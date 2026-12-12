//! Dispatch fulfillment and billing example.

pub mod auth;
pub mod extensions;
pub mod handlers;
pub mod jobs;
mod metrics;
pub mod models;
pub mod ops;
pub mod routes;
pub mod services;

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

use cadre::Priority::{High, Low, Normal};

/// Declares Dispatch's databases, services, jobs, routines, and HTTP application.
pub fn app() -> cadre::App {
    app_with_schemas(PRIMARY_SCHEMA, ANALYTICS_SCHEMA)
}

fn app_with_schemas(primary: cadre::Schema, analytics: cadre::Schema) -> cadre::App {
    cadre::app!()
        .database::<cadre::PrimaryDb>(primary)
        .database::<AnalyticsDb>(analytics)
        .service::<MailerService>()
        .service::<PaymentGateway>()
        .service::<CarrierClient>()
        .service::<FraudScorer>()
        .service::<AuditSink>()
        .concurrency::<Payments>(2, |p| {
            p.job::<ProcessPaymentWebhook>(High)
                .job::<IssueRefund>(High)
                .job::<ChargeInvoice>(Normal)
        })
        .concurrency::<Carrier>(4, |c| {
            c.job::<CreateShippingLabel>(High)
                .job::<SyncShipment>(Low)
                .max_concurrent(2)
        })
        .concurrency::<Mailer>(2, |m| {
            m.job::<SendShipmentAlert>(High)
                .job::<SendInvoiceEmail>(Normal)
        })
        .job::<CancelShipment>()
        .job::<RollupDayMetrics>()
        .max_concurrent(1)
        .routine::<TrackingSweep>()
        .routine::<DailyRollupTrigger>()
        .routine::<PruneAuditTrail>()
        .auth_managed::<DispatchIdentity>()
        .error_type::<DispatchError>()
        .extend::<DispatchHttp>()
        .routes::<AppRoutes>()
}

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod test_postgres;

#[cfg(test)]
#[path = "../tests/support/catalog_sqlite.rs"]
mod catalog_sqlite;
