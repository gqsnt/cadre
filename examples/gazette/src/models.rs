//! Gazette Toasty models, typed IDs, domain enums, and structured plain-text sections.

use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::{Embed, Model};

cadre::id_types!(
    SiteId,
    UserId,
    StoryId,
    RevisionId,
    ReviewEventId,
    TopicId,
    RevisionTopicId,
    CollectionId,
    CollectionItemId,
    BookmarkId,
    CommentId,
    PreviewLinkId,
    SubscriberId,
    UnsubscribeTokenId,
    OutboxMailId
);

/// Site-wide account role.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum UserRole {
    Reader,
    Writer,
    Editor,
}

impl UserRole {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Reader => "Reader",
            Self::Writer => "Writer",
            Self::Editor => "Editor",
        }
    }

    #[must_use]
    pub const fn can_access_desk(self) -> bool {
        matches!(self, Self::Writer | Self::Editor)
    }

    #[must_use]
    pub const fn is_editor(self) -> bool {
        matches!(self, Self::Editor)
    }
}

/// Lifecycle state of an immutable story revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum RevisionStatus {
    Draft,
    Submitted,
    ChangesRequested,
    Approved,
    Published,
    Superseded,
}

impl RevisionStatus {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Draft => "Draft",
            Self::Submitted => "Submitted",
            Self::ChangesRequested => "Changes requested",
            Self::Approved => "Approved",
            Self::Published => "Published",
            Self::Superseded => "Superseded",
        }
    }

    #[must_use]
    pub const fn badge_class(self) -> &'static str {
        match self {
            Self::Draft => "bg-stone-200/80 text-stone-800 border-stone-300",
            Self::Submitted => "bg-amber-100/90 text-amber-900 border-amber-300",
            Self::ChangesRequested => "bg-rose-100/90 text-rose-900 border-rose-300",
            Self::Approved => "bg-emerald-100/90 text-emerald-900 border-emerald-300",
            Self::Published => "bg-primary text-primary-foreground border-primary",
            Self::Superseded => "bg-stone-100 text-stone-500 border-stone-200",
        }
    }
}

/// Editorial audit event recorded against a story revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum ReviewAction {
    Created,
    Edited,
    Submitted,
    ChangesRequested,
    Approved,
    Scheduled,
    ScheduleSuperseded,
    Published,
    PublishedBySchedule,
    Withdrawn,
    Featured,
    Unfeatured,
}

impl ReviewAction {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Created => "Created draft",
            Self::Edited => "Saved new revision",
            Self::Submitted => "Submitted for review",
            Self::ChangesRequested => "Requested changes",
            Self::Approved => "Approved revision",
            Self::Scheduled => "Scheduled edition",
            Self::ScheduleSuperseded => "Superseded schedule",
            Self::Published => "Published immediately",
            Self::PublishedBySchedule => "Published on schedule",
            Self::Withdrawn => "Withdrawn from publication",
            Self::Featured => "Marked as cover story",
            Self::Unfeatured => "Removed from cover",
        }
    }
}

/// Moderation state of a reader comment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum CommentStatus {
    Visible,
    Retracted,
    Hidden,
}

impl CommentStatus {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Visible => "Visible",
            Self::Retracted => "Retracted by author",
            Self::Hidden => "Hidden by editor",
        }
    }
}

/// Subscription state of a newsletter reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum SubscriberStatus {
    Pending,
    Confirmed,
    Unsubscribed,
}

impl SubscriberStatus {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "Pending confirmation",
            Self::Confirmed => "Confirmed",
            Self::Unsubscribed => "Unsubscribed",
        }
    }
}

/// Category of local outbound newsletter email.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum MailKind {
    Confirmation,
    StoryIssue,
}

impl MailKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Confirmation => "Confirmation",
            Self::StoryIssue => "Issue dispatch",
        }
    }
}

/// One structured plain-text section inside a story revision.
/// No raw HTML is stored or rendered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorySection {
    pub heading: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_quote: Option<String>,
}

