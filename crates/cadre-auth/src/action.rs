//! An action fixes its backend, target and read/write kind. A proof carries
//! the decision for that exact action. Reads borrow request-admission state,
//! while writes own the actor and membership reloaded in the transaction.

use std::borrow::Borrow;

use topcoat::{
    Error, Result,
    context::Cx,
    router::error::{forbidden, not_found},
};

use crate::backend::{AuthBackend, Resource};

// Keep the proof itself a concrete type for higher-ranked async handlers.
// Only storage varies by kind. Reads never allocate or clone a membership.
mod sealed {
    pub trait Sealed {
        type Stored<'r, T: Send + Sync + 'static>: std::borrow::Borrow<T> + Send + Sync;
        type Transaction: Send + Sync;
    }
}

/// Sealed type-level marker distinguishing mutating ([`Write`]) vs. read-only ([`Read`]) actions.
///
/// Enforced at type-check time (`cargo check` & `rust-analyzer`):
/// - `Auth::authorize_in_tx` / `Auth::authorize_tenant_in_tx` accept ONLY `Kind = Write`.
/// - `Auth::authorize_read` / `Auth::authorize_tenant_read` accept ONLY `Kind = Read`.
pub trait ActionKind: sealed::Sealed + Copy + Send + Sync + 'static {
    /// `true` for [`Write`], `false` for [`Read`].
    const WRITES: bool;
    #[doc(hidden)]
    type Argument<'a, T: 'a>;
}

/// Type-level marker for mutating actions (`type Kind = Write;`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Write;

impl sealed::Sealed for Write {
    type Stored<'r, T: Send + Sync + 'static> = T;
    type Transaction = Option<u64>;
}
impl ActionKind for Write {
    const WRITES: bool = true;
    type Argument<'a, T: 'a> = T;
}

/// Type-level marker for read-only actions (`type Kind = Read;`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Read;

impl sealed::Sealed for Read {
    type Stored<'r, T: Send + Sync + 'static> = &'r T;
    type Transaction = ();
}
impl ActionKind for Read {
    const WRITES: bool = false;
    type Argument<'a, T: 'a> = &'a T;
}

/// Synchronous authorization verdict returned by [`Action::decide`] and [`TenantAction::decide`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Permit the action and mint the proof.
    Allow,
    /// Authenticated caller lacks authority (`403 Forbidden`).
    Deny,
    /// Hide the target's existence (`404 Not Found`).
    Hide,
}

/// Active credential scope handed to [`Action::decide`] / [`TenantAction::decide`].
#[derive(Debug, Clone, Copy)]
pub enum CredentialGrant<'a, G> {
    /// Authenticated via session cookie (full user/membership authority).
    Session,
    /// Authenticated via Bearer token carrying token-specific grant/scopes `G`.
    Bearer(&'a G),
}

/// Record-level domain authorization rule (pure, synchronous, zero I/O, independently unit-testable).
///
/// Every implementation declares `type Kind = Write;` (mutating — requires `authorize_in_tx` inside
/// a write transaction and is blocked on safe `GET`/`HEAD`/`OPTIONS` methods) or `type Kind = Read;`
/// (read-only — uses `authorize_read` and cannot mint write `Proof`s or `cadre_data::sql`).
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot authorize a borrowed record",
    label = "for a keyed write, use auth.write(cx, tx, {Self}.on(key)).await"
)]
pub trait Action: Copy + Send + Sync + 'static {
    /// Backend whose identity and grants this rule evaluates.
    type Backend: AuthBackend;
    /// Record evaluated by the rule and borrowed by the proof.
    type Resource: Resource<TenantId = <Self::Backend as AuthBackend>::TenantId>;

    /// Whether this action mutates state ([`Write`]) or is read-only ([`Read`]).
    type Kind: ActionKind;

    /// Pure decision over already-loaded actor, membership, credential grant, and record.
    fn decide(
        self,
        user: &<Self::Backend as AuthBackend>::User,
        membership: Option<&<Self::Backend as AuthBackend>::Membership>,
        grant: CredentialGrant<'_, <Self::Backend as AuthBackend>::BearerGrant>,
        resource: &Self::Resource,
    ) -> Decision;
}

/// Tenant-level authorization rule for record creation or collection reads where no
/// individual record exists yet.
///
/// Every implementation declares `type Kind = Write;` or `type Kind = Read;`.
pub trait TenantAction: Copy + Send + Sync + 'static {
    /// Backend whose identity and grants this rule evaluates.
    type Backend: AuthBackend;

    /// Whether this tenant action mutates state ([`Write`]) or is read-only ([`Read`]).
    type Kind: ActionKind;

    /// Low-level backends may implement extra membership validation.
    fn matches_tenant(
        _user: &<Self::Backend as AuthBackend>::User,
        _member: &<Self::Backend as AuthBackend>::Membership,
        _tenant: &<Self::Backend as AuthBackend>::TenantId,
    ) -> bool {
        true
    }

    /// Pure decision over already-loaded actor, tenant membership, and credential grant.
    fn decide(
        self,
        user: &<Self::Backend as AuthBackend>::User,
        membership: &<Self::Backend as AuthBackend>::Membership,
        grant: CredentialGrant<'_, <Self::Backend as AuthBackend>::BearerGrant>,
    ) -> Decision;
}

type Stored<'r, K, T> = <K as sealed::Sealed>::Stored<'r, T>;
type Transaction<K> = <K as sealed::Sealed>::Transaction;
type User<B> = <B as AuthBackend>::User;
type Membership<B> = <B as AuthBackend>::Membership;
type TenantId<B> = <B as AuthBackend>::TenantId;

