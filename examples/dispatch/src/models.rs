//! Toasty models and database markers for Dispatch.

use std::fmt;

use cadre::{Database, DatabaseDriver, MigrationFile, MigrationSet};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::{Embed, Model};

cadre::id_types!(
    TenantId,
    AccountId,
    MembershipId,
    ShipmentId,
    InvoiceId,
    SessionId,
    ApiKeyId,
    TelemetryEventId,
    DailyMetricId,
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum Role {
    Owner,
    Ops,
    Viewer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum ShipmentStatus {
    Pending,
    Labeled,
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
    pub tracking_number: Option<String>,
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
    #[version]
    pub version: u64,
    pub created_at: Timestamp,
}

#[derive(Clone, Model)]
#[table = "dispatch_sessions"]
pub struct DispatchSessionRow {
    #[key]
    #[auto]
    pub id: SessionId,
    #[unique]
    pub token_hash: String,
    #[index]
    pub account_id: AccountId,
    pub csrf_token: String,
    pub auth_hash: String,
    pub device_fingerprint: String,
    pub user_agent: String,
    pub replaced_by: Option<String>,
    pub reauth_at: Option<Timestamp>,
    #[index]
    pub expires_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

#[derive(Clone, Model)]
#[table = "dispatch_api_keys"]
#[index(tenant_id, label)]
pub struct DispatchApiKeyRow {
    #[key]
    #[auto]
    pub id: ApiKeyId,
    pub tenant_id: Option<TenantId>,
    #[index]
    pub account_id: AccountId,
    pub label: String,
    #[unique]
    pub token_hash: String,
    pub scopes_json: String,
    pub expires_at: Option<Timestamp>,
    pub revoked_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "telemetry_events"]
#[index(tenant_id, occurred_at)]
pub struct TelemetryEvent {
    #[key]
    #[auto]
    pub id: TelemetryEventId,
    pub tenant_id: TenantId,
    pub name: String,
    pub payload_json: String,
    pub occurred_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "daily_metrics"]
#[unique(tenant_id, day)]
pub struct DailyMetric {
    #[key]
    #[auto]
    pub id: DailyMetricId,
    pub tenant_id: TenantId,
    /// UTC calendar date in YYYY-MM-DD format.
    pub day: String,
    pub shipment_count: i64,
    pub revenue_cents: i64,
}

pub const PRIMARY_SCHEMA: cadre::Schema = cadre::Schema {
    models: || {
        toasty::models!(
            Tenant,
            Account,
            Membership,
            Shipment,
            Invoice,
            DispatchSessionRow,
            DispatchApiKeyRow
        )
    },
    migrations: |driver| match driver {
        DatabaseDriver::Sqlite => MAIN_SQLITE,
        DatabaseDriver::Postgres => MAIN_POSTGRES,
        DatabaseDriver::Mysql => MigrationSet::default(),
    },
};

pub struct AnalyticsDb;

impl Database for AnalyticsDb {
    const NAME: &'static str = "analytics";

    fn models() -> toasty::ModelSet {
        toasty::models!(TelemetryEvent, DailyMetric)
    }

    fn migrations(driver: DatabaseDriver) -> MigrationSet {
        match driver {
            DatabaseDriver::Sqlite => ANALYTICS_SQLITE,
            DatabaseDriver::Postgres => ANALYTICS_POSTGRES,
            DatabaseDriver::Mysql => MigrationSet::default(),
        }
    }
}

const MAIN_SQLITE: MigrationSet = MigrationSet::new(&[
    MigrationFile::new(
        1,
        "initial",
        include_str!("../migrations/main/0001_initial.sql"),
    ),
    MigrationFile::new(
        2,
        "api_key_tenant",
        include_str!("../migrations/main/0002_api_key_tenant.sql"),
    ),
]);

const MAIN_POSTGRES: MigrationSet = MigrationSet::new(&[
    MigrationFile::new(
        1,
        "initial",
        include_str!("../migrations/main_postgres/0001_initial.sql"),
    ),
    MigrationFile::new(
        2,
        "api_key_tenant",
        include_str!("../migrations/main_postgres/0002_api_key_tenant.sql"),
    ),
]);

const ANALYTICS_SQLITE: MigrationSet = MigrationSet::new(&[MigrationFile::new(
    1,
    "initial",
    include_str!("../migrations/analytics/0001_initial.sql"),
)]);

const ANALYTICS_POSTGRES: MigrationSet = MigrationSet::new(&[MigrationFile::new(
    1,
    "initial",
    include_str!("../migrations/analytics_postgres/0001_initial.sql"),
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
