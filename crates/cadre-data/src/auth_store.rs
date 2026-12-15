//! Framework-owned session and bearer persistence over Toasty.

use std::{fmt::Display, future::Future, hash::Hash, str::FromStr};

use cadre_auth::{
    ActorId, AuthBackend, AuthRecheck, AuthSessionTx, BearerBinding, BearerHash, BearerLabel,
    BearerRecord, DelegatedAuthBackend, DelegatedGrant, NewSession, RotateOutcome, SessionRecord,
    constant_time_eq, generate_token, token_hash_hex,
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use toasty::{Embed, Executor, Model};
use topcoat::{Error, Result, session::TokenHash};

use crate::{PrimaryDb, Tx, begin_write_raw, exec_sql_with_placeholders, timestamp_bind_value};

pub(crate) const SESSIONS_TABLE_NAME: &str = "cadre_sessions";
pub(crate) const BEARER_TOKENS_TABLE_NAME: &str = "cadre_bearer_tokens";
const MAX_LINEAGE_HOPS: usize = 32;

/// Typed identifier for a persisted session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Embed)]
pub struct SessionEntryId(pub u64);

/// Typed identifier for a persisted bearer token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Embed)]
pub struct BearerEntryId(pub u64);

/// Framework session row keyed by the SHA-256 digest of the cookie token.
#[derive(Clone, Model)]
#[table = "cadre_sessions"]
pub struct CadreSession {
    #[key]
    #[auto]
    pub id: SessionEntryId,
    #[unique]
    pub token_hash: String,
    #[index]
    pub user_id: String,
    pub csrf_token: String,
    pub auth_hash: String,
    pub replaced_by: Option<String>,
    pub reauth_at: Option<Timestamp>,
    pub meta_json: String,
    #[index]
    pub expires_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

/// Framework bearer row keyed by the SHA-256 digest of the presented token.
#[derive(Clone, Model)]
#[table = "cadre_bearer_tokens"]
#[index(tenant_id, label)]
pub struct CadreBearerToken {
    #[key]
    #[auto]
    pub id: BearerEntryId,
    #[unique]
    pub token_hash: String,
    #[index]
    pub user_id: String,
    pub grant_json: String,
    pub label: Option<String>,
    pub tenant_id: Option<String>,
    pub expires_at: Option<Timestamp>,
    pub revoked_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

/// Optional identifiers for looking up and revoking a bearer token by tenant and label.
#[derive(Clone, Debug)]
pub struct BearerTokenMetadata<T = ()> {
    pub label: Option<BearerLabel>,
    pub tenant_id: Option<T>,
}

impl<T> Default for BearerTokenMetadata<T> {
    fn default() -> Self {
        Self {
            label: None,
            tenant_id: None,
        }
    }
}

/// A newly issued API key and its binding. Deliver the secret once.
pub struct IssuedBearer<T> {
    pub token: String,
    pub label: BearerLabel,
    pub tenant: Option<T>,
}

/// Application identity with a stable ID that round-trips through its text representation.
pub trait AuthUser: Clone + Send + Sync + 'static {
    type Id: Display + FromStr + Clone + Eq + Send + Sync + 'static;

    fn id(&self) -> Self::Id;

    /// Credential state whose change invalidates existing sessions (e.g. a password hash).
    fn session_auth_hash(&self) -> &[u8] {
        &[]
    }
}

/// Application-owned identity and membership lookups using the supplied executor.
pub trait IdentityLoader: Send + Sync + 'static + Default {
    type User: AuthUser;
    type TenantId: Display + FromStr + Clone + Eq + Hash + Send + Sync + 'static;
    type Membership: cadre_auth::rules::MemberOf<Self::User, Self::TenantId> + Send + Sync + 'static;
    type BearerGrant: Serialize + DeserializeOwned + Send + Sync + 'static;
    type SessionMeta: Serialize + DeserializeOwned + Default + Send + Sync + 'static;

    /// Whether this account can authenticate or receive credentials.
    fn is_active(&self, _user: &Self::User) -> bool {
        true
    }

    fn load_user(
        &self,
        exec: &mut dyn Executor,
        id: <Self::User as AuthUser>::Id,
    ) -> impl Future<Output = Result<Option<Self::User>>> + Send;

    fn load_membership(
        &self,
        exec: &mut dyn Executor,
        tenant_id: &Self::TenantId,
        user: &Self::User,
    ) -> impl Future<Output = Result<Option<Self::Membership>>> + Send;
}

/// Whether an explicit stale-cookie reset may clear the presented session cookie.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClearStaleDecision {
    /// This token or a rotation successor still has an active session.
    ActiveOrSuperseded,
    /// No active session was found within the bounded lineage lookup.
    Clearable,
}

