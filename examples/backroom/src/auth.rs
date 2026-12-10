//! Backroom authentication backend, `Resource` impl, and pure domain `Action` rules
//! wired onto `cadre-auth` (Module #2).

use cadre_auth::{
    Action, Auth, AuthBackend, AuthRecheck, AuthSessionTx, BearerHash, BearerRecord,
    CredentialGrant, Decision, NewSession, Resource, RotateOutcome, SessionRecord, Write,
    token_hash_hex,
};
use jiff::Timestamp;
use toasty::Executor;
use toasty_core::driver::operation::TransactionMode;
use topcoat::{Result, session::TokenHash};

use crate::models::{
    BearerTokenRow, Membership, Order, OrderStatus, OrgId, Role, SessionRow, User,
};

/// Session cookie base name (`Profile::Test` / `Production` -> `__Host-backroom_session`).
pub const SESSION_COOKIE_BASE: &str = "backroom_session";

/// Concrete zero-turbofish auth facade for Backroom handlers & views.
pub type AppAuth = Auth<BackroomAuth>;

/// Token-scoped permissions carried by a Bearer credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BearerScopes {
    pub can_refund: bool,
}

/// Custom app-defined metadata persisted on every Backroom `SessionRow`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionMeta {
    pub user_agent: String,
}

impl Resource for Order {
    type TenantId = OrgId;

    fn tenant_id(&self) -> Option<&OrgId> {
        Some(&self.org_id)
    }
}

/// Pure, synchronous, independently unit-testable refund authorization rule.
///
/// Single source of truth used by:
/// - `order_show` (`AppAuth::can(cx, RefundOrder, &order)?`)
/// - `order_refund_form` (`AppAuth::authorize_in_tx(cx, &mut tx, RefundOrder, &live_order).await?`)
/// - `api_refund_json` (`AppAuth::authorize_in_tx(cx, &mut tx, RefundOrder, &live_order).await?`)
#[derive(Debug, Clone, Copy)]
pub struct RefundOrder;

impl Action<BackroomAuth, Order> for RefundOrder {
    type Kind = Write;

    fn decide(
        self,
        _user: &User,
        membership: Option<&Membership>,
        grant: CredentialGrant<'_, BearerScopes>,
        order: &Order,
    ) -> Decision {
        if let CredentialGrant::Bearer(scopes) = grant
            && !scopes.can_refund
        {
            return Decision::Deny;
        }
        let Some(membership) = membership else {
            return Decision::Hide;
        };
        if membership.role != Role::Admin {
            return Decision::Deny;
        }
        if order.status != OrderStatus::Paid {
            return Decision::Deny;
        }
        Decision::Allow
    }
}

/// Authorization rule for archiving an order in a delegated job.
#[derive(Debug, Clone, Copy)]
pub struct ArchiveOrderAction;

impl Action<BackroomAuth, Order> for ArchiveOrderAction {
    type Kind = Write;

    fn decide(
        self,
        _user: &User,
        membership: Option<&Membership>,
        _grant: CredentialGrant<'_, BearerScopes>,
        order: &Order,
    ) -> Decision {
        match membership {
            None => Decision::Hide,
            Some(membership)
                if membership.role == Role::Admin && order.status != OrderStatus::Archived =>
            {
                Decision::Allow
            }
            Some(_) => Decision::Deny,
        }
    }
}

/// Toasty-backed `AuthBackend` + `AuthRecheck<toasty::Transaction<'_>>` for Backroom.
#[derive(Clone)]
pub struct BackroomAuth {
    db: toasty::Db,
}

impl BackroomAuth {
    #[must_use]
    pub fn new(db: toasty::Db) -> Self {
        Self { db }
    }
}

/// Formats a `jiff::Timestamp` in the fixed 9-fractional-digit RFC 3339 format
/// that Toasty `0.11.0` uses in SQLite so raw SQL comparisons (`expires_at > ?1`)
/// sort accurately even inside the final second.
pub fn format_sqlite_timestamp(ts: Timestamp) -> String {
    format!("{ts:.9}")
}

