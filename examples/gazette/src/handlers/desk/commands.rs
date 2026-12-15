//! Mutation commands for the editorial desk. The proof supplies the transaction,
//! live actor and the story or preview selected by the route.

use cadre::prelude::*;
use jiff::SignedDuration;
use topcoat::router::error::not_found;

use crate::{
    auth::{AuthorStory, ReviewStory, RevokePreview},
    editorial::{
        attach_topics_to_revision_in_tx, format_timestamp_in_zone, parse_schedule_instant,
        publish_now,
    },
    error::GazetteError,
    handlers::{
        RequestChangesForm, RevisionActionForm, ScheduleStoryForm, StoryEditForm, StoryVersionForm,
    },
    jobs::FanoutStoryIssue,
    models::{
        PreviewLink, ReviewAction, ReviewEvent, RevisionId, RevisionStatus, Story, StoryId,
        StoryRevision,
    },
};

async fn revision_for(tx: &mut Tx<'_>, story: StoryId, id: RevisionId) -> Result<StoryRevision> {
    StoryRevision::filter(StoryRevision::fields().id().eq(id))
        .filter(StoryRevision::fields().story_id().eq(story))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(|| not_found().into())
}

pub(super) struct DraftRevision {
    pub form: Validated<StoryEditForm>,
    pub sections_json: String,
    pub reading_minutes: i64,
    pub motif: String,
}

pub(super) async fn save_revision(
    proof: Proof<'_, '_, AuthorStory>,
    DraftRevision {
        form,
        sections_json,
        reading_minutes,
        motif,
    }: DraftRevision,
) -> Result<i64> {
    let (tx, story, actor) = proof.into_parts();
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }

    let existing_revs = StoryRevision::filter(StoryRevision::fields().story_id().eq(story.id))
        .exec(tx)
        .await?;
    let max_num = existing_revs
        .iter()
        .map(|r| r.revision_number)
        .max()
        .unwrap_or(0);
    let next_num = max_num
        .checked_add(1)
        .ok_or_else(|| cadre::Error::msg("revision number overflow"))?;
    let next_version = story
        .version
        .checked_add(1)
        .ok_or_else(|| cadre::Error::msg("story version overflow"))?;

    // Create a brand new immutable Draft revision.
    let new_rev = StoryRevision::create()
        .story_id(story.id)
        .revision_number(next_num)
        .author_id(actor.id)
        .title(form.title.trim().to_owned())
        .summary(form.summary.trim().to_owned())
        .sections_json(sections_json)
        .reading_minutes(reading_minutes)
        .status(RevisionStatus::Draft)
        .parent_revision_id(story.latest_revision_id)
        .created_at(now)
        .submitted_at(None)
        .approved_at(None)
        .published_at(None)
        .exec(tx)
        .await?;

    // Optimistic version-guarded update of story pointer.
    // Note: live_revision_id and scheduled_revision_id are NEVER modified here!
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .latest_revision_id(Some(new_rev.id))
        .cover_motif(motif)
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    // Edits after submission supersede an unscheduled Submitted revision so new review is required.
    if let Some(prev_id) = story.latest_revision_id
        && Some(prev_id) != story.scheduled_revision_id
        && Some(prev_id) != story.live_revision_id
        && let Some(prev_rev) = existing_revs.iter().find(|r| r.id == prev_id)
        && prev_rev.status == RevisionStatus::Submitted
    {
        StoryRevision::filter(StoryRevision::fields().id().eq(prev_id))
            .update()
            .status(RevisionStatus::Superseded)
            .exec(tx)
            .await?;
    }

    attach_topics_to_revision_in_tx(tx, new_rev.id, &form.topics_csv).await?;

    let note = if form.edit_note.trim().is_empty() {
        format!("Saved draft revision #{next_num}")
    } else {
        form.edit_note.trim().to_owned()
    };
    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(new_rev.id)
        .actor_id(actor.id)
        .action(ReviewAction::Edited)
        .note(note)
        .created_at(now)
        .exec(tx)
        .await?;
    Ok(next_num)
}

