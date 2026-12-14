//! Durable transactional outbox jobs, shared mailer concurrency limit, and scheduled publishing routine.

use cadre::{JobError, data::ToastyErrorExt, prelude::*};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};

use crate::{
    editorial::{format_editorial_date, generate_secret_token, hash_token, publish_revision_in_tx},
    models::{
        MailKind, OutboxMail, RevisionId, Story, StoryId, StoryRevision, Subscriber, SubscriberId,
        SubscriberStatus, UnsubscribeToken, User,
    },
};

/// Optional editorial configuration for public canonical links in outbound mail.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditorialSettings {
    pub public_origin: String,
}

impl define::Config for EditorialSettings {
    const PATH: &'static str = "services.editorial";
}

/// Service exposing the canonical public origin for background email formatting.
#[derive(Debug, Clone)]
pub struct EditorialService {
    public_origin: String,
}

impl Default for EditorialService {
    fn default() -> Self {
        Self {
            public_origin: "http://127.0.0.1:4102".to_owned(),
        }
    }
}

impl EditorialService {
    #[must_use]
    pub fn with_origin(origin: impl Into<String>) -> Self {
        Self {
            public_origin: origin.into().trim_end_matches('/').to_owned(),
        }
    }

    #[must_use]
    pub fn public_origin(&self) -> &str {
        &self.public_origin
    }
}

impl define::Service for EditorialService {
    type Inputs = Option<Config<EditorialSettings>>;

    fn boot(config: Self::Inputs) -> Result<Self> {
        let origin = config
            .map(|c| c.into_inner().public_origin)
            .unwrap_or_else(|| "http://127.0.0.1:4102".to_owned());
        Ok(Self::with_origin(origin))
    }
}

/// Shared concurrency limit for local newsletter mail delivery jobs.
pub struct Mailer;

impl define::Limit for Mailer {
    const NAME: &'static str = "mailer";
}

/// Sends a double opt-in confirmation email into the inspectable local `mail_outbox`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SendConfirmationEmail {
    pub subscriber_id: SubscriberId,
    pub confirm_path: String,
    pub token_prefix: String,
}

impl define::Job for SendConfirmationEmail {
    type Inputs = Service<EditorialService>;
    const NAME: &'static str = "gazette.send_confirmation_email";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 5;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(24));

    async fn run(self, cx: &JobCx, delivery: Delivery, editorial: Self::Inputs) -> Result<()> {
        delivery.ensure_before_deadline(cx)?;

        let mut db = cx.db();
        let mut tx = db.begin().await?;
        let now = tx.now_utc();
        let Some(sub) = Subscriber::filter(Subscriber::fields().id().eq(self.subscriber_id))
            .first()
            .exec(&mut tx)
            .await?
        else {
            return Err(JobError::dead_letter("subscriber_not_found").into());
        };
        if sub.status != SubscriberStatus::Pending {
            tx.commit().await?;
            return Ok(());
        }

        let op_id = format!("confirm:{}:{}", self.subscriber_id, self.token_prefix);
        if OutboxMail::filter(OutboxMail::fields().operation_id().eq(op_id.as_str()))
            .first()
            .exec(&mut tx)
            .await?
            .is_some()
        {
            tx.commit().await?;
            return Ok(());
        }

        let confirm_url = format!("{}{}", editorial.public_origin(), self.confirm_path);
        let subject = "Confirm your Gazette newsletter subscription".to_owned();
        let body = format!(
            "Welcome to The Gazette.\n\nConfirm your subscription by opening the link below and submitting the confirmation form:\n{confirm_url}\n\nIf you did not request this newsletter, you may ignore this message."
        );

        match OutboxMail::create()
            .operation_id(op_id)
            .kind(MailKind::Confirmation)
            .recipient_email(sub.email)
            .subject(subject)
            .body_text(body)
            .story_id(None)
            .revision_id(None)
            .created_at(now)
            .exec(&mut tx)
            .await
        {
            Ok(_) => {}
            Err(err) if err.is_unique_violation() => {}
            Err(err) => return Err(err.into()),
        }

        tx.commit().await?;
        Ok(())
    }
}

