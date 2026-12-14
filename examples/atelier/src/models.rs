//! Atelier's Toasty models: accounts, instructor profiles, workshops, dated
//! sessions, bookings and the local mailbox.

use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::{Embed, Model};

cadre::id_types!(
    StudioId,
    UserId,
    InstructorId,
    WorkshopId,
    SessionId,
    BookingId,
    MessageId
);

/// The account role. Instructors are additionally linked to an [`Instructor`] profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum Role {
    Member,
    Instructor,
    Manager,
}

impl Role {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Member => "Member",
            Self::Instructor => "Instructor",
            Self::Manager => "Studio manager",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum Discipline {
    Ceramics,
    Photography,
    Woodworking,
    Cooking,
}

impl Discipline {
    pub const ALL: [Self; 4] = [
        Self::Ceramics,
        Self::Photography,
        Self::Woodworking,
        Self::Cooking,
    ];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Ceramics => "Ceramics",
            Self::Photography => "Photography",
            Self::Woodworking => "Woodworking",
            Self::Cooking => "Cooking",
        }
    }

    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Ceramics => "ceramics",
            Self::Photography => "photography",
            Self::Woodworking => "woodworking",
            Self::Cooking => "cooking",
        }
    }

    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|d| d.key() == key)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum Level {
    Beginner,
    Intermediate,
    Advanced,
}

impl Level {
    pub const ALL: [Self; 3] = [Self::Beginner, Self::Intermediate, Self::Advanced];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Beginner => "Beginner",
            Self::Intermediate => "Intermediate",
            Self::Advanced => "Advanced",
        }
    }

    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Beginner => "beginner",
            Self::Intermediate => "intermediate",
            Self::Advanced => "advanced",
        }
    }

    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.key() == key)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum SessionStatus {
    Scheduled,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum BookingStatus {
    /// Holds a seat.
    Confirmed,
    /// Queued for automatic promotion.
    Waiting,
    /// The member cancelled a confirmed seat.
    Cancelled,
    /// The member left the waiting list.
    Left,
    /// The studio cancelled the class.
    ClassCancelled,
}

impl BookingStatus {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Confirmed => "Confirmed",
            Self::Waiting => "On the waiting list",
            Self::Cancelled => "You cancelled",
            Self::Left => "You left the waiting list",
            Self::ClassCancelled => "Class cancelled by the studio",
        }
    }

    #[must_use]
    pub fn is_active(self) -> bool {
        matches!(self, Self::Confirmed | Self::Waiting)
    }
}

#[derive(Clone, Model)]
#[table = "users"]
pub struct User {
    #[key]
    #[auto]
    pub id: UserId,
    #[unique]
    pub email: String,
    pub name: String,
    pub password_hash: String,
    pub role: Role,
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
            .field("name", &self.name)
            .field("role", &self.role)
            .field("password_hash", &"[REDACTED]")
            .finish()
    }
}

/// A public instructor profile, optionally linked to the account that teaches.
#[derive(Debug, Clone, Model)]
#[table = "instructors"]
pub struct Instructor {
    #[key]
    #[auto]
    pub id: InstructorId,
    #[unique]
    pub slug: String,
    pub name: String,
    pub craft: String,
    pub bio: String,
    #[unique]
    pub user_id: Option<UserId>,
}

/// A repeatable class format. Dated occurrences are [`ClassSession`]s.
#[derive(Debug, Clone, Model)]
#[table = "workshops"]
pub struct Workshop {
    #[key]
    #[auto]
    pub id: WorkshopId,
    #[unique]
    pub slug: String,
    pub title: String,
    pub discipline: Discipline,
    pub level: Level,
    pub summary: String,
    pub materials: String,
    pub access: String,
    pub location: String,
    pub duration_minutes: i64,
}

/// One dated class. `version` guards every seat decision.
#[derive(Debug, Clone, Model)]
#[table = "class_sessions"]
pub struct ClassSession {
    #[key]
    #[auto]
    pub id: SessionId,
    #[index]
    pub workshop_id: WorkshopId,
    #[index]
    pub instructor_id: InstructorId,
    #[index]
    pub starts_at: Timestamp,
    pub ends_at: Timestamp,
    pub capacity: i64,
    pub status: SessionStatus,
    pub cancel_reason: Option<String>,
    pub version: i64,
}

/// A member's place (or queue entry) in one session.
///
/// `active_slot` is `s{session}:u{user}` while confirmed or waiting and NULL
/// otherwise, so the unique index allows one active booking per member/session.
#[derive(Debug, Clone, Model)]
#[table = "bookings"]
pub struct Booking {
    #[key]
    #[auto]
    pub id: BookingId,
    #[index]
    pub session_id: SessionId,
    #[index]
    pub user_id: UserId,
    pub status: BookingStatus,
    #[unique]
    pub active_slot: Option<String>,
    pub auto_promote: bool,
    pub joined_at: Timestamp,
    pub confirmed_at: Option<Timestamp>,
    pub closed_at: Option<Timestamp>,
    pub attended: Option<bool>,
    pub reminder_queued_at: Option<Timestamp>,
}

#[must_use]
pub fn active_slot(session_id: SessionId, user_id: UserId) -> String {
    format!("s{session_id}:u{user_id}")
}

/// A message delivered to the local mailbox. `delivery_key` makes delivery idempotent.
#[derive(Debug, Clone, Model)]
#[table = "mailbox_messages"]
pub struct MailboxMessage {
    #[key]
    #[auto]
    pub id: MessageId,
    #[index]
    pub user_id: UserId,
    #[unique]
    pub delivery_key: String,
    pub recipient: String,
    pub subject: String,
    pub body: String,
    pub sent_at: Timestamp,
}
