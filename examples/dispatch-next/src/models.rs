//! Toasty models and database markers for Dispatch.

use std::fmt;

use cadre::{MigrationFile, MigrationSet, define};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::{Embed, Model};

cadre::id_types!(
    TenantId,
    AccountId,
    MembershipId,
    ShipmentId,
    InvoiceId,
    OrderId,
    QuoteId,
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum Role {
    Owner,
    Ops,
    Finance,
    Viewer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum ShipmentStatus {
    Labeled,
    Collected,
    InTransit,
    Delivered,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum InvoiceStatus {
    Open,
    Paid,
    Refunded,
}

#[derive(Debug, Clone, Model)]
#[table = "tenants"]
pub struct Tenant {
    #[key]
    #[auto]
    pub id: TenantId,
    pub name: String,
    pub carrier_timeout: bool,
    pub payment_timeout: bool,
}

#[derive(Clone, Model)]
#[table = "accounts"]
pub struct Account {
    #[key]
    #[auto]
    pub id: AccountId,
    #[unique]
    pub email: String,
    pub name: String,
    pub password_hash: String,
    pub disabled_at: Option<Timestamp>,
}

impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Account")
            .field("id", &self.id)
            .field("email", &self.email)
            .field("name", &self.name)
            .field("password_hash", &"[REDACTED]")
            .field("disabled_at", &self.disabled_at)
            .finish()
    }
}

#[derive(Debug, Clone, Model)]
#[table = "memberships"]
#[unique(tenant_id, account_id)]
pub struct Membership {
    #[key]
    #[auto]
    pub id: MembershipId,
    pub tenant_id: TenantId,
    #[index]
    pub account_id: AccountId,
    pub role: Role,
}

#[derive(Debug, Clone, Model)]
#[table = "shipments"]
#[unique(tenant_id, reference)]
pub struct Shipment {
    #[key]
    #[auto]
    pub id: ShipmentId,
    pub tenant_id: TenantId,
    pub reference: String,
    pub status: ShipmentStatus,
    #[unique]
    pub tracking_number: String,
    #[unique]
    pub order_id: OrderId,
    #[version]
    pub version: u64,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "invoices"]
#[unique(tenant_id, reference)]
pub struct Invoice {
    #[key]
    #[auto]
    pub id: InvoiceId,
    pub tenant_id: TenantId,
    pub reference: String,
    pub status: InvoiceStatus,
    pub total_cents: i64,
    #[unique]
    pub shipment_id: ShipmentId,
    #[version]
    pub version: u64,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "orders"]
#[unique(tenant_id, reference)]
pub struct MerchantOrder {
    #[key]
    #[auto]
    pub id: OrderId,
    pub tenant_id: TenantId,
    pub reference: String,
    pub destination: String,
    pub grams: i64,
    pub length_cm: i64,
    pub width_cm: i64,
    pub height_cm: i64,
    pub revision: i64,
    pub state: String,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "quotes"]
pub struct Quote {
    #[key]
    #[auto]
    pub id: QuoteId,
    pub tenant_id: TenantId,
    pub order_id: OrderId,
    pub revision: i64,
    pub service: String,
    pub cents: i64,
    pub expires_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "purchases"]
#[unique(order_id, revision)]
pub struct Purchase {
    #[key]
    #[auto]
    pub id: i64,
    pub tenant_id: TenantId,
    pub order_id: OrderId,
    pub revision: i64,
    pub quote_id: QuoteId,
    pub cents: i64,
    pub operation: String,
}

#[derive(Debug, Clone, Model)]
#[table = "pickups"]
pub struct Pickup {
    #[key]
    #[auto]
    pub id: i64,
    pub tenant_id: TenantId,
    #[unique]
    pub shipment_id: ShipmentId,
    pub booked_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "observations"]
#[unique(tenant_id, event)]
pub struct Observation {
    #[key]
    #[auto]
    pub id: i64,
    pub tenant_id: TenantId,
    pub shipment_id: ShipmentId,
    pub event: String,
    pub stage: ShipmentStatus,
    pub advanced: bool,
    pub occurred_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "charges"]
pub struct Charge {
    #[key]
    #[auto]
    pub id: i64,
    pub tenant_id: TenantId,
    #[unique]
    pub invoice_id: InvoiceId,
    pub cents: i64,
    pub operation: String,
}

#[derive(Debug, Clone, Model)]
#[table = "refunds"]
pub struct Refund {
    #[key]
    #[auto]
    pub id: i64,
    pub tenant_id: TenantId,
    pub invoice_id: InvoiceId,
    pub cents: i64,
    #[unique]
    pub operation: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum OperationState {
    Pending,
    Applied,
    Suppressed,
}

#[derive(Debug, Clone, Model)]
#[table = "operations"]
pub struct Operation {
    #[key]
    #[auto]
    pub id: i64,
    pub tenant_id: TenantId,
    #[unique]
    pub operation: String,
    pub kind: String,
    pub job_id: i64,
    pub state: OperationState,
    pub timeout: bool,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "provider_receipts"]
pub struct ProviderReceipt {
    #[key]
    #[auto]
    pub id: i64,
    pub tenant_id: TenantId,
    #[unique]
    pub operation: String,
    pub accepted_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "ledger"]
pub struct Ledger {
    #[key]
    #[auto]
    pub id: i64,
    pub tenant_id: TenantId,
    #[unique]
    pub operation: String,
    pub invoice_id: InvoiceId,
    pub cents: i64,
    pub occurred_at: Timestamp,
    pub projected: bool,
}

#[derive(Debug, Clone, Model)]
#[table = "audit"]
pub struct Audit {
    #[key]
    #[auto]
    pub id: i64,
    pub tenant_id: TenantId,
    pub action: String,
    pub occurred_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "settlements"]
pub struct Settlement {
    #[key]
    #[auto]
    pub id: i64,
    pub tenant_id: TenantId,
    #[unique]
    pub event_id: i64,
    pub invoice_id: InvoiceId,
    pub cents: i64,
    pub occurred_at: Timestamp,
}

fn primary_models() -> toasty::ModelSet {
    toasty::models!(
        Tenant,
        Account,
        Membership,
        Shipment,
        Invoice,
        MerchantOrder,
        Quote,
        Purchase,
        Pickup,
        Observation,
        Charge,
        Refund,
        Operation,
        ProviderReceipt,
        Ledger,
        Audit
    )
}
fn analytics_models() -> toasty::ModelSet {
    toasty::models!(Settlement)
}
pub const PRIMARY_SCHEMA: cadre::Schema = cadre::Schema::postgres(primary_models, MAIN);
pub const ANALYTICS_SCHEMA: cadre::Schema = cadre::Schema::postgres(analytics_models, ANALYTICS);

pub struct AnalyticsDb;
impl define::Database for AnalyticsDb {
    const NAME: &'static str = "analytics";
}

const MAIN: MigrationSet = MigrationSet::new(&[
    MigrationFile::new(
        1,
        "initial",
        include_str!("../migrations/main/0001_initial.sql"),
    ),
    MigrationFile::new(
        2,
        "operation_state",
        include_str!("../migrations/main/0002_operation_state.sql"),
    ),
]);

const ANALYTICS: MigrationSet = MigrationSet::new(&[MigrationFile::new(
    1,
    "initial",
    include_str!("../migrations/analytics/0001_initial.sql"),
)]);

impl cadre::TenantOwned for Invoice {
    type Id = InvoiceId;
    type Tenant = TenantId;

    fn in_tenant(
        tenant: Self::Tenant,
        id: Self::Id,
    ) -> toasty::stmt::Query<toasty::stmt::List<Self>> {
        toasty::stmt::Query::all()
            .filter(Self::fields().tenant_id().eq(tenant))
            .filter(Self::fields().id().eq(id))
    }
}

impl cadre::TenantOwned for Shipment {
    type Id = ShipmentId;
    type Tenant = TenantId;

    fn in_tenant(
        tenant: Self::Tenant,
        id: Self::Id,
    ) -> toasty::stmt::Query<toasty::stmt::List<Self>> {
        toasty::stmt::Query::all()
            .filter(Self::fields().tenant_id().eq(tenant))
            .filter(Self::fields().id().eq(id))
    }
}
