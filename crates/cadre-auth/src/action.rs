//! Pure synchronous domain authorization (`Action`, `TenantAction`, `ActionKind`, `Write`, `Read`,
//! `Decision`) and unforgeable authorization proofs:
//!
//! - [`Proof`] / [`TenantProof`]: minted **only** inside an open database transaction for
//!   mutating actions (`type Kind = Write;`) by [`Auth::authorize_in_tx`](crate::Auth::authorize_in_tx)
//!   / [`Auth::authorize_tenant_in_tx`](crate::Auth::authorize_tenant_in_tx), proving live credential,
//!   live membership, live resource checks, and active `Tx` identity.
//! - [`ReadProof`] / [`TenantReadProof`]: minted **only** for read-only actions (`type Kind = Read;`)
//!   by [`Auth::authorize_read`](crate::Auth::authorize_read) /
//!   [`Auth::authorize_tenant_read`](crate::Auth::authorize_tenant_read). Distinct types from
//!   [`Proof`] / [`TenantProof`] so write services and `cadre_data::sql` reject read checks at
//!   compile time (during `cargo check` and in `rust-analyzer`).

use std::marker::PhantomData;

use topcoat::{
    Error, Result,
    context::Cx,
    router::error::{forbidden, not_found},
};

use crate::backend::{AuthBackend, Resource};

mod sealed {
    pub trait Sealed {}
}

/// Sealed type-level marker distinguishing mutating ([`Write`]) vs. read-only ([`Read`]) actions.
///
/// Enforced at type-check time (`cargo check` & `rust-analyzer`):
/// - `Auth::authorize_in_tx` / `Auth::authorize_tenant_in_tx` accept ONLY `Kind = Write`.
/// - `Auth::authorize_read` / `Auth::authorize_tenant_read` accept ONLY `Kind = Read`.
pub trait ActionKind: sealed::Sealed + Copy + Send + Sync + 'static {
    /// `true` for [`Write`], `false` for [`Read`].
    const WRITES: bool;
}

/// Type-level marker for mutating actions (`type Kind = Write;`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Write;

impl sealed::Sealed for Write {}
impl ActionKind for Write {
    const WRITES: bool = true;
}

/// Type-level marker for read-only actions (`type Kind = Read;`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Read;