async fn create_session_exec(
    exec: &mut dyn Executor,
    new_session: NewSession<'_, User, SessionMeta>,
) -> Result<()> {
    SessionRow::create()
        .token_hash(token_hash_hex(new_session.token_hash))
        .user_id(new_session.user.id)
        .csrf_token(new_session.csrf_token.to_owned())
        .user_agent(new_session.meta.user_agent.clone())
        .expires_at(new_session.expires_at)
        .exec(exec)
        .await?;
    Ok(())
}

async fn rotate_session_exec(
    exec: &mut dyn Executor,
    old_hash: &TokenHash,
    replacement: NewSession<'_, User, SessionMeta>,
    now: Timestamp,
) -> Result<RotateOutcome> {
    let old_hex = token_hash_hex(old_hash);
    let changed = toasty::sql::statement(
        "UPDATE sessions SET revoked_at = ?1 \
         WHERE token_hash = ?2 AND revoked_at IS NULL AND expires_at > ?1",
    )
    .bind(format_sqlite_timestamp(now))
    .bind(old_hex)
    .exec(exec)
    .await?;

    if changed != 1 {
        return Ok(RotateOutcome::StaleOrRevoked);
    }

    create_session_exec(exec, replacement).await?;
    Ok(RotateOutcome::Rotated)
}

async fn revoke_session_exec(
    exec: &mut dyn Executor,
    token_hash: &TokenHash,
    now: Timestamp,
) -> Result<bool> {
    let changed = toasty::sql::statement(
        "UPDATE sessions SET revoked_at = ?1 WHERE token_hash = ?2 AND revoked_at IS NULL",
    )
    .bind(format_sqlite_timestamp(now))
    .bind(token_hash_hex(token_hash))
    .exec(exec)
    .await?;
    Ok(changed == 1)
}

async fn load_session_exec(
    exec: &mut dyn Executor,
    token_hash: &TokenHash,
) -> Result<Option<SessionRecord<User>>> {
    let hash = token_hash_hex(token_hash);
    let rows = SessionRow::filter(SessionRow::fields().token_hash().eq(hash))
        .exec(exec)
        .await?;
    let Some(session) = rows.into_iter().next() else {
        return Ok(None);
    };
    let users = User::filter(User::fields().id().eq(session.user_id))
        .exec(exec)
        .await?;
    let Some(user) = users.into_iter().next() else {
        return Ok(None);
    };
    Ok(Some(SessionRecord {
        user,
        csrf_token: session.csrf_token,
        expires_at: session.expires_at,
        revoked_at: session.revoked_at,
    }))
}

async fn load_bearer_exec(
    exec: &mut dyn Executor,
    token_hash: &BearerHash,
) -> Result<Option<BearerRecord<User, BearerScopes>>> {
    let hash = token_hash.to_hex();
    let rows = BearerTokenRow::filter(BearerTokenRow::fields().token_hash().eq(hash))
        .exec(exec)
        .await?;
    let Some(bearer) = rows.into_iter().next() else {
        return Ok(None);
    };
    let users = User::filter(User::fields().id().eq(bearer.user_id))
        .exec(exec)
        .await?;
    let Some(user) = users.into_iter().next() else {
        return Ok(None);
    };
    Ok(Some(BearerRecord {
        user,
        grant: BearerScopes {
            can_refund: bearer.can_refund,
        },
        expires_at: None,
        revoked_at: bearer.revoked_at,
    }))
}

async fn load_membership_exec(
    exec: &mut dyn Executor,
    org_id: OrgId,
    user: &User,
) -> Result<Option<Membership>> {
    let rows = Membership::filter(Membership::fields().org_id().eq(org_id))
        .filter(Membership::fields().user_id().eq(user.id))
        .exec(exec)
        .await?;
    Ok(rows.into_iter().next())
}

