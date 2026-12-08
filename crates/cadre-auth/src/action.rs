//! Pure synchronous domain authorization (`Action`, `TenantAction`, `Decision`)
//! and unforgeable request/transaction proofs (`Proof`, `TenantProof`).

use std::sync::Arc;

use topcoat::{
    Error, Result,
    context::Cx,
    router::error::{forbidden, not_found, unauthorized},
};

use crate::{
    backend::{AuthBackend, AuthRecheck, Resource},
    layer::{AuthFrame, AuthInner, ResolvedCredential},
};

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
/// `WRITES` defaults to `true`: minting a write proof during a safe HTTP method
/// (`GET`, `HEAD`, `OPTIONS`) fails closed with `500 Internal Server Error`.
/// Read-only actions explicitly set `const WRITES: bool = false;`.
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
/// `WRITES` defaults to `true` (matching [`Action::WRITES`]): minting a tenant proof
/// during a safe HTTP method (`GET`, `HEAD`, `OPTIONS`) fails closed with `500`.
/// Read-only collection actions explicitly set `const WRITES: bool = false;`.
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

/// Unforgeable record-level authorization proof minted exclusively by [`Auth::authorize`](crate::Auth::authorize).
///
/// Mutation services accept `proof: Proof<'_, B, R, A>` instead of raw records/IDs
/// and call [`proof.recheck(&mut tx).await?`](Self::recheck) inside their open
/// write transaction to close the TOCTOU revocation/demotion window.
pub struct Proof<'r, B: AuthBackend, R: Resource<TenantId = B::TenantId>, A: Action<B, R>> {
    cx: &'r Cx,
    inner: Arc<AuthInner<B>>,
    frame: &'r AuthFrame<B>,
    user: &'r B::User,
    route_tenant: Option<&'r B::TenantId>,
    resource: &'r R,
    action: A,
}

impl<'r, B: AuthBackend, R: Resource<TenantId = B::TenantId>, A: Action<B, R>> Proof<'r, B, R, A> {
    pub(crate) fn new(
        cx: &'r Cx,
        inner: Arc<AuthInner<B>>,
        frame: &'r AuthFrame<B>,
        user: &'r B::User,
        route_tenant: Option<&'r B::TenantId>,
        resource: &'r R,
        action: A,
    ) -> Self {
        Self {
            cx,
            inner,
            frame,
            user,
            route_tenant,
            resource,
            action,
        }
    }

    /// The request [`Cx`] from which this proof was minted.
    #[must_use]
    pub fn cx(&self) -> &'r Cx {
        self.cx
    }

    /// The authorized record reference.
    #[must_use]
    pub fn resource(&self) -> &'r R {
        self.resource
    }

    /// The authenticated user who held this proof when it was minted.
    #[must_use]
    pub fn user(&self) -> &'r B::User {
        self.user
    }

    /// The resource's tenant ID (guaranteed to match the route's tenant on tenant-bound routes).
    #[must_use]
    pub fn tenant_id(&self) -> Option<&'r B::TenantId> {
        self.resource.tenant_id()
    }

    /// Authoritatively re-verifies the live credential (expiry + revocation), reloads
    /// route-bound tenant membership inside `tx`, and re-runs `A::decide` against the live state.
    ///
    /// Uses the exact same membership input rule as [`Auth::authorize`](crate::Auth::authorize):
    /// on tenant-bound routes, membership is reloaded for the route tenant (`404` if missing);
    /// on non-tenant routes (`Access::Authenticated`), `membership` is `None`.
    /// Also observes same-request session transitions (`Auth::rotate` rechecks the new session;
    /// `Auth::logout` fails closed with `401`).
    ///
    /// Because `B: AuthRecheck<Tx>` is only implemented for your transaction type
    /// (e.g. `toasty::Transaction<'_>`), calling `recheck` outside an open
    /// transaction is a compile-time error.
    pub async fn recheck<Tx: ?Sized>(&self, tx: &mut Tx) -> Result<()>
    where
        B: AuthRecheck<Tx>,
    {
        let resolved = self.frame.current_resolved().ok_or_else(unauthorized)?;
        let now = self.inner.clock.now_utc();
        let (live_user, live_grant) = match &resolved.credential {
            ResolvedCredential::Session { token_hash, .. } => {
                let rec = self
                    .inner
                    .backend
                    .recheck_session_in_tx(tx, token_hash)
                    .await?
                    .ok_or_else(unauthorized)?;
                if rec.revoked_at.is_some() || now >= rec.expires_at {
                    return Err(unauthorized().into());
                }
                (rec.user, LiveGrant::Session)
            }
            ResolvedCredential::Bearer { token_hash, .. } => {
                let rec = self
                    .inner
                    .backend
                    .recheck_bearer_in_tx(tx, token_hash)
                    .await?
                    .ok_or_else(unauthorized)?;
                if rec.revoked_at.is_some() || rec.expires_at.is_some_and(|exp| now >= exp) {
                    return Err(unauthorized().into());
                }
                (rec.user, LiveGrant::Bearer(rec.grant))
            }
        };

        let live_membership = match self.route_tenant {
            Some(tid) => {
                let m = self
                    .inner
                    .backend
                    .load_membership_in_tx(tx, tid, &live_user)
                    .await?
                    .ok_or_else(not_found)?;
                Some(m)
            }
            None => None,
        };

        let grant_ref = match &live_grant {
            LiveGrant::Session => CredentialGrant::Session,
            LiveGrant::Bearer(g) => CredentialGrant::Bearer(g),
        };
        decision_to_result(self.action.decide(
            &live_user,
            live_membership.as_ref(),
            grant_ref,
            self.resource,
        ))
    }
}

