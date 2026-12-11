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
    AnalyticsQueue, CancelShipment, ChargeInvoice, CreateShippingLabel, CriticalQueue,
    DefaultQueue, IssueRefund, NotificationsQueue, ProcessPaymentWebhook, PruneAuditTrail,
    RollupDailyMetrics, SendInvoiceEmail, SendShipmentAlert, SyncCarrierTracking,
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

use cadre::{Housekeeping, On};

/// Queue placement for every Dispatch job.
pub type DispatchWork = (
    On<DefaultQueue, (CreateShippingLabel, SyncCarrierTracking, CancelShipment)>,
    On<CriticalQueue, (ChargeInvoice, ProcessPaymentWebhook, IssueRefund)>,
    On<NotificationsQueue, (SendInvoiceEmail, SendShipmentAlert)>,
    On<AnalyticsQueue, (RollupDailyMetrics, PruneAuditTrail)>,
);

/// Declares Dispatch's databases, services, job queues, schedules, and HTTP application.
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
        .work::<DispatchWork>(Housekeeping::Enabled)
        .auth_managed::<DispatchIdentity>()
        .error_type::<DispatchError>()
        .extend::<DispatchHttp>()
        .routes(|_| Ok(AppRoutes::new()))
}

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod test_postgres;

#[cfg(test)]
#[path = "../tests/support/catalog_sqlite.rs"]
mod catalog_sqlite;
