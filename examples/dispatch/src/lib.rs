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
    RollupDailyMetrics, SendInvoiceEmail, SendShipmentAlert, SyncCarrierTracking, schedules,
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

use cadre::Cron;

/// Declares Dispatch's databases, services, job queues, schedules, and HTTP application.
pub fn app() -> cadre::App {
    with_databases(PRIMARY_SCHEMA, ANALYTICS_SCHEMA)
}

pub fn postgres_app() -> cadre::App {
    with_databases(models::PG_PRIMARY, models::PG_ANALYTICS)
}

fn with_databases(main: cadre::Schema, analytics: cadre::Schema) -> cadre::App {
    cadre::app!()
        .database::<cadre::PrimaryDb>(main)
        .database::<AnalyticsDb>(analytics)
        .service::<MailerService>()
        .service::<PaymentGateway>()
        .service::<CarrierClient>()
        .service::<FraudScorer>()
        .service::<AuditSink>()
        .queue::<DefaultQueue>(|q| {
            q.job::<CreateShippingLabel>()
                .job::<SyncCarrierTracking>()
                .job::<CancelShipment>()
        })
        .queue::<CriticalQueue>(|q| {
            q.job::<ChargeInvoice>()
                .job::<ProcessPaymentWebhook>()
                .job::<IssueRefund>()
        })
        .queue::<NotificationsQueue>(|q| q.job::<SendInvoiceEmail>().job::<SendShipmentAlert>())
        .queue::<AnalyticsQueue>(|q| q.job::<RollupDailyMetrics>().job::<PruneAuditTrail>())
        .cron(Cron::housekeeping().with(jobs::schedules))
        .auth_managed::<DispatchIdentity>()
        .error_type::<DispatchError>()
        .extend::<DispatchHttp>()
        .routes(|_| Ok(AppRoutes::new()))
}
