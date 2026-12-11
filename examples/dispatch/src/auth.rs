//! Dispatch's session, API key, and tenant authorization policies.

use cadre::{
    Action, ActorId, AuthBackend, AuthRecheck, AuthSessionTx, CredentialGrant, Database, Db,
    Decision, DelegatedAction, DelegatedAuthBackend, Error, PrimaryDb, Read, Resource, Result, Tx,
    Write,
    auth::{
        BearerHash, BearerRecord, DelegatedGrant, NewSession, RotateOutcome, SessionRecord,
        TenantAction, constant_time_eq, generate_token, token_hash_hex,
    },
    begin_write_raw,
    data::timestamp_bind_value,
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::Executor;
use toasty_core::driver::SqlPlaceholder;
use topcoat::session::TokenHash;

use crate::models::{
    Account, AccountId, DailyMetric, DispatchApiKeyRow, DispatchSessionRow, Invoice, InvoiceStatus,
    MainDb, Membership, Role, Shipment, ShipmentStatus, TenantId,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchSessionMeta {
    pub device_fingerprint: String,
    pub user_agent: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchScopes {
    pub shipments_write: bool,
    pub billing_refund: bool,
    pub analytics_read: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispatchBearerGrant {
    pub tenant_id: Option<TenantId>,
    pub scopes: DispatchScopes,
}

#[derive(Clone)]
pub struct DispatchAuth {
    db: Db,
}

impl DispatchAuth {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// Issues an API key on the supplied executor and returns its secret once.
    pub async fn create_api_key(
        &self,
        exec: &mut dyn Executor,
        account: &Account,
        label: &str,
        scopes: DispatchScopes,
        expires_at: Option<Timestamp>,
        now: Timestamp,
    ) -> Result<String> {
        if enabled_account(exec, account.id).await?.is_none() {
            return Err(Error::msg("API keys require an active account"));
        }
        let raw = generate_token()?.encode();
        DispatchApiKeyRow::create()
            .account_id(account.id)
            .label(label.to_owned())
            .token_hash(BearerHash::from_raw(&raw).to_hex())
            .scopes_json(serde_json::to_string(&scopes)?)
            .expires_at(expires_at)
            .created_at(now)
            .exec(exec)
            .await?;
        Ok(raw)
    }
}

async fn enabled_account(exec: &mut dyn Executor, id: AccountId) -> Result<Option<Account>> {
    let account = Account::filter(Account::fields().id().eq(id))
        .first()
        .exec(exec)
        .await?;
    Ok(account.filter(|account| account.disabled_at.is_none()))
}

async fn load_membership(
    exec: &mut dyn Executor,
    tenant_id: TenantId,
    account_id: AccountId,
) -> Result<Option<Membership>> {
    Ok(
        Membership::filter(Membership::fields().tenant_id().eq(tenant_id))
            .filter(Membership::fields().account_id().eq(account_id))
            .first()
            .exec(exec)
            .await?,
    )
}

fn auth_hash(account: &Account) -> String {
    BearerHash::from_raw(&account.password_hash).to_hex()
}

async fn load_session(
    exec: &mut dyn Executor,
    token_hash: &TokenHash,
) -> Result<Option<SessionRecord<Account>>> {
    let Some(row) = DispatchSessionRow::filter(
        DispatchSessionRow::fields()
            .token_hash()
            .eq(token_hash_hex(token_hash)),
    )
    .first()
    .exec(exec)
    .await?
    else {
        return Ok(None);
    };
    let Some(user) = enabled_account(exec, row.account_id)
        .await?
        .filter(|account| constant_time_eq(&row.auth_hash, &auth_hash(account)))
    else {
        return Ok(None);
    };
    Ok(Some(SessionRecord {
        user,
        csrf_token: row.csrf_token,
        expires_at: row.expires_at,
        revoked_at: row.revoked_at,
    }))
}

async fn load_bearer(
    exec: &mut dyn Executor,
    token_hash: &BearerHash,
) -> Result<Option<BearerRecord<Account, DispatchBearerGrant>>> {
    let Some(row) = DispatchApiKeyRow::filter(
        DispatchApiKeyRow::fields()
            .token_hash()
            .eq(token_hash.to_hex()),
    )
    .first()
    .exec(exec)
    .await?
    else {
        return Ok(None);
    };
    let Some(user) = enabled_account(exec, row.account_id).await? else {
        return Ok(None);
    };
    Ok(Some(BearerRecord {
        user,
        grant: DispatchBearerGrant {
            tenant_id: row.tenant_id,
            scopes: serde_json::from_str(&row.scopes_json)?,
        },
        expires_at: row.expires_at,
        revoked_at: row.revoked_at,
    }))
}

async fn insert_session(
    exec: &mut dyn Executor,
    session: NewSession<'_, Account, DispatchSessionMeta>,
    reauth_at: Option<Timestamp>,
) -> Result<()> {
    DispatchSessionRow::create()
        .account_id(session.user.id)
        .token_hash(token_hash_hex(session.token_hash))
        .csrf_token(session.csrf_token.to_owned())
        .auth_hash(auth_hash(session.user))
        .device_fingerprint(session.meta.device_fingerprint.clone())
        .user_agent(session.meta.user_agent.clone())
        .reauth_at(reauth_at)
        .expires_at(session.expires_at)
        .created_at(session.created_at)
        .exec(exec)
        .await?;
    Ok(())
}

fn placeholder_prefix(exec: &mut dyn Executor) -> Result<char> {
    match exec.capability().sql_placeholder {
        Some(SqlPlaceholder::NumberedQuestionMark) => Ok('?'),
        Some(SqlPlaceholder::DollarNumber) => Ok('$'),
        _ => Err(Error::msg("Dispatch auth requires SQLite or PostgreSQL")),
    }
}

async fn rotate_session(
    exec: &mut dyn Executor,
    old_hash: &TokenHash,
    replacement: NewSession<'_, Account, DispatchSessionMeta>,
    now: Timestamp,
) -> Result<RotateOutcome> {
    let Some(account) = enabled_account(exec, replacement.user.id).await? else {
        return Ok(RotateOutcome::StaleOrRevoked);
    };
    let expected_hash = auth_hash(replacement.user);
    if !constant_time_eq(&expected_hash, &auth_hash(&account)) {
        return Ok(RotateOutcome::StaleOrRevoked);
    }
    let p = placeholder_prefix(exec)?;
    let changed = toasty::sql::statement(format!(
        "UPDATE dispatch_sessions SET revoked_at = {p}1, replaced_by = {p}3
         WHERE token_hash = {p}2 AND revoked_at IS NULL AND expires_at > {p}1
           AND account_id = {p}4 AND auth_hash = {p}5"
    ))
    .bind(timestamp_bind_value(
        exec.capability().native_timestamp,
        now,
    ))
    .bind(token_hash_hex(old_hash))
    .bind(token_hash_hex(replacement.token_hash))
    .bind(replacement.user.id.as_i64()?)
    .bind(expected_hash)
    .exec(exec)
    .await?;
    if changed != 1 {
        return Ok(RotateOutcome::StaleOrRevoked);
    }

    insert_session(exec, replacement, Some(now)).await?;
    Ok(RotateOutcome::Rotated)
}

async fn revoke_session(
    exec: &mut dyn Executor,
    token_hash: &TokenHash,
    now: Timestamp,
) -> Result<bool> {
    let p = placeholder_prefix(exec)?;
    let changed = toasty::sql::statement(format!(
        "UPDATE dispatch_sessions SET revoked_at = {p}1
         WHERE token_hash = {p}2 AND revoked_at IS NULL AND expires_at > {p}1"
    ))
    .bind(timestamp_bind_value(
        exec.capability().native_timestamp,
        now,
    ))
    .bind(token_hash_hex(token_hash))
    .exec(exec)
    .await?;
    Ok(changed == 1)
}

impl AuthBackend for DispatchAuth {
    type User = Account;
    type TenantId = TenantId;
    type Membership = Membership;
    type BearerGrant = DispatchBearerGrant;
    type SessionMeta = DispatchSessionMeta;

    fn rate_limit_user_key(&self, user: &Account) -> Option<String> {
        Some(user.id.to_string())
    }

    async fn load_session(&self, token_hash: &TokenHash) -> Result<Option<SessionRecord<Account>>> {
        load_session(&mut self.db.clone(), token_hash).await
    }

    async fn load_bearer(
        &self,
        token_hash: &BearerHash,
    ) -> Result<Option<BearerRecord<Account, DispatchBearerGrant>>> {
        load_bearer(&mut self.db.clone(), token_hash).await
    }

    async fn load_membership(
        &self,
        tenant_id: &TenantId,
        user: &Account,
    ) -> Result<Option<Membership>> {
        load_membership(&mut self.db.clone(), *tenant_id, user.id).await
    }

    async fn create_session(
        &self,
        session: NewSession<'_, Account, DispatchSessionMeta>,
    ) -> Result<()> {
        insert_session(&mut self.db.clone(), session, None).await
    }

    async fn rotate_session(
        &self,
        old_hash: &TokenHash,
        replacement: NewSession<'_, Account, DispatchSessionMeta>,
        now: Timestamp,
    ) -> Result<RotateOutcome> {
        let mut db = self.db.clone();
        let mut tx = begin_write_raw(&mut db).await?;
        let outcome = rotate_session(&mut tx, old_hash, replacement, now).await?;
        match outcome {
            RotateOutcome::Rotated => tx.commit().await?,
            RotateOutcome::StaleOrRevoked => tx.rollback().await?,
        }
        Ok(outcome)
    }

    async fn revoke_session(&self, token_hash: &TokenHash, now: Timestamp) -> Result<bool> {
        revoke_session(&mut self.db.clone(), token_hash, now).await
    }
}

// Cadre exposes the first configured database through both of these markers.
trait DispatchMainDatabase: Database {}
impl DispatchMainDatabase for PrimaryDb {}
impl DispatchMainDatabase for MainDb {}

impl<D: DispatchMainDatabase> AuthSessionTx<Tx<'_, D>> for DispatchAuth {
    async fn create_session_in_tx(
        &self,
        tx: &mut Tx<'_, D>,
        session: NewSession<'_, Account, DispatchSessionMeta>,
    ) -> Result<()> {
        insert_session(tx, session, None).await
    }

    async fn rotate_session_in_tx(
        &self,
        tx: &mut Tx<'_, D>,
        old_hash: &TokenHash,
        replacement: NewSession<'_, Account, DispatchSessionMeta>,
        now: Timestamp,
    ) -> Result<RotateOutcome> {
        let mut savepoint = tx.savepoint().await?;
        let result = rotate_session(&mut savepoint, old_hash, replacement, now).await;
        match &result {
            Ok(RotateOutcome::Rotated) => savepoint.commit().await?,
            _ => savepoint.rollback().await?,
        }
        result
    }

    async fn revoke_session_in_tx(
        &self,
        tx: &mut Tx<'_, D>,
        token_hash: &TokenHash,
        now: Timestamp,
    ) -> Result<bool> {
        revoke_session(tx, token_hash, now).await
    }
}

impl<D: DispatchMainDatabase> AuthRecheck<Tx<'_, D>> for DispatchAuth {
    async fn recheck_session_in_tx(
        &self,
        tx: &mut Tx<'_, D>,
        token_hash: &TokenHash,
    ) -> Result<Option<SessionRecord<Account>>> {
        load_session(tx, token_hash).await
    }

    async fn recheck_bearer_in_tx(
        &self,
        tx: &mut Tx<'_, D>,
        token_hash: &BearerHash,
    ) -> Result<Option<BearerRecord<Account, DispatchBearerGrant>>> {
        load_bearer(tx, token_hash).await
    }

    async fn load_membership_in_tx(
        &self,
        tx: &mut Tx<'_, D>,
        tenant_id: &TenantId,
        user: &Account,
    ) -> Result<Option<Membership>> {
        load_membership(tx, *tenant_id, user.id).await
    }
}

impl DelegatedAuthBackend<DispatchAuth> for DispatchAuth {
    /// Delegated jobs identify the account by its canonical account ID.
    async fn load_delegated_actor(
        &self,
        actor_id: &ActorId,
    ) -> Result<Option<DelegatedGrant<Self>>> {
        let Ok(id) = actor_id.as_str().parse::<AccountId>() else {
            return Ok(None);
        };
        if id.to_string() != actor_id.as_str() || id.as_i64().is_err() {
            return Ok(None);
        }
        Ok(enabled_account(&mut self.db.clone(), id)
            .await?
            .map(|user| DelegatedGrant { user, grant: None }))
    }

    async fn load_delegated_membership(
        &self,
        tenant_id: &TenantId,
        user: &Account,
    ) -> Result<Option<Membership>> {
        self.load_membership(tenant_id, user).await
    }
}

impl Resource for Shipment {
    type TenantId = TenantId;

    fn tenant_id(&self) -> Option<&TenantId> {
        Some(&self.tenant_id)
    }
}

impl Resource for Invoice {
    type TenantId = TenantId;

    fn tenant_id(&self) -> Option<&TenantId> {
        Some(&self.tenant_id)
    }
}

impl Resource for DailyMetric {
    type TenantId = TenantId;

    fn tenant_id(&self) -> Option<&TenantId> {
        Some(&self.tenant_id)
    }
}

fn membership_for<'a>(
    user: &Account,
    membership: Option<&'a Membership>,
    tenant_id: TenantId,
) -> Option<&'a Membership> {
    membership.filter(|member| member.account_id == user.id && member.tenant_id == tenant_id)
}

