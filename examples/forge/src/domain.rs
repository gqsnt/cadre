use crate::{auth::*, jobs::Notify, models::*};
use cadre::prelude::*;
use garde::Validate;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::Executor;
use topcoat::router::error::not_found;

#[derive(Debug)]
pub struct Conflict(pub &'static str);
impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Conflict {}
impl IntoProblem for Conflict {
    fn into_problem(&self) -> Problem {
        Problem::conflict("release_conflict", self.0)
    }
}

// All changes, including callbacks, take this lock first and only then
// read grants, release heads, intents and the latest build.
pub async fn lock(tx: &mut Tx<'_>, id: ProjectId) -> Result<Project> {
    toasty::sql::query("SELECT id FROM projects WHERE id=$1 FOR UPDATE")
        .bind(id.get())
        .exec(tx)
        .await?;
    Project::filter_by_id(id)
        .first()
        .exec(tx)
        .await?
        .ok_or_else(|| not_found().into())
}
pub async fn writer(tx: &mut Tx<'_>, org: OrgId, id: ProjectId, user: i64) -> Result<AccessRecord> {
    let p = lock(tx, id).await?;
    if p.org != org {
        return Err(not_found().into());
    }
    AccessRecord::load(tx, p, user).await
}
pub async fn head(db: &mut dyn Executor, r: &Release) -> Result<Revision> {
    Revision::filter_by_release_and_number(r.id, r.revision)
        .first()
        .exec(db)
        .await?
        .ok_or_else(|| not_found().into())
}
pub async fn audit(
    tx: &mut Tx<'_>,
    release: ReleaseId,
    actor: i64,
    event: impl Into<String>,
) -> Result<()> {
    Audit::create()
        .release(release)
        .actor(actor)
        .event(event.into())
        .occurred_at(tx.now_utc())
        .exec(tx)
        .await?;
    Ok(())
}

#[derive(Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    #[garde(length(min = 1, max = 40))]
    pub version: String,
    #[garde(length(min = 1, max = 4000))]
    pub notes: String,
    #[garde(length(min = 7, max = 64))]
    pub commit: String,
    #[garde(length(min = 1, max = 20))]
    pub target: String,
}
flash_fields!(Draft{version=>VERSION,notes=>NOTES,commit=>COMMIT,target=>TARGET});
pub fn digest_ok(value: &str) -> bool {
    (7..=64).contains(&value.len())
        && value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
impl Draft {
    pub fn invalid(&self) -> Option<&'static str> {
        if self.version.split('.').count() != 3
            || !self.version.split('.').all(|v| {
                !v.is_empty()
                    && (v == "0" || !v.starts_with('0'))
                    && v.bytes().all(|c| c.is_ascii_digit())
            })
        {
            return Some("Enter a three-part version such as 2.4.0.");
        }
        if self.notes.trim().is_empty() {
            return Some("Write release notes before saving.");
        }
        if !digest_ok(&self.commit) {
            return Some("Use 7 to 64 lowercase hexadecimal characters for the commit.");
        }
        if !matches!(self.target.as_str(), "production" | "staging") {
            return Some("Select production or staging.");
        }
        None
    }
    async fn save(&self, tx: &mut Tx<'_>, release: ReleaseId, number: i64) -> Result<()> {
        // A conflict on this specific key means another revision occupies the slot.
        // Leave every other database error intact.
        let now = tx.now_utc();
        let timestamp = cadre::data::timestamp_bind_value(tx.capability().native_timestamp, now);
        let inserted = toasty::sql::statement(
            "INSERT INTO revisions (release, number, version, notes, target, digest, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (release, number) DO NOTHING",
        )
        .bind(release.get())
        .bind(number)
        .bind(self.version.as_str())
        .bind(self.notes.as_str())
        .bind(self.target.as_str())
        .bind(self.commit.as_str())
        .bind(timestamp)
        .exec(tx)
        .await?;
        if inserted == 0 {
            return Err(Conflict("This revision already exists. Reload the draft.").into());
        }
        Ok(())
    }
}
pub async fn create(proof: Proof<'_, '_, CreateDraft>, draft: &Draft) -> Result<ReleaseId> {
    let (tx, record, actor) = proof.into_parts();
    let author = actor.id;
    let r = Release::create()
        .project(record.project.id)
        .author(author)
        .revision(1)
        .status("draft")
        .exec(tx)
        .await?;
    draft.save(tx, r.id, 1).await?;
    audit(tx, r.id, author, "Created draft · r1").await?;
    Ok(r.id)
}
#[derive(Deserialize, Validate)]
pub struct Edit {
    #[garde(range(min = 1))]
    revision: i64,
    #[serde(flatten)]
    #[garde(dive)]
    pub draft: Draft,
}
impl Edit {
    pub const REVISION: &'static str = "revision";
}
impl cadre::forms::Flashable for Edit {
    // Decode failures are never automatically attached to a newer revision.
    fn write_flash_old_input(&self, out: &mut cadre::forms::FlashOldInput) {
        self.draft.write_flash_old_input(out);
        out.insert(Edit::REVISION, self.revision.to_string());
    }
}
pub fn current(r: &Release, revision: i64) -> Result<()> {
    if r.revision != revision {
        return Err(Conflict("Stale revision. Reload and compare your changes.").into());
    }
    if matches!(r.status.as_str(), "cancelled" | "published") {
        return Err(Conflict("Release closed. Create a new draft.").into());
    }
    Ok(())
}
pub async fn revise(draft: Proof<'_, '_, EditDraft>, edit: cadre::Validated<Edit>) -> Result<()> {
    let (tx, target, author) = draft.into_parts();
    let r = target.release();
    current(r, edit.revision)?;
    let draft = edit.into_inner().draft;
    let v = head(tx, r).await?;
    if v.notes == draft.notes
        && v.digest == draft.commit
        && v.version == draft.version
        && v.target == draft.target
    {
        return Err(Conflict("Change the release details before saving a revision.").into());
    }
    let next = r.revision + 1;
    advance(tx, r, next, "draft").await?;
    supersede(tx, r.id).await?;
    draft.save(tx, r.id, next).await?;
    audit(
        tx,
        r.id,
        author.id,
        format!("Saved r{next} · prior reviews and schedules cleared"),
    )
    .await
}

