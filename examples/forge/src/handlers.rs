use crate::{Routes, auth::*, domain::*, jobs::Notify, models::*};
use cadre::{
    auth::{PasswordHashError, VerifyOutcome},
    forms::{FlashForm, FlashPayload},
    prelude::*,
};
use garde::Validate;
use serde::Deserialize;
use topcoat::router::error::{SeeOther, bad_request, not_found};

#[derive(Deserialize, Validate)]
pub struct Login {
    #[garde(email, length(max = 254))]
    email: String,
    #[garde(length(min = 1, max = 200))]
    password: String,
}
flash_fields!(Login{email=>EMAIL} skip{password});
pub async fn signin(
    cx: &Cx,
    r: Routes,
    (mut db, auth): Session,
    form: FlashForm<Login>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(f) => f.into_inner(),
        Err(e) => return Flash::put_redirect(cx, r.login.url_static(), e.into_payload()).await,
    };
    let u = Account::filter_by_email(&input.email)
        .first()
        .exec(&mut db)
        .await?;
    let result = cx
        .password_hasher()?
        .verify_password(
            &input.password,
            u.as_ref().map(|u| u.password_hash.as_str()),
        )
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let (VerifyOutcome::Valid { .. }, Some(account)) = (result, u) else {
        return Flash::put_redirect(
            cx,
            r.login.url_static(),
            FlashPayload::message("Check your email and password.").with_old(&input),
        )
        .await;
    };
    let mut tx = db.begin().await?;
    let u = Account::filter_by_id(account.id)
        .filter(Account::fields().password_hash().eq(&account.password_hash))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let target = match Membership::filter(Membership::fields().user().eq(u.id))
        .order_by(Membership::fields().id().asc())
        .first()
        .exec(&mut tx)
        .await?
    {
        Some(m) => r.projects.url(m.org)?,
        None => r.reviews.url_static(),
    };
    let cookie = auth.login_in_tx(cx, &mut tx, &u).await?;
    tx.commit_and(cookie).await?;
    Ok(target.see_other())
}
pub async fn logout(cx: &Cx, r: Routes, (mut db, auth): Session) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let cookie = auth.logout_in_tx(cx, &mut tx).await?;
    tx.commit_and(cookie).await?;
    Ok(r.home.url_static().see_other())
}

pub async fn new(
    cx: &Cx,
    (org, id): (OrgId, ProjectId),
    routes: Routes,
    (mut db, auth): Session,
    form: FlashForm<Draft>,
) -> Result<SeeOther> {
    let back = routes.projects.url(org)?;
    let draft = match form.validate() {
        Ok(v) => v.into_inner(),
        Err(e) => return Flash::redirect_invalid(cx, back, e).await,
    };
    if let Some(error) = draft.invalid() {
        return Flash::put_redirect(cx, back, FlashPayload::message(error).with_old(&draft)).await;
    }
    let mut tx = db.begin().await?;
    let record = writer(&mut tx, org, id, auth.user(cx)?.id).await?;
    let proof = auth.write(cx, &mut tx, record).await?;
    let release = create(proof, &draft).await?;
    tx.commit().await?;
    Ok(routes.release.url(release)?.see_other())
}

pub async fn edit(
    cx: &Cx,
    path: crate::ReleasePath,
    routes: Routes,
    (mut db, auth): Session,
    form: FlashForm<Edit>,
) -> Result<SeeOther> {
    let back = routes.release.url(path.2)?;
    let edit = match form.validate() {
        Ok(v) => v,
        Err(e) => {
            if e.old()
                .get(Edit::REVISION)
                .and_then(|v| v.parse::<i64>().ok())
                .is_none_or(|v| v < 1)
            {
                return Err(bad_request("Missing or invalid base revision").into());
            }
            return Flash::redirect_invalid(cx, back, e).await;
        }
    };

    if let Some(error) = edit.draft.invalid() {
        return Flash::put_redirect(
            cx,
            back,
            FlashPayload::message(error).with_old(edit.as_ref()),
        )
        .await;
    }
    cx.execute(revise, auth, &mut db, path, edit).await?;
    Ok(back.see_other())
}
#[derive(Validate, Deserialize)]
pub struct Pin {
    #[garde(range(min = 1))]
    revision: i64,
}
pub async fn request(
    cx: &Cx,
    path: crate::ReleasePath,
    routes: Routes,
    (mut db, auth): Session,
    ValidatedForm(input): ValidatedForm<Pin>,
) -> Result<SeeOther> {
    let id = cx
        .execute(request_review, auth, &mut db, path, input.revision)
        .await?;
    Ok(routes.release.url(id)?.see_other())
}

