//! Editorial domain operations: slug & section parsing, timezone-safe scheduling,
//! live-revision projection, and atomic publication transitions.

use std::collections::{HashMap, HashSet};

use cadre::prelude::*;
use jiff::{Timestamp, civil::DateTime, tz::TimeZone};
use sha2::{Digest, Sha256};

use crate::{
    error::GazetteError,
    jobs::FanoutStoryIssue,
    models::{
        Collection, CollectionId, CollectionItem, ReviewAction, ReviewEvent, RevisionId,
        RevisionStatus, RevisionTopic, Story, StoryId, StoryRevision, StorySection, Topic, TopicId,
        User, UserId,
    },
};

/// Curated editorial IANA time zones offered in the schedule form.
pub const SUPPORTED_ZONES: &[(&str, &str)] = &[
    ("UTC", "UTC (Coordinated Universal Time)"),
    ("America/New_York", "America/New_York (Eastern)"),
    ("America/Chicago", "America/Chicago (Central)"),
    ("America/Los_Angeles", "America/Los_Angeles (Pacific)"),
    ("Europe/London", "Europe/London (UK)"),
    ("Europe/Berlin", "Europe/Berlin (Central Europe)"),
    ("Asia/Tokyo", "Asia/Tokyo (Japan)"),
];

/// Supported original local SVG cover art motifs.
pub const COVER_MOTIFS: &[(&str, &str)] = &[
    (
        "archipelago",
        "Archipelago — Coastal channels & night ferries",
    ),
    ("foundry", "Foundry — Cast iron geometry & workshops"),
    ("observatory", "Observatory — Star charts & domes"),
    ("ledger", "Ledger — Archival folios & typography"),
    ("meridian", "Meridian — Cartography & tidal lines"),
    ("botanical", "Botanical — Field specimen & pressed flora"),
];

/// Default editorial display time zone.
pub const DEFAULT_EDITORIAL_ZONE: &str = "UTC";

/// Generates a 256-bit cryptographically random hex token.
pub fn generate_secret_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| cadre::Error::msg("random generator failed"))?;
    Ok(hex::encode(bytes))
}

/// Computes a lowercase SHA-256 hex digest of a raw secret token.
#[must_use]
pub fn hash_token(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    hex::encode(hasher.finalize())
}

