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

#[derive(Deserialize, Validate)]
pub struct Notes {
    #[garde(length(min = 1, max = 40))]
    version: String,
    #[garde(length(min = 1, max = 4000))]
    notes: String,
    #[garde(length(min = 7, max = 64))]
    commit: String,
    #[garde(length(min = 1, max = 20))]
    target: String,
    #[garde(range(min = 1))]
    revision: Option<i64>,
}
flash_fields!(Notes{version=>VERSION,notes=>NOTES,commit=>COMMIT,target=>TARGET}skip{revision});
impl Notes {
    fn draft(self) -> Draft {
        Draft {
            version: self.version,
            notes: self.notes,
            commit: self.commit,
            target: self.target,
        }
    }
}
async fn parse(
    form: FlashForm<Notes>,
    cx: &Cx,
    back: RouteUrl<Get>,
) -> Result<std::result::Result<(Draft, Option<i64>), SeeOther>> {
    let f = match form.validate() {
        Ok(f) => f.into_inner(),
        Err(e) => return Ok(Err(Flash::put_redirect(cx, back, e.into_payload()).await?)),
    };
    let revision = f.revision;
    let draft = f.draft();
    if let Some(error) = draft.invalid() {
        return Ok(Err(Flash::put_redirect(
            cx,
            back,
            FlashPayload::message(error).with_old(&draft),
        )
        .await?));
    }
    Ok(Ok((draft, revision)))
}
pub async fn new(
    cx: &Cx,
    (org, id): (i64, i64),
    routes: Routes,
    (mut db, auth): Session,
    form: FlashForm<Notes>,
) -> Result<SeeOther> {
    let (draft, _) = match parse(form, cx, routes.projects.url(org)?).await? {
        Ok(v) => v,
        Err(redirect) => return Ok(redirect),
    };
    let mut tx = db.begin().await?;
    let record = writer(&mut tx, org, id, auth.user(cx)?.id).await?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, CreateDraft, &record)
        .await?;
    let release = create(&mut tx, proof, &draft).await?;
    tx.commit().await?;
    Ok(routes.release.url(release)?.see_other())
}

