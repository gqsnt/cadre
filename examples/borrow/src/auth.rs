//! Identity loading and authorization rules.
//!
//! Borrow is single-site: the tenant ID is the inert [`Site`] and membership lookup returns
//! `None`. Authority comes from the live user row: staff work only at their assigned desk,
//! members act only on their own reservations.

use cadre::{Action, CredentialGrant, Decision, IdentityLoader, Read, Resource, Result, Write};
use toasty::Executor;

use crate::models::{Location, Reservation, Role, Site, User, UserId};

pub type BorrowAuth = cadre::ManagedAuth<BorrowIdentity>;

#[derive(Clone, Default)]
pub struct BorrowIdentity;

impl IdentityLoader for BorrowIdentity {
    type User = User;
    type TenantId = Site;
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
        _tenant_id: &Site,
        _user: &User,
    ) -> Result<Option<()>> {
        Ok(None)
    }
}

impl Resource for Location {
    type TenantId = Site;

    fn tenant_id(&self) -> Option<&Site> {
        None
    }
}

impl Resource for Reservation {
    type TenantId = Site;

    fn tenant_id(&self) -> Option<&Site> {
        None
    }
}

fn desk_decision(user: &User, location: &Location) -> Decision {
    match (user.role, user.desk_id) {
        (Role::Staff, Some(desk)) if desk == location.id => Decision::Allow,
        // Staff from another desk must not learn about this desk's borrowers.
        (Role::Staff, _) => Decision::Hide,
        (Role::Member, _) => Decision::Deny,
    }
}

/// Read a desk's pickups, loans and inventory.
#[derive(Debug, Clone, Copy)]
pub struct ViewDesk;

impl Action for ViewDesk {
    type Backend = BorrowAuth;
    type Resource = Location;
    type Kind = Read;

    fn decide(
        self,
        user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        location: &Location,
    ) -> Decision {
        desk_decision(user, location)
    }
}

/// Check out, return, resolve conflicts and manage inventory at one desk.
/// The proof is minted inside the write transaction from the live user row.
#[derive(Debug, Clone, Copy)]
pub struct OperateDesk;

impl Action for OperateDesk {
    type Backend = BorrowAuth;
    type Resource = Location;
    type Kind = Write;

    fn decide(
        self,
        user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        location: &Location,
    ) -> Decision {
        desk_decision(user, location)
    }
}

/// A member cancels their own reservation before it is collected.
#[derive(Debug, Clone, Copy)]
pub struct CancelReservation;

impl Action for CancelReservation {
    type Backend = BorrowAuth;
    type Resource = Reservation;
    type Kind = Write;

    fn decide(
        self,
        user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        reservation: &Reservation,
    ) -> Decision {
        if reservation.member_id != user.id {
            Decision::Hide
        } else if reservation.status.is_open() {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}
