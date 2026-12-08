//! Pure synchronous domain authorization (`Action`, `TenantAction`, `Decision`)
//! and unforgeable authorization proofs:
//!
//! - [`Proof`] / [`TenantProof`]: minted **only** inside an open database transaction
//!   by [`Auth::authorize_in_tx`](crate::Auth::authorize_in_tx) /
//!   [`Auth::authorize_tenant_in_tx`](crate::Auth::authorize_tenant_in_tx), proving
//!   live credential, live membership, and live resource checks already ran inside `tx`.
//! - [`ReadProof`] / [`TenantReadProof`]: minted for non-mutating (`WRITES == false`)
//!   read handlers by [`Auth::authorize_read`](crate::Auth::authorize_read) /
//!   [`Auth::authorize_tenant_read`](crate::Auth::authorize_tenant_read). Distinct
//!   types from [`Proof`] / [`TenantProof`] so a write service accepting `Proof`
//!   cannot accept a non-transactional read check at compile time.

use std::marker::PhantomData;

use topcoat::{
    Error, Result,
    context::Cx,
    router::error::{forbidden, not_found},
};

use crate::backend::{AuthBackend, Resource};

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
/// `WRITES` defaults to `true`:
/// - Minting a write proof during a safe HTTP method (`GET`, `HEAD`, `OPTIONS`) fails closed (`500`).
/// - Calling [`Auth::authorize_read`](crate::Auth::authorize_read) with a `WRITES = true` action
///   fails closed (`500`), directing callers to [`Auth::authorize_in_tx`](crate::Auth::authorize_in_tx).
/// - Read-only actions explicitly set `const WRITES: bool = false;`.
pub trait Action<B: AuthBackend, R: Resource<TenantId = B::TenantId>>:
    Copy + Send + Sync + 'static
{
    /// Whether this action mutates state. Defaults to `true` (fail-safe against mutations on GET).
    const WRITES: bool = true;

    /// Pure decision over already-loaded actor, membership, credential grant, and record.
    fn decide(
        self,
        user: &B::User,
        membership: Option<&B::Membership>,
        grant: CredentialGrant<'_, B::BearerGrant>,
        resource: &R,
    ) -> Decision;
}

/// Tenant-level authorization rule for record creation or collection reads where no
/// individual record exists yet.
///
/// `WRITES` defaults to `true` (matching [`Action::WRITES`]):
/// - Minting a write proof during a safe HTTP method (`GET`, `HEAD`, `OPTIONS`) fails closed (`500`).
/// - Read-only collection actions explicitly set `const WRITES: bool = false;`.
pub trait TenantAction<B: AuthBackend>: Copy + Send + Sync + 'static {
    /// Whether this tenant action mutates state. Defaults to `true` (fail-safe against mutations on GET).
    const WRITES: bool = true;

    /// Pure decision over already-loaded actor, tenant membership, and credential grant.
    fn decide(
        self,
        user: &B::User,
        membership: &B::Membership,
        grant: CredentialGrant<'_, B::BearerGrant>,
    ) -> Decision;
}

/// Unforgeable, authoritative in-transaction record proof minted **exclusively** by
/// [`Auth::authorize_in_tx`](crate::Auth::authorize_in_tx).
///
/// Holding a `Proof<'_, B, R, A>` guarantees at compile time that:
/// 1. The credential (session or bearer) was re-verified live inside the write transaction.
/// 2. Route-bound tenant membership was reloaded live inside the write transaction.
/// 3. The One-Target Rule matched `resource.tenant_id()` against the route tenant.
/// 4. `A::decide` returned [`Decision::Allow`] against the **live** user, membership, grant, and `resource`.
///
/// Mutation services accept `proof: Proof<'_, B, R, A>` — there is no separate `.recheck()` step to forget.
pub struct Proof<'r, B: AuthBackend, R: Resource<TenantId = B::TenantId>, A: Action<B, R>> {
    cx: &'r Cx,
    user: B::User,
    membership: Option<B::Membership>,
    resource: &'r R,
    _action: PhantomData<A>,
}

impl<'r, B: AuthBackend, R: Resource<TenantId = B::TenantId>, A: Action<B, R>> Proof<'r, B, R, A> {
    pub(crate) fn new(
        cx: &'r Cx,
        user: B::User,
        membership: Option<B::Membership>,
        resource: &'r R,
    ) -> Self {
        Self {
            cx,
            user,
            membership,
            resource,
            _action: PhantomData,
        }
    }

    /// The request [`Cx`] from which this proof was minted.
    #[must_use]
    pub fn cx(&self) -> &'r Cx {
        self.cx
    }

    /// The live authorized record reference evaluated inside `tx`.
    #[must_use]
    pub fn resource(&self) -> &'r R {
        self.resource
    }

    /// The live authenticated user reloaded inside `tx`.
    #[must_use]
    pub fn user(&self) -> &B::User {
        &self.user
    }

    /// The live route-bound tenant membership reloaded inside `tx` (`None` on non-tenant routes).
    #[must_use]
    pub fn membership(&self) -> Option<&B::Membership> {
        self.membership.as_ref()
    }

    /// The resource's tenant ID (guaranteed to match the route's tenant on tenant-bound routes).
    #[must_use]
    pub fn tenant_id(&self) -> Option<&'r B::TenantId> {
        self.resource.tenant_id()
    }
}