/// Toasty-backed auth adapter with application-owned identity and membership loading.
///
/// Session writes and authorization rechecks require a primary transaction.
///
/// ```compile_fail,E0277
/// use cadre_auth::{AuthRecheck, AuthSessionTx};
/// use cadre_data::{Database, ManagedAuth, IdentityLoader, Tx};
/// fn secondary<L: IdentityLoader, SecondaryDb: Database>() {
///     fn require<T: AuthRecheck<U> + AuthSessionTx<U>, U>() {}
///     require::<ManagedAuth<L>, Tx<'_, SecondaryDb>>();
/// }
/// ```
#[derive(Clone)]
pub struct ManagedAuth<L: IdentityLoader> {
    db: toasty::Db,
    loader: L,
}

impl<L: IdentityLoader> ManagedAuth<L> {
    /// Uses a database registered with [the framework models](crate::framework_models).
    #[must_use]
    pub fn new(db: toasty::Db, loader: L) -> Self {
        Self { db, loader }
    }

    #[must_use]
    pub fn loader(&self) -> &L {
        &self.loader
    }

    #[must_use]
    pub fn db(&self) -> toasty::Db {
        self.db.clone()
    }

    /// Creates a bearer token on the supplied executor and returns its raw value for delivery.
    pub async fn create_bearer_token(
        &self,
        exec: &mut dyn Executor,
        user: &L::User,
        grant: &L::BearerGrant,
        expires_at: Option<Timestamp>,
        now: Timestamp,
    ) -> Result<String> {
        self.issue_bearer(exec, user, grant, expires_at, now).await
    }

    /// Issues an unlabeled bearer token and returns its raw value for delivery.
    pub async fn issue_bearer(
        &self,
        exec: &mut dyn Executor,
        user: &L::User,
        grant: &L::BearerGrant,
        expires_at: Option<Timestamp>,
        now: Timestamp,
    ) -> Result<String> {
        self.issue_bearer_with_metadata(
            exec,
            user,
            grant,
            expires_at,
            now,
            BearerTokenMetadata::default(),
        )
        .await
    }

    /// Issues a bearer token with optional label and tenant identifiers for revocation.
    pub async fn issue_bearer_with_metadata(
        &self,
        exec: &mut dyn Executor,
        user: &L::User,
        grant: &L::BearerGrant,
        expires_at: Option<Timestamp>,
        now: Timestamp,
        metadata: BearerTokenMetadata<L::TenantId>,
    ) -> Result<String> {
        let raw_token = generate_token()?.encode();
        CadreBearerToken::create()
            .token_hash(BearerHash::from_raw(&raw_token).to_hex())
            .user_id(user.id().to_string())
            .grant_json(serde_json::to_string(grant)?)
            .label(metadata.label.map(|label| label.as_str().to_owned()))
            .tenant_id(metadata.tenant_id.map(|id| id.to_string()))
            .expires_at(expires_at)
            .created_at(now)
            .exec(exec)
            .await?;
        Ok(raw_token)
    }

    /// Issues a labeled API key, checking the current account and tenant membership.
    pub async fn issue_api_key(
        &self,
        user: &L::User,
        grant: &L::BearerGrant,
        label: BearerLabel,
        tenant: Option<L::TenantId>,
        expires_at: Option<Timestamp>,
        now: Timestamp,
    ) -> Result<IssuedBearer<L::TenantId>> {
        let mut db = self.db();
        let mut tx = begin_write_raw(&mut db).await?;
        let issued = self
            .issue_checked_key(&mut tx, user, grant, (label, tenant), expires_at, now)
            .await?;
        tx.commit().await?;
        Ok(issued)
    }

    /// Issues an API key in the caller's primary write transaction.
    pub async fn issue_api_key_in_tx(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        user: &L::User,
        grant: &L::BearerGrant,
        label: BearerLabel,
        tenant: Option<L::TenantId>,
        expires_at: Option<Timestamp>,
    ) -> Result<IssuedBearer<L::TenantId>> {
        let now = tx.now_utc();
        self.issue_checked_key(tx, user, grant, (label, tenant), expires_at, now)
            .await
    }