/// Fans out one `DeliverStoryEmail` job per currently confirmed subscriber when a new story
/// publishes for the first time.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FanoutStoryIssue {
    pub story_id: StoryId,
    pub revision_id: RevisionId,
}

impl define::Job for FanoutStoryIssue {
    type Inputs = Job<DeliverStoryEmail>;
    const NAME: &'static str = "gazette.fanout_story_issue";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 5;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(24));

    async fn run(self, cx: &JobCx, _delivery: Delivery, deliver: Self::Inputs) -> Result<()> {
        let mut db = cx.db();
        let mut tx = db.begin().await?;

        let Some(story) = Story::filter(Story::fields().id().eq(self.story_id))
            .first()
            .exec(&mut tx)
            .await?
        else {
            return Err(JobError::dead_letter("story_not_found").into());
        };
        // Re-read current state: if withdrawn before delivery, send nothing.
        if story.live_revision_id.is_none() || story.withdrawn_at.is_some() {
            tx.commit().await?;
            return Ok(());
        }

        let confirmed = Subscriber::filter(
            Subscriber::fields()
                .status()
                .eq(SubscriberStatus::Confirmed),
        )
        .exec(&mut tx)
        .await?;

        for subscriber in confirmed {
            deliver
                .enqueue(
                    &mut tx,
                    DeliverStoryEmail {
                        story_id: self.story_id,
                        revision_id: self.revision_id,
                        subscriber_id: subscriber.id,
                    },
                )
                .await?;
        }

        tx.commit().await?;
        Ok(())
    }
}

/// Delivers one idempotent issue email to one confirmed subscriber, rechecking live story
/// publication and live subscription status inside the transaction before writing to `mail_outbox`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeliverStoryEmail {
    pub story_id: StoryId,
    pub revision_id: RevisionId,
    pub subscriber_id: SubscriberId,
}

impl define::Job for DeliverStoryEmail {
    type Inputs = Service<EditorialService>;
    const NAME: &'static str = "gazette.deliver_story_email";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 5;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));

