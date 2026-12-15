//! Dispatch's identity loader and tenant authorization policies.

use crate::models::{
    Account, AccountId, DailyMetric, Invoice, InvoiceStatus, Membership, Role, Shipment,
    ShipmentStatus, TenantId,
};
use cadre::{
    AllowJobs, AuthUser, Check, CredentialGrant, Decision, IdentityLoader, ManagedAuth, Resource,
    Result, ScopedResource,
    auth::TenantAction,
    auth::{Action, Read, Write},
};
use serde::{Deserialize, Serialize};
use toasty::Executor;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSessionMeta {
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

#[derive(Clone, Default)]
pub struct DispatchIdentity;

pub type DispatchAuth = ManagedAuth<DispatchIdentity>;

impl AuthUser for Account {
    type Id = AccountId;

    fn id(&self) -> AccountId {
        self.id
    }

    fn session_auth_hash(&self) -> &[u8] {
        self.password_hash.as_bytes()
    }
}

impl cadre::MemberOf<Account, TenantId> for Membership {
    fn tenant_for(&self, user: &Account) -> Option<&TenantId> {
        (self.account_id == user.id).then_some(&self.tenant_id)
    }
}
impl IdentityLoader for DispatchIdentity {
    type User = Account;
    type TenantId = TenantId;
    type Membership = Membership;
    type BearerGrant = DispatchScopes;
    type SessionMeta = DeviceSessionMeta;

    fn is_active(&self, user: &Account) -> bool {
        user.disabled_at.is_none()
    }

    async fn load_user(&self, exec: &mut dyn Executor, id: AccountId) -> Result<Option<Account>> {
        Ok(Account::filter(Account::fields().id().eq(id))
            .first()
            .exec(exec)
            .await?)
    }

    async fn load_membership(
        &self,
        exec: &mut dyn Executor,
        tenant: &TenantId,
        user: &Account,
    ) -> Result<Option<Membership>> {
        Ok(
            Membership::filter(Membership::fields().tenant_id().eq(*tenant))
                .filter(Membership::fields().account_id().eq(user.id))
                .first()
                .exec(exec)
                .await?,
        )
    }
}

impl ScopedResource for Shipment {
    type Backend = DispatchAuth;
    fn tenant(&self) -> &TenantId {
        &self.tenant_id
    }
}

impl ScopedResource for Invoice {
    type Backend = DispatchAuth;
    fn tenant(&self) -> &TenantId {
        &self.tenant_id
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
    grant: CredentialGrant<'_, DispatchScopes>,
    scope: impl FnOnce(&DispatchScopes) -> bool,
) -> bool {
    match grant {
        CredentialGrant::Session => true,
        CredentialGrant::Bearer(grant) => scope(grant),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CreateShipmentAction;

impl TenantAction for CreateShipmentAction {
    type Backend = DispatchAuth;
    type Kind = Write;

    fn decide(
        self,
        user: &Account,
        membership: &Membership,
        grant: CredentialGrant<'_, DispatchScopes>,
    ) -> Decision {
        allowed_if(
            membership.account_id == user.id
                && matches!(membership.role, Role::Owner | Role::Ops)
                && scope_allows(grant, |scopes| scopes.shipments_write),
        )
    }
}

impl Action for CreateShipmentAction {
    type Backend = DispatchAuth;
    type Resource = Shipment;
    type Kind = Write;

    fn decide(
        self,
        user: &Account,
        membership: Option<&Membership>,
        grant: CredentialGrant<'_, DispatchScopes>,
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

impl cadre::Action for CancelShipmentAction {
    type On = cadre::Write<Shipment, AllowJobs>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(
            matches!(cx.member.role, Role::Owner | Role::Ops)
                && cx.allows(|s| s.shipments_write)
                && cx.target.status != ShipmentStatus::Cancelled,
        )
    }
}
#[derive(Debug, Clone, Copy)]
pub struct ApproveRefund;
impl cadre::Action for ApproveRefund {
    type On = cadre::Write<Invoice, AllowJobs>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        cadre::Action::decide(RefundAccess, cx).require(cx.target.status == InvoiceStatus::Paid)
    }
}

/// The fixture worker also rechecks access during provider reconciliation.
#[derive(Clone, Copy)]
pub(crate) struct RefundAccess;
impl cadre::Action for RefundAccess {
    type On = cadre::Write<Invoice, AllowJobs>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.member.role == Role::Owner && cx.allows(|s| s.billing_refund))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ReadAnalyticsAction;

impl TenantAction for ReadAnalyticsAction {
    type Backend = DispatchAuth;
    type Kind = Read;

    fn decide(
        self,
        user: &Account,
        membership: &Membership,
        grant: CredentialGrant<'_, DispatchScopes>,
    ) -> Decision {
        allowed_if(
            membership.account_id == user.id && scope_allows(grant, |scopes| scopes.analytics_read),
        )
    }
}

impl Action for ReadAnalyticsAction {
    type Backend = DispatchAuth;
    type Resource = DailyMetric;
    type Kind = Read;

    fn decide(
        self,
        user: &Account,
        membership: Option<&Membership>,
        grant: CredentialGrant<'_, DispatchScopes>,
        metric: &DailyMetric,
    ) -> Decision {
        match membership_for(user, membership, metric.tenant_id) {
            Some(membership) => TenantAction::decide(self, user, membership, grant),
            None => Decision::Hide,
        }
    }
}
