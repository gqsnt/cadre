//! Commons' Toasty models, typed IDs and domain enums.
//!
//! Pair uniqueness (one membership per group and person, one reaction of each kind,
//! one notification per recipient and post, ...) is enforced by a `#[unique]` composite
//! `key` column built by the `*_key` helpers below, because Toasty 0.11 declares
//! uniqueness per column.

use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::{Embed, Model};

cadre::id_types!(
    UserId,
    GroupId,
    MemberId,
    InviteId,
    ThreadId,
    PostId,
    ReactionId,
    ReportId,
    MuteId,
    ReadMarkId,
    NotificationId,
    ModActionId
);

#[derive(Clone, Model)]
#[table = "users"]
pub struct User {
    #[key]
    #[auto]
    pub id: UserId,
    #[unique]
    pub email: String,
    #[unique]
    pub handle: String,
    pub display_name: String,
    pub password_hash: String,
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
            .field("handle", &self.handle)
            .field("password_hash", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum Visibility {
    Public,
    Private,
}

/// The drawn emblem for a group, rendered as local inline SVG.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum Emblem {
    Sprout,
    Keystone,
    Lantern,
    Kettle,
}

#[derive(Debug, Clone, Model)]
#[table = "groups"]
pub struct Group {
    #[key]
    #[auto]
    pub id: GroupId,
    #[unique]
    pub slug: String,
    pub name: String,
    pub about: String,
    pub visibility: Visibility,
    pub emblem: Emblem,
    pub created_at: Timestamp,
}

impl Group {
    #[must_use]
    pub fn is_public(&self) -> bool {
        self.visibility == Visibility::Public
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum Role {
    Owner,
    Moderator,
    Member,
}

impl Role {
    #[must_use]
    pub fn moderates(self) -> bool {
        matches!(self, Self::Owner | Self::Moderator)
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Moderator => "moderator",
            Self::Member => "member",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum MemberStatus {
    Active,
    Removed,
}

/// Per-group notification preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum NotifyPref {
    /// Replies to my posts and mentions.
    All,
    /// Mentions only.
    Mentions,
    /// Nothing from this group.
    Off,
}

impl NotifyPref {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "Replies and mentions",
            Self::Mentions => "Mentions only",
            Self::Off => "Nothing",
        }
    }

    #[must_use]
    pub fn value(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Mentions => "mentions",
            Self::Off => "off",
        }
    }
}

#[derive(Debug, Clone, Model)]
#[table = "members"]
pub struct Member {
    #[key]
    #[auto]
    pub id: MemberId,
    #[unique]
    pub key: String,
    #[index]
    pub group_id: GroupId,
    #[index]
    pub user_id: UserId,
    pub role: Role,
    pub status: MemberStatus,
    pub notify: NotifyPref,
    pub joined_at: Timestamp,
}

impl Member {
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.status == MemberStatus::Active
    }

    #[must_use]
    pub fn moderates(&self) -> bool {
        self.is_active() && self.role.moderates()
    }
}

#[must_use]
pub fn member_key(group: GroupId, user: UserId) -> String {
    format!("{group}:{user}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum InviteStatus {
    Pending,
    Accepted,
    Expired,
}

#[derive(Debug, Clone, Model)]
#[table = "invites"]
pub struct Invite {
    #[key]
    #[auto]
    pub id: InviteId,
    #[index]
    pub group_id: GroupId,
    #[index]
    pub email: String,
    pub invited_by: UserId,
    pub status: InviteStatus,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    pub accepted_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Model)]
#[table = "threads"]
pub struct Thread {
    #[key]
    #[auto]
    pub id: ThreadId,
    #[index]
    pub group_id: GroupId,
    #[index]
    pub author_id: UserId,
    pub title: String,
    pub locked: bool,
    pub lock_note: Option<String>,
    pub created_at: Timestamp,
    pub last_activity_at: Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum PostState {
    Visible,
    Retracted,
    Hidden,
}

#[derive(Debug, Clone, Model)]
#[table = "posts"]
pub struct Post {
    #[key]
    #[auto]
    pub id: PostId,
    #[index]
    pub thread_id: ThreadId,
    #[index]
    pub group_id: GroupId,
    #[index]
    pub author_id: UserId,
    pub parent_id: Option<PostId>,
    pub body: String,
    pub state: PostState,
    pub created_at: Timestamp,
    pub edited_at: Option<Timestamp>,
}

impl Post {
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.state == PostState::Visible
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum ReactionKind {
    Thanks,
    Agree,
    Helpful,
}

impl ReactionKind {
    pub const ALL: [Self; 3] = [Self::Thanks, Self::Agree, Self::Helpful];

    #[must_use]
    pub fn value(self) -> &'static str {
        match self {
            Self::Thanks => "thanks",
            Self::Agree => "agree",
            Self::Helpful => "helpful",
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Thanks => "Thanks",
            Self::Agree => "Agree",
            Self::Helpful => "Helpful",
        }
    }
}

#[derive(Debug, Clone, Model)]
#[table = "reactions"]
pub struct Reaction {
    #[key]
    #[auto]
    pub id: ReactionId,
    #[unique]
    pub key: String,
    #[index]
    pub post_id: PostId,
    pub user_id: UserId,
    pub kind: ReactionKind,
    pub created_at: Timestamp,
}

#[must_use]
pub fn reaction_key(post: PostId, user: UserId, kind: ReactionKind) -> String {
    format!("{post}:{user}:{}", kind.value())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum ReportStatus {
    Open,
    Actioned,
    Dismissed,
}

#[derive(Debug, Clone, Model)]
#[table = "reports"]
pub struct Report {
    #[key]
    #[auto]
    pub id: ReportId,
    #[unique]
    pub key: String,
    #[index]
    pub group_id: GroupId,
    pub thread_id: ThreadId,
    pub post_id: PostId,
    pub reporter_id: UserId,
    pub reason: String,
    pub status: ReportStatus,
    pub created_at: Timestamp,
    pub resolved_by: Option<UserId>,
    pub resolution: Option<String>,
    pub resolved_at: Option<Timestamp>,
}

#[must_use]
pub fn pair_key(left: impl fmt::Display, right: impl fmt::Display) -> String {
    format!("{left}:{right}")
}

#[derive(Debug, Clone, Model)]
#[table = "mutes"]
pub struct Mute {
    #[key]
    #[auto]
    pub id: MuteId,
    #[unique]
    pub key: String,
    #[index]
    pub user_id: UserId,
    pub thread_id: ThreadId,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "read_marks"]
pub struct ReadMark {
    #[key]
    #[auto]
    pub id: ReadMarkId,
    #[unique]
    pub key: String,
    #[index]
    pub user_id: UserId,
    pub thread_id: ThreadId,
    pub read_at: Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum NoticeKind {
    Mention,
    Reply,
}

#[derive(Debug, Clone, Model)]
#[table = "notifications"]
pub struct Notification {
    #[key]
    #[auto]
    pub id: NotificationId,
    /// `recipient:post` — one notification per recipient and event.
    #[unique]
    pub key: String,
    #[index]
    pub recipient_id: UserId,
    pub group_id: GroupId,
    pub thread_id: ThreadId,
    pub post_id: PostId,
    pub actor_id: UserId,
    pub kind: NoticeKind,
    pub created_at: Timestamp,
    pub read_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Model)]
#[table = "mod_actions"]
pub struct ModAction {
    #[key]
    #[auto]
    pub id: ModActionId,
    #[index]
    pub group_id: GroupId,
    pub actor_id: UserId,
    pub action: String,
    pub target: String,
    pub reason: String,
    pub created_at: Timestamp,
}
