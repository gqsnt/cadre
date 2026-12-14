//! Repeatable non-production seed command installing demo accounts, linked published stories,
//! a curated collection, a draft, a scheduled edition, and a confirmed newsletter subscriber.

use cadre::{Db, PasswordHasher, Profile, Result, RuntimeScope, auth::PasswordHasherConfig};
use jiff::{SignedDuration, Timestamp};

use crate::{
    editorial::{attach_topics_to_revision_in_tx, estimate_reading_minutes, hash_token},
    models::{
        Collection, CollectionItem, Comment, CommentStatus, ReviewAction, ReviewEvent,
        RevisionStatus, Story, StoryRevision, StorySection, Subscriber, SubscriberStatus, Topic,
        User, UserId, UserRole,
    },
};

/// Demo password used ONLY in development/test seeding (never in production).
pub const DEMO_PASSWORD: &str = "gazette-demo";

pub const WRITER_CLARA_EMAIL: &str = "clara@gazette.test";
pub const WRITER_TOMAS_EMAIL: &str = "tomas@gazette.test";
pub const EDITOR_MAREN_EMAIL: &str = "editor@gazette.test";
pub const READER_SAMIRA_EMAIL: &str = "reader@gazette.test";
pub const DEMO_SUBSCRIBER_EMAIL: &str = "dispatch@gazette.test";

/// Runs the repeatable demo seed through `RuntimeScope` (refuses `Profile::Production`).
pub async fn seed_demo(runtime: &RuntimeScope) -> Result<()> {
    runtime.require_non_production()?;
    let db = runtime.db()?;
    seed_demo_with_db(db, runtime.profile()).await
}

