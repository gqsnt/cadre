use crate::{auth::*, models::*};
use cadre::{BearerLabel, Error, PasswordHasher, Result, RuntimeScope, auth::PasswordHasherConfig};
use jiff::SignedDuration;

pub async fn seed(runtime: &RuntimeScope) -> Result<()> {
    runtime.require_non_production()?;
    let mut db = runtime.db()?;
    let mut tx = db.begin().await?;
    toasty::sql::query("SELECT 1 FROM pg_advisory_xact_lock(4107000)")
        .exec(&mut tx)
        .await?;
    if Organization::all().first().exec(&mut tx).await?.is_some() {
        return Ok(());
    }
    let hasher = PasswordHasher::new(PasswordHasherConfig::default())?;
    for (org_name, project, public, description) in [
        (
            "Northline",
            "Switchyard",
            true,
            "A routing library for offline maps",
        ),
        (
            "Halftone",
            "Inkwell",
            false,
            "Internal print and layout tools",
        ),
    ] {
        let org = Organization::create().name(org_name).exec(&mut tx).await?;
        let p = Project::create()
            .name(project)
            .org(org.id)
            .public(public)
            .description(description)
            .connected(true)
            .simulate_failure(false)
            .exec(&mut tx)
            .await?;
        for name in ["production", "staging"] {
            Environment::create()
                .name(name)
                .project(p.id)
                .enabled(true)
                .exec(&mut tx)
                .await?;
        }
        let mut author = 0;
        for (name, role) in [
            ("Mina", "author"),
            ("Theo", "reviewer"),
            ("Iris", "reviewer"),
            ("Kai", "reviewer"),
            ("Luca", "manager"),
            ("Ada", "admin"),
        ] {
            let local = if public {
                name.to_lowercase()
            } else {
                format!("print.{}", name.to_lowercase())
            };
            let account = Account::create()
                .email(format!("{local}@forge.test"))
                .name(name)
                .password_hash(hasher.hash_password("forge-demo").await?)
                .exec(&mut tx)
                .await?;
            Membership::create()
                .org(org.id)
                .user(account.id)
                .exec(&mut tx)
                .await?;
            Assignment::create()
                .project(p.id)
                .user(account.id)
                .role(role)
                .generation(1)
                .exec(&mut tx)
                .await?;
            if role == "author" {
                author = account.id
            }
        }
        let history = if public {
            vec![
                (
                    "2.1.0",
                    "261f504",
                    "production",
                    "Smaller route files\n\nMap packs now share a single street index. Existing packs remain compatible.",
                ),
                (
                    "2.2.0",
                    "a870f12",
                    "production",
                    "Route previews\n\nPreview the next two turns before leaving the route planner. Walking directions now flag steps and steep paths.",
                ),
                (
                    "2.3.0",
                    "b2ce704",
                    "production",
                    "Faster routes, even offline\n\nSwitchyard now keeps frequently used intersections in a local cache. Reopening a saved route works without a connection.\n\nFixed a rounding error that sent cyclists past their final turn.",
                ),
                (
                    "2.4.0",
                    "cc0220d",
                    "staging",
                    "Internal map comparison on staging only.",
                ),
            ]
        } else {
            vec![(
                "1.0.0",
                "ecb1991",
                "production",
                "Private proof sheets for the Inkwell team.",
            )]
        };
        for (n, (version, digest, target, notes)) in history.into_iter().enumerate() {
            let when = tx.now_utc() - SignedDuration::from_hours(24 * (49 - 15 * n as i64));
            let r = Release::create()
                .project(p.id)
                .author(author)
                .revision(1)
                .status("published")
                .exec(&mut tx)
                .await?;
            let v = Revision::create()
                .release(r.id)
                .number(1)
                .version(version)
                .digest(digest)
                .notes(notes)
                .target(target)
                .created_at(when)
                .exec(&mut tx)
                .await?;
            Publication::create()
                .project(p.id)
                .release(r.id)
                .revision(v.id)
                .version(version)
                .digest(digest)
                .notes(notes)
                .target(target)
                .published_at(when)
                .exec(&mut tx)
                .await?;
            Audit::create()
                .release(r.id)
                .actor(author)
                .event("Imported published history")
                .occurred_at(when)
                .exec(&mut tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

pub async fn key(runtime: &RuntimeScope, write: bool) -> Result<String> {
    runtime.require_non_production()?;
    let mut db = runtime.db()?;
    let auth = Backend::new(db.raw()?, Loader);
    let mut tx = db.begin().await?;
    let user = Account::filter_by_email("mina@forge.test")
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(|| Error::msg("Seed Forge first."))?;
    let assignment = Assignment::filter(Assignment::fields().user().eq(user.id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(|| Error::msg("No project."))?;
    let project = crate::domain::lock(&mut tx, assignment.project).await?;
    let label = BearerLabel::new(if write { "drafts" } else { "read" })?;
    let now = tx.now_utc();
    auth.revoke_bearer_by_label(&mut tx, Some(&project.org), None, &label, now)
        .await?;
    let key = auth
        .issue_api_key_in_tx(
            &mut tx,
            &user,
            &ScopeGrant {
                project: project.id,
                write,
            },
            label,
            Some(project.org),
            Some(now + SignedDuration::from_hours(24)),
        )
        .await?;
    tx.commit().await?;
    Ok(key.token)
}
