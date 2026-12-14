use crate::{auth::*, models::*};
use cadre::{BearerLabel, PasswordHasher, Result, RuntimeScope, auth::PasswordHasherConfig};
use jiff::SignedDuration as D;
use topcoat::router::error::not_found;

pub async fn seed(runtime: &RuntimeScope) -> Result<()> {
    runtime.require_non_production()?;
    let mut db = runtime.db()?;
    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let hasher = PasswordHasher::new(PasswordHasherConfig::default())?;
    for (name, slug, internal, people) in [
        ("Fjord Mail", "fjord", false, ["Ada", "Lou", "Kim"]),
        ("Lumen Studio", "lumen", true, ["Sol", "Ivo", "Pia"]),
    ] {
        if Workspace::filter(Workspace::fields().slug().eq(slug))
            .first()
            .exec(&mut tx)
            .await?
            .is_some()
        {
            continue;
        }
        let w = Workspace::create()
            .name(name)
            .slug(slug)
            .internal(internal)
            .exec(&mut tx)
            .await?
            .id;
        let mut ids = Vec::new();
        for (index, person) in people.iter().enumerate() {
            let hash = hasher.hash_password("beacon-demo").await?;
            let a = Account::create()
                .name(*person)
                .email(format!("{}@beacon.example", person.to_lowercase()))
                .password_hash(hash)
                .exec(&mut tx)
                .await?;
            Member::create()
                .workspace(w)
                .account(a.id)
                .manager(index == 0)
                .exec(&mut tx)
                .await?;
            ids.push(a.id);
        }
        Destination::create()
            .workspace(w)
            .channel(format!("{slug}-events"))
            .online(true)
            .exec(&mut tx)
            .await?;
        for (index, (team, component, service, key)) in [
            ("Messaging", "Email delivery", "Mail transfer", "mail"),
            ("Platform", "Developer API", "API gateway", "api"),
        ]
        .into_iter()
        .enumerate()
        {
            let t = Team::create()
                .workspace(w)
                .name(team)
                .delay(5)
                .exec(&mut tx)
                .await?
                .id;
            let c = Component::create()
                .workspace(w)
                .name(component)
                .exec(&mut tx)
                .await?
                .id;
            let s = ServiceMap::create()
                .workspace(w)
                .name(service)
                .team(t)
                .component(c)
                .integration(format!("{slug}-{key}"))
                .exec(&mut tx)
                .await?
                .id;
            if index == 0 {
                for secondary in [false, true] {
                    Shift::create()
                        .workspace(w)
                        .team(t)
                        .account(if secondary { ids[0] } else { ids[1] })
                        .secondary(secondary)
                        .starts(now - D::from_hours(24))
                        .ends(now + D::from_hours(168))
                        .exec(&mut tx)
                        .await?;
                }
                Override::create()
                    .workspace(w)
                    .team(t)
                    .account(ids[2])
                    .secondary(true)
                    .starts(now - D::from_hours(2))
                    .ends(now + D::from_hours(24))
                    .exec(&mut tx)
                    .await?;
                Maintenance::create()
                    .workspace(w)
                    .component(c)
                    .starts(now + D::from_hours(4))
                    .ends(now + D::from_hours(5))
                    .summary("Mail queue upgrade · retries may take longer")
                    .state("scheduled")
                    .exec(&mut tx)
                    .await?;
            } else {
                let end = now - D::from_hours(48);
                let start = end - D::from_mins(18);
                let i = Incident::create()
                    .workspace(w)
                    .service(s)
                    .team(t)
                    .component(c)
                    .fingerprint("gateway")
                    .title("Edge pool unavailable")
                    .severity(1)
                    .commander(Some(ids[0]))
                    .opened(start)
                    .due(start + D::from_mins(5))
                    .resolved(Some(end))
                    .phase("Resolved")
                    .revision(2)
                    .exec(&mut tx)
                    .await?
                    .id;
                for (revision, phase, at, summary, impact) in [
                    (
                        1,
                        "Investigating",
                        start,
                        "Some API requests are failing.",
                        1,
                    ),
                    (
                        2,
                        "Resolved",
                        end,
                        "All API requests are completing normally.",
                        0,
                    ),
                ] {
                    Entry::create()
                        .workspace(w)
                        .incident(i)
                        .actor(people[0])
                        .at(at)
                        .previous(if revision == 1 {
                            "New"
                        } else {
                            "Investigating"
                        })
                        .phase(phase)
                        .revision(revision)
                        .detail("Published update")
                        .exec(&mut tx)
                        .await?;
                    Publication::create()
                        .workspace(w)
                        .component(c)
                        .incident(i)
                        .revision(revision)
                        .actor(people[0])
                        .at(at)
                        .summary(summary)
                        .phase(phase)
                        .impact(impact)
                        .exec(&mut tx)
                        .await?;
                }
                ReportEvent::create()
                    .workspace(w)
                    .component(c)
                    .incident(i)
                    .revision(2)
                    .starts(start)
                    .ends(Some(end))
                    .projected(false)
                    .exec(&mut tx)
                    .await?;
            }
        }
    }
    tx.commit().await?;
    Ok(())
}

pub async fn key(runtime: &RuntimeScope, read_only: bool) -> Result<String> {
    runtime.require_non_production()?;
    let mut db = runtime.db()?;
    let auth = Backend::new(db.raw()?, Directory);
    let mut tx = db.begin().await?;
    let user = Account::filter(Account::fields().name().eq("Lou"))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let w = Workspace::filter(Workspace::fields().slug().eq("fjord"))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?
        .id;
    lock(&mut tx, w).await?;
    member(&mut tx, w, user.id).await?.ok_or_else(not_found)?;
    let label: BearerLabel = if read_only { "observer" } else { "responder" }.parse()?;
    let now = tx.now_utc();
    auth.revoke_bearer_by_label(&mut tx, Some(&w), None, &label, now)
        .await?;
    let key = auth
        .issue_api_key_in_tx(
            &mut tx,
            &user,
            &Scopes {
                list: true,
                declare: !read_only,
                acknowledge: !read_only,
            },
            label,
            Some(w),
            None,
        )
        .await?;
    tx.commit().await?;
    Ok(key.token)
}

/// Only the local operator can open the simulated customer's mailbox.
pub async fn inbox(runtime: &RuntimeScope, email: &str) -> Result<()> {
    runtime.require_non_production()?;
    let mut db = runtime.db()?;
    let routes = crate::Routes::default();
    for s in Subscription::filter(Subscription::fields().email().eq(email.to_lowercase()))
        .exec(&mut db)
        .await?
    {
        if s.active {
            println!(
                "Manage subscription for component {}: {}",
                s.component,
                routes.subscription.url(s.token)?
            );
        }
        for d in Dispatch::filter(Dispatch::fields().workspace().eq(s.workspace))
            .filter(Dispatch::fields().subscription().eq(Some(s.id)))
            .filter(Dispatch::fields().state().eq("sent"))
            .order_by(Dispatch::fields().id().asc())
            .exec(&mut db)
            .await?
        {
            println!("{} · {}", d.operation, d.payload);
        }
    }
    Ok(())
}
