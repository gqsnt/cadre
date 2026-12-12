//! Dispatch fulfillment and billing example.

mod audit;
pub mod auth;
pub mod extensions;
pub mod handlers;
pub mod jobs;
mod metrics;
pub mod models;
pub mod ops;
pub mod routes;
pub mod services;
mod shipping;

pub use auth::{
    ApproveRefund, CancelShipmentAction, CreateShipmentAction, DeviceSessionMeta, DispatchIdentity,
    DispatchScopes, ReadAnalyticsAction,
};
pub use extensions::{
    AuditErrorObserver, AuditFlashObserver, BillingRefundScope, BrandedHtmlErrorRenderer,
    CarrierErrorMapper, CarrierGatewayError, DispatchError, DispatchHttp, ObservingRateLimiter,
};
pub use handlers::{
    AnalyticsMetric, LoginForm, RefundInput, RefundReceipt, ShipmentInput, ShipmentReceipt,
    api_create_shipment, api_refund_invoice, api_tenant_analytics, login_page, login_submit,
    logout, payment_webhook, shipment_create_form, shipment_label, shipments_index,
};
pub use jobs::{
    CancelShipment, Carrier, ChargeInvoice, CreateShippingLabel, DailyRollupTrigger, IssueRefund,
    Mailer, Payments, ProcessPaymentWebhook, PruneAuditTrail, RollupDayMetrics, SendInvoiceEmail,
    SendShipmentAlert, SyncShipment, TrackingSweep,
};
pub use models::{
    ANALYTICS_SCHEMA, Account, AccountId, AnalyticsDb, DailyMetric, DailyMetricId, Invoice,
    InvoiceId, InvoiceStatus, Membership, MembershipId, PRIMARY_SCHEMA, Role, Shipment, ShipmentId,
    ShipmentStatus, TelemetryEvent, TelemetryEventId, Tenant, TenantId,
};
pub use ops::{audit_summary, backfill_metrics, enqueue_sync, rotate_api_key, seed_demo};
pub use routes::{AppRoutes, TenantsRoutes};
pub use services::{
    AuditConfig, AuditEvent, AuditSink, CarrierClient, CarrierConfig, CarrierLabel, FraudConfig,
    FraudScorer, MailerConfig, MailerService, PaymentGateway, PaymentOperation, PaymentReceipt,
    PaymentsConfig, SentMail, TrackingStatus,
};

use audit::Audit;
use cadre::blueprint::modules::{
    Capped, Concurrency, High, JobOf, Module, Normal, PlanRoutes, RoutineOf, ServiceOf,
};
use shipping::Shipping;

/// Declares Dispatch's databases, services, jobs, routines, and HTTP application.
pub fn app() -> cadre::App {
    app_with_schemas(PRIMARY_SCHEMA, ANALYTICS_SCHEMA)
}

fn app_with_schemas(primary: cadre::Schema, analytics: cadre::Schema) -> cadre::App {
    let app = cadre::app!()
        .plan()
        .database::<cadre::PrimaryDb>(primary)
        .database::<AnalyticsDb>(analytics)
        .root::<SharedServices>()
        .root::<Billing>();
    let app = app.module::<Shipping>();
    let app = app
        .root::<Notifications>()
        .root::<Reporting>()
        .module::<Audit>();
    app.auth_managed::<DispatchIdentity>()
        .error_type::<DispatchError>()
        .extend::<DispatchHttp>()
        .routes::<AppRoutes>()
}

struct SharedServices;

impl Module for SharedServices {
    type Registrations = (
        ServiceOf<MailerService>,
        ServiceOf<PaymentGateway>,
        ServiceOf<FraudScorer>,
    );
}

struct Billing;

impl Module for Billing {
    type Registrations = Concurrency<
        Payments,
        2,
        (
            High<ProcessPaymentWebhook>,
            High<IssueRefund>,
            Normal<ChargeInvoice>,
        ),
    >;
}

struct Notifications;

impl Module for Notifications {
    type Registrations =
        Concurrency<Mailer, 2, (High<SendShipmentAlert>, Normal<SendInvoiceEmail>)>;
}

struct Reporting;

impl Module for Reporting {
    type Registrations = (
        Capped<JobOf<RollupDayMetrics>, 1>,
        RoutineOf<DailyRollupTrigger>,
    );
}

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod test_postgres;

#[cfg(test)]
#[path = "../tests/support/catalog_sqlite.rs"]
mod catalog_sqlite;

#[cfg(test)]
#[path = "../tests/support/composition.rs"]
mod composition;
