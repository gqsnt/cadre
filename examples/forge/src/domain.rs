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
pub async fn lock(tx: &mut Tx<'_>, id: i64) -> Result<Project> {
    toasty::sql::query("SELECT id FROM projects WHERE id=$1 FOR UPDATE")
        .bind(id)
        .exec(tx)
        .await?;
    Project::filter_by_id(id)
        .first()
        .exec(tx)
        .await?
        .ok_or_else(|| not_found().into())
}
pub async fn writer(tx: &mut Tx<'_>, org: i64, id: i64, user: i64) -> Result<AccessRecord> {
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
    release: i64,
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
    async fn save(&self, tx: &mut Tx<'_>, release: i64, number: i64) -> Result<()> {
        Revision::create()
            .release(release)
            .number(number)
            .version(&self.version)
            .notes(&self.notes)
            .target(&self.target)
            .digest(&self.commit)
            .created_at(tx.now_utc())
            .exec(tx)
            .await?;
        Ok(())
    }
}
pub async fn create(tx: &mut Tx<'_>, proof: Proof<'_, CreateDraft>, draft: &Draft) -> Result<i64> {
    let author = proof.user().id;
    let r = Release::create()
        .project(proof.resource().project.id)
        .author(author)
        .revision(1)
        .status("draft")
        .exec(tx)
        .await?;
    draft.save(tx, r.id, 1).await?;
    audit(tx, r.id, author, "Created draft · r1").await?;
    Ok(r.id)
}
pub async fn revise(
    tx: &mut Tx<'_>,
    proof: Proof<'_, EditDraft>,
    r: &mut Release,
    draft: &Draft,
) -> Result<()> {
    let next = r.revision + 1;
    supersede(tx, r.id).await?;
    r.update().revision(next).status("draft").exec(tx).await?;
    draft.save(tx, r.id, next).await?;
    audit(
        tx,
        r.id,
        proof.user().id,
        format!("Saved r{next} · prior reviews and schedules cleared"),
    )
    .await
}
pub async fn supersede(tx: &mut Tx<'_>, release: i64) -> Result<()> {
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

pub async fn plan(
    tx: &mut Tx<'_>,
    proof: Proof<'_, ManageRelease>,
    r: &mut Release,
    v: &Revision,
    due: Timestamp,
) -> Result<Intent> {
    let manager = proof.user().id;
    supersede(tx, r.id).await?;
    let intent = Intent::create()
        .project(r.project)
        .release(r.id)
        .revision(v.id)
        .manager(manager)
        .generation(proof.resource().seat.generation)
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
    Ok(intent)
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
