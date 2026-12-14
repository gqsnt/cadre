//! Dispatch's identity loader and tenant authorization policies.

use crate::models::{
    Account, AccountId, Invoice, InvoiceStatus, Membership, Role, Settlement, Shipment,
    ShipmentStatus, TenantId,
};
use cadre::{
    Action, AuthUser, CredentialGrant, Decision, DelegatedAction, IdentityLoader, ManagedAuth,
    Read, Resource, Result, Write, auth::TenantAction,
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

impl Resource for Settlement {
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

impl Action for CancelShipmentAction {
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
        match Action::decide(CreateShipmentAction, user, membership, grant, shipment) {
            Decision::Allow => allowed_if(shipment.status == ShipmentStatus::Labeled),
            decision => decision,
        }
    }
}

impl DelegatedAction for CancelShipmentAction {}

#[derive(Debug, Clone, Copy)]
pub struct ApproveRefund;

impl Action for ApproveRefund {
    type Backend = DispatchAuth;
    type Resource = Invoice;
    type Kind = Write;

    fn decide(
        self,
        user: &Account,
        membership: Option<&Membership>,
        grant: CredentialGrant<'_, DispatchScopes>,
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

impl Action for RefundAccess {
    type Backend = DispatchAuth;
    type Resource = Invoice;
    type Kind = Write;

    fn decide(
        self,
        user: &Account,
        membership: Option<&Membership>,
        grant: CredentialGrant<'_, DispatchScopes>,
        invoice: &Invoice,
    ) -> Decision {
        let Some(membership) = membership_for(user, membership, invoice.tenant_id) else {
            return Decision::Hide;
        };
        allowed_if(
            matches!(membership.role, Role::Owner | Role::Finance)
                && scope_allows(grant, |scopes| scopes.billing_refund),
        )
    }
}

impl DelegatedAction for RefundAccess {}

impl DelegatedAction for ApproveRefund {}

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
            membership.account_id == user.id
                && membership.role.finance()
                && scope_allows(grant, |scopes| scopes.analytics_read),
        )
    }
}

impl Action for ReadAnalyticsAction {
    type Backend = DispatchAuth;
    type Resource = Settlement;
    type Kind = Read;

    fn decide(
        self,
        user: &Account,
        membership: Option<&Membership>,
        grant: CredentialGrant<'_, DispatchScopes>,
        metric: &Settlement,
    ) -> Decision {
        match membership_for(user, membership, metric.tenant_id) {
            Some(membership) => TenantAction::decide(self, user, membership, grant),
            None => Decision::Hide,
        }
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
impl TenantAction for Manage {
    type Backend = DispatchAuth;
    type Kind = Write;
    fn decide(
        self,
        user: &Account,
        member: &Membership,
        grant: CredentialGrant<'_, DispatchScopes>,
    ) -> Decision {
        allowed_if(
            user.id == member.account_id
                && member.role == Role::Owner
                && matches!(grant, CredentialGrant::Session),
        )
    }
}
#[derive(Clone, Copy)]
pub struct Reconcile;
impl TenantAction for Reconcile {
    type Backend = DispatchAuth;
    type Kind = Write;
    fn decide(
        self,
        user: &Account,
        member: &Membership,
        grant: CredentialGrant<'_, DispatchScopes>,
    ) -> Decision {
        allowed_if(
            user.id == member.account_id
                && member.role.finance()
                && matches!(grant, CredentialGrant::Session),
        )
    }
}
#[derive(Clone, Copy)]
pub struct ReadOrders;
impl TenantAction for ReadOrders {
    type Backend = DispatchAuth;
    type Kind = Read;
    fn decide(
        self,
        user: &Account,
        member: &Membership,
        grant: CredentialGrant<'_, DispatchScopes>,
    ) -> Decision {
        allowed_if(member.account_id == user.id && scope_allows(grant, |s| s.orders_read))
    }
}
