//! Borrow's Toasty models. Equipment models, physical units, desks, reservations, loans,
//! condition records and maintenance are separate tables so history is never rewritten.

use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::{Embed, Model};

cadre::id_types!(
    UserId,
    LocationId,
    ItemModelId,
    UnitId,
    ReservationId,
    LoanId,
    ConditionRecordId,
    MaintenanceId,
    ReservationEventId,
    NotificationId,
    OverdueMarkId
);

/// The single site this library runs. Borrow has no organizations; the tenant ID is inert.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Site;

impl fmt::Display for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("site")
    }
}

impl std::str::FromStr for Site {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value == "site" {
            Ok(Self)
        } else {
            Err("Borrow is a single-site library")
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum Role {
    Member,
    Staff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum Category {
    Camera,
    Music,
    Camping,
}

impl Category {
    pub const ALL: [Self; 3] = [Self::Camera, Self::Music, Self::Camping];

    #[must_use]
    pub fn slug(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Music => "music",
            Self::Camping => "camping",
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Camera => "Cameras & imaging",
            Self::Music => "Music",
            Self::Camping => "Camping",
        }
    }

    #[must_use]
    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.slug() == slug)
    }
}

/// Physical condition of a unit. Only `Good` units can be assigned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum Condition {
    Good,
    Damaged,
    Retired,
}

impl Condition {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Good => "Good",
            Self::Damaged => "Damaged, in repair",
            Self::Retired => "Retired",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum ReservationStatus {
    /// Holds a unit for [start, end) and waits for pickup.
    Booked,
    /// Lost its unit (damage, late return, maintenance) and no replacement was free.
    Attention,
    /// Collected: a loan row exists.
    Collected,
    Returned,
    Cancelled,
    Expired,
}

impl ReservationStatus {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Booked => "Booked",
            Self::Attention => "Needs attention",
            Self::Collected => "On loan",
            Self::Returned => "Returned",
            Self::Cancelled => "Cancelled",
            Self::Expired => "Expired uncollected",
        }
    }

    #[must_use]
    pub fn is_open(self) -> bool {
        matches!(self, Self::Booked | Self::Attention)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum MaintenanceKind {
    Planned,
    Repair,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum MaintenanceStatus {
    Open,
    Closed,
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
    /// Desk a staff member is assigned to. Members have none.
    pub desk_id: Option<LocationId>,
    /// Shown on the member card and checked at pickup.
    #[unique]
    pub member_ref: String,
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
            .field("role", &self.role)
            .field("desk_id", &self.desk_id)
            .field("password_hash", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Model)]
#[table = "locations"]
pub struct Location {
    #[key]
    #[auto]
    pub id: LocationId,
    #[unique]
    pub slug: String,
    pub name: String,
    pub address: String,
    pub hours: String,
}

#[derive(Debug, Clone, Model)]
#[table = "item_models"]
pub struct ItemModel {
    #[key]
    #[auto]
    pub id: ItemModelId,
    #[unique]
    pub slug: String,
    pub name: String,
    pub category: Category,
    pub summary: String,
    /// One `label: value` spec per line.
    pub specs: String,
    /// One included item per line.
    pub kit: String,
    /// Key of the line drawing in `art.rs`.
    pub drawing: String,
}

#[derive(Debug, Clone, Model)]
#[table = "units"]
pub struct Unit {
    #[key]
    #[auto]
    pub id: UnitId,
    #[index]
    pub model_id: ItemModelId,
    #[index]
    pub location_id: LocationId,
    #[unique]
    pub serial: String,
    pub condition: Condition,
    /// Bumped by every assignment and condition change (conditional writes).
    pub version: i64,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "reservations"]
pub struct Reservation {
    #[key]
    #[auto]
    pub id: ReservationId,
    #[index]
    pub member_id: UserId,
    #[index]
    pub model_id: ItemModelId,
    #[index]
    pub location_id: LocationId,
    #[index]
    pub unit_id: Option<UnitId>,
    /// Local Europe/Paris calendar date, `YYYY-MM-DD`, inclusive.
    pub start_date: String,
    /// Local Europe/Paris calendar date, `YYYY-MM-DD`, exclusive.
    pub end_date: String,
    /// 18:00 local on the start date, stored in UTC.
    pub pickup_deadline: Timestamp,
    /// 10:00 local on the end date, stored in UTC.
    pub due_at: Timestamp,
    #[unique]
    pub pickup_ref: String,
    pub status: ReservationStatus,
    pub note: String,
    pub version: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "loans"]
pub struct Loan {
    #[key]
    #[auto]
    pub id: LoanId,
    #[unique]
    pub reservation_id: ReservationId,
    #[index]
    pub unit_id: UnitId,
    #[index]
    pub member_id: UserId,
    #[index]
    pub location_id: LocationId,
    pub due_at: Timestamp,
    pub checked_out_at: Timestamp,
    pub checked_out_by: UserId,
    pub returned_at: Option<Timestamp>,
    pub returned_by: Option<UserId>,
    pub return_condition: Option<Condition>,
}

/// Append-only condition history for a unit.
#[derive(Debug, Clone, Model)]
#[table = "condition_records"]
pub struct ConditionRecord {
    #[key]
    #[auto]
    pub id: ConditionRecordId,
    #[index]
    pub unit_id: UnitId,
    pub loan_id: Option<LoanId>,
    pub event: String,
    pub condition: Condition,
    pub note: String,
    pub staff_id: UserId,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "maintenance"]
pub struct Maintenance {
    #[key]
    #[auto]
    pub id: MaintenanceId,
    #[index]
    pub unit_id: UnitId,
    #[index]
    pub location_id: LocationId,
    pub kind: MaintenanceKind,
    pub status: MaintenanceStatus,
    pub start_date: String,
    /// Exclusive end date. Repairs stay open-ended until staff closes them.
    pub end_date: Option<String>,
    pub reason: String,
    pub opened_by: UserId,
    pub closed_by: Option<UserId>,
    pub closed_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

/// Append-only reservation history: booking, reassignment, attention, pickup, return.
#[derive(Debug, Clone, Model)]
#[table = "reservation_events"]
pub struct ReservationEvent {
    #[key]
    #[auto]
    pub id: ReservationEventId,
    #[index]
    pub reservation_id: ReservationId,
    pub actor_id: Option<UserId>,
    pub kind: String,
    pub detail: String,
    pub created_at: Timestamp,
}

/// Local delivery mailbox. A unique key makes duplicate job delivery harmless.
#[derive(Debug, Clone, Model)]
#[table = "notifications"]
pub struct Notification {
    #[key]
    #[auto]
    pub id: NotificationId,
    #[index]
    pub user_id: UserId,
    pub reservation_id: Option<ReservationId>,
    #[unique]
    pub dedupe_key: String,
    pub subject: String,
    pub body: String,
    pub created_at: Timestamp,
}

/// One row per overdue loan per local date, so the sweep enqueues one reminder per day.
#[derive(Debug, Clone, Model)]
#[table = "overdue_marks"]
pub struct OverdueMark {
    #[key]
    #[auto]
    pub id: OverdueMarkId,
    #[unique]
    pub mark: String,
    pub reservation_id: ReservationId,
    pub created_at: Timestamp,
}
