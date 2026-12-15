//! Dispatch's identity loader and tenant authorization policies.

use crate::models::{
    Account, AccountId, Invoice, InvoiceStatus, Membership, Role, Settlement, Shipment,
    ShipmentStatus, TenantId,
};
use cadre::{
    AuthUser, Decision, IdentityLoader, ManagedAuth, Result,
    {Action, AllowJobs, Check, Read, ScopedResource, Within, Write},
};
type MerchantScope = Within<DispatchAuth>;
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
    pub orders_read: bool,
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

impl ScopedResource for Settlement {
    type Backend = DispatchAuth;
    fn tenant(&self) -> &TenantId {
        &self.tenant_id
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CreateShipment;

impl Action for CreateShipment {
    type On = Write<MerchantScope>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.member.role.fulfill() && cx.allows(|s| s.shipments_write))
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct OperateShipment;
impl Action for OperateShipment {
    type On = Write<Shipment>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        cx.check_tenant(CreateShipment)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CancelShipmentAction;

impl Action for CancelShipmentAction {
    type On = Write<Shipment>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        OperateShipment
            .decide(cx)
            .require(cx.target.status == ShipmentStatus::Labeled)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ApproveRefund;

impl Action for ApproveRefund {
    type On = Write<Invoice, AllowJobs>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        RefundAccess
            .decide(cx)
            .require(cx.target.status == InvoiceStatus::Paid)
    }
}

/// The live authority required to retrieve a refund receipt, even after the job ran.
#[derive(Clone, Copy)]
pub(crate) struct RefundAccess;

impl Action for RefundAccess {
    type On = Write<Invoice>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.member.role.finance() && cx.allows(|s| s.billing_refund))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ReadAnalyticsAction;

impl Action for ReadAnalyticsAction {
    type On = Read<MerchantScope>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.member.role.finance() && cx.allows(|s| s.analytics_read))
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ReadSettlement;
impl Action for ReadSettlement {
    type On = Read<Settlement>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        cx.check_tenant(ReadAnalyticsAction)
    }
}

impl Role {
    pub fn fulfill(self) -> bool {
        matches!(self, Role::Owner | Role::Ops)
    }
    pub fn finance(self) -> bool {
        matches!(self, Role::Owner | Role::Finance)
    }
}
#[derive(Clone, Copy)]
pub struct Manage;
impl Action for Manage {
    type On = Write<MerchantScope>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.member.role == Role::Owner && cx.is_session())
    }
}
#[derive(Clone, Copy)]
pub struct Reconcile;
impl Action for Reconcile {
    type On = Write<MerchantScope>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.member.role.finance() && cx.is_session())
    }
}
#[derive(Clone, Copy)]
pub struct ReadOrders;
impl Action for ReadOrders {
    type On = Read<MerchantScope>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.allows(|s| s.orders_read))
    }
}

#[cfg(test)]
#[path = "decision_cases.rs"]
mod decision_cases;
