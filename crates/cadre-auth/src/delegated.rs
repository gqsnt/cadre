use std::{fmt, future::Future, marker::PhantomData};

use serde::{Deserialize, Serialize};
use topcoat::{Error, Result};

use crate::{Action, AuthBackend, CredentialGrant, Decision, Resource};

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
    /// `None` evaluates with `CredentialGrant::Session` (user-level authority);
    /// `Some(g)` evaluates with `CredentialGrant::Bearer(&g)`.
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

/// Opts an action into delegated execution for this specific backend and resource.
/// Each policy that workers may invoke needs its own explicit implementation.
pub trait DelegatedAction<B: AuthBackend, R: Resource<TenantId = B::TenantId>>:
    Action<B, R>
{
}

/// Proof that delegated authorization reloaded the actor and any tenant membership, and
/// that the action allowed access to the resource.
///
/// ```compile_fail,E0451
/// use cadre_auth::{Action, AuthBackend, DelegatedProof, Resource};
///
/// fn substitute_resource<'r, B, R, A>(
///     proof: DelegatedProof<'r, B, R, A>,
///     resource: &'r R,
/// ) -> DelegatedProof<'r, B, R, A>
/// where
///     B: AuthBackend,
///     R: Resource<TenantId = B::TenantId>,
///     A: Action<B, R>,
/// {
///     DelegatedProof { resource, ..proof }
/// }
/// ```
pub struct DelegatedProof<'r, B: AuthBackend, R: Resource<TenantId = B::TenantId>, A: Action<B, R>>
{
    actor_id: ActorId,
    user: B::User,
    membership: Option<B::Membership>,
    resource: &'r R,
    tenant_id: Option<B::TenantId>,
    _action: PhantomData<A>,
}

impl<'r, B: AuthBackend, R: Resource<TenantId = B::TenantId>, A: Action<B, R>>
    DelegatedProof<'r, B, R, A>
{
    /// Returns the [`ActorId`] used to reload the actor.
    #[must_use]
    pub fn actor_id(&self) -> &ActorId {
        &self.actor_id
    }

    /// Returns the freshly reloaded user record.
    #[must_use]
    pub fn user(&self) -> &B::User {
        &self.user
    }

    /// Returns the freshly reloaded membership for the record's own tenant, if tenant-scoped.
    #[must_use]
    pub fn membership(&self) -> Option<&B::Membership> {
        self.membership.as_ref()
    }

    /// Returns the authorized resource.
    #[must_use]
    pub fn resource(&self) -> &'r R {
        self.resource
    }

    /// Returns the record's own tenant ID verified during authorization.
    #[must_use]
    pub fn tenant_id(&self) -> Option<&B::TenantId> {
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
///     A: Action<B, R>,
/// {
///     authorize_delegated(db, id, action, record).await.unwrap();
/// }
/// ```
pub async fn authorize_delegated<'r, B, D, R, A>(
    backend: &D,
    actor_id: &ActorId,
    action: A,
    resource: &'r R,
) -> Result<DelegatedProof<'r, B, R, A>, DelegatedAuthError>
where
    B: AuthBackend,
    D: DelegatedAuthBackend<B>,
    R: Resource<TenantId = B::TenantId>,
    A: DelegatedAction<B, R>,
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
    let grant = match loaded.grant.as_ref() {
        Some(grant) => CredentialGrant::Bearer(grant),
        None => CredentialGrant::Session,
    };

    match action.decide(&loaded.user, membership.as_ref(), grant, resource) {
        Decision::Allow => Ok(DelegatedProof {
            actor_id: actor_id.clone(),
            user: loaded.user,
            membership,
            resource,
            tenant_id,
            _action: PhantomData,
        }),
        Decision::Deny => Err(DelegatedAuthError::Denied),
        Decision::Hide => Err(DelegatedAuthError::Hidden),
    }
}