/// Repeatable demo seed directly over a `Db` handle (used by both the seed binary and tests).
pub async fn seed_demo_with_db(mut db: Db, profile: Profile) -> Result<()> {
    if profile == Profile::Production {
        return Err(cadre::Error::msg(
            "seeding demo content is disabled in Production",
        ));
    }

    let hasher_cfg = match profile {
        Profile::Test => PasswordHasherConfig::fast_for_test(),
        Profile::Development | Profile::Production => PasswordHasherConfig::default(),
    };
    let hasher = PasswordHasher::new(hasher_cfg)?;
    let demo_hash = hasher.hash_password(DEMO_PASSWORD).await?;

    let mut tx = db.begin().await?;
    let now = tx.now_utc();

    // 1. Two authors (Writers), one Editor, and one Reader.
    let clara = ensure_user(
        &mut tx,
        WRITER_CLARA_EMAIL,
        "clara-vance",
        "Clara Vance",
        "Maritime and urban infrastructure correspondent covering night transit, ports, and coastal observatories.",
        UserRole::Writer,
        &demo_hash,
        now,
    )
    .await?;
    let tomas = ensure_user(
        &mut tx,
        WRITER_TOMAS_EMAIL,
        "tomas-lind",
        "Tomas Lind",
        "Essays on municipal workshops, small foundries, public archives, and rural footpaths.",
        UserRole::Writer,
        &demo_hash,
        now,
    )
    .await?;
    let maren = ensure_user(
        &mut tx,
        EDITOR_MAREN_EMAIL,
        "maren-okafor",
        "Maren Okafor",
        "Managing editor of The Gazette.",
        UserRole::Editor,
        &demo_hash,
        now,
    )
    .await?;
    let samira = ensure_user(
        &mut tx,
        READER_SAMIRA_EMAIL,
        "samira-chen",
        "Samira Chen",
        "Civil engineer and regular Gazette subscriber.",
        UserRole::Reader,
        &demo_hash,
        now,
    )
    .await?;

    // 2. Topics.
    for (slug, name, desc) in [
        (
            "cities",
            "Cities",
            "Transit, public works, and the quiet machinery of urban life.",
        ),
        (
            "craft",
            "Craft",
            "Small workshops, material trades, and long-lived tools.",
        ),
        (
            "climate",
            "Climate",
            "Coastlines, weather stations, and ecological adaptation.",
        ),
        (
            "technology",
            "Technology",
            "Instruments, archives, and civic software.",
        ),
        (
            "culture",
            "Culture",
            "Libraries, civic rituals, and print history.",
        ),
    ] {
        if Topic::filter(Topic::fields().slug().eq(slug))
            .first()
            .exec(&mut tx)
            .await?
            .is_none()
        {
            Topic::create()
                .slug(slug)
                .name(name)
                .description(desc)
                .exec(&mut tx)
                .await?;
        }
    }

    // 3. Four linked published stories (first is the Cover Story).
    let t_ferries = now.checked_sub(SignedDuration::from_hours(48))?;
    let ferries = ensure_published_story(
        &mut tx,
        PublishedSeed {
            slug: "night-ferries",
            author_id: clara.id,
            editor_id: maren.id,
            title: "The Quiet Infrastructure of Night Ferries",
            summary: "Between midnight and five in the morning, a small fleet of municipal vessels keeps the outer harbor supplied with bakers, nurses, and line mechanics.",
            motif: "archipelago",
            topics_csv: "cities, climate",
            is_featured: true,
            published_at: t_ferries,
            sections: vec![
                StorySection {
                    heading: "The 00:15 Crossing".to_owned(),
                    body: "Most commuters know the bay only in daylight, when express catamarans churn across the channel every twenty minutes. After midnight, the schedule contracts to a single steel-hulled boat built in 1984.\n\nIts passengers rarely carry briefcases. They bring insulated bread crates, tool belts, and folded rain slickers while the deckhand checks the mooring lines by hand lantern.".to_owned(),
                    pull_quote: Some("A city reveals its real priorities in the routes it pays to keep open at two in the morning.".to_owned()),
                },
                StorySection {
                    heading: "Timber Pilings and Tide Tables".to_owned(),
                    body: "Every quarter, harbor engineers row beneath the slipways at low spring tide to sound the creosote pilings with brass hammers. A hollow ring means teredo worms have reached the core and the slip must be rebuilt before winter storms arrive.".to_owned(),
                    pull_quote: None,
                },
            ],
        },
    )
    .await?;

    let t_foundries = now.checked_sub(SignedDuration::from_hours(36))?;
    let foundries = ensure_published_story(
        &mut tx,
        PublishedSeed {
            slug: "small-foundries",
            author_id: tomas.id,
            editor_id: maren.id,
            title: "Small Foundries and the Second Life of Cast Iron",
            summary: "Why three family-run workshops still pour replacement streetlamp brackets, hydrant caps, and bridge medallions from salvaged scrap.",
            motif: "foundry",
            topics_csv: "craft, cities",
            is_featured: false,
            published_at: t_foundries,
            sections: vec![
                StorySection {
                    heading: "Patterns in White Pine".to_owned(),
                    body: "Before molten iron ever leaves the crucible, a patternmaker carves a wooden negative slightly oversized to account for shrinkage. Shelves along the foundry wall hold sixty years of city drainage grates and bench legs.".to_owned(),
                    pull_quote: Some("Nothing is obsolete while the wooden pattern still sits dry in the loft.".to_owned()),
                },
                StorySection {
                    heading: "The Economics of Repair".to_owned(),
                    body: "Buying a single replacement bollard from a global catalog can take nine months. Pouring one from local remelt takes four days and keeps three apprentices employed through the winter.".to_owned(),
                    pull_quote: None,
                },
            ],
        },
    )
    .await?;

    let t_obs = now.checked_sub(SignedDuration::from_hours(24))?;
    let _observatories = ensure_published_story(
        &mut tx,
        PublishedSeed {
            slug: "vanishing-observatories",
            author_id: clara.id,
            editor_id: maren.id,
            title: "Mapping the Vanishing Coastal Observatories",
            summary: "Unbroken barometric ledgers dating back to 1891 survive in twelve hilltop weather houses now threatened by salt air and automation.",
            motif: "observatory",
            topics_csv: "climate, technology",
            is_featured: false,
            published_at: t_obs,
            sections: vec![
                StorySection {
                    heading: "Ink on Drum Paper".to_owned(),
                    body: "Inside the North Head dome, a brass barograph still traces purple ink across a seven-day cylinder. Digital sensors sit beside it, yet climatologists prize the paper rolls for calibrating forty-year drift.".to_owned(),
                    pull_quote: Some("Calibration is a form of memory that instruments cannot keep on their own.".to_owned()),
                },
            ],
        },
    )
    .await?;

    let t_archiving = now.checked_sub(SignedDuration::from_hours(12))?;
    let archiving = ensure_published_story(
        &mut tx,
        PublishedSeed {
            slug: "slow-archiving",
            author_id: tomas.id,
            editor_id: maren.id,
            title: "Notes on Slow Archiving in Local Libraries",
            summary: "How regional librarians catalog hand-annotated zoning maps, union pamphlets, and oral histories without surrendering them to proprietary clouds.",
            motif: "ledger",
            topics_csv: "culture, technology",
            is_featured: false,
            published_at: t_archiving,
            sections: vec![
                StorySection {
                    heading: "Acid-Free Folders and Plain Text".to_owned(),
                    body: "In the basement reading room of the Central Annex, every newly digitized ledger is stored alongside an ASCII transcript and checksum manifest printed on archival cotton rag.".to_owned(),
                    pull_quote: Some("A plain-text index outlives every software vendor that ever promised permanence.".to_owned()),
                },
            ],
        },
    )
    .await?;

    // 4. Sample reader comment on the cover story.
    let existing_comments = Comment::filter(Comment::fields().story_id().eq(ferries.id))
        .exec(&mut tx)
        .await?;
    if existing_comments.is_empty() {
        Comment::create()
            .story_id(ferries.id)
            .author_id(samira.id)
            .body("I rode the 01:40 boat every winter during the bridge retrofit. The coffee urn in the lower cabin was the warmest place in the harbor.")
            .status(CommentStatus::Visible)
            .reported_count(0)
            .last_report_reason(None)
            .moderated_by(None)
            .moderation_note(None)
            .created_at(now.checked_sub(SignedDuration::from_hours(6))?)
            .updated_at(now.checked_sub(SignedDuration::from_hours(6))?)
            .exec(&mut tx)
            .await?;
    }

    // 5. Curated Collection linking published stories.
    let col = match Collection::filter(Collection::fields().slug().eq("public-works"))
        .first()
        .exec(&mut tx)
        .await?
    {
        Some(existing) => existing,
        None => {
            Collection::create()
                .slug("public-works")
                .title("Field Notes on Public Works")
                .description("Three dispatches examining the ferries, foundries, and municipal libraries that hold ordinary civic life together.")
                .is_featured(true)
                .created_at(t_ferries)
                .updated_at(now)
                .exec(&mut tx)
                .await?
        }
    };
    for (pos, story_id) in [(1, ferries.id), (2, foundries.id), (3, archiving.id)] {
        let exists = CollectionItem::filter(CollectionItem::fields().collection_id().eq(col.id))
            .filter(CollectionItem::fields().story_id().eq(story_id))
            .first()
            .exec(&mut tx)
            .await?
            .is_some();
        if !exists {
            CollectionItem::create()
                .collection_id(col.id)
                .story_id(story_id)
                .position(pos)
                .exec(&mut tx)
                .await?;
        }
    }

    // 6. Unpublished Draft by Clara Vance (MUST NOT appear on public pages, search, or RSS!).
    if Story::filter(Story::fields().slug().eq("municipal-bell-towers"))
        .first()
        .exec(&mut tx)
        .await?
        .is_none()
    {
        let sections = vec![StorySection {
            heading: "Clockworks Above the Square".to_owned(),
            body: "UNPUBLISHED_DRAFT_SENTINEL: Mechanical town clocks still require weekly hand winding in seven hill towns.".to_owned(),
            pull_quote: None,
        }];
        let draft_story = Story::create()
            .slug("municipal-bell-towers")
            .author_id(clara.id)
            .live_revision_id(None)
            .latest_revision_id(None)
            .scheduled_revision_id(None)
            .scheduled_for(None)
            .scheduled_zone(None)
            .first_published_at(None)
            .live_published_at(None)
            .withdrawn_at(None)
            .is_featured(false)
            .cover_motif("meridian")
            .version(1)
            .created_at(now)
            .updated_at(now)
            .exec(&mut tx)
            .await?;
        let draft_rev = StoryRevision::create()
            .story_id(draft_story.id)
            .revision_number(1)
            .author_id(clara.id)
            .title("A Primer on Municipal Bell Towers")
            .summary("Draft notes on clockmakers keeping public chimes synchronized without GPS.")
            .sections_json(serde_json::to_string(&sections)?)
            .reading_minutes(estimate_reading_minutes(&sections))
            .status(RevisionStatus::Draft)
            .parent_revision_id(None)
            .created_at(now)
            .submitted_at(None)
            .approved_at(None)
            .published_at(None)
            .exec(&mut tx)
            .await?;
        Story::filter(Story::fields().id().eq(draft_story.id))
            .update()
            .latest_revision_id(Some(draft_rev.id))
            .exec(&mut tx)
            .await?;
        attach_topics_to_revision_in_tx(&mut tx, draft_rev.id, "craft, culture").await?;
        ReviewEvent::create()
            .story_id(draft_story.id)
            .revision_id(draft_rev.id)
            .actor_id(clara.id)
            .action(ReviewAction::Created)
            .note("Seeded working draft".to_owned())
            .created_at(now)
            .exec(&mut tx)
            .await?;
    }

    // 7. Scheduled piece by Tomas Lind (pinned for now + 2 hours; MUST NOT appear publicly until due!).
    if Story::filter(Story::fields().slug().eq("tidal-footpaths"))
        .first()
        .exec(&mut tx)
        .await?
        .is_none()
    {
        let sched_time = now.checked_add(SignedDuration::from_hours(2))?;
        let sections = vec![StorySection {
            heading: "Causeways That Vanish Twice a Day".to_owned(),
            body: "SCHEDULED_EDITION_SENTINEL: Across the estuary, stone stepping ways emerge for only four hours at neap tide, linking two fishing hamlets on foot.".to_owned(),
            pull_quote: Some("Every tidal path teaches walkers to read the moon before their wristwatch.".to_owned()),
        }];
        let sched_story = Story::create()
            .slug("tidal-footpaths")
            .author_id(tomas.id)
            .live_revision_id(None)
            .latest_revision_id(None)
            .scheduled_revision_id(None)
            .scheduled_for(Some(sched_time))
            .scheduled_zone(Some("UTC".to_owned()))
            .first_published_at(None)
            .live_published_at(None)
            .withdrawn_at(None)
            .is_featured(false)
            .cover_motif("botanical")
            .version(3)
            .created_at(now)
            .updated_at(now)
            .exec(&mut tx)
            .await?;
        let sched_rev = StoryRevision::create()
            .story_id(sched_story.id)
            .revision_number(1)
            .author_id(tomas.id)
            .title("The Cartography of Tidal Footpaths")
            .summary("Walking the submerged stone causeways surveyed on nineteenth-century admiralty charts.")
            .sections_json(serde_json::to_string(&sections)?)
            .reading_minutes(estimate_reading_minutes(&sections))
            .status(RevisionStatus::Approved)
            .parent_revision_id(None)
            .created_at(now)
            .submitted_at(Some(now))
            .approved_at(Some(now))
            .published_at(None)
            .exec(&mut tx)
            .await?;
        Story::filter(Story::fields().id().eq(sched_story.id))
            .update()
            .latest_revision_id(Some(sched_rev.id))
            .scheduled_revision_id(Some(sched_rev.id))
            .exec(&mut tx)
            .await?;
        attach_topics_to_revision_in_tx(&mut tx, sched_rev.id, "climate, cities").await?;
        ReviewEvent::create()
            .story_id(sched_story.id)
            .revision_id(sched_rev.id)
            .actor_id(maren.id)
            .action(ReviewAction::Scheduled)
            .note("Seeded scheduled edition pinned for +2h UTC".to_owned())
            .created_at(now)
            .exec(&mut tx)
            .await?;
    }

    // 8. One confirmed newsletter subscriber for local delivery walkthroughs.
    if Subscriber::filter(Subscriber::fields().email().eq(DEMO_SUBSCRIBER_EMAIL))
        .first()
        .exec(&mut tx)
        .await?
        .is_none()
    {
        Subscriber::create()
            .email(DEMO_SUBSCRIBER_EMAIL)
            .status(SubscriberStatus::Confirmed)
            .confirm_token_hash(hash_token("seeded-confirmed-subscriber"))
            .confirmed_at(Some(now))
            .unsubscribed_at(None)
            .created_at(now)
            .updated_at(now)
            .exec(&mut tx)
            .await?;
    }

    tx.commit().await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn ensure_user(
    tx: &mut cadre::Tx<'_>,
    email: &str,
    slug: &str,
    name: &str,
    bio: &str,
    role: UserRole,
    password_hash: &str,
    now: Timestamp,
) -> Result<User> {
    if let Some(existing) = User::filter(User::fields().email().eq(email))
        .first()
        .exec(tx)
        .await?
    {
        return Ok(existing);
    }
    User::create()
        .email(email)
        .slug(slug)
        .name(name)
        .bio(bio)
        .role(role)
        .password_hash(password_hash)
        .last_login_at(None)
        .created_at(now)
        .exec(tx)
        .await
        .map_err(Into::into)
}

struct PublishedSeed<'a> {
    slug: &'a str,
    author_id: UserId,
    editor_id: UserId,
    title: &'a str,
    summary: &'a str,
    motif: &'a str,
    topics_csv: &'a str,
    is_featured: bool,
    published_at: Timestamp,
    sections: Vec<StorySection>,
}