/// Unforgeable, authoritative in-transaction tenant proof minted **exclusively** by
/// [`Auth::authorize_tenant_in_tx`](crate::Auth::authorize_tenant_in_tx).
///
/// Use for tenant-scoped mutations (e.g. `CreateOrder`) where no individual record exists yet.
pub struct TenantProof<'r, B: AuthBackend, A: TenantAction<B>> {
    cx: &'r Cx,
    user: B::User,
    membership: B::Membership,
    tenant_id: &'r B::TenantId,
    _action: PhantomData<A>,
}

impl<'r, B: AuthBackend, A: TenantAction<B>> TenantProof<'r, B, A> {
    pub(crate) fn new(
        cx: &'r Cx,
        user: B::User,
        membership: B::Membership,
        tenant_id: &'r B::TenantId,
    ) -> Self {
        Self {
            cx,
            user,
            membership,
            tenant_id,
            _action: PhantomData,
        }
    }

    /// The request [`Cx`] from which this proof was minted.
    #[must_use]
    pub fn cx(&self) -> &'r Cx {
        self.cx
    }

    /// The verified tenant ID.
    #[must_use]
    pub fn tenant_id(&self) -> &'r B::TenantId {
        self.tenant_id
    }

    /// The live authenticated user reloaded inside `tx`.
    #[must_use]
    pub fn user(&self) -> &B::User {
        &self.user
    }

    /// The live tenant membership reloaded inside `tx`.
    #[must_use]
    pub fn membership(&self) -> &B::Membership {
        &self.membership
    }
}

/// Unforgeable read-only record proof minted exclusively by
/// [`Auth::authorize_read`](crate::Auth::authorize_read) for actions with `WRITES == false`.
///
/// Deliberately a distinct type from [`Proof`] so mutation services accepting `Proof`
/// reject non-transactional read checks at compile time.
pub struct ReadProof<'r, B: AuthBackend, R: Resource<TenantId = B::TenantId>, A: Action<B, R>> {
    cx: &'r Cx,
    user: &'r B::User,
    membership: Option<&'r B::Membership>,
    resource: &'r R,
    _action: PhantomData<A>,
}

impl<'r, B: AuthBackend, R: Resource<TenantId = B::TenantId>, A: Action<B, R>>
    ReadProof<'r, B, R, A>
{
    pub(crate) fn new(
        cx: &'r Cx,
        user: &'r B::User,
        membership: Option<&'r B::Membership>,
        resource: &'r R,
    ) -> Self {
        Self {
            cx,
            user,
            membership,
            resource,
            _action: PhantomData,
        }
    }

    /// The request [`Cx`] from which this read proof was minted.
    #[must_use]
    pub fn cx(&self) -> &'r Cx {
        self.cx
    }

    /// The authorized record reference.
    #[must_use]
    pub fn resource(&self) -> &'r R {
        self.resource
    }

    /// The authenticated user from request admission.
    #[must_use]
    pub fn user(&self) -> &'r B::User {
        self.user
    }

    /// The route-bound tenant membership from request admission (`None` on non-tenant routes).
    #[must_use]
    pub fn membership(&self) -> Option<&'r B::Membership> {
        self.membership
    }

    /// The resource's tenant ID.
    #[must_use]
    pub fn tenant_id(&self) -> Option<&'r B::TenantId> {
        self.resource.tenant_id()
    }
}

/// Unforgeable read-only tenant proof minted exclusively by
/// [`Auth::authorize_tenant_read`](crate::Auth::authorize_tenant_read) for actions with `WRITES == false`.
pub struct TenantReadProof<'r, B: AuthBackend, A: TenantAction<B>> {
    cx: &'r Cx,
    user: &'r B::User,
    membership: &'r B::Membership,
    tenant_id: &'r B::TenantId,
    _action: PhantomData<A>,
}

impl<'r, B: AuthBackend, A: TenantAction<B>> TenantReadProof<'r, B, A> {
    pub(crate) fn new(
        cx: &'r Cx,
        user: &'r B::User,
        membership: &'r B::Membership,
        tenant_id: &'r B::TenantId,
    ) -> Self {
        Self {
            cx,
            user,
            membership,
            tenant_id,
            _action: PhantomData,
        }
    }

    /// The request [`Cx`] from which this read proof was minted.
    #[must_use]
    pub fn cx(&self) -> &'r Cx {
        self.cx
    }

    /// The verified tenant ID.
    #[must_use]
    pub fn tenant_id(&self) -> &'r B::TenantId {
        self.tenant_id
    }

    /// The authenticated user from request admission.
    #[must_use]
    pub fn user(&self) -> &'r B::User {
        self.user
    }

    /// The tenant membership from request admission.
    #[must_use]
    pub fn membership(&self) -> &'r B::Membership {
        self.membership
    }
}

pub(crate) fn decision_to_result(decision: Decision) -> Result<()> {
    match decision {
        Decision::Allow => Ok(()),
        Decision::Deny => Err(forbidden().into()),
        Decision::Hide => Err(not_found().into()),
    }
}

pub(crate) fn check_write_on_safe_method(writes: bool, is_safe: bool) -> Result<()> {
    if writes && is_safe {
        return Err(Error::msg(
            "refused to mint a write authorization proof during a safe (GET/HEAD/OPTIONS) request",
        ));
    }
    Ok(())
}

pub(crate) fn check_read_only_action(writes: bool) -> Result<()> {
    if writes {
        return Err(Error::msg(
            "mutating action (`WRITES = true`) cannot use `authorize_read`; use `authorize_in_tx(cx, &mut tx, action, &live_resource)` inside a write transaction",
        ));
    }
    Ok(())
}