pub(super) async fn submit(
    proof: Proof<'_, '_, AuthorStory>,
    form: Validated<RevisionActionForm>,
) -> Result<i64> {
    let (tx, story, actor) = proof.into_parts();
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }
    let rev = revision_for(tx, story.id, RevisionId::try_from(form.revision_id)?).await?;
    if !matches!(
        rev.status,
        RevisionStatus::Draft | RevisionStatus::ChangesRequested
    ) {
        return Err(GazetteError::InvalidTransition(format!(
            "Revision #{} cannot be submitted from state {}.",
            rev.revision_number,
            rev.status.label()
        ))
        .into());
    }

    let next_version = story.version + 1;
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    StoryRevision::filter(StoryRevision::fields().id().eq(rev.id))
        .update()
        .status(RevisionStatus::Submitted)
        .submitted_at(Some(now))
        .exec(tx)
        .await?;

    let note = if form.note.trim().is_empty() {
        format!(
            "Submitted revision #{} for editorial review",
            rev.revision_number
        )
    } else {
        form.note.trim().to_owned()
    };
    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(rev.id)
        .actor_id(actor.id)
        .action(ReviewAction::Submitted)
        .note(note)
        .created_at(now)
        .exec(tx)
        .await?;
    Ok(rev.revision_number)
}

pub(super) async fn request_changes(
    proof: Proof<'_, '_, ReviewStory>,
    form: Validated<RequestChangesForm>,
) -> Result<i64> {
    let (tx, story, actor) = proof.into_parts();
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }
    let rev = revision_for(tx, story.id, RevisionId::try_from(form.revision_id)?).await?;
    if rev.status != RevisionStatus::Submitted {
        return Err(GazetteError::InvalidTransition(format!(
            "Revision #{} is {}, not awaiting review.",
            rev.revision_number,
            rev.status.label()
        ))
        .into());
    }

    let next_version = story.version + 1;
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    StoryRevision::filter(StoryRevision::fields().id().eq(rev.id))
        .update()
        .status(RevisionStatus::ChangesRequested)
        .exec(tx)
        .await?;

    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(rev.id)
        .actor_id(actor.id)
        .action(ReviewAction::ChangesRequested)
        .note(form.feedback.trim().to_owned())
        .created_at(now)
        .exec(tx)
        .await?;
    Ok(rev.revision_number)
}

pub(super) async fn approve(
    proof: Proof<'_, '_, ReviewStory>,
    form: Validated<RevisionActionForm>,
) -> Result<i64> {
    let (tx, story, actor) = proof.into_parts();
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }
    let rev = revision_for(tx, story.id, RevisionId::try_from(form.revision_id)?).await?;
    if rev.status != RevisionStatus::Submitted {
        return Err(GazetteError::InvalidTransition(format!(
            "Only a Submitted revision can be approved (Rev #{} is {}).",
            rev.revision_number,
            rev.status.label()
        ))
        .into());
    }

    let next_version = story.version + 1;
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    StoryRevision::filter(StoryRevision::fields().id().eq(rev.id))
        .update()
        .status(RevisionStatus::Approved)
        .approved_at(Some(now))
        .exec(tx)
        .await?;

    let note = if form.note.trim().is_empty() {
        format!("Approved revision #{}", rev.revision_number)
    } else {
        form.note.trim().to_owned()
    };
    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(rev.id)
        .actor_id(actor.id)
        .action(ReviewAction::Approved)
        .note(note)
        .created_at(now)
        .exec(tx)
        .await?;
    Ok(rev.revision_number)
}

pub(super) async fn schedule(
    proof: Proof<'_, '_, ReviewStory>,
    form: Validated<ScheduleStoryForm>,
) -> Result<(i64, String)> {
    let (tx, story, actor) = proof.into_parts();
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }

    let (scheduled_utc, zone) = parse_schedule_instant(&form.scheduled_local, &form.timezone, now)?;

    let rev = revision_for(tx, story.id, RevisionId::try_from(form.revision_id)?).await?;
    if rev.status != RevisionStatus::Approved {
        return Err(GazetteError::InvalidTransition(format!(
            "Approve revision #{} before scheduling it (current state: {}).",
            rev.revision_number,
            rev.status.label()
        ))
        .into());
    }

    let previous_sched = story.scheduled_revision_id;
    let next_version = story.version + 1;
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .scheduled_revision_id(Some(rev.id))
        .scheduled_for(Some(scheduled_utc))
        .scheduled_zone(Some(zone.clone()))
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    if let Some(prev_rev_id) = previous_sched
        && prev_rev_id != rev.id
    {
        ReviewEvent::create()
            .story_id(story.id)
            .revision_id(prev_rev_id)
            .actor_id(actor.id)
            .action(ReviewAction::ScheduleSuperseded)
            .note(format!(
                "Superseded by scheduled revision #{}",
                rev.revision_number
            ))
            .created_at(now)
            .exec(tx)
            .await?;
    }

    let when_label = format_timestamp_in_zone(scheduled_utc, Some(&zone));
    let note = if form.note.trim().is_empty() {
        format!("Pinned revision #{} for {when_label}", rev.revision_number)
    } else {
        format!("{} ({when_label})", form.note.trim())
    };
    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(rev.id)
        .actor_id(actor.id)
        .action(ReviewAction::Scheduled)
        .note(note)
        .created_at(now)
        .exec(tx)
        .await?;
    Ok((rev.revision_number, when_label))
}

