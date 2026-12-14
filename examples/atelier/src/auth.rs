//! Identity loading and Atelier's authorization rules.
//!
//! Atelier is a single studio: there are no tenants. `StudioId` only exists
//! because `IdentityLoader` needs a parseable tenant type; membership lookup
//! always returns `None` and every resource is global (`tenant_id() == None`).
//! Roles live on the account and are re-read inside every write transaction
//! by `authorize_in`.

use cadre::{Action, CredentialGrant, Decision, IdentityLoader, Read, Resource, Result, Write};
use toasty::Executor;

use crate::models::{Booking, ClassSession, Role, StudioId, User, UserId};

pub type AtelierAuth = cadre::ManagedAuth<AtelierIdentity>;
type Grant<'a> = CredentialGrant<'a, ()>;

#[derive(Clone, Default)]
pub struct AtelierIdentity;

impl IdentityLoader for AtelierIdentity {
    type User = User;
    type TenantId = StudioId;
    type Membership = ();
    type BearerGrant = ();
    type SessionMeta = ();

    async fn load_user(&self, exec: &mut dyn Executor, id: UserId) -> Result<Option<User>> {
        Ok(User::filter(User::fields().id().eq(id))
            .first()
            .exec(exec)
            .await?)
    }

    async fn load_membership(
        &self,
        _exec: &mut dyn Executor,
        _tenant_id: &StudioId,
        _user: &User,
    ) -> Result<Option<()>> {
        Ok(None)
    }
}

/// A class session together with the account that teaches it.
#[derive(Debug, Clone)]
pub struct TaughtSession {
    pub session: ClassSession,
    pub teacher: Option<UserId>,
}

impl TaughtSession {
    fn taught_by(&self, user: &User) -> bool {
        user.role == Role::Instructor && self.teacher == Some(user.id)
    }
}

impl Resource for TaughtSession {
    type TenantId = StudioId;
    fn tenant_id(&self) -> Option<&StudioId> {
        None
    }
}

impl Resource for Booking {
    type TenantId = StudioId;
    fn tenant_id(&self) -> Option<&StudioId> {
        None
    }
}

impl Resource for ClassSession {
    type TenantId = StudioId;
    fn tenant_id(&self) -> Option<&StudioId> {
        None
    }
}

/// The studio's catalogue as a whole (instructors, workshops, schedule).
#[derive(Debug, Clone, Copy)]
pub struct Studio;

impl Resource for Studio {
    type TenantId = StudioId;
    fn tenant_id(&self) -> Option<&StudioId> {
        None
    }
}

fn roster_rule(user: &User, session: &TaughtSession) -> Decision {
    if user.role == Role::Manager || session.taught_by(user) {
        Decision::Allow
    } else {
        Decision::Deny
    }
}

/// Opening a class roster: the assigned instructor or a manager. Never members.
#[derive(Debug, Clone, Copy)]
pub struct ViewRoster;

impl Action for ViewRoster {
    type Backend = AtelierAuth;
    type Resource = TaughtSession;
    type Kind = Read;

    fn decide(self, user: &User, _: Option<&()>, _: Grant<'_>, s: &TaughtSession) -> Decision {
        roster_rule(user, s)
    }
}

/// Marking attendance for a class the caller teaches (or any class, for a manager).
#[derive(Debug, Clone, Copy)]
pub struct RecordAttendance;

impl Action for RecordAttendance {
    type Backend = AtelierAuth;
    type Resource = TaughtSession;
    type Kind = Write;

    fn decide(self, user: &User, _: Option<&()>, _: Grant<'_>, s: &TaughtSession) -> Decision {
        roster_rule(user, s)
    }
}

/// Cancelling a scheduled class and informing everyone booked or waiting.
#[derive(Debug, Clone, Copy)]
pub struct CancelClass;

impl Action for CancelClass {
    type Backend = AtelierAuth;
    type Resource = TaughtSession;
    type Kind = Write;

    fn decide(self, user: &User, _: Option<&()>, _: Grant<'_>, s: &TaughtSession) -> Decision {
        // Whether the class can still be cancelled is state, checked in the write
        // transaction so a repeated request gets an explanation rather than a 403.
        roster_rule(user, s)
    }
}

/// Reserving a seat or joining a queue. The instructor of the class cannot book it.
#[derive(Debug, Clone, Copy)]
pub struct BookSeat;

impl Action for BookSeat {
    type Backend = AtelierAuth;
    type Resource = TaughtSession;
    type Kind = Write;

    fn decide(self, user: &User, _: Option<&()>, _: Grant<'_>, s: &TaughtSession) -> Decision {
        if s.teacher == Some(user.id) {
            Decision::Deny
        } else {
            Decision::Allow
        }
    }
}

/// Cancelling one's own seat or leaving one's own queue entry.
/// Other members' bookings are hidden (404), not merely forbidden.
#[derive(Debug, Clone, Copy)]
pub struct ChangeOwnBooking;

impl Action for ChangeOwnBooking {
    type Backend = AtelierAuth;
    type Resource = Booking;
    type Kind = Write;

    fn decide(self, user: &User, _: Option<&()>, _: Grant<'_>, booking: &Booking) -> Decision {
        if booking.user_id == user.id {
            Decision::Allow
        } else {
            Decision::Hide
        }
    }
}

fn manager_rule(user: &User) -> Decision {
    if user.role == Role::Manager {
        Decision::Allow
    } else {
        Decision::Deny
    }
}

/// Reading the management console.
#[derive(Debug, Clone, Copy)]
pub struct ViewStudio;

impl Action for ViewStudio {
    type Backend = AtelierAuth;
    type Resource = Studio;
    type Kind = Read;

    fn decide(self, user: &User, _: Option<&()>, _: Grant<'_>, _: &Studio) -> Decision {
        manager_rule(user)
    }
}

/// Creating and editing instructors, workshops and scheduled dates.
#[derive(Debug, Clone, Copy)]
pub struct ManageStudio;

impl Action for ManageStudio {
    type Backend = AtelierAuth;
    type Resource = Studio;
    type Kind = Write;

    fn decide(self, user: &User, _: Option<&()>, _: Grant<'_>, _: &Studio) -> Decision {
        manager_rule(user)
    }
}

/// Opening the teaching dashboard.
#[derive(Debug, Clone, Copy)]
pub struct ViewTeaching;

impl Action for ViewTeaching {
    type Backend = AtelierAuth;
    type Resource = Studio;
    type Kind = Read;

    fn decide(self, user: &User, _: Option<&()>, _: Grant<'_>, _: &Studio) -> Decision {
        match user.role {
            Role::Instructor | Role::Manager => Decision::Allow,
            Role::Member => Decision::Deny,
        }
    }
}