#[derive(Validate, Deserialize)]
pub struct Vote {
    #[garde(range(min = 1))]
    revision: i64,
    #[garde(length(min = 1, max = 12))]
    verdict: String,
    #[garde(length(max = 500))]
    reason: String,
}
flash_fields!(Vote{reason=>REASON}skip{revision,verdict});
pub async fn review(
    cx: &Cx,
    path: crate::ReleasePath,
    routes: Routes,
    (mut db, auth): Session,
    form: FlashForm<Vote>,
) -> Result<SeeOther> {
    let back = routes.release.url(path.2)?;
    let f = match form.validate() {
        Ok(f) => f.into_inner(),
        Err(e) => return Flash::put_redirect(cx, back, e.into_payload()).await,
    };
    let mut tx = db.begin().await?;
    let proof = auth.write(cx, &mut tx, CastReview.on(path)).await?;
    let r = proof.resource().release();
    current(r, f.revision)?;
    if r.status == "draft" {
        return Err(Conflict("Wait for the author to request review.").into());
    }
    if !matches!(f.verdict.as_str(), "approve" | "changes") {
        return Err(bad_request("Unknown verdict").into());
    }
    if f.verdict == "changes" && f.reason.trim().is_empty() {
        tx.rollback().await?;
        return Flash::put_redirect(
            cx,
            back,
            FlashPayload::message("Explain the requested changes.").with_old(&f),
        )
        .await;
    }
    record_review(proof, &f).await?;
    tx.commit().await?;
    Ok(back.see_other())
}
async fn record_review(proof: Proof<'_, '_, CastReview>, f: &Vote) -> Result<()> {
    let (review_tx, target, reviewer) = proof.into_parts();
    let r = target.release();
    let v = head(review_tx, r).await?;
    let reviewer = reviewer.id;
    let generation = target.generation();
    if Review::filter_by_revision_and_reviewer_and_generation(v.id, reviewer, generation)
        .first()
        .exec(&mut *review_tx)
        .await?
        .is_some()
    {
        return Err(Conflict("You already reviewed this revision.").into());
    }
    Review::create()
        .revision(v.id)
        .reviewer(reviewer)
        .generation(generation)
        .verdict(&f.verdict)
        .reason(&f.reason)
        .exec(&mut *review_tx)
        .await?;
    let action = if f.verdict == "approve" {
        "Approved"
    } else {
        "Requested changes on"
    };
    audit(
        review_tx,
        r.id,
        reviewer,
        format!("{action} r{} {}", r.revision, f.reason),
    )
    .await
}

#[derive(Deserialize, Validate)]
pub struct Schedule {
    #[garde(range(min = 1))]
    revision: i64,
    #[garde(length(min = 1, max = 12))]
    action: String,
    #[serde(default)]
    #[garde(length(max = 32))]
    due: String,
}
flash_fields!(Schedule{due=>DUE}skip{revision,action});
pub async fn manage(
    cx: &Cx,
    path: crate::ReleasePath,
    routes: Routes,
    (mut db, auth, notify): (Db, Auth<Backend>, Job<Notify>),
    form: FlashForm<Schedule>,
) -> Result<SeeOther> {
    let back = routes.release.url(path.2)?;
    let f = match form.validate() {
        Ok(f) => f.into_inner(),
        Err(e) => return Flash::put_redirect(cx, back, e.into_payload()).await,
    };
    let mut tx = db.begin().await?;
    let grant = auth.write(cx, &mut tx, PlanRelease.on(path)).await?;
    current(grant.resource().release(), f.revision)?;
    let when = match f.action.as_str() {
        "cancel" => PublicationPlan::Cancel,
        "publish" => PublicationPlan::Now,
        "schedule" => {
            let now = now_utc(cx)?;
            let Some(due) = format!("{}Z", f.due)
                .parse::<jiff::Timestamp>()
                .ok()
                .filter(|t| *t > now)
            else {
                tx.rollback().await?;
                return Flash::put_redirect(
                    cx,
                    back,
                    FlashPayload::message("Choose a future date and time in UTC.").with_old(&f),
                )
                .await;
            };
            PublicationPlan::At(due)
        }
        _ => return Err(bad_request("Unknown publication command").into()),
    };
    if let Some(blockers) = plan(grant, when, notify).await? {
        tx.rollback().await?;
        return Flash::put_redirect(cx, back, FlashPayload::message(blockers).with_old(&f)).await;
    }
    tx.commit().await?;
    Ok(back.see_other())
}

