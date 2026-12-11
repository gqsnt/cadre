use std::{future::Future, hash::Hash};

use cadre_auth::{
    ActorId, AuthBackend, AuthRecheck, AuthSessionTx, BearerHash, BearerRecord,
    DelegatedAuthBackend, DelegatedGrant, NewSession, RotateOutcome, SessionRecord,
};
use jiff::Timestamp;
use toasty::{Db, Executor};
use topcoat::{Result, session::TokenHash};

use crate::{PrimaryDb, Tx, begin_write_raw};

/// Reloads delegated grants through the same transaction used for the protected write.
pub trait DelegatedAuthRecheck: Sized + for<'a> AuthRecheck<Tx<'a>> {
    fn delegated_actor_on(
        &self,
        exec: &mut dyn Executor,
        actor: &ActorId,
    ) -> impl Future<Output = Result<Option<DelegatedGrant<Self>>>> + Send;
}

impl<E: ExecAuthBackend> DelegatedAuthRecheck for DbAuth<E> {
    async fn delegated_actor_on(
        &self,
        exec: &mut dyn Executor,
        actor: &ActorId,
    ) -> Result<Option<DelegatedGrant<Self>>> {
        Ok(self
            .inner
            .load_delegated_actor(exec, actor)
            .await?
            .map(|(user, grant)| DelegatedGrant { user, grant }))
    }
}

/// A live delegated actor and its optional bearer grant.
pub type ExecDelegatedActor<U, G> = (U, Option<G>);

type BackendBearer<B> = BearerRecord<
    <B as ExecAuthBackend>::User,
    <B as ExecAuthBackend>::BearerGrant,
    <B as ExecAuthBackend>::TenantId,
>;

/// Database operations for custom authentication storage.
///
/// [`DbAuth`] supplies the executor for each operation. Use that executor for every
/// read and write so the same implementation works during admission and inside a
/// caller's transaction.
pub trait ExecAuthBackend: Send + Sync + 'static {
    type User: Clone + Send + Sync + 'static;
    type TenantId: Clone + Eq + Hash + Send + Sync + 'static;
    type Membership: Send + Sync + 'static;
    type BearerGrant: Send + Sync + 'static;
    type SessionMeta: Send + Sync + 'static;

    /// Returns a stable user key for rate limiting, if available.
    ///
    /// ```compile_fail,E0061
    /// use cadre_data::ExecAuthBackend;
    /// fn old_key<E: ExecAuthBackend>(backend: &E, db: &mut dyn toasty::Executor, user: &E::User) {
    ///     backend.rate_limit_user_key(db, user);
    /// }
    /// ```
    fn rate_limit_user_key(&self, _user: &Self::User) -> Option<String> {
        None
    }

    fn load_session(
        &self,
        exec: &mut dyn Executor,
        token_hash: &TokenHash,
    ) -> impl Future<Output = Result<Option<SessionRecord<Self::User>>>> + Send;

    fn load_bearer(
        &self,
        exec: &mut dyn Executor,
        token_hash: &BearerHash,
    ) -> impl Future<Output = Result<Option<BackendBearer<Self>>>> + Send;

    fn load_membership(
        &self,
        exec: &mut dyn Executor,
        tenant_id: &Self::TenantId,
        user: &Self::User,
    ) -> impl Future<Output = Result<Option<Self::Membership>>> + Send;

    fn create_session(
        &self,
        exec: &mut dyn Executor,
        session: NewSession<'_, Self::User, Self::SessionMeta>,
    ) -> impl Future<Output = Result<()>> + Send;

    /// Conditionally revokes the live old session and inserts its replacement.
    ///
    /// The executor is already inside a transaction or savepoint. Only return
    /// [`RotateOutcome::Rotated`] once both writes succeed.
    fn rotate_session(
        &self,
        exec: &mut dyn Executor,
        old_hash: &TokenHash,
        replacement: NewSession<'_, Self::User, Self::SessionMeta>,
        now: Timestamp,
    ) -> impl Future<Output = Result<RotateOutcome>> + Send;

    /// Revokes a live session and returns whether a row was revoked.
    fn revoke_session(
        &self,
        exec: &mut dyn Executor,
        token_hash: &TokenHash,
        now: Timestamp,
    ) -> impl Future<Output = Result<bool>> + Send;

    /// Loads a live actor and its optional bearer grant for delegated authorization.
    fn load_delegated_actor(
        &self,
        exec: &mut dyn Executor,
        actor_id: &ActorId,
    ) -> impl Future<Output = Result<Option<ExecDelegatedActor<Self::User, Self::BearerGrant>>>> + Send;
}

/// Adapts executor-based storage to Cadre's request, transaction, and job auth traits.
///
/// Session writes and authorization rechecks require a primary transaction.
///
/// ```compile_fail,E0277
/// use cadre_auth::{AuthRecheck, AuthSessionTx};
/// use cadre_data::{Database, DbAuth, ExecAuthBackend, Tx};
/// fn secondary<E: ExecAuthBackend, SecondaryDb: Database>() {
///     fn require<T: AuthRecheck<U> + AuthSessionTx<U>, U>() {}
///     require::<DbAuth<E>, Tx<'_, SecondaryDb>>();
/// }
/// ```
#[derive(Clone)]
pub struct DbAuth<E> {
    db: Db,
    inner: E,
}