    async fn run(self, cx: &JobCx, delivery: Delivery, editorial: Self::Inputs) -> Result<()> {
        delivery.ensure_before_deadline(cx)?;

        let mut db = cx.db();
        let mut tx = db.begin().await?;
        let now = tx.now_utc();

        // Re-read live subscriber status right before delivery ("recheck unsubscribe").
        let Some(subscriber) = Subscriber::filter(Subscriber::fields().id().eq(self.subscriber_id))
            .first()
            .exec(&mut tx)
            .await?
        else {
            tx.commit().await?;
            return Ok(());
        };
        if subscriber.status != SubscriberStatus::Confirmed {
            tx.commit().await?;
            return Ok(());
        }

        // Re-read live story state (a late worker skips withdrawn stories).
        let Some(story) = Story::filter(Story::fields().id().eq(self.story_id))
            .first()
            .exec(&mut tx)
            .await?
        else {
            return Err(JobError::dead_letter("story_not_found").into());
        };
        if story.live_revision_id.is_none() || story.withdrawn_at.is_some() {
            tx.commit().await?;
            return Ok(());
        }

        // Use the live revision if still published so we never email stale/unpublished text.
        let effective_rev_id = story.live_revision_id.unwrap_or(self.revision_id);
        let Some(revision) =
            StoryRevision::filter(StoryRevision::fields().id().eq(effective_rev_id))
                .first()
                .exec(&mut tx)
                .await?
        else {
            return Err(JobError::dead_letter("revision_not_found").into());
        };

        // Stable operation ID guarantees at most one message per (story, subscriber),
        // absorbing duplicate delivery cleanly.
        let op_id = format!("issue:{}:sub:{}", self.story_id, self.subscriber_id);
        if OutboxMail::filter(OutboxMail::fields().operation_id().eq(op_id.as_str()))
            .first()
            .exec(&mut tx)
            .await?
            .is_some()
        {
            tx.commit().await?;
            return Ok(());
        }

        let author_name = User::filter(User::fields().id().eq(story.author_id))
            .first()
            .exec(&mut tx)
            .await?
            .map_or_else(|| "Gazette Staff".to_owned(), |u| u.name);

        // Mint a revocable unsubscribe link bound to this subscriber (only hash stored in DB).
        let raw_unsub = generate_secret_token()?;
        let unsub_hash = hash_token(&raw_unsub);
        UnsubscribeToken::create()
            .subscriber_id(subscriber.id)
            .token_hash(unsub_hash)
            .revoked_at(None)
            .created_at(now)
            .exec(&mut tx)
            .await?;

        let story_url = format!("{}/stories/{}", editorial.public_origin(), story.slug);
        let unsub_url = format!(
            "{}/newsletter/unsubscribe/{}",
            editorial.public_origin(),
            raw_unsub
        );
        let published_label = format_editorial_date(story.live_published_at.unwrap_or(now));

        let subject = format!("The Gazette: {}", revision.title);
        let body = format!(
            "{title}\nBy {author} · {date}\n\n{summary}\n\nRead the full edition:\n{story_url}\n\n---\nYou received this dispatch because you confirmed your Gazette subscription.\nUnsubscribe: {unsub_url}",
            title = revision.title,
            author = author_name,
            date = published_label,
            summary = revision.summary,
        );

        match OutboxMail::create()
            .operation_id(op_id)
            .kind(MailKind::StoryIssue)
            .recipient_email(subscriber.email)
            .subject(subject)
            .body_text(body)
            .story_id(Some(story.id))
            .revision_id(Some(revision.id))
            .created_at(now)
            .exec(&mut tx)
            .await
        {
            Ok(_) => {}
            Err(err) if err.is_unique_violation() => {}
            Err(err) => return Err(err.into()),
        }

        tx.commit().await?;
        Ok(())
    }
}

/// Due-row sweep routine that atomically publishes scheduled stories once `scheduled_for <= now`
/// using the exact same transition as immediate editor publish.
pub struct PublishScheduledStories {
    fanout: Job<FanoutStoryIssue>,
}

impl define::Routine for PublishScheduledStories {
    type Inputs = Job<FanoutStoryIssue>;
    const NAME: &'static str = "gazette.publish_scheduled_stories";
    const LEASE: Lease = Lease::Exclusive;
    const CURSOR: Cursor = Cursor::Memory;

    fn boot(fanout: Self::Inputs) -> Result<Self> {
        Ok(Self { fanout })
    }

    async fn tick(&self, _cx: &RoutineCx, tick: &mut Tick<'_>) -> Result<()> {
        let fanout = &self.fanout;
        tick.atomic(async move |tx| {
            let now = tx.now_utc();
            // Capability-aware Toasty timestamp filter (`scheduled_for <= now`) plus explicit Rust guard.
            let candidates = Story::filter(Story::fields().scheduled_for().le(now))
                .exec(tx)
                .await?;
            for story in candidates {
                let Some(sched_rev_id) = story.scheduled_revision_id else {
                    continue;
                };
                if story.scheduled_for.is_none_or(|ts| ts > now) {
                    continue;
                }
                let Some(revision) =
                    StoryRevision::filter(StoryRevision::fields().id().eq(sched_rev_id))
                        .first()
                        .exec(tx)
                        .await?
                else {
                    continue;
                };
                let _ = publish_revision_in_tx(
                    tx,
                    &story,
                    &revision,
                    story.author_id,
                    true,
                    format!("Published scheduled revision #{}", revision.revision_number),
                    fanout,
                )
                .await?;
            }
            Ok(())
        })
        .await
    }
}