    async fn checked_membership(
        &self,
        exec: &mut dyn Executor,
        tenant: &L::TenantId,
        user: &L::User,
    ) -> Result<Option<L::Membership>> {
        use cadre_auth::rules::MemberOf;
        let row = self.loader.load_membership(exec, tenant, user).await?;
        Ok(row.filter(|m| m.tenant_for(user) == Some(tenant)))
    }
    async fn issue_checked_key(
        &self,
        exec: &mut dyn Executor,
        user: &L::User,
        grant: &L::BearerGrant,
        (label, tenant): (BearerLabel, Option<L::TenantId>),
        expires_at: Option<Timestamp>,
        now: Timestamp,
    ) -> Result<IssuedBearer<L::TenantId>> {
        let current = self.active_account(exec, user).await?;
        if let Some(tenant) = &tenant
            && self
                .checked_membership(exec, tenant, &current)
                .await?
                .is_none()
        {
            return Err(Error::msg("API key requires tenant membership"));
        }
        let metadata = BearerTokenMetadata {
            label: Some(label.clone()),
            tenant_id: tenant.clone(),
        };
        let token = self
            .issue_bearer_with_metadata(exec, &current, grant, expires_at, now, metadata)
            .await?;
        Ok(IssuedBearer {
            token,
            label,
            tenant,
        })
    }

    async fn active_account(&self, exec: &mut dyn Executor, user: &L::User) -> Result<L::User> {
        if self.loader.is_active(user)
            && let Some(current) = self.loader.load_user(exec, user.id()).await?
            && self.loader.is_active(&current)
        {
            return Ok(current);
        }
        Err(Error::msg("credential requires an active account"))
    }

    /// Reads the typed metadata recorded at login or rotation for this session.
    pub async fn load_session_meta(&self, hash: &TokenHash) -> Result<Option<L::SessionMeta>> {
        load_session_meta_exec(&mut self.db(), hash).await
    }

    /// Reads session metadata in the caller's transaction.
    pub async fn load_session_meta_in_tx(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        hash: &TokenHash,
    ) -> Result<Option<L::SessionMeta>> {
        load_session_meta_exec(tx, hash).await
    }

    /// Revokes an unrevoked bearer token by hash.
    pub async fn revoke_bearer(
        &self,
        exec: &mut dyn Executor,
        token_hash: &BearerHash,
        now: Timestamp,
    ) -> Result<bool> {
        let now = timestamp_bind_value(exec.capability().native_timestamp, now);
        let changed = exec_sql_with_placeholders(
            exec,
            "UPDATE cadre_bearer_tokens SET revoked_at = {1} WHERE token_hash = {2} AND revoked_at IS NULL",
            [now, token_hash.to_hex().into()],
        )
        .await?;
        Ok(changed == 1)
    }