async fn advance(tx: &mut Tx<'_>, r: &Release, number: i64, status: &str) -> Result<()> {
    let f = Release::fields();
    let write = Release::filter_by_id(r.id)
        .filter(f.project().eq(r.project))
        .filter(f.author().eq(r.author))
        .filter(f.revision().eq(r.revision))
        .filter(f.status().eq(&r.status))
        .update()
        .revision(number)
        .status(status);
    if !cadre::update_one(tx, write).await? {
        return Err(Conflict("Draft changed during the operation.").into());
    }
    Ok(())
}
pub async fn request_review(draft: Proof<'_, '_, EditDraft>, base: i64) -> Result<ReleaseId> {
    let (tx, target, author) = draft.into_parts();
    let r = target.release();
    current(r, base)?;
    if r.status != "draft" {
        return Err(Conflict("This revision has already been submitted for review.").into());
    }
    advance(tx, r, r.revision, "review").await?;
    audit(
        tx,
        r.id,
        author.id,
        format!("Requested review of r{}", r.revision),
    )
    .await?;
    Ok(r.id)
}
pub async fn supersede(tx: &mut Tx<'_>, release: ReleaseId) -> Result<()> {
    Intent::filter(Intent::fields().release().eq(release))
        .filter(Intent::fields().state().eq("pending"))
        .update()
        .state("superseded")
        .exec(tx)
        .await?;
    Ok(())
}

pub struct Gates {
    pub latest: Option<Observation>,
    pub reviews: Vec<(Review, bool)>,
    pub approved: usize,
    pub needed: usize,
    pub blockers: Vec<String>,
}
pub async fn gates(db: &mut dyn Executor, p: &Project, r: &Release, v: &Revision) -> Result<Gates> {
    let mut blockers = Vec::new();
    if r.status == "draft" {
        blockers.push("Author must request review.".into());
    }
    let needed = if v.target == "production" { 2 } else { 1 };
    if !Environment::filter_by_project_and_name(p.id, &v.target)
        .first()
        .exec(db)
        .await?
        .is_some_and(|e| e.enabled)
    {
        blockers.push(format!(
            "{} is disabled. Ask an admin to enable it.",
            v.target
        ));
    }
    if !p.connected {
        blockers.push("Build integration disconnected.".into());
    }
    let f = Observation::fields();
    let latest = Observation::filter(f.project().eq(p.id))
        .filter(f.digest().eq(&v.digest))
        .order_by(f.run_id().desc())
        .order_by(f.attempt().desc())
        .order_by(f.sequence().desc())
        .first()
        .exec(db)
        .await?;
    match &latest {
        Some(b) if b.result == "success" => (),
        Some(b) => blockers.push(format!(
            "Run {} attempt {} is {}.",
            b.run_id, b.attempt, b.result
        )),
        None => blockers.push(format!("Waiting for a successful build of {}.", v.digest)),
    }
    let mut reviews = Vec::new();
    let mut approved = 0;
    for review in Review::filter(Review::fields().revision().eq(v.id))
        .order_by(Review::fields().id().asc())
        .exec(db)
        .await?
    {
        let live = review.reviewer != r.author
            && Assignment::filter_by_project_and_user(p.id, review.reviewer)
                .first()
                .exec(db)
                .await?
                .is_some_and(|a| a.role == "reviewer" && a.generation == review.generation)
            && Membership::filter_by_org_and_user(p.org, review.reviewer)
                .first()
                .exec(db)
                .await?
                .is_some()
            && Account::filter_by_id(review.reviewer)
                .first()
                .exec(db)
                .await?
                .is_some();
        if review.verdict == "changes" {
            blockers.push("Changes requested. The author must save a new revision.".into())
        } else if live {
            approved += 1;
        }
        reviews.push((review, live));
    }
    if approved < needed {
        blockers.push(format!(
            "{approved} of {needed} current approvals. Ask another reviewer."
        ));
    }
    if Publication::filter_by_project_and_target_and_version(p.id, &v.target, &v.version)
        .first()
        .exec(db)
        .await?
        .is_some()
    {
        blockers.push(format!("{} already published to {}.", v.version, v.target));
    }
    Ok(Gates {
        latest,
        reviews,
        approved,
        needed,
        blockers,
    })
}