async fn ensure_published_story(tx: &mut cadre::Tx<'_>, seed: PublishedSeed<'_>) -> Result<Story> {
    if let Some(existing) = Story::filter(Story::fields().slug().eq(seed.slug))
        .first()
        .exec(tx)
        .await?
    {
        return Ok(existing);
    }
    let reading_minutes = estimate_reading_minutes(&seed.sections);
    let sections_json = serde_json::to_string(&seed.sections)?;

    let story = Story::create()
        .slug(seed.slug)
        .author_id(seed.author_id)
        .live_revision_id(None)
        .latest_revision_id(None)
        .scheduled_revision_id(None)
        .scheduled_for(None)
        .scheduled_zone(None)
        .first_published_at(Some(seed.published_at))
        .live_published_at(Some(seed.published_at))
        .withdrawn_at(None)
        .is_featured(seed.is_featured)
        .cover_motif(seed.motif)
        .version(2)
        .created_at(seed.published_at)
        .updated_at(seed.published_at)
        .exec(tx)
        .await?;

    let rev = StoryRevision::create()
        .story_id(story.id)
        .revision_number(1)
        .author_id(seed.author_id)
        .title(seed.title)
        .summary(seed.summary)
        .sections_json(sections_json)
        .reading_minutes(reading_minutes)
        .status(RevisionStatus::Published)
        .parent_revision_id(None)
        .created_at(seed.published_at)
        .submitted_at(Some(seed.published_at))
        .approved_at(Some(seed.published_at))
        .published_at(Some(seed.published_at))
        .exec(tx)
        .await?;

    Story::filter(Story::fields().id().eq(story.id))
        .update()
        .live_revision_id(Some(rev.id))
        .latest_revision_id(Some(rev.id))
        .exec(tx)
        .await?;

    attach_topics_to_revision_in_tx(tx, rev.id, seed.topics_csv).await?;

    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(rev.id)
        .actor_id(seed.editor_id)
        .action(ReviewAction::Published)
        .note("Seeded published edition".to_owned())
        .created_at(seed.published_at)
        .exec(tx)
        .await?;

    Story::filter(Story::fields().id().eq(story.id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(|| cadre::Error::msg("seeded story missing"))
}