pub type Path = (i64, i64, i64);
async fn load(tx: &mut Tx<'_>, user: i64, (org, p, id): Path) -> Result<(AccessRecord, Release)> {
    let record = writer(tx, org, p, user).await?;
    let r = Release::filter_by_id(id)
        .first()
        .exec(tx)
        .await?
        .filter(|r| r.project == p)
        .ok_or_else(not_found)?;
    Ok((record, r))
}
fn current(r: &Release, revision: i64) -> Result<()> {
    if r.revision != revision {
        return Err(Conflict("Stale revision. Reload and compare your changes.").into());
    }
    if matches!(r.status.as_str(), "cancelled" | "published") {
        return Err(Conflict("Release closed. Create a new draft.").into());
    }
    Ok(())
}
pub async fn edit(
    cx: &Cx,
    path: Path,
    routes: Routes,
    (mut db, auth): Session,
    form: FlashForm<Notes>,
) -> Result<SeeOther> {
    let back = routes.release.url(path.2)?;
    let (draft, revision) = match parse(form, cx, back.clone()).await? {
        Ok(v) => v,
        Err(redirect) => return Ok(redirect),
    };
    let mut tx = db.begin().await?;
    let (record, mut r) = load(&mut tx, auth.user(cx)?.id, path).await?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, EditDraft(r.author), &record)
        .await?;
    current(&r, revision.ok_or_else(|| bad_request("Missing revision"))?)?;
    let v = head(&mut tx, &r).await?;
    if v.notes == draft.notes
        && v.digest == draft.commit
        && v.version == draft.version
        && v.target == draft.target
    {
        return Err(Conflict("Change the release details before saving a revision.").into());
    }
    revise(&mut tx, proof, &mut r, &draft).await?;
    tx.commit().await?;
    Ok(back.see_other())
}
#[derive(Validate, Deserialize)]
pub struct Pin {
    #[garde(range(min = 1))]
    revision: i64,
}
pub async fn request(
    cx: &Cx,
    path: Path,
    routes: Routes,
    (mut db, auth): Session,
    ValidatedForm(input): ValidatedForm<Pin>,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let (record, mut r) = load(&mut tx, auth.user(cx)?.id, path).await?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, EditDraft(r.author), &record)
        .await?;
    current(&r, input.revision)?;
    if r.status != "draft" {
        return Err(Conflict("This revision has already been submitted for review.").into());
    }
    r.update().status("review").exec(&mut tx).await?;
    audit(
        &mut tx,
        r.id,
        proof.user().id,
        format!("Requested review of r{}", r.revision),
    )
    .await?;
    tx.commit().await?;
    Ok(routes.release.url(r.id)?.see_other())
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
    path: Path,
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
    let (record, r) = load(&mut tx, auth.user(cx)?.id, path).await?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, CastReview(r.author), &record)
        .await?;
    current(&r, f.revision)?;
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
    let v = head(&mut tx, &r).await?;
    let reviewer = proof.user().id;
    let generation = record.seat.generation;
    if Review::filter_by_revision_and_reviewer_and_generation(v.id, reviewer, generation)
        .first()
        .exec(&mut tx)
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
        .exec(&mut tx)
        .await?;
    let action = if f.verdict == "approve" {
        "Approved"
    } else {
        "Requested changes on"
    };
    audit(
        &mut tx,
        r.id,
        reviewer,
        format!("{action} r{} {}", r.revision, f.reason),
    )
    .await?;
    tx.commit().await?;
    Ok(back.see_other())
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
    path: Path,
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
    let (record, mut r) = load(&mut tx, auth.user(cx)?.id, path).await?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, ManageRelease, &record)
        .await?;
    current(&r, f.revision)?;
    match f.action.as_str() {
        "cancel" => {
            supersede(&mut tx, r.id).await?;
            r.update().status("cancelled").exec(&mut tx).await?;
            audit(&mut tx, r.id, proof.user().id, "Cancelled release").await?;
        }
        "schedule" | "publish" => {
            if r.status == "draft" {
                return Err(Conflict("The author must request review first.").into());
            }
            let v = head(&mut tx, &r).await?;
            let now = tx.now_utc();
            if f.action == "publish" {
                let mut i = plan(&mut tx, proof, &mut r, &v, now).await?;
                publish(&mut tx, &record.project, &mut r, &mut i, notify).await?;
            } else {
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
                let checks = gates(&mut tx, &record.project, &r, &v).await?;
                if !checks.blockers.is_empty() {
                    tx.rollback().await?;
                    return Flash::put_redirect(
                        cx,
                        back,
                        FlashPayload::message(checks.blockers.join(" ")).with_old(&f),
                    )
                    .await;
                }
                plan(&mut tx, proof, &mut r, &v, due).await?;
                r.update().status("scheduled").exec(&mut tx).await?;
            }
        }
        _ => return Err(bad_request("Unknown publication command").into()),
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
    (org, id): (i64, i64),
    routes: Routes,
    (mut db, auth): Session,
    ValidatedForm(f): ValidatedForm<Setting>,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let mut record = writer(&mut tx, org, id, auth.user(cx)?.id).await?;
    auth.authorize_in_tx(cx, &mut tx, Administer, &record)
        .await?;
    match f.setting.as_str() {
        "production" | "staging" => {
            let mut env = Environment::filter_by_project_and_name(id, &f.setting)
                .first()
                .exec(&mut tx)
                .await?
                .ok_or_else(not_found)?;
            env.update().enabled(f.enabled).exec(&mut tx).await?;
        }
        "integration" => {
            record
                .project
                .update()
                .connected(f.enabled)
                .exec(&mut tx)
                .await?;
        }
        "failure" => {
            record
                .project
                .update()
                .simulate_failure(f.enabled)
                .exec(&mut tx)
                .await?;
        }
        _ => return Err(bad_request("Unknown setting").into()),
    }
    tx.commit().await?;
    Ok(routes.settings.url((org, id))?.see_other())
}

#[derive(Deserialize, Validate)]
pub struct Seat {
    #[garde(length(min = 1, max = 12))]
    role: String,
}
pub async fn assign(
    cx: &Cx,
    (org, id, user): Path,
    routes: Routes,
    (mut db, auth): Session,
    ValidatedForm(f): ValidatedForm<Seat>,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let record = writer(&mut tx, org, id, auth.user(cx)?.id).await?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, Administer, &record)
        .await?;
    if user == proof.user().id {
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
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let mut seat = Assignment::filter_by_project_and_user(id, user)
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    if f.role != seat.role {
        let generation = seat.generation + 1;
        seat.update()
            .role(&f.role)
            .generation(generation)
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await?;
    Ok(routes.settings.url((org, id))?.see_other())
}
pub async fn retry(
    cx: &Cx,
    (org, id, notice): Path,
    routes: Routes,
    (mut db, auth, notify): (Db, Auth<Backend>, Job<Notify>),
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let record = writer(&mut tx, org, id, auth.user(cx)?.id).await?;
    auth.authorize_in_tx(cx, &mut tx, ManageRelease, &record)
        .await?;
    let mut n = Notice::filter_by_id(notice)
        .first()
        .exec(&mut tx)
        .await?
        .filter(|n| n.project == id)
        .ok_or_else(not_found)?;
    if n.state != "failed" {
        return Err(Conflict("Only failed notices can be retried.").into());
    }
    n.update().state("queued").exec(&mut tx).await?;
    notify
        .enqueue(
            &mut tx,
            Notify {
                notice,
                project: id,
                attempt: n.attempts + 1,
            },
        )
        .await?;
    tx.commit().await?;
    Ok(routes.operations.url_static().see_other())
}