fn allowed_if(condition: bool) -> Decision {
    if condition {
        Decision::Allow
    } else {
        Decision::Deny
    }
}

fn scope_allows(
    grant: CredentialGrant<'_, DispatchBearerGrant>,
    scope: impl FnOnce(&DispatchScopes) -> bool,
) -> bool {
    match grant {
        CredentialGrant::Session => true,
        CredentialGrant::Bearer(grant) => scope(&grant.scopes),
    }
}

fn bearer_tenant_mismatch(
    grant: CredentialGrant<'_, DispatchBearerGrant>,
    tenant_id: Option<&TenantId>,
) -> bool {
    matches!(
        grant,
        CredentialGrant::Bearer(grant)
            if grant.tenant_id.as_ref().is_some_and(|bound| Some(bound) != tenant_id)
    )
}

#[derive(Debug, Clone, Copy)]
pub struct CreateShipmentAction;

impl TenantAction<DispatchAuth> for CreateShipmentAction {
    type Kind = Write;

    fn decide(
        self,
        user: &Account,
        membership: &Membership,
        grant: CredentialGrant<'_, DispatchBearerGrant>,
    ) -> Decision {
        if bearer_tenant_mismatch(grant, Some(&membership.tenant_id)) {
            return Decision::Hide;
        }
        allowed_if(
            membership.account_id == user.id
                && matches!(membership.role, Role::Owner | Role::Ops)
                && scope_allows(grant, |scopes| scopes.shipments_write),
        )
    }
}