pub enum PublicationPlan {
    Cancel,
    Now,
    At(Timestamp),
}

/// Returns blockers for a schedule that needs operator attention.
pub async fn plan(
    proof: Proof<'_, '_, PlanRelease>,
    when: PublicationPlan,
    notify: Job<Notify>,
) -> Result<Option<String>> {
    let (tx, target, user) = proof.into_parts();
    let (record, mut r) = target.into_release();
    let manager = user.id;
    if matches!(when, PublicationPlan::Cancel) {
        supersede(tx, r.id).await?;
        r.update().status("cancelled").exec(tx).await?;
        audit(tx, r.id, manager, "Cancelled release").await?;
        return Ok(None);
    }
    if r.status == "draft" {
        return Err(Conflict("The author must request review first.").into());
    }
    let v = head(tx, &r).await?;
    let due = if let PublicationPlan::At(due) = when {
        let checks = gates(tx, &record.project, &r, &v).await?;
        if !checks.blockers.is_empty() {
            return Ok(Some(checks.blockers.join(" ")));
        }
        due
    } else {
        tx.now_utc()
    };
    supersede(tx, r.id).await?;
    let mut intent = Intent::create()
        .project(r.project)
        .release(r.id)
        .revision(v.id)
        .manager(manager)
        .generation(record.seat.generation)
        .due(due)
        .wake(due)
        .state("pending")
        .reason("")
        .exec(tx)
        .await?;
    audit(
        tx,
        r.id,
        manager,
        format!("Scheduled r{} for {due}", r.revision),
    )
    .await?;
    if matches!(when, PublicationPlan::Now) {
        publish(tx, &record.project, &mut r, &mut intent, notify).await?;
    } else {
        r.update().status("scheduled").exec(tx).await?;
    }
    Ok(None)
}

pub async fn block(tx: &mut Tx<'_>, r: &mut Release, i: &mut Intent, reason: &str) -> Result<()> {
    i.update().state("blocked").reason(reason).exec(tx).await?;
    r.update().status("blocked").exec(tx).await?;
    audit(tx, r.id, i.manager, format!("Blocked · {reason}")).await
}

// Both execution paths enter here with manager authority checked under lock.
pub async fn publish(
    tx: &mut Tx<'_>,
    p: &Project,
    r: &mut Release,
    i: &mut Intent,
    notify: Job<Notify>,
) -> Result<()> {
    let v = head(tx, r).await?;
    if i.revision != v.id
        || i.project != p.id
        || i.release != r.id
        || r.project != p.id
        || r.status == "published"
        || r.status == "cancelled"
        || i.state != "pending"
        || i.due > tx.now_utc()
    {
        return Ok(());
    }
    let checks = gates(tx, p, r, &v).await?;
    if !checks.blockers.is_empty() {
        return block(tx, r, i, &checks.blockers.join(" ")).await;
    }
    let output = Publication::create()
        .project(p.id)
        .release(r.id)
        .revision(v.id)
        .version(&v.version)
        .target(&v.target)
        .notes(&v.notes)
        .digest(&v.digest)
        .published_at(tx.now_utc())
        .exec(tx)
        .await?;
    let notice = Notice::create()
        .project(p.id)
        .publication(output.id)
        .state("queued")
        .attempts(0)
        .message(format!(
            "{} {} published to {}",
            p.name, v.version, v.target
        ))
        .exec(tx)
        .await?;
    notify
        .enqueue(
            tx,
            Notify {
                project: p.id,
                notice: notice.id,
                attempt: 1,
            },
        )
        .await?;
    r.update().status("published").exec(tx).await?;
    i.update().state("published").exec(tx).await?;
    audit(
        tx,
        r.id,
        i.manager,
        format!(
            "Published {} to {} · notice #{} queued",
            v.version, v.target, notice.id
        ),
    )
    .await
}