#[derive(Deserialize, Validate)]
pub struct Setting {
    #[garde(length(min = 1, max = 24))]
    setting: String,
    #[garde(skip)]
    enabled: bool,
}
pub async fn configure(
    cx: &Cx,
    (org, id): (OrgId, ProjectId),
    routes: Routes,
    (mut db, auth): Session,
    ValidatedForm(f): ValidatedForm<Setting>,
) -> Result<SeeOther> {
    cx.execute(configure_project, auth, &mut db, (org, id), f)
        .await?;
    Ok(routes.settings.url((org, id))?.see_other())
}

async fn configure_project(
    proof: Proof<'_, '_, Administer>,
    f: cadre::Validated<Setting>,
) -> Result<()> {
    let (tx, mut record, _) = proof.into_parts();
    let id = record.project.id;
    match f.setting.as_str() {
        "production" | "staging" => {
            let mut env = Environment::filter_by_project_and_name(id, &f.setting)
                .first()
                .exec(tx)
                .await?
                .ok_or_else(not_found)?;
            env.update().enabled(f.enabled).exec(tx).await?;
        }
        "integration" => {
            record
                .project
                .update()
                .connected(f.enabled)
                .exec(tx)
                .await?;
        }
        "failure" => {
            record
                .project
                .update()
                .simulate_failure(f.enabled)
                .exec(tx)
                .await?;
        }
        _ => return Err(bad_request("Unknown setting").into()),
    }
    Ok(())
}

#[derive(Deserialize, Validate)]
pub struct Seat {
    #[garde(length(min = 1, max = 12))]
    role: String,
}
pub async fn assign(
    cx: &Cx,
    (org, id, user): (OrgId, ProjectId, i64),
    routes: Routes,
    (mut db, auth): Session,
    ValidatedForm(f): ValidatedForm<Seat>,
) -> Result<SeeOther> {
    cx.execute(assign_role, auth, &mut db, (org, id), (user, f))
        .await?;
    Ok(routes.settings.url((org, id))?.see_other())
}

async fn assign_role(
    proof: Proof<'_, '_, Administer>,
    (user, f): (i64, cadre::Validated<Seat>),
) -> Result<()> {
    let (tx, record, actor) = proof.into_parts();
    let (org, id) = (record.project.org, record.project.id);
    if user == actor.id {
        return Err(Conflict("Ask another admin to change your own role.").into());
    }
    if !matches!(
        f.role.as_str(),
        "author" | "reviewer" | "manager" | "admin" | "revoked"
    ) {
        return Err(bad_request("Unknown role").into());
    }
    Membership::filter_by_org_and_user(org, user)
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?;
    let mut seat = Assignment::filter_by_project_and_user(id, user)
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?;
    if f.role != seat.role {
        let generation = seat.generation + 1;
        seat.update()
            .role(&f.role)
            .generation(generation)
            .exec(tx)
            .await?;
    }
    Ok(())
}

pub async fn retry(
    cx: &Cx,
    (org, id, notice): (OrgId, ProjectId, i64),
    routes: Routes,
    (mut db, auth, notify): (Db, Auth<Backend>, Job<Notify>),
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let record = writer(&mut tx, org, id, auth.user(cx)?.id).await?;
    let proof = auth.write(cx, &mut tx, ManageRelease.on(record)).await?;
    retry_notice(proof, notice, &notify).await?;
    tx.commit().await?;
    Ok(routes.operations.url_static().see_other())
}

async fn retry_notice(
    proof: Proof<'_, '_, ManageRelease>,
    notice: i64,
    notify: &Job<Notify>,
) -> Result<()> {
    let (tx, record, _) = proof.into_parts();
    let id = record.project.id;
    let mut n = Notice::filter_by_id(notice)
        .first()
        .exec(tx)
        .await?
        .filter(|n| n.project == id)
        .ok_or_else(not_found)?;
    if n.state != "failed" {
        return Err(Conflict("Only failed notices can be retried.").into());
    }
    n.update().state("queued").exec(tx).await?;
    notify
        .enqueue(
            tx,
            Notify {
                notice,
                project: id,
                attempt: n.attempts + 1,
            },
        )
        .await?;
    Ok(())
}