/// Unforgeable tenant-level authorization proof minted exclusively by
/// [`Auth::authorize_tenant`](crate::Auth::authorize_tenant).
pub struct TenantProof<'r, B: AuthBackend, A: TenantAction<B>> {
    cx: &'r Cx,
    inner: Arc<AuthInner<B>>,
    frame: &'r AuthFrame<B>,
    user: &'r B::User,
    tenant_id: &'r B::TenantId,
    action: A,
}

impl<'r, B: AuthBackend, A: TenantAction<B>> TenantProof<'r, B, A> {
    pub(crate) fn new(
        cx: &'r Cx,
        inner: Arc<AuthInner<B>>,
        frame: &'r AuthFrame<B>,
        user: &'r B::User,
        tenant_id: &'r B::TenantId,
        action: A,
    ) -> Self {
        Self {
            cx,
            inner,
            frame,
            user,
            tenant_id,
            action,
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

    /// The authenticated user who held this proof when it was minted.
    #[must_use]
    pub fn user(&self) -> &'r B::User {
        self.user
    }

    /// Authoritatively re-verifies the live credential and tenant membership inside `tx`.
    pub async fn recheck<Tx: ?Sized>(&self, tx: &mut Tx) -> Result<()>
    where
        B: AuthRecheck<Tx>,
    {
        let resolved = self.frame.current_resolved().ok_or_else(unauthorized)?;
        let now = self.inner.clock.now_utc();
        let (live_user, live_grant) = match &resolved.credential {
            ResolvedCredential::Session { token_hash, .. } => {
                let rec = self
                    .inner
                    .backend
                    .recheck_session_in_tx(tx, token_hash)
                    .await?
                    .ok_or_else(unauthorized)?;
                if rec.revoked_at.is_some() || now >= rec.expires_at {
                    return Err(unauthorized().into());
                }
                (rec.user, LiveGrant::Session)
            }
            ResolvedCredential::Bearer { token_hash, .. } => {
                let rec = self
                    .inner
                    .backend
                    .recheck_bearer_in_tx(tx, token_hash)
                    .await?
                    .ok_or_else(unauthorized)?;
                if rec.revoked_at.is_some() || rec.expires_at.is_some_and(|exp| now >= exp) {
                    return Err(unauthorized().into());
                }
                (rec.user, LiveGrant::Bearer(rec.grant))
            }
        };

        let live_membership = self
            .inner
            .backend
            .load_membership_in_tx(tx, self.tenant_id, &live_user)
            .await?
            .ok_or_else(not_found)?;

        let grant_ref = match &live_grant {
            LiveGrant::Session => CredentialGrant::Session,
            LiveGrant::Bearer(g) => CredentialGrant::Bearer(g),
        };
        decision_to_result(self.action.decide(&live_user, &live_membership, grant_ref))
    }
}

enum LiveGrant<G> {
    Session,
    Bearer(G),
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