    /// Revokes all active tokens for this tenant, owner and label and returns the count.
    ///
    /// A missing tenant matches only unbound tokens. A missing user matches all owners.
    ///
    /// ```compile_fail,E0308
    /// use cadre_data::{IdentityLoader, ManagedAuth};
    /// async fn revoke<L: IdentityLoader<TenantId = u64>>(auth: &ManagedAuth<L>, db: &mut toasty::Db, now: jiff::Timestamp) {
    ///     auth.revoke_bearer_by_label(db, Some("tenant"), None, "deploy", now).await;
    /// }
    /// ```
    pub async fn revoke_bearer_by_label(
        &self,
        exec: &mut dyn Executor,
        tenant_id: Option<&L::TenantId>,
        user_id: Option<&<L::User as AuthUser>::Id>,
        label: &BearerLabel,
        now: Timestamp,
    ) -> Result<u64> {
        let now = timestamp_bind_value(exec.capability().native_timestamp, now);
        let mut sql = String::from(
            "UPDATE cadre_bearer_tokens SET revoked_at = {1}
            WHERE label = {2} AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > {1})",
        );
        let mut params = vec![now, label.as_str().into()];
        if let Some(id) = tenant_id {
            params.push(id.to_string().into());
            sql.push_str(" AND tenant_id = {3}");
        } else {
            sql.push_str(" AND tenant_id IS NULL");
        }
        if let Some(id) = user_id {
            params.push(id.to_string().into());
            sql.push_str(&format!(" AND user_id = {{{}}}", params.len()));
        }
        exec_sql_with_placeholders(exec, &sql, params).await
    }

    /// Checks the presented session and follows up to 32 rotation links.
    pub async fn check_clear_stale_lineage(
        &self,
        token_hash: &TokenHash,
        now: Timestamp,
    ) -> Result<ClearStaleDecision> {
        let mut db = self.db();
        let mut hash = token_hash_hex(token_hash);
        for hops in 0..=MAX_LINEAGE_HOPS {
            let Some(session) = find_session(&mut db, hash).await? else {
                break;
            };
            if session.revoked_at.is_none()
                && session.expires_at > now
                && self.load_session_user(&mut db, &session).await?.is_some()
            {
                return Ok(ClearStaleDecision::ActiveOrSuperseded);
            }
            let Some(successor) = session.replaced_by else {
                break;
            };
            if hops == MAX_LINEAGE_HOPS {
                return Ok(ClearStaleDecision::ActiveOrSuperseded);
            }
            hash = successor;
        }
        Ok(ClearStaleDecision::Clearable)
    }

    /// Returns the recorded reauthentication time for the given session token.
    pub async fn load_reauth_at(&self, token_hash: &TokenHash) -> Result<Option<Timestamp>> {
        Ok(find_session(&mut self.db(), token_hash_hex(token_hash))
            .await?
            .filter(|session| session.revoked_at.is_none())
            .and_then(|session| session.reauth_at))
    }

    /// Records a successful step-up for a live session.
    pub async fn mark_reauthenticated(
        &self,
        token_hash: &TokenHash,
        now: Timestamp,
    ) -> Result<bool> {
        mark_reauthenticated_exec(&mut self.db(), token_hash, now).await
    }

    /// Records a successful step-up inside the caller's primary write transaction.
    pub async fn mark_reauthenticated_in_tx(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        token_hash: &TokenHash,
        now: Timestamp,
    ) -> Result<bool> {
        mark_reauthenticated_exec(tx, token_hash, now).await
    }

    async fn load_stored_user(&self, exec: &mut dyn Executor, id: &str) -> Result<Option<L::User>> {
        let id = id
            .parse()
            .map_err(|_| Error::msg("invalid user ID in managed auth store"))?;
        Ok(self
            .loader
            .load_user(exec, id)
            .await?
            .filter(|user| self.loader.is_active(user)))
    }

    async fn load_session_exec(
        &self,
        exec: &mut dyn Executor,
        token_hash: &TokenHash,
    ) -> Result<Option<SessionRecord<L::User>>> {
        let Some(session) = find_session(exec, token_hash_hex(token_hash)).await? else {
            return Ok(None);
        };
        let Some(user) = self.load_session_user(exec, &session).await? else {
            return Ok(None);
        };
        Ok(Some(SessionRecord {
            user,
            csrf_token: session.csrf_token,
            expires_at: session.expires_at,
            revoked_at: session.revoked_at,
        }))
    }

    async fn load_session_user(
        &self,
        exec: &mut dyn Executor,
        session: &CadreSession,
    ) -> Result<Option<L::User>> {
        Ok(self
            .load_stored_user(exec, &session.user_id)
            .await?
            .filter(|user| constant_time_eq(&session.auth_hash, &session_auth_digest(user))))
    }

    async fn load_bearer_exec(
        &self,
        exec: &mut dyn Executor,
        token_hash: &BearerHash,
    ) -> Result<Option<BearerRecord<L::User, L::BearerGrant, L::TenantId>>> {
        let Some(bearer) = CadreBearerToken::filter(
            CadreBearerToken::fields()
                .token_hash()
                .eq(token_hash.to_hex()),
        )
        .first()
        .exec(exec)
        .await?
        else {
            return Ok(None);
        };
        let Some(user) = self.load_stored_user(exec, &bearer.user_id).await? else {
            return Ok(None);
        };
        let Ok(tenant) = bearer.tenant_id.as_deref().map(str::parse).transpose() else {
            return Ok(None);
        };
        let Ok(label) = bearer.label.map(BearerLabel::new).transpose() else {
            return Ok(None);
        };
        Ok(Some(BearerRecord {
            binding: BearerBinding { tenant, label },
            user,
            grant: serde_json::from_str(&bearer.grant_json)?,
            expires_at: bearer.expires_at,
            revoked_at: bearer.revoked_at,
        }))
    }
}

async fn load_session_meta_exec<M: DeserializeOwned>(
    exec: &mut dyn Executor,
    hash: &TokenHash,
) -> Result<Option<M>> {
    Ok(find_session(exec, token_hash_hex(hash))
        .await?
        .map(|row| serde_json::from_str(&row.meta_json))
        .transpose()?)
}