impl<E: ExecAuthBackend> DbAuth<E> {
    /// Uses `db` for operations outside a caller-supplied transaction.
    #[must_use]
    pub fn new(db: Db, inner: E) -> Self {
        Self { db, inner }
    }
}

impl<E: ExecAuthBackend> AuthBackend for DbAuth<E> {
    type User = E::User;
    type TenantId = E::TenantId;
    type Membership = E::Membership;
    type BearerGrant = E::BearerGrant;
    type SessionMeta = E::SessionMeta;

    fn rate_limit_user_key(&self, user: &E::User) -> Option<String> {
        self.inner.rate_limit_user_key(user)
    }

    async fn load_session(&self, token_hash: &TokenHash) -> Result<Option<SessionRecord<E::User>>> {
        self.inner
            .load_session(&mut self.db.clone(), token_hash)
            .await
    }

    async fn load_bearer(
        &self,
        token_hash: &BearerHash,
    ) -> Result<Option<BearerRecord<E::User, E::BearerGrant, E::TenantId>>> {
        self.inner
            .load_bearer(&mut self.db.clone(), token_hash)
            .await
    }

    async fn load_membership(
        &self,
        tenant_id: &E::TenantId,
        user: &E::User,
    ) -> Result<Option<E::Membership>> {
        self.inner
            .load_membership(&mut self.db.clone(), tenant_id, user)
            .await
    }

    async fn create_session(&self, session: NewSession<'_, E::User, E::SessionMeta>) -> Result<()> {
        self.inner
            .create_session(&mut self.db.clone(), session)
            .await
    }

    async fn rotate_session(
        &self,
        old_hash: &TokenHash,
        replacement: NewSession<'_, E::User, E::SessionMeta>,
        now: Timestamp,
    ) -> Result<RotateOutcome> {
        let mut db = self.db.clone();
        let mut tx = begin_write_raw(&mut db).await?;
        let result = self
            .inner
            .rotate_session(&mut tx, old_hash, replacement, now)
            .await;
        match &result {
            Ok(RotateOutcome::Rotated) => tx.commit().await?,
            Ok(RotateOutcome::StaleOrRevoked) => tx.rollback().await?,
            Err(_) => {
                let _ = tx.rollback().await;
            }
        }
        result
    }

    async fn revoke_session(&self, token_hash: &TokenHash, now: Timestamp) -> Result<bool> {
        self.inner
            .revoke_session(&mut self.db.clone(), token_hash, now)
            .await
    }
}

impl<E: ExecAuthBackend> AuthSessionTx<Tx<'_, PrimaryDb>> for DbAuth<E> {
    async fn create_session_in_tx(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        session: NewSession<'_, E::User, E::SessionMeta>,
    ) -> Result<()> {
        self.inner.create_session(tx, session).await
    }

    async fn rotate_session_in_tx(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        old_hash: &TokenHash,
        replacement: NewSession<'_, E::User, E::SessionMeta>,
        now: Timestamp,
    ) -> Result<RotateOutcome> {
        let mut savepoint = tx.savepoint().await?;
        let result = self
            .inner
            .rotate_session(&mut savepoint, old_hash, replacement, now)
            .await;
        match &result {
            Ok(RotateOutcome::Rotated) => savepoint.commit().await?,
            Ok(RotateOutcome::StaleOrRevoked) => savepoint.rollback().await?,
            Err(_) => {
                let _ = savepoint.rollback().await;
            }
        }
        result
    }

    async fn revoke_session_in_tx(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        token_hash: &TokenHash,
        now: Timestamp,
    ) -> Result<bool> {
        self.inner.revoke_session(tx, token_hash, now).await
    }
}

impl<E: ExecAuthBackend> AuthRecheck<Tx<'_, PrimaryDb>> for DbAuth<E> {
    async fn recheck_session_in_tx(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        token_hash: &TokenHash,
    ) -> Result<Option<SessionRecord<E::User>>> {
        self.inner.load_session(tx, token_hash).await
    }

    async fn recheck_bearer_in_tx(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        token_hash: &BearerHash,
    ) -> Result<Option<BearerRecord<E::User, E::BearerGrant, E::TenantId>>> {
        self.inner.load_bearer(tx, token_hash).await
    }

    async fn load_membership_in_tx(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        tenant_id: &E::TenantId,
        user: &E::User,
    ) -> Result<Option<E::Membership>> {
        self.inner.load_membership(tx, tenant_id, user).await
    }
}

impl<E: ExecAuthBackend> DelegatedAuthBackend<Self> for DbAuth<E> {
    async fn load_delegated_actor(
        &self,
        actor_id: &ActorId,
    ) -> Result<Option<DelegatedGrant<Self>>> {
        crate::DelegatedAuthRecheck::delegated_actor_on(self, &mut self.db.clone(), actor_id).await
    }

    async fn load_delegated_membership(
        &self,
        tenant_id: &E::TenantId,
        user: &E::User,
    ) -> Result<Option<E::Membership>> {
        self.load_membership(tenant_id, user).await
    }
}