pub(super) async fn unschedule(
    proof: Proof<'_, '_, ReviewStory>,
    form: Validated<StoryVersionForm>,
) -> Result<()> {
    let (tx, story, actor) = proof.into_parts();
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }
    let Some(sched_rev_id) = story.scheduled_revision_id else {
        return Err(
            GazetteError::InvalidTransition("Story has no scheduled revision.".into()).into(),
        );
    };

    let next_version = story.version + 1;
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .scheduled_revision_id(None)
        .scheduled_for(None)
        .scheduled_zone(None)
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(sched_rev_id)
        .actor_id(actor.id)
        .action(ReviewAction::ScheduleSuperseded)
        .note(if form.note.trim().is_empty() {
            "Cleared scheduled publication".to_owned()
        } else {
            form.note.trim().to_owned()
        })
        .created_at(now)
        .exec(tx)
        .await?;
    Ok(())
}

pub(super) async fn publish(
    proof: Proof<'_, '_, ReviewStory>,
    (form, fanout): (Validated<RevisionActionForm>, &Job<FanoutStoryIssue>),
) -> Result<(bool, i64)> {
    publish_now(
        proof,
        RevisionId::try_from(form.revision_id)?,
        form.expected_version,
        form.note.trim(),
        fanout,
    )
    .await
}

pub(super) async fn withdraw(
    proof: Proof<'_, '_, ReviewStory>,
    form: Validated<StoryVersionForm>,
) -> Result<()> {
    let (tx, story, actor) = proof.into_parts();
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }
    let Some(live_rev_id) = story.live_revision_id else {
        return Err(GazetteError::InvalidTransition("Story is not currently live.".into()).into());
    };

    let next_version = story.version + 1;
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .live_revision_id(None)
        .withdrawn_at(Some(now))
        .is_featured(false)
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(live_rev_id)
        .actor_id(actor.id)
        .action(ReviewAction::Withdrawn)
        .note(if form.note.trim().is_empty() {
            "Withdrawn from public circulation".to_owned()
        } else {
            form.note.trim().to_owned()
        })
        .created_at(now)
        .exec(tx)
        .await?;
    Ok(())
}

pub(super) async fn toggle_feature(
    proof: Proof<'_, '_, ReviewStory>,
    form: Validated<StoryVersionForm>,
) -> Result<bool> {
    let (tx, story, actor) = proof.into_parts();
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }
    let Some(live_rev_id) = story.live_revision_id else {
        return Err(
            GazetteError::InvalidTransition("Only a live story can be featured.".into()).into(),
        );
    };

    let next_featured = !story.is_featured;
    if next_featured {
        // Clear previous featured story so one clear cover story leads the front page.
        Story::filter(Story::fields().is_featured().eq(true))
            .update()
            .is_featured(false)
            .exec(tx)
            .await?;
    }

    let next_version = story.version + 1;
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .is_featured(next_featured)
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(live_rev_id)
        .actor_id(actor.id)
        .action(if next_featured {
            ReviewAction::Featured
        } else {
            ReviewAction::Unfeatured
        })
        .note(if next_featured {
            "Promoted to front-page cover story".to_owned()
        } else {
            "Removed from cover story slot".to_owned()
        })
        .created_at(now)
        .exec(tx)
        .await?;
    Ok(next_featured)
}

pub(super) async fn create_preview(
    proof: Proof<'_, '_, AuthorStory>,
    (rev_id, token_hash, token_prefix): (RevisionId, String, String),
) -> Result<i64> {
    let (tx, story, actor) = proof.into_parts();
    let now = tx.now_utc();

    let rev = revision_for(tx, story.id, rev_id).await?;

    let expires_at = now.checked_add(SignedDuration::from_hours(24))?;
    PreviewLink::create()
        .story_id(story.id)
        .revision_id(rev.id)
        .token_hash(token_hash)
        .token_prefix(token_prefix)
        .created_by(actor.id)
        .expires_at(expires_at)
        .revoked_at(None)
        .created_at(now)
        .exec(tx)
        .await?;
    Ok(rev.revision_number)
}

pub(super) async fn revoke_preview(proof: Proof<'_, '_, RevokePreview>, (): ()) -> Result<String> {
    let (tx, preview, _) = proof.into_parts();
    let now = tx.now_utc();
    let story = Story::filter(Story::fields().id().eq(preview.story_id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?;

    PreviewLink::filter(PreviewLink::fields().id().eq(preview.id))
        .update()
        .revoked_at(Some(now))
        .exec(tx)
        .await?;
    Ok(story.slug)
}