impl sealed::Sealed for Read {}
impl ActionKind for Read {
    const WRITES: bool = false;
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
pub trait Action<B: AuthBackend, R: Resource<TenantId = B::TenantId>>:
    Copy + Send + Sync + 'static
{
    /// Whether this action mutates state ([`Write`]) or is read-only ([`Read`]).
    type Kind: ActionKind;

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
/// Every implementation declares `type Kind = Write;` or `type Kind = Read;`.
pub trait TenantAction<B: AuthBackend>: Copy + Send + Sync + 'static {
    /// Whether this tenant action mutates state ([`Write`]) or is read-only ([`Read`]).
    type Kind: ActionKind;

    /// Pure decision over already-loaded actor, tenant membership, and credential grant.
    fn decide(
        self,
        user: &B::User,
        membership: &B::Membership,
        grant: CredentialGrant<'_, B::BearerGrant>,
    ) -> Decision;
}

/// Unforgeable, authoritative in-transaction record proof minted **exclusively** by
/// [`Auth::authorize_in_tx`](crate::Auth::authorize_in_tx) for mutating actions (`Kind = Write`).
///
/// Holding a `Proof<'_, B, R, A>` guarantees at compile time that:
/// 1. `A` is a [`Write`] action (read actions cannot even name or construct `Proof`).
/// 2. The credential (session or bearer) was re-verified live inside the write transaction.
/// 3. Route-bound tenant membership was reloaded live inside the write transaction.
/// 4. The One-Target Rule matched `resource.tenant_id()` against the route tenant.
/// 5. `A::decide` returned [`Decision::Allow`] against the **live** user, membership, grant, and `resource`.
/// 6. When `cadre-data` is mounted, `tx_id` binds this proof to the exact active `Tx` so `cadre_data::sql`
///    rejects stale proofs after commit/rollback or across transactions.
///
/// Mutation services accept `proof: Proof<'_, B, R, A>` — there is no separate `.recheck()` step to forget.
pub struct Proof<
    'r,
    B: AuthBackend,
    R: Resource<TenantId = B::TenantId>,
    A: Action<B, R, Kind = Write>,
> {
    cx: &'r Cx,
    user: B::User,
    membership: Option<B::Membership>,
    resource: &'r R,
    authorized_tenant: Option<B::TenantId>,
    tx_id: Option<u64>,
    _action: PhantomData<A>,
}

impl<'r, B: AuthBackend, R: Resource<TenantId = B::TenantId>, A: Action<B, R, Kind = Write>>
    Proof<'r, B, R, A>
{
    pub(crate) fn new(
        cx: &'r Cx,
        user: B::User,
        membership: Option<B::Membership>,
        resource: &'r R,
        authorized_tenant: Option<B::TenantId>,
        tx_id: Option<u64>,
    ) -> Self {
        Self {
            cx,
            user,
            membership,
            resource,
            authorized_tenant,
            tx_id,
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

    /// The route-verified tenant ID (`Some` ONLY on tenant-bound routes where membership was
    /// verified live and matched `resource.tenant_id()`; `None` on non-tenant routes).
    #[must_use]
    pub fn tenant_id(&self) -> Option<&B::TenantId> {
        self.authorized_tenant.as_ref()
    }

    /// Request-scoped ID of the guarded transaction in which this proof was minted (if `TxTracker`
    /// was active on `cx`), used by `cadre-data` to reject proofs reused after commit or on another `Tx`.
    #[must_use]
    pub const fn tx_id(&self) -> Option<u64> {
        self.tx_id
    }
}

/// Unforgeable, authoritative in-transaction tenant proof minted **exclusively** by
/// [`Auth::authorize_tenant_in_tx`](crate::Auth::authorize_tenant_in_tx) for mutating tenant actions
/// (`Kind = Write`).
///
/// Use for tenant-scoped mutations (e.g. `CreateOrder`) where no individual record exists yet.
pub struct TenantProof<'r, B: AuthBackend, A: TenantAction<B, Kind = Write>> {
    cx: &'r Cx,
    user: B::User,
    membership: B::Membership,
    tenant_id: &'r B::TenantId,
    tx_id: Option<u64>,
    _action: PhantomData<A>,
}

impl<'r, B: AuthBackend, A: TenantAction<B, Kind = Write>> TenantProof<'r, B, A> {
    pub(crate) fn new(
        cx: &'r Cx,
        user: B::User,
        membership: B::Membership,
        tenant_id: &'r B::TenantId,
        tx_id: Option<u64>,
    ) -> Self {
        Self {
            cx,
            user,
            membership,
            tenant_id,
            tx_id,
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

    /// Request-scoped ID of the guarded transaction in which this proof was minted (if `TxTracker`
    /// was active on `cx`).
    #[must_use]
    pub const fn tx_id(&self) -> Option<u64> {
        self.tx_id
    }
}

/// Unforgeable read-only record proof minted exclusively by
/// [`Auth::authorize_read`](crate::Auth::authorize_read) for read-only actions (`Kind = Read`).
///
/// Deliberately a distinct type from [`Proof`] so mutation services accepting `Proof`
/// reject non-transactional read checks at compile time.
pub struct ReadProof<
    'r,
    B: AuthBackend,
    R: Resource<TenantId = B::TenantId>,
    A: Action<B, R, Kind = Read>,
> {
    cx: &'r Cx,
    user: &'r B::User,
    membership: Option<&'r B::Membership>,
    resource: &'r R,
    authorized_tenant: Option<&'r B::TenantId>,
    _action: PhantomData<A>,
}

impl<'r, B: AuthBackend, R: Resource<TenantId = B::TenantId>, A: Action<B, R, Kind = Read>>
    ReadProof<'r, B, R, A>
{
    pub(crate) fn new(
        cx: &'r Cx,
        user: &'r B::User,
        membership: Option<&'r B::Membership>,
        resource: &'r R,
        authorized_tenant: Option<&'r B::TenantId>,
    ) -> Self {
        Self {
            cx,
            user,
            membership,
            resource,
            authorized_tenant,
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

    /// The route-verified tenant ID (`Some` ONLY on tenant-bound routes).
    #[must_use]
    pub fn tenant_id(&self) -> Option<&'r B::TenantId> {
        self.authorized_tenant
    }
}

/// Unforgeable read-only tenant proof minted exclusively by
/// [`Auth::authorize_tenant_read`](crate::Auth::authorize_tenant_read) for read-only actions (`Kind = Read`).
pub struct TenantReadProof<'r, B: AuthBackend, A: TenantAction<B, Kind = Read>> {
    cx: &'r Cx,
    user: &'r B::User,
    membership: &'r B::Membership,
    tenant_id: &'r B::TenantId,
    _action: PhantomData<A>,
}

impl<'r, B: AuthBackend, A: TenantAction<B, Kind = Read>> TenantReadProof<'r, B, A> {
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

pub(crate) fn check_write_on_safe_method(is_safe: bool) -> Result<()> {
    if is_safe {
        return Err(Error::msg(
            "refused to mint a write authorization proof during a safe (GET/HEAD/OPTIONS) request",
        ));
    }
    Ok(())
}