impl Action<DispatchAuth, Shipment> for CreateShipmentAction {
    type Kind = Write;

    fn decide(
        self,
        user: &Account,
        membership: Option<&Membership>,
        grant: CredentialGrant<'_, DispatchBearerGrant>,
        shipment: &Shipment,
    ) -> Decision {
        match membership_for(user, membership, shipment.tenant_id) {
            Some(membership) => TenantAction::decide(self, user, membership, grant),
            None => Decision::Hide,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CancelShipmentAction;

impl Action<DispatchAuth, Shipment> for CancelShipmentAction {
    type Kind = Write;

    fn decide(
        self,
        user: &Account,
        membership: Option<&Membership>,
        grant: CredentialGrant<'_, DispatchBearerGrant>,
        shipment: &Shipment,
    ) -> Decision {
        match Action::decide(CreateShipmentAction, user, membership, grant, shipment) {
            Decision::Allow => allowed_if(shipment.status != ShipmentStatus::Cancelled),
            decision => decision,
        }
    }
}

impl DelegatedAction<Shipment> for CancelShipmentAction {
    type Backend = DispatchAuth;
}

#[derive(Debug, Clone, Copy)]
pub struct ApproveRefund;

impl Action<DispatchAuth, Invoice> for ApproveRefund {
    type Kind = Write;

    fn decide(
        self,
        user: &Account,
        membership: Option<&Membership>,
        grant: CredentialGrant<'_, DispatchBearerGrant>,
        invoice: &Invoice,
    ) -> Decision {
        match RefundAccess.decide(user, membership, grant, invoice) {
            Decision::Allow => allowed_if(invoice.status == InvoiceStatus::Paid),
            decision => decision,
        }
    }
}

/// The live authority required to retrieve a refund receipt, even after the job ran.
#[derive(Clone, Copy)]
pub(crate) struct RefundAccess;

impl Action<DispatchAuth, Invoice> for RefundAccess {
    type Kind = Write;

    fn decide(
        self,
        user: &Account,
        membership: Option<&Membership>,
        grant: CredentialGrant<'_, DispatchBearerGrant>,
        invoice: &Invoice,
    ) -> Decision {
        if bearer_tenant_mismatch(grant, invoice.tenant_id()) {
            return Decision::Hide;
        }
        let Some(membership) = membership_for(user, membership, invoice.tenant_id) else {
            return Decision::Hide;
        };
        allowed_if(
            membership.role == Role::Owner && scope_allows(grant, |scopes| scopes.billing_refund),
        )
    }
}

impl DelegatedAction<Invoice> for ApproveRefund {
    type Backend = DispatchAuth;
}

#[derive(Debug, Clone, Copy)]
pub struct ReadAnalyticsAction;

impl TenantAction<DispatchAuth> for ReadAnalyticsAction {
    type Kind = Read;

    fn decide(
        self,
        user: &Account,
        membership: &Membership,
        grant: CredentialGrant<'_, DispatchBearerGrant>,
    ) -> Decision {
        if bearer_tenant_mismatch(grant, Some(&membership.tenant_id)) {
            return Decision::Hide;
        }
        allowed_if(
            membership.account_id == user.id && scope_allows(grant, |scopes| scopes.analytics_read),
        )
    }
}

impl Action<DispatchAuth, DailyMetric> for ReadAnalyticsAction {
    type Kind = Read;

    fn decide(
        self,
        user: &Account,
        membership: Option<&Membership>,
        grant: CredentialGrant<'_, DispatchBearerGrant>,
        metric: &DailyMetric,
    ) -> Decision {
        match membership_for(user, membership, metric.tenant_id) {
            Some(membership) => TenantAction::decide(self, user, membership, grant),
            None => Decision::Hide,
        }
    }
}