impl AuthBackend for BackroomAuth {
    type User = User;
    type TenantId = OrgId;
    type Membership = Membership;
    type BearerGrant = BearerScopes;
    type SessionMeta = SessionMeta;

    fn rate_limit_user_key(&self, user: &User) -> Option<String> {
        Some(user.id.0.to_string())
    }

    async fn load_session(&self, token_hash: &TokenHash) -> Result<Option<SessionRecord<User>>> {
        let mut db = self.db.clone();
        load_session_exec(&mut db, token_hash).await
    }

    async fn load_bearer(
        &self,
        token_hash: &BearerHash,
    ) -> Result<Option<BearerRecord<User, BearerScopes>>> {
        let mut db = self.db.clone();
        load_bearer_exec(&mut db, token_hash).await
    }

    async fn load_membership(&self, tenant_id: &OrgId, user: &User) -> Result<Option<Membership>> {
        let mut db = self.db.clone();
        load_membership_exec(&mut db, *tenant_id, user).await
    }

    async fn create_session(&self, new_session: NewSession<'_, User, SessionMeta>) -> Result<()> {
        let mut db = self.db.clone();
        create_session_exec(&mut db, new_session).await
    }

    async fn rotate_session(
        &self,
        old_hash: &TokenHash,
        replacement: NewSession<'_, User, SessionMeta>,
        now: Timestamp,
    ) -> Result<RotateOutcome> {
        let mut db = self.db.clone();
        let mut tx = db
            .transaction_builder()
            .mode(TransactionMode::Immediate)
            .begin()
            .await?;
        let outcome = rotate_session_exec(&mut tx, old_hash, replacement, now).await?;
        if outcome == RotateOutcome::Rotated {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(outcome)
    }

    async fn revoke_session(&self, token_hash: &TokenHash, now: Timestamp) -> Result<bool> {
        let mut db = self.db.clone();
        let mut tx = db
            .transaction_builder()
            .mode(TransactionMode::Immediate)
            .begin()
            .await?;
        let revoked = revoke_session_exec(&mut tx, token_hash, now).await?;
        if revoked {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(revoked)
    }
}

impl AuthSessionTx<cadre_data::Tx<'_>> for BackroomAuth {
    async fn create_session_in_tx(
        &self,
        tx: &mut cadre_data::Tx<'_>,
        new_session: NewSession<'_, User, SessionMeta>,
    ) -> Result<()> {
        create_session_exec(tx, new_session).await
    }

    async fn rotate_session_in_tx(
        &self,
        tx: &mut cadre_data::Tx<'_>,
        old_hash: &TokenHash,
        replacement: NewSession<'_, User, SessionMeta>,
        now: Timestamp,
    ) -> Result<RotateOutcome> {
        rotate_session_exec(tx, old_hash, replacement, now).await
    }

    async fn revoke_session_in_tx(
        &self,
        tx: &mut cadre_data::Tx<'_>,
        token_hash: &TokenHash,
        now: Timestamp,
    ) -> Result<bool> {
        revoke_session_exec(tx, token_hash, now).await
    }
}

impl AuthRecheck<cadre_data::Tx<'_>> for BackroomAuth {
    async fn recheck_session_in_tx(
        &self,
        tx: &mut cadre_data::Tx<'_>,
        token_hash: &TokenHash,
    ) -> Result<Option<SessionRecord<User>>> {
        load_session_exec(tx, token_hash).await
    }

    async fn recheck_bearer_in_tx(
        &self,
        tx: &mut cadre_data::Tx<'_>,
        token_hash: &BearerHash,
    ) -> Result<Option<BearerRecord<User, BearerScopes>>> {
        load_bearer_exec(tx, token_hash).await
    }

    async fn load_membership_in_tx(
        &self,
        tx: &mut cadre_data::Tx<'_>,
        tenant_id: &OrgId,
        user: &User,
    ) -> Result<Option<Membership>> {
        load_membership_exec(tx, *tenant_id, user).await
    }
}