async fn mark_reauthenticated_exec(
    exec: &mut dyn Executor,
    hash: &TokenHash,
    now: Timestamp,
) -> Result<bool> {
    let now = timestamp_bind_value(exec.capability().native_timestamp, now);
    let changed = exec_sql_with_placeholders(
        exec,
        "UPDATE cadre_sessions SET reauth_at = {1}
         WHERE token_hash = {2} AND revoked_at IS NULL AND expires_at > {1}",
        [now, token_hash_hex(hash).into()],
    )
    .await?;
    Ok(changed == 1)
}

async fn find_session(exec: &mut dyn Executor, hash: String) -> Result<Option<CadreSession>> {
    Ok(
        CadreSession::filter(CadreSession::fields().token_hash().eq(hash))
            .first()
            .exec(exec)
            .await?,
    )
}

fn session_auth_digest(user: &impl AuthUser) -> String {
    format!("{:x}", Sha256::digest(user.session_auth_hash()))
}

async fn insert_session<U: AuthUser, M: Serialize>(
    exec: &mut dyn Executor,
    session: NewSession<'_, U, M>,
    reauth_at: Option<Timestamp>,
) -> Result<()> {
    CadreSession::create()
        .token_hash(token_hash_hex(session.token_hash))
        .user_id(session.user.id().to_string())
        .csrf_token(session.csrf_token.to_owned())
        .auth_hash(session_auth_digest(session.user))
        .reauth_at(reauth_at)
        .meta_json(serde_json::to_string(session.meta)?)
        .expires_at(session.expires_at)
        .created_at(session.created_at)
        .exec(exec)
        .await?;
    Ok(())
}

async fn rotate_session_exec<L: IdentityLoader>(
    loader: &L,
    exec: &mut dyn Executor,
    old_hash: &TokenHash,
    replacement: NewSession<'_, L::User, L::SessionMeta>,
    now: Timestamp,
) -> Result<RotateOutcome> {
    let id = replacement.user.id();
    let digest = session_auth_digest(replacement.user);
    let Some(user) = loader.load_user(exec, id.clone()).await? else {
        return Ok(RotateOutcome::StaleOrRevoked);
    };
    if !loader.is_active(replacement.user)
        || !loader.is_active(&user)
        || !constant_time_eq(&digest, &session_auth_digest(&user))
    {
        return Ok(RotateOutcome::StaleOrRevoked);
    }
    let revoked_at = timestamp_bind_value(exec.capability().native_timestamp, now);
    let changed = exec_sql_with_placeholders(
        exec,
        "UPDATE cadre_sessions SET revoked_at = {1}, replaced_by = {3}
         WHERE token_hash = {2} AND revoked_at IS NULL AND expires_at > {1} AND user_id = {4} AND auth_hash = {5}",
        [
            revoked_at,
            token_hash_hex(old_hash).into(),
            token_hash_hex(replacement.token_hash).into(),
            id.to_string().into(),
            digest.into(),
        ],
    )
    .await?;

    if changed != 1 {
        return Ok(RotateOutcome::StaleOrRevoked);
    }

    let predecessor = find_session(exec, token_hash_hex(old_hash))
        .await?
        .ok_or_else(|| Error::msg("rotated session disappeared"))?;
    insert_session(exec, replacement, predecessor.reauth_at).await?;
    Ok(RotateOutcome::Rotated)
}

async fn revoke_session_exec(
    exec: &mut dyn Executor,
    token_hash: &TokenHash,
    now: Timestamp,
) -> Result<bool> {
    let revoked_at = timestamp_bind_value(exec.capability().native_timestamp, now);
    let changed = exec_sql_with_placeholders(
        exec,
        "UPDATE cadre_sessions SET revoked_at = {1}
         WHERE token_hash = {2} AND revoked_at IS NULL AND expires_at > {1}",
        [revoked_at, token_hash_hex(token_hash).into()],
    )
    .await?;
    Ok(changed == 1)
}

impl<L: IdentityLoader> AuthBackend for ManagedAuth<L> {
    type User = L::User;
    type TenantId = L::TenantId;
    type Membership = L::Membership;
    type BearerGrant = L::BearerGrant;
    type SessionMeta = L::SessionMeta;

    fn rate_limit_user_key(&self, user: &L::User) -> Option<String> {
        Some(user.id().to_string())
    }

    async fn load_session(&self, token_hash: &TokenHash) -> Result<Option<SessionRecord<L::User>>> {
        self.load_session_exec(&mut self.db(), token_hash).await
    }

