use crate::{auth::*, models::*, sales::*};
use cadre::{BearerLabel, PasswordHasher, RuntimeScope, auth::PasswordHasherConfig, prelude::*};
use jiff::SignedDuration;

pub async fn seed_demo(runtime: &RuntimeScope) -> Result<()> {
    runtime.require_non_production()?;
    seed(runtime.db()?).await
}

pub async fn seed(mut db: Db) -> Result<()> {
    let mut tx = db.begin().await?;
    if Org::filter(Org::fields().name().eq("Jetty Club"))
        .first()
        .exec(&mut tx)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let now = tx.now_utc();
    let hash = PasswordHasher::new(PasswordHasherConfig::default())?
        .hash_password("afterhours")
        .await?;
    let mut users = vec![];
    for name in [
        "host", "door", "door2", "other", "buyer", "friend", "ops", "eastdoor",
    ] {
        users.push(
            User::create()
                .email(format!("{name}@onsale.test"))
                .password_hash(&hash)
                .operator(name == "ops")
                .exec(&mut tx)
                .await?,
        );
    }
    let jetty = Org::create().name("Jetty Club").exec(&mut tx).await?;
    let radio = Org::create().name("Radio Est").exec(&mut tx).await?;
    for (idx, org, role) in [
        (0, jetty.id, "manager"),
        (1, jetty.id, "gate"),
        (2, jetty.id, "gate"),
        (3, radio.id, "manager"),
        (7, radio.id, "gate"),
    ] {
        Membership::create()
            .user_id(users[idx].id)
            .org_id(org)
            .role(role)
            .exec(&mut tx)
            .await?;
    }
    let hours = SignedDuration::from_hours;
    for (org, title, slug, venue, opens, days, capacity, state) in [
        (
            jetty.id,
            "Harbor Nights",
            "harbor-nights",
            "Dock 04 · Marseille",
            -24,
            14,
            160,
            "draft",
        ),
        (
            jetty.id,
            "Low Tide",
            "low-tide",
            "La Digue · Cassis",
            -24,
            6,
            36,
            "published",
        ),
        (
            radio.id,
            "Signal Perdu",
            "signal-perdu",
            "Le Phare · Nice",
            48,
            24,
            90,
            "published",
        ),
        (
            radio.id,
            "Palm Echo",
            "palm-echo",
            "Le Phare · Nice",
            -24,
            11,
            0,
            "published",
        ),
        (
            jetty.id,
            "Last Light",
            "last-light",
            "Dock 04 · Marseille",
            -24,
            9,
            1,
            "published",
        ),
    ] {
        let starts = now + hours(days * 24);
        let e=Event::create()
             .org_id(org)
             .title(title)
             .slug(slug)
             .venue(venue)
             .opens(now+hours(opens))
             .closes(starts-hours(1))
             .starts(starts)
             .state(state)
             .terms("General admission. Doors one hour before showtime. Transfers end at admission. Contact the organizer for unused ticket refunds.")
             .exec(&mut tx).await?;
        assign_staff(
            &mut tx,
            &e,
            if slug == "last-light" {
                "door@onsale.test"
            } else {
                ""
            },
        )
        .await?;
        create_categories(&mut tx, e.id, [(capacity, 2400), (capacity / 2, 3600)]).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn partner_key(runtime: &RuntimeScope) -> Result<String> {
    runtime.require_non_production()?;
    issue_key(runtime.db()?).await
}
pub async fn issue_key(mut db: Db) -> Result<String> {
    let auth = Backend::new(db.raw()?, Directory);
    let mut tx = db.begin().await?;
    let host = User::filter(User::fields().email().eq("host@onsale.test"))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(missing)?;
    let member = Membership::filter(Membership::fields().user_id().eq(host.id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(missing)?;
    let grant = Partner {
        read: true,
        reserve: true,
        client: token()?,
    };
    let key = auth
        .issue_api_key_in_tx(
            &mut tx,
            &host,
            &grant,
            BearerLabel::new("Development partner")?,
            Some(member.org_id),
            None,
        )
        .await?;
    tx.commit().await?;
    Ok(key.token)
}