/// Permission for one specific record, borrowed for the request.
///
/// [`Read`] actions borrow admission state. [`Write`] actions require
/// a live credential and membership check inside a write transaction. Only
/// write proofs expose the transaction ID for proof-bound SQL.
pub struct Proof<'r, A: Action> {
    cx: &'r Cx,
    user: Stored<'r, A::Kind, User<A::Backend>>,
    membership: Option<Stored<'r, A::Kind, Membership<A::Backend>>>,
    resource: &'r A::Resource,
    authorized_tenant: Option<&'r TenantId<A::Backend>>,
    tx_id: Transaction<A::Kind>,
}

impl<'r, A: Action> Proof<'r, A> {
    #[must_use]
    pub fn cx(&self) -> &'r Cx {
        self.cx
    }

    /// The exact record against which the action was evaluated.
    #[must_use]
    pub fn resource(&self) -> &'r A::Resource {
        self.resource
    }

    /// Actor at admission for reads, or reloaded in the transaction for writes.
    #[must_use]
    pub fn user(&self) -> &User<A::Backend> {
        self.user.borrow()
    }

    /// Membership verified on a tenant-bound route.
    #[must_use]
    pub fn membership(&self) -> Option<&Membership<A::Backend>> {
        self.membership.as_ref().map(Borrow::borrow)
    }

    /// Only tenant-bound routes supply a verified route tenant.
    #[must_use]
    pub fn tenant_id(&self) -> Option<&'r TenantId<A::Backend>> {
        self.authorized_tenant
    }
}

impl<'r, A: Action<Kind = Read>> Proof<'r, A> {
    pub(crate) fn read(
        cx: &'r Cx,
        user: &'r User<A::Backend>,
        membership: Option<&'r Membership<A::Backend>>,
        resource: &'r A::Resource,
        authorized_tenant: Option<&'r TenantId<A::Backend>>,
    ) -> Self {
        Self {
            cx,
            user,
            membership,
            resource,
            authorized_tenant,
            tx_id: (),
        }
    }
}

impl<'r, A: Action<Kind = Write>> Proof<'r, A> {
    /// Consume the write proof and take ownership of the reloaded actor.
    #[must_use]
    pub fn into_user(self) -> User<A::Backend> {
        self.user
    }

    pub(crate) fn write(
        cx: &'r Cx,
        user: User<A::Backend>,
        membership: Option<Membership<A::Backend>>,
        resource: &'r A::Resource,
        authorized_tenant: Option<&'r TenantId<A::Backend>>,
        tx_id: Option<u64>,
    ) -> Self {
        Self {
            cx,
            user,
            membership,
            resource,
            authorized_tenant,
            tx_id,
        }
    }

    /// Active guarded transaction at authorization, if tracking is installed.
    #[must_use]
    pub const fn tx_id(&self) -> Option<u64> {
        self.tx_id
    }
}

/// Permission for a tenant collection or a create operation. The tenant
/// and membership are guaranteed. No individual record has been authorized.
pub struct TenantProof<'r, A: TenantAction> {
    cx: &'r Cx,
    user: Stored<'r, A::Kind, User<A::Backend>>,
    membership: Stored<'r, A::Kind, Membership<A::Backend>>,
    tenant_id: &'r TenantId<A::Backend>,
    tx_id: Transaction<A::Kind>,
}

impl<'r, A: TenantAction> TenantProof<'r, A> {
    #[must_use]
    pub fn cx(&self) -> &'r Cx {
        self.cx
    }

    #[must_use]
    pub fn tenant_id(&self) -> &'r TenantId<A::Backend> {
        self.tenant_id
    }

    /// Actor at admission for reads, or reloaded in the transaction for writes.
    #[must_use]
    pub fn user(&self) -> &User<A::Backend> {
        self.user.borrow()
    }

    #[must_use]
    pub fn membership(&self) -> &Membership<A::Backend> {
        self.membership.borrow()
    }
}

impl<'r, A: TenantAction<Kind = Read>> TenantProof<'r, A> {
    pub(crate) fn read(
        cx: &'r Cx,
        user: &'r User<A::Backend>,
        membership: &'r Membership<A::Backend>,
        tenant_id: &'r TenantId<A::Backend>,
    ) -> Self {
        Self {
            cx,
            user,
            membership,
            tenant_id,
            tx_id: (),
        }
    }
}

impl<'r, A: TenantAction<Kind = Write>> TenantProof<'r, A> {
    pub fn into_user(self) -> User<A::Backend> {
        self.user
    }
    pub(crate) fn write(
        cx: &'r Cx,
        user: User<A::Backend>,
        membership: Membership<A::Backend>,
        tenant_id: &'r TenantId<A::Backend>,
        tx_id: Option<u64>,
    ) -> Self {
        Self {
            cx,
            user,
            membership,
            tenant_id,
            tx_id,
        }
    }

    /// Active guarded transaction at authorization, if tracking is installed.
    #[must_use]
    pub const fn tx_id(&self) -> Option<u64> {
        self.tx_id
    }
}

pub(crate) fn decision_to_result(decision: Decision) -> Result<()> {
    match decision {
        Decision::Allow => Ok(()),
        Decision::Deny => Err(forbidden().into()),
        Decision::Hide => Err(not_found().into()),
    }
}

pub(crate) fn check_write_on_safe_method(is_safe: bool) -> Result<()> {
    if is_safe {
        return Err(Error::msg(
            "refused to mint a write authorization proof during a safe (GET/HEAD/OPTIONS) request",
        ));
    }
    Ok(())
}