/// Registered Gazette account (reader, writer, or editor).
#[derive(Clone, Model)]
#[table = "users"]
pub struct User {
    #[key]
    #[auto]
    pub id: UserId,
    #[unique]
    pub email: String,
    #[unique]
    pub slug: String,
    pub name: String,
    pub bio: String,
    pub role: UserRole,
    pub password_hash: String,
    pub last_login_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

impl cadre::AuthUser for User {
    type Id = UserId;

    fn id(&self) -> UserId {
        self.id
    }

    fn session_auth_hash(&self) -> &[u8] {
        self.password_hash.as_bytes()
    }
}

impl fmt::Debug for User {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("User")
            .field("id", &self.id)
            .field("email", &self.email)
            .field("slug", &self.slug)
            .field("name", &self.name)
            .field("role", &self.role)
            .field("last_login_at", &self.last_login_at)
            .field("password_hash", &"[REDACTED]")
            .finish()
    }
}

/// Persistent story identity whose slug stays stable across immutable revisions.
#[derive(Debug, Clone, Model)]
#[table = "stories"]
pub struct Story {
    #[key]
    #[auto]
    pub id: StoryId,
    #[unique]
    pub slug: String,
    #[index]
    pub author_id: UserId,
    pub live_revision_id: Option<RevisionId>,
    pub latest_revision_id: Option<RevisionId>,
    pub scheduled_revision_id: Option<RevisionId>,
    #[index]
    pub scheduled_for: Option<Timestamp>,
    pub scheduled_zone: Option<String>,
    pub first_published_at: Option<Timestamp>,
    pub live_published_at: Option<Timestamp>,
    pub withdrawn_at: Option<Timestamp>,
    pub is_featured: bool,
    pub cover_motif: String,
    pub version: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Immutable revision snapshot of a story.
#[derive(Debug, Clone, Model)]
#[table = "story_revisions"]
pub struct StoryRevision {
    #[key]
    #[auto]
    pub id: RevisionId,
    #[index]
    pub story_id: StoryId,
    pub revision_number: i64,
    #[index]
    pub author_id: UserId,
    pub title: String,
    pub summary: String,
    pub sections_json: String,
    pub reading_minutes: i64,
    pub status: RevisionStatus,
    pub parent_revision_id: Option<RevisionId>,
    pub created_at: Timestamp,
    pub submitted_at: Option<Timestamp>,
    pub approved_at: Option<Timestamp>,
    pub published_at: Option<Timestamp>,
}

impl StoryRevision {
    /// Decodes the stored structured plain-text sections.
    #[must_use]
    pub fn sections(&self) -> Vec<StorySection> {
        serde_json::from_str(&self.sections_json).unwrap_or_default()
    }
}

/// Chronological editorial review / publication event.
#[derive(Debug, Clone, Model)]
#[table = "review_events"]
pub struct ReviewEvent {
    #[key]
    #[auto]
    pub id: ReviewEventId,
    #[index]
    pub story_id: StoryId,
    #[index]
    pub revision_id: RevisionId,
    pub actor_id: UserId,
    pub action: ReviewAction,
    pub note: String,
    pub created_at: Timestamp,
}

/// Editorial topic / tag.
#[derive(Debug, Clone, Model)]
#[table = "topics"]
pub struct Topic {
    #[key]
    #[auto]
    pub id: TopicId,
    #[unique]
    pub slug: String,
    pub name: String,
    pub description: String,
}

/// Topic attached to a specific immutable revision so draft tags never leak publicly.
#[derive(Debug, Clone, Model)]
#[table = "revision_topics"]
pub struct RevisionTopic {
    #[key]
    #[auto]
    pub id: RevisionTopicId,
    #[index]
    pub revision_id: RevisionId,
    #[index]
    pub topic_id: TopicId,
}

/// Curated editorial collection of published stories.
#[derive(Debug, Clone, Model)]
#[table = "collections"]
pub struct Collection {
    #[key]
    #[auto]
    pub id: CollectionId,
    #[unique]
    pub slug: String,
    pub title: String,
    pub description: String,
    pub is_featured: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Ordered membership of a story within a collection.
#[derive(Debug, Clone, Model)]
#[table = "collection_items"]
pub struct CollectionItem {
    #[key]
    #[auto]
    pub id: CollectionItemId,
    #[index]
    pub collection_id: CollectionId,
    #[index]
    pub story_id: StoryId,
    pub position: i64,
}

/// Saved/bookmarked story for an authenticated reader.
#[derive(Debug, Clone, Model)]
#[table = "bookmarks"]
pub struct Bookmark {
    #[key]
    #[auto]
    pub id: BookmarkId,
    #[index]
    pub user_id: UserId,
    #[index]
    pub story_id: StoryId,
    pub created_at: Timestamp,
}

/// Reader comment on a published story.
#[derive(Debug, Clone, Model)]
#[table = "comments"]
pub struct Comment {
    #[key]
    #[auto]
    pub id: CommentId,
    #[index]
    pub story_id: StoryId,
    #[index]
    pub author_id: UserId,
    pub body: String,
    pub status: CommentStatus,
    pub reported_count: i64,
    pub last_report_reason: Option<String>,
    pub moderated_by: Option<UserId>,
    pub moderation_note: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Revocable 24-hour private preview link naming a single revision.
#[derive(Clone, Model)]
#[table = "preview_links"]
pub struct PreviewLink {
    #[key]
    #[auto]
    pub id: PreviewLinkId,
    #[index]
    pub story_id: StoryId,
    #[index]
    pub revision_id: RevisionId,
    #[unique]
    pub token_hash: String,
    pub token_prefix: String,
    pub created_by: UserId,
    pub expires_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

impl fmt::Debug for PreviewLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreviewLink")
            .field("id", &self.id)
            .field("story_id", &self.story_id)
            .field("revision_id", &self.revision_id)
            .field("token_prefix", &self.token_prefix)
            .field("expires_at", &self.expires_at)
            .field("revoked_at", &self.revoked_at)
            .finish()
    }
}

/// Newsletter subscriber with double opt-in confirmation state.
#[derive(Clone, Model)]
#[table = "subscribers"]
pub struct Subscriber {
    #[key]
    #[auto]
    pub id: SubscriberId,
    #[unique]
    pub email: String,
    pub status: SubscriberStatus,
    #[unique]
    pub confirm_token_hash: String,
    pub confirmed_at: Option<Timestamp>,
    pub unsubscribed_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl fmt::Debug for Subscriber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Subscriber")
            .field("id", &self.id)
            .field("email", &self.email)
            .field("status", &self.status)
            .field("confirmed_at", &self.confirmed_at)
            .field("unsubscribed_at", &self.unsubscribed_at)
            .finish()
    }
}

/// Revocable unsubscribe link token bound to a newsletter subscriber.
#[derive(Clone, Model)]
#[table = "unsubscribe_tokens"]
pub struct UnsubscribeToken {
    #[key]
    #[auto]
    pub id: UnsubscribeTokenId,
    #[index]
    pub subscriber_id: SubscriberId,
    #[unique]
    pub token_hash: String,
    pub revoked_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

impl fmt::Debug for UnsubscribeToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnsubscribeToken")
            .field("id", &self.id)
            .field("subscriber_id", &self.subscriber_id)
            .field("revoked_at", &self.revoked_at)
            .finish()
    }
}

/// Inspectable local newsletter mail outbox with stable operation ID deduplication.
#[derive(Debug, Clone, Model)]
#[table = "mail_outbox"]
pub struct OutboxMail {
    #[key]
    #[auto]
    pub id: OutboxMailId,
    #[unique]
    pub operation_id: String,
    pub kind: MailKind,
    #[index]
    pub recipient_email: String,
    pub subject: String,
    pub body_text: String,
    pub story_id: Option<StoryId>,
    pub revision_id: Option<RevisionId>,
    pub created_at: Timestamp,
}