/// Converts freeform text into a clean URL slug.
#[must_use]
pub fn slugify(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_hyphen = true;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_hyphen = false;
        } else if !prev_hyphen && !out.is_empty() {
            out.push('-');
            prev_hyphen = true;
        }
        if out.len() >= 80 {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Validates a canonical lowercase slug (`2..=80` ASCII alphanumeric & internal hyphens).
#[must_use]
pub fn is_valid_slug(slug: &str) -> bool {
    if !(2..=80).contains(&slug.len()) {
        return false;
    }
    if slug.starts_with('-') || slug.ends_with('-') || slug.contains("--") {
        return false;
    }
    slug.bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Normalizes a chosen cover motif to one of the supported original local SVG motifs.
#[must_use]
pub fn normalize_motif(motif: &str) -> String {
    let trimmed = motif.trim().to_ascii_lowercase();
    if COVER_MOTIFS.iter().any(|(key, _)| *key == trimmed) {
        trimmed
    } else {
        "meridian".to_owned()
    }
}

/// Parses structured plain-text editorial copy into ordered sections.
///
/// Format:
/// - `## Section Heading` starts a new section.
/// - `> Pull quote text` sets a pull quote for the current section.
/// - Plain lines form paragraphs separated by blank lines.
///
/// No HTML is interpreted or preserved as markup; everything is plain text.
pub fn parse_sections_text(raw: &str) -> Result<Vec<StorySection>> {
    let mut sections: Vec<StorySection> = Vec::new();
    let mut current_heading = String::new();
    let mut current_paragraphs: Vec<String> = Vec::new();
    let mut current_para_lines: Vec<String> = Vec::new();
    let mut current_quote: Option<String> = None;
    let mut saw_any = false;

    let flush_para = |para_lines: &mut Vec<String>, paragraphs: &mut Vec<String>| {
        if !para_lines.is_empty() {
            paragraphs.push(para_lines.join(" "));
            para_lines.clear();
        }
    };

    let flush_section = |sections: &mut Vec<StorySection>,
                         heading: &mut String,
                         paragraphs: &mut Vec<String>,
                         para_lines: &mut Vec<String>,
                         quote: &mut Option<String>| {
        flush_para(para_lines, paragraphs);
        let body = paragraphs.join("\n\n").trim().to_owned();
        let clean_heading = heading.trim().to_owned();
        let clean_quote = quote
            .take()
            .map(|q| q.trim().to_owned())
            .filter(|q| !q.is_empty());
        if !body.is_empty() || !clean_heading.is_empty() {
            sections.push(StorySection {
                heading: clean_heading,
                body,
                pull_quote: clean_quote,
            });
        }
        heading.clear();
        paragraphs.clear();
    };

    for line in raw.replace("\r\n", "\n").lines() {
        let trimmed = line.trim();
        if let Some(heading_text) = trimmed.strip_prefix("## ") {
            if saw_any {
                flush_section(
                    &mut sections,
                    &mut current_heading,
                    &mut current_paragraphs,
                    &mut current_para_lines,
                    &mut current_quote,
                );
            }
            saw_any = true;
            current_heading = heading_text.trim().to_owned();
        } else if let Some(quote_text) = trimmed.strip_prefix("> ") {
            saw_any = true;
            flush_para(&mut current_para_lines, &mut current_paragraphs);
            let piece = quote_text.trim();
            if !piece.is_empty() {
                match &mut current_quote {
                    Some(existing) => {
                        existing.push(' ');
                        existing.push_str(piece);
                    }
                    None => current_quote = Some(piece.to_owned()),
                }
            }
        } else if trimmed.is_empty() {
            flush_para(&mut current_para_lines, &mut current_paragraphs);
        } else {
            saw_any = true;
            current_para_lines.push(trimmed.to_owned());
        }
    }

    if saw_any {
        flush_section(
            &mut sections,
            &mut current_heading,
            &mut current_paragraphs,
            &mut current_para_lines,
            &mut current_quote,
        );
    }

    sections.retain(|s| !s.body.trim().is_empty());
    if sections.is_empty() {
        return Err(GazetteError::EmptySections.into());
    }
    Ok(sections)
}

/// Formats structured sections back into editable plain-text markup.
#[must_use]
pub fn format_sections_text(sections: &[StorySection]) -> String {
    let mut blocks = Vec::with_capacity(sections.len());
    for section in sections {
        let mut lines = Vec::new();
        if !section.heading.trim().is_empty() {
            lines.push(format!("## {}", section.heading.trim()));
        }
        if !section.body.trim().is_empty() {
            lines.push(section.body.trim().to_owned());
        }
        if let Some(quote) = section
            .pull_quote
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
        {
            lines.push(format!("> {quote}"));
        }
        blocks.push(lines.join("\n\n"));
    }
    blocks.join("\n\n")
}

/// Estimates reading time in whole minutes (minimum 1 minute).
#[must_use]
pub fn estimate_reading_minutes(sections: &[StorySection]) -> i64 {
    let words: usize = sections
        .iter()
        .map(|s| {
            s.heading.split_whitespace().count()
                + s.body.split_whitespace().count()
                + s.pull_quote
                    .as_deref()
                    .map_or(0, |q| q.split_whitespace().count())
        })
        .sum();
    i64::try_from((words / 200).max(1)).unwrap_or(1)
}

/// Parses a civil calendar date-time in an explicit IANA zone, rejecting ambiguous or
/// nonexistent DST wall-clock inputs and past instants.
pub fn parse_schedule_instant(
    local_input: &str,
    tz_name: &str,
    now: Timestamp,
) -> Result<(Timestamp, String)> {
    let tz_clean = tz_name.trim();
    if !SUPPORTED_ZONES.iter().any(|(z, _)| *z == tz_clean) {
        return Err(GazetteError::InvalidTimeZone(tz_clean.to_owned()).into());
    }
    let tz =
        TimeZone::get(tz_clean).map_err(|_| GazetteError::InvalidTimeZone(tz_clean.to_owned()))?;

    let trimmed = local_input.trim();
    let normalized = if trimmed.len() == 16 {
        format!("{trimmed}:00")
    } else {
        trimmed.to_owned()
    };
    let civil: DateTime = normalized.parse().map_err(|_| {
        GazetteError::AmbiguousScheduleTime(
            "Enter a valid date and time as YYYY-MM-DDTHH:MM (for example, 2026-12-20T09:00)."
                .to_owned(),
        )
    })?;

    let ambiguous = tz.to_ambiguous_zoned(civil);
    if ambiguous.is_ambiguous() {
        return Err(GazetteError::AmbiguousScheduleTime(format!(
            "The local time `{trimmed}` in `{tz_clean}` is ambiguous or does not exist due to a daylight saving transition. Choose a non-transition time or schedule in UTC."
        ))
        .into());
    }
    let zoned = ambiguous.unambiguous().map_err(|_| {
        GazetteError::AmbiguousScheduleTime(format!(
            "The local time `{trimmed}` in `{tz_clean}` could not be resolved unambiguously."
        ))
    })?;
    let instant = zoned.timestamp();
    if instant <= now {
        return Err(GazetteError::ScheduleInPast.into());
    }
    Ok((instant, tz_clean.to_owned()))
}

/// Formats a UTC timestamp in the given editorial time zone, appending UTC when non-UTC.
#[must_use]
pub fn format_timestamp_in_zone(ts: Timestamp, zone_name: Option<&str>) -> String {
    let requested = zone_name.unwrap_or(DEFAULT_EDITORIAL_ZONE);
    if let Ok(tz) = TimeZone::get(requested) {
        let zoned = ts.to_zoned(tz);
        let formatted = zoned.strftime("%b %d, %Y · %H:%M %Z").to_string();
        if requested == "UTC" {
            formatted
        } else {
            let utc = ts.to_zoned(TimeZone::UTC).strftime("%H:%M UTC").to_string();
            format!("{formatted} ({utc})")
        }
    } else {
        ts.to_zoned(TimeZone::UTC)
            .strftime("%b %d, %Y · %H:%M UTC")
            .to_string()
    }
}

/// Formats a publication date for public magazine bylines (`December 14, 2026`).
#[must_use]
pub fn format_editorial_date(ts: Timestamp) -> String {
    ts.to_zoned(TimeZone::UTC).strftime("%B %d, %Y").to_string()
}

/// Formats an ISO-8601 UTC date string for HTML `<time datetime="...">`.
#[must_use]
pub fn format_iso_utc(ts: Timestamp) -> String {
    ts.to_zoned(TimeZone::UTC)
        .strftime("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// Single authoritative projection of a publicly published story revision.
///
/// Every public route (`/`, `/stories/{slug}`, `/topics/{slug}`, `/authors/{slug}`,
/// `/collections/{slug}`, `/search`, `/feed.xml`) renders exclusively from this struct,
/// ensuring zero leakage of unpublished draft, submitted, or scheduled revisions.
#[derive(Debug, Clone)]
pub struct PublishedStory {
    pub story: Story,
    pub revision: StoryRevision,
    pub author: User,
    pub topics: Vec<Topic>,
    pub published_at: Timestamp,
}

impl PublishedStory {
    #[must_use]
    pub fn sections(&self) -> Vec<StorySection> {
        self.revision.sections()
    }

    /// Plain-text snippet for search results strictly derived from the published revision.
    #[must_use]
    pub fn search_snippet(&self, query: &str) -> String {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return self.revision.summary.clone();
        }
        if self.revision.summary.to_ascii_lowercase().contains(&needle) {
            return self.revision.summary.clone();
        }
        for section in self.sections() {
            for candidate in [
                section.heading.as_str(),
                section.body.as_str(),
                section.pull_quote.as_deref().unwrap_or(""),
            ] {
                if candidate.to_ascii_lowercase().contains(&needle) {
                    return excerpt_around(candidate, &needle, 180);
                }
            }
        }
        self.revision.summary.clone()
    }

    /// Returns whether this published revision matches a case-insensitive search query.
    #[must_use]
    pub fn matches_query(&self, query: &str) -> bool {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return true;
        }
        if self.revision.title.to_ascii_lowercase().contains(&needle)
            || self.revision.summary.to_ascii_lowercase().contains(&needle)
            || self.author.name.to_ascii_lowercase().contains(&needle)
            || self
                .topics
                .iter()
                .any(|t| t.name.to_ascii_lowercase().contains(&needle) || t.slug.contains(&needle))
        {
            return true;
        }
        self.sections().iter().any(|s| {
            s.heading.to_ascii_lowercase().contains(&needle)
                || s.body.to_ascii_lowercase().contains(&needle)
                || s.pull_quote
                    .as_deref()
                    .is_some_and(|q| q.to_ascii_lowercase().contains(&needle))
        })
    }
}

fn excerpt_around(text: &str, needle_lower: &str, max_chars: usize) -> String {
    let lower = text.to_ascii_lowercase();
    let Some(byte_pos) = lower.find(needle_lower) else {
        return text.chars().take(max_chars).collect();
    };
    let char_pos = text[..byte_pos].chars().count();
    let chars: Vec<char> = text.chars().collect();
    let start = char_pos.saturating_sub(45);
    let end = (start + max_chars).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
}

/// Loads all currently published stories ordered newest-published first.
/// Unpublished, draft, scheduled-only, and withdrawn stories are strictly excluded.
pub async fn load_published_stories(
    exec: &mut dyn toasty::Executor,
) -> Result<Vec<PublishedStory>> {
    let stories = Story::all().exec(exec).await?;
    let live_stories: Vec<Story> = stories
        .into_iter()
        .filter(|s| s.live_revision_id.is_some() && s.withdrawn_at.is_none())
        .collect();
    if live_stories.is_empty() {
        return Ok(Vec::new());
    }

    let revisions = StoryRevision::all().exec(exec).await?;
    let rev_map: HashMap<RevisionId, StoryRevision> =
        revisions.into_iter().map(|r| (r.id, r)).collect();

    let users = User::all().exec(exec).await?;
    let user_map: HashMap<UserId, User> = users.into_iter().map(|u| (u.id, u)).collect();

    let topics = Topic::all().exec(exec).await?;
    let topic_map: HashMap<TopicId, Topic> = topics.into_iter().map(|t| (t.id, t)).collect();

    let rev_topics = RevisionTopic::all().exec(exec).await?;
    let mut topics_by_rev: HashMap<RevisionId, Vec<Topic>> = HashMap::new();
    for rt in rev_topics {
        if let Some(topic) = topic_map.get(&rt.topic_id) {
            topics_by_rev
                .entry(rt.revision_id)
                .or_default()
                .push(topic.clone());
        }
    }
    for list in topics_by_rev.values_mut() {
        list.sort_by(|a, b| a.name.cmp(&b.name));
    }

    let mut published = Vec::with_capacity(live_stories.len());
    for story in live_stories {
        let Some(live_rev_id) = story.live_revision_id else {
            continue;
        };
        let Some(revision) = rev_map.get(&live_rev_id).cloned() else {
            continue;
        };
        let Some(author) = user_map.get(&story.author_id).cloned() else {
            continue;
        };
        let published_at = story
            .live_published_at
            .or(revision.published_at)
            .unwrap_or(story.updated_at);
        let story_topics = topics_by_rev.remove(&live_rev_id).unwrap_or_default();
        published.push(PublishedStory {
            story,
            revision,
            author,
            topics: story_topics,
            published_at,
        });
    }

    published.sort_by(|a, b| {
        b.published_at
            .cmp(&a.published_at)
            .then_with(|| b.story.id.cmp(&a.story.id))
    });
    Ok(published)
}

/// Loads one published story by slug, returning `None` if nonexistent, unpublished, or withdrawn.
pub async fn load_published_story_by_slug(
    exec: &mut dyn toasty::Executor,
    slug: &str,
) -> Result<Option<PublishedStory>> {
    let Some(story) = Story::filter(Story::fields().slug().eq(slug))
        .first()
        .exec(exec)
        .await?
    else {
        return Ok(None);
    };
    let Some(live_rev_id) = story.live_revision_id else {
        return Ok(None);
    };
    if story.withdrawn_at.is_some() {
        return Ok(None);
    }
    let Some(revision) = StoryRevision::filter(StoryRevision::fields().id().eq(live_rev_id))
        .first()
        .exec(exec)
        .await?
    else {
        return Ok(None);
    };
    let Some(author) = User::filter(User::fields().id().eq(story.author_id))
        .first()
        .exec(exec)
        .await?
    else {
        return Ok(None);
    };
    let topics = load_topics_for_revision(exec, live_rev_id).await?;
    let published_at = story
        .live_published_at
        .or(revision.published_at)
        .unwrap_or(story.updated_at);
    Ok(Some(PublishedStory {
        story,
        revision,
        author,
        topics,
        published_at,
    }))
}

/// Loads topics attached to a specific revision, ordered alphabetically.
pub async fn load_topics_for_revision(
    exec: &mut dyn toasty::Executor,
    revision_id: RevisionId,
) -> Result<Vec<Topic>> {
    let links = RevisionTopic::filter(RevisionTopic::fields().revision_id().eq(revision_id))
        .exec(exec)
        .await?;
    if links.is_empty() {
        return Ok(Vec::new());
    }
    let topic_ids: HashSet<TopicId> = links.into_iter().map(|l| l.topic_id).collect();
    let mut topics: Vec<Topic> = Topic::all()
        .exec(exec)
        .await?
        .into_iter()
        .filter(|t| topic_ids.contains(&t.id))
        .collect();
    topics.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(topics)
}

/// Loads curated collections paired with their ordered published stories.
pub async fn load_collections_with_stories(
    exec: &mut dyn toasty::Executor,
    published: &[PublishedStory],
) -> Result<Vec<(Collection, Vec<PublishedStory>)>> {
    let mut collections = Collection::all().exec(exec).await?;
    collections.sort_by(|a, b| {
        b.is_featured
            .cmp(&a.is_featured)
            .then_with(|| a.title.cmp(&b.title))
    });
    let items = CollectionItem::all().exec(exec).await?;
    let by_story: HashMap<StoryId, &PublishedStory> =
        published.iter().map(|p| (p.story.id, p)).collect();

    let mut items_by_col: HashMap<CollectionId, Vec<CollectionItem>> = HashMap::new();
    for item in items {
        items_by_col
            .entry(item.collection_id)
            .or_default()
            .push(item);
    }

    let mut result = Vec::with_capacity(collections.len());
    for col in collections {
        let mut col_items = items_by_col.remove(&col.id).unwrap_or_default();
        col_items.sort_by_key(|i| (i.position, i.id));
        let col_stories: Vec<PublishedStory> = col_items
            .into_iter()
            .filter_map(|item| by_story.get(&item.story_id).copied().cloned())
            .collect();
        result.push((col, col_stories));
    }
    Ok(result)
}

/// Resolves or creates topic records for a comma-separated list of topic slugs/names inside `tx`
/// and binds them strictly to `revision_id`.
pub async fn attach_topics_to_revision_in_tx(
    tx: &mut Tx<'_>,
    revision_id: RevisionId,
    topics_csv: &str,
) -> Result<Vec<Topic>> {
    let mut seen_slugs = HashSet::new();
    let mut attached = Vec::new();
    for raw in topics_csv.split(',') {
        let clean_name = raw.trim();
        if clean_name.is_empty() {
            continue;
        }
        let slug = slugify(clean_name);
        if !is_valid_slug(&slug) || !seen_slugs.insert(slug.clone()) {
            continue;
        }
        let topic = match Topic::filter(Topic::fields().slug().eq(slug.as_str()))
            .first()
            .exec(tx)
            .await?
        {
            Some(existing) => existing,
            None => {
                let display_name = title_case_topic(clean_name);
                Topic::create()
                    .slug(slug)
                    .name(display_name.clone())
                    .description(format!("Reporting and essays filed under {display_name}."))
                    .exec(tx)
                    .await?
            }
        };
        RevisionTopic::create()
            .revision_id(revision_id)
            .topic_id(topic.id)
            .exec(tx)
            .await?;
        attached.push(topic);
    }
    Ok(attached)
}

fn title_case_topic(raw: &str) -> String {
    raw.split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => {
                    let mut s = first.to_uppercase().to_string();
                    s.push_str(&chars.as_str().to_ascii_lowercase());
                    s
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

enum Publication {
    Immediate(UserId),
    Scheduled(UserId),
}

pub(crate) async fn publish_now(
    proof: Proof<'_, '_, crate::auth::ReviewStory>,
    rev_id: RevisionId,
    expected_version: i64,
    note: &str,
    fanout: &Job<FanoutStoryIssue>,
) -> Result<(bool, i64)> {
    let (tx, story, editor) = proof.into_parts();
    if story.version != expected_version {
        return Err(GazetteError::VersionConflict.into());
    }

    let rev = StoryRevision::filter(StoryRevision::fields().id().eq(rev_id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(topcoat::router::error::not_found)?;
    if rev.story_id != story.id {
        return Err(topcoat::router::error::not_found().into());
    }
    if !matches!(
        rev.status,
        RevisionStatus::Approved | RevisionStatus::Submitted
    ) {
        return Err(GazetteError::InvalidTransition(format!(
            "Revision #{} must be Submitted or Approved before publishing (current state: {}).",
            rev.revision_number,
            rev.status.label()
        ))
        .into());
    }

    let note = if note.is_empty() {
        format!("Published revision #{} immediately", rev.revision_number)
    } else {
        note.to_owned()
    };
    let first = publish_revision_in_tx(
        tx,
        &story,
        &rev,
        Publication::Immediate(editor.id),
        note,
        fanout,
    )
    .await?;
    Ok((first, rev.revision_number))
}

/// Scheduling is a durable editorial decision. The routine executes that decision
/// without borrowing the author's identity or requiring a live editor session.
pub(crate) async fn publish_due(
    tx: &mut Tx<'_>,
    story: &Story,
    fanout: &Job<FanoutStoryIssue>,
) -> Result<()> {
    let Some(rev_id) = story.scheduled_revision_id else {
        return Ok(());
    };
    if story.scheduled_for.is_none_or(|at| at > tx.now_utc()) {
        return Ok(());
    }
    let revision = StoryRevision::filter(StoryRevision::fields().id().eq(rev_id))
        .filter(StoryRevision::fields().story_id().eq(story.id))
        .filter(
            StoryRevision::fields()
                .status()
                .eq(RevisionStatus::Approved),
        )
        .first()
        .exec(tx)
        .await?
        .ok_or_else(|| {
            GazetteError::InvalidTransition(
                "The scheduled revision must belong to this story and be approved.".into(),
            )
        })?;
    // The same revision can be rescheduled by another editor at the same clock instant.
    let fields = ReviewEvent::fields();
    let schedule = ReviewEvent::filter(fields.story_id().eq(story.id))
        .filter(fields.action().eq(ReviewAction::Scheduled))
        .order_by(fields.id().desc())
        .first()
        .exec(tx)
        .await?
        .filter(|event| event.revision_id == rev_id)
        .ok_or_else(|| {
            GazetteError::InvalidTransition(
                "No matching editorial decision for this schedule.".into(),
            )
        })?;
    let note = format!(
        "Routine published scheduled revision #{}",
        revision.revision_number
    );
    publish_revision_in_tx(
        tx,
        story,
        &revision,
        Publication::Scheduled(schedule.actor_id),
        note,
        fanout,
    )
    .await?;
    Ok(())
}

/// Shared atomic publication transition used by BOTH immediate editor publish and the
/// scheduled publication routine (`PublishScheduledStories`).
///
/// Guarantees:
/// - Optimistic `story.version` guard prevents competing editors / duplicate publish races.
/// - Sets `live_revision_id`, updates `live_published_at`, clears `withdrawn_at` and schedule fields.
/// - Marks previous live revision `Superseded` and target revision `Published`.
/// - Records a chronological `ReviewEvent`.
/// - Atomically enqueues `FanoutStoryIssue` ONLY on first publication (`first_published_at` was `None`);
///   revisions/corrections of already-published stories skip newsletter delivery.
async fn publish_revision_in_tx(
    tx: &mut Tx<'_>,
    story: &Story,
    revision: &StoryRevision,
    publication: Publication,
    note: String,
    fanout: &Job<FanoutStoryIssue>,
) -> Result<bool> {
    let now = tx.now_utc();
    if revision.story_id != story.id {
        return Err(GazetteError::InvalidTransition(
            "Revision does not belong to this story.".into(),
        )
        .into());
    }

    let next_version = story
        .version
        .checked_add(1)
        .ok_or_else(|| cadre::Error::msg("story version overflow"))?;
    let is_first_publish = story.first_published_at.is_none();
    let first_published_at = story.first_published_at.unwrap_or(now);

    // Conditional write guarded by story.version (competing editors / routine fencing).
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(story.version))
        .update()
        .live_revision_id(Some(revision.id))
        .scheduled_revision_id(None)
        .scheduled_for(None)
        .scheduled_zone(None)
        .first_published_at(Some(first_published_at))
        .live_published_at(Some(now))
        .withdrawn_at(None)
        .version(next_version)
        .updated_at(now);

    if !cadre::update_one(tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    // Supersede the previous live revision if it differs from the newly published one.
    if let Some(old_live_id) = story.live_revision_id
        && old_live_id != revision.id
    {
        StoryRevision::filter(StoryRevision::fields().id().eq(old_live_id))
            .update()
            .status(RevisionStatus::Superseded)
            .exec(tx)
            .await?;
    }

    // Mark the target revision Published.
    StoryRevision::filter(StoryRevision::fields().id().eq(revision.id))
        .update()
        .status(RevisionStatus::Published)
        .published_at(Some(now))
        .exec(tx)
        .await?;

    let (actor_id, action) = match publication {
        Publication::Immediate(editor) => (editor, ReviewAction::Published),
        Publication::Scheduled(editor) => (editor, ReviewAction::PublishedBySchedule),
    };
    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(revision.id)
        .actor_id(actor_id)
        .action(action)
        .note(note)
        .created_at(now)
        .exec(tx)
        .await?;

    // Only first-time publication triggers newsletter issue delivery; corrections skip email.
    if is_first_publish {
        fanout
            .enqueue(
                tx,
                FanoutStoryIssue {
                    story_id: story.id,
                    revision_id: revision.id,
                },
            )
            .await?;
    }

    Ok(is_first_publish)
}