    async fn load_bearer(
        &self,
        token_hash: &BearerHash,
    ) -> Result<Option<BearerRecord<L::User, L::BearerGrant, L::TenantId>>> {
        self.load_bearer_exec(&mut self.db(), token_hash).await
    }

    async fn load_membership(
        &self,
        tenant_id: &L::TenantId,
        user: &L::User,
    ) -> Result<Option<L::Membership>> {
        self.checked_membership(&mut self.db(), tenant_id, user)
            .await
    }

    async fn create_session(&self, session: NewSession<'_, L::User, L::SessionMeta>) -> Result<()> {
        let reauth_at = Some(session.created_at);
        let mut db = self.db();
        let mut tx = begin_write_raw(&mut db).await?;
        self.active_account(&mut tx, session.user).await?;
        insert_session(&mut tx, session, reauth_at).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn rotate_session(
        &self,
        old_hash: &TokenHash,
        replacement: NewSession<'_, L::User, L::SessionMeta>,
        now: Timestamp,
    ) -> Result<RotateOutcome> {
        let mut db = self.db();
        let mut tx = begin_write_raw(&mut db).await?;
        let outcome =
            rotate_session_exec(&self.loader, &mut tx, old_hash, replacement, now).await?;
        match outcome {
            RotateOutcome::Rotated => tx.commit().await?,
            RotateOutcome::StaleOrRevoked => tx.rollback().await?,
        }
        Ok(outcome)
    }

    async fn revoke_session(&self, token_hash: &TokenHash, now: Timestamp) -> Result<bool> {
        revoke_session_exec(&mut self.db(), token_hash, now).await
    }
}

impl<L: IdentityLoader> crate::DelegatedAuthRecheck for ManagedAuth<L> {
    async fn delegated_actor_on(
        &self,
        exec: &mut dyn Executor,
        actor: &ActorId,
    ) -> Result<Option<DelegatedGrant<Self>>> {
        let Ok(id) = actor.as_str().parse() else {
            return Ok(None);
        };
        Ok(self
            .loader()
            .load_user(exec, id)
            .await?
            .filter(|user| self.loader.is_active(user))
            .map(|user| DelegatedGrant { user, grant: None }))
    }
}

impl<L: IdentityLoader> DelegatedAuthBackend<ManagedAuth<L>> for ManagedAuth<L> {
    async fn load_delegated_actor(
        &self,
        actor_id: &ActorId,
    ) -> Result<Option<DelegatedGrant<Self>>> {
        crate::DelegatedAuthRecheck::delegated_actor_on(self, &mut self.db(), actor_id).await
    }

    async fn load_delegated_membership(
        &self,
        tenant_id: &L::TenantId,
        user: &L::User,
    ) -> Result<Option<L::Membership>> {
        self.load_membership(tenant_id, user).await
    }
}

impl<L: IdentityLoader> AuthRecheck<Tx<'_, PrimaryDb>> for ManagedAuth<L> {
    async fn recheck_session_in_tx(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        token_hash: &TokenHash,
    ) -> Result<Option<SessionRecord<L::User>>> {
        self.load_session_exec(tx, token_hash).await
    }

    async fn recheck_bearer_in_tx(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        token_hash: &BearerHash,
    ) -> Result<Option<BearerRecord<L::User, L::BearerGrant, L::TenantId>>> {
        self.load_bearer_exec(tx, token_hash).await
    }

    async fn load_membership_in_tx(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        tenant_id: &L::TenantId,
        user: &L::User,
    ) -> Result<Option<L::Membership>> {
        self.checked_membership(tx, tenant_id, user).await
    }
}

impl<L: IdentityLoader> AuthSessionTx<Tx<'_, PrimaryDb>> for ManagedAuth<L> {
    async fn create_session_in_tx(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        session: NewSession<'_, L::User, L::SessionMeta>,
    ) -> Result<()> {
        let reauth_at = Some(session.created_at);
        self.active_account(tx, session.user).await?;
        insert_session(tx, session, reauth_at).await
    }

    async fn rotate_session_in_tx(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        old_hash: &TokenHash,
        replacement: NewSession<'_, L::User, L::SessionMeta>,
        now: Timestamp,
    ) -> Result<RotateOutcome> {
        // Keep the caller's transaction usable even if persisting the replacement fails.
        let mut savepoint = tx.savepoint().await?;
        let result =
            rotate_session_exec(&self.loader, &mut savepoint, old_hash, replacement, now).await;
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
        revoke_session_exec(tx, token_hash, now).await
    }
}
