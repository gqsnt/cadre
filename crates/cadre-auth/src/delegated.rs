use std::{fmt, future::Future};

use serde::{Deserialize, Serialize};
use topcoat::{Error, Result};

use crate::{Action, AuthBackend, Decision, Resource};

/// Canonical identifier used to reload an actor for delegated authorization.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ActorId(String);

impl ActorId {
    /// Creates an [`ActorId`] from any canonical string representation (e.g., user ID).
    ///
    /// # Panics
    ///
    /// Panics if `raw` is empty or whitespace-only.
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Self {
        let s = raw.into();
        assert!(!s.trim().is_empty(), "ActorId must not be empty");
        Self(s)
    }

    /// Creates an [`ActorId`] from a `Display` value (such as a typed numeric or UUID user ID).
    #[must_use]
    pub fn from_display(value: impl fmt::Display) -> Self {
        Self::new(value.to_string())
    }

    /// Returns the raw canonical string representation.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ActorId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Fresh actor and optional bearer scope loaded for delegated authorization.
#[derive(Debug, Clone)]
pub struct DelegatedGrant<B: AuthBackend> {
    pub user: B::User,
    /// `None` represents delegated user authority, never a browser session.
    /// `Some(g)` further restricts the delegated authority to this grant.
    pub grant: Option<B::BearerGrant>,
}

/// Application persistence adapter for reloading delegated actors and tenant memberships.
pub trait DelegatedAuthBackend<B: AuthBackend>: Send + Sync + 'static {
    /// Reloads the live actor for `actor_id` (return `Ok(None)` if deleted, disabled, or revoked).
    fn load_delegated_actor(
        &self,
        actor_id: &ActorId,
    ) -> impl Future<Output = Result<Option<DelegatedGrant<B>>>> + Send;

    /// Reloads the live tenant membership for `(tenant_id, user)` against the record's own tenant.
    fn load_delegated_membership(
        &self,
        tenant_id: &B::TenantId,
        user: &B::User,
    ) -> impl Future<Output = Result<Option<B::Membership>>> + Send;
}

/// A record write explicitly declared with [`crate::rules::AllowJobs`].
/// The worker always rechecks this rule with the current delegated authority.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not enabled for delegated jobs",
    note = "use Write<Record, AllowJobs> only when workers may recheck this policy"
)]
pub trait DelegatedAction: Action + crate::rules::eligible::Sealed {
    fn decide_delegated(
        self,
        user: &<Self::Backend as AuthBackend>::User,
        member: Option<&<Self::Backend as AuthBackend>::Membership>,
        scope: Option<&<Self::Backend as AuthBackend>::BearerGrant>,
        target: &Self::Resource,
    ) -> Decision;
}

/// Proof that delegated authorization reloaded the actor and any tenant membership, and
/// that the action allowed access to the resource.
///
/// ```compile_fail,E0451
/// use cadre_auth::{AuthBackend, DelegatedAction, DelegatedProof, Resource};
///
/// fn substitute_resource<'r, B, R, A>(
///     proof: DelegatedProof<'r, A>,
///     resource: &'r R,
/// ) -> DelegatedProof<'r, A>
/// where
///     B: AuthBackend,
///     R: Resource<TenantId = B::TenantId>,
///     A: DelegatedAction<Backend = B, Resource = R>,
/// {
///     DelegatedProof { resource, ..proof }
/// }
/// ```
pub struct DelegatedProof<'r, A: DelegatedAction> {
    actor_id: ActorId,
    user: <A::Backend as AuthBackend>::User,
    membership: Option<<A::Backend as AuthBackend>::Membership>,
    resource: &'r A::Resource,
    tenant_id: Option<<A::Backend as AuthBackend>::TenantId>,
}

impl<'r, A: DelegatedAction> DelegatedProof<'r, A> {
    /// Returns the [`ActorId`] used to reload the actor.
    #[must_use]
    pub fn actor_id(&self) -> &ActorId {
        &self.actor_id
    }

    /// Returns the freshly reloaded user record.
    #[must_use]
    pub fn user(&self) -> &<A::Backend as AuthBackend>::User {
        &self.user
    }

    /// Returns the freshly reloaded membership for the record's own tenant, if tenant-scoped.
    #[must_use]
    pub fn membership(&self) -> Option<&<A::Backend as AuthBackend>::Membership> {
        self.membership.as_ref()
    }

    /// Returns the authorized resource.
    #[must_use]
    pub fn resource(&self) -> &'r A::Resource {
        self.resource
    }

    /// Returns the record's own tenant ID verified during authorization.
    #[must_use]
    pub fn tenant_id(&self) -> Option<&<A::Backend as AuthBackend>::TenantId> {
        self.tenant_id.as_ref()
    }
}

/// Failure to authorize a delegated action.
#[derive(Debug)]
pub enum DelegatedAuthError {
    /// The actor was missing, disabled, or revoked.
    ActorNotFound,
    /// The action denied access.
    Denied,
    /// The action hid the resource.
    Hidden,
    /// Reloading the actor or membership failed.
    Backend(Error),
}

/// Reloads an actor and the membership for the resource's tenant, then evaluates the action.
///
/// A proof is minted only when the action returns [`Decision::Allow`].
///
/// A request policy alone cannot mint a delegated proof.
///
/// ```compile_fail,E0277
/// use cadre_auth::{Action, ActorId, AuthBackend, DelegatedAuthBackend, Resource, authorize_delegated};
///
/// async fn request_only<B, D, R, A>(db: &D, id: &ActorId, action: A, record: &R)
/// where
///     B: AuthBackend,
///     D: DelegatedAuthBackend<B>,
///     R: Resource<TenantId = B::TenantId>,
///     A: Action<Backend = B, Resource = R>,
/// {
///     authorize_delegated(db, id, action, record).await.unwrap();
/// }
/// ```
pub async fn authorize_delegated<'r, B, D, A>(
    backend: &D,
    actor_id: &ActorId,
    action: A,
    resource: &'r A::Resource,
) -> Result<DelegatedProof<'r, A>, DelegatedAuthError>
where
    B: AuthBackend,
    D: DelegatedAuthBackend<B>,
    A: DelegatedAction<Backend = B>,
{
    let loaded = backend
        .load_delegated_actor(actor_id)
        .await
        .map_err(DelegatedAuthError::Backend)?
        .ok_or(DelegatedAuthError::ActorNotFound)?;

    let tenant_id = resource.tenant_id().cloned();
    let membership = match tenant_id.as_ref() {
        Some(tenant_id) => backend
            .load_delegated_membership(tenant_id, &loaded.user)
            .await
            .map_err(DelegatedAuthError::Backend)?,
        None => None,
    };
    match action.decide_delegated(
        &loaded.user,
        membership.as_ref(),
        loaded.grant.as_ref(),
        resource,
    ) {
        Decision::Allow => Ok(DelegatedProof {
            actor_id: actor_id.clone(),
            user: loaded.user,
            membership,
            resource,
            tenant_id,
        }),
        Decision::Deny => Err(DelegatedAuthError::Denied),
        Decision::Hide => Err(DelegatedAuthError::Hidden),
    }
}
