//! Dispatch fulfillment and billing example.
//!
//! Producers can enqueue shipping work in their transaction.
//!
//! ```
//! use cadre::prelude::*;
//! use dispatch::{CreateShippingLabel, ShipmentId, TenantId};
//!
//! async fn submit(tx: &mut Tx<'_>, labels: Job<CreateShippingLabel>,
//!                 tenant_id: TenantId, shipment_id: ShipmentId) -> Result<()> {
//!     labels.enqueue(tx, CreateShippingLabel { tenant_id: Some(tenant_id), shipment_id }).await?;
//!     Ok(())
//! }
//! ```
//!
//! Shipping owns the carrier adapter.
//!
//! ```compile_fail,E0432
//! use dispatch::CarrierClient;
//! ```
//!
//! ```compile_fail,E0432
//! use dispatch::services::CarrierClient;
//! ```
//!
//! ```compile_fail,E0603
//! use dispatch::shipping::carrier::CarrierClient;
//! ```
//!
//! Projecting a worker's inputs confers no access to carrier operations.
//!
//! ```compile_fail,E0624
//! use dispatch::{CreateShippingLabel, ShipmentId};
//! fn bypass(input: <CreateShippingLabel as cadre::define::Job>::Inputs, id: ShipmentId) {
//!     let _ = input.create_label_idempotent("key", id);
//! }
//! ```
//!
//! ```compile_fail,E0624
//! use dispatch::SyncShipment;
//! fn bypass(input: <SyncShipment as cadre::define::Job>::Inputs) {
//!     let _ = input.0.sync_tracking("number");
//! }
//! ```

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
    ApproveRefund, CancelShipmentAction, CreateShipmentAction, DeviceSessionMeta, DispatchAuth,
    DispatchIdentity, DispatchScopes, ReadAnalyticsAction,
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
    CancelShipment, ChargeInvoice, CreateShippingLabel, DailyRollupTrigger, IssueRefund, Mailer,
    Payments, ProcessPaymentWebhook, PruneAuditTrail, RollupDayMetrics, SendInvoiceEmail,
    SendShipmentAlert, SyncShipment,
};
pub use models::{
    ANALYTICS_SCHEMA, Account, AccountId, AnalyticsDb, DailyMetric, DailyMetricId, Invoice,
    InvoiceId, InvoiceStatus, Membership, MembershipId, PRIMARY_SCHEMA, Role, Shipment, ShipmentId,
    ShipmentStatus, TelemetryEvent, TelemetryEventId, Tenant, TenantId,
};
pub use ops::{audit_summary, backfill_metrics, enqueue_sync, rotate_api_key, seed_demo};
pub use routes::{AppRoutes, TenantsRoutes};
pub use services::{
    AuditConfig, AuditEvent, AuditSink, FraudConfig, FraudScorer, MailerConfig, MailerService,
    PaymentGateway, PaymentOperation, PaymentReceipt, PaymentsConfig, SentMail,
};

use audit::Audit;
use cadre::{
    Cadence, Capped, Concurrency, High, Job, Normal, RouteSet, RouteWebhookExt, Service, define,
};
use shipping::Shipping;

/// Declares Dispatch's databases, services, jobs, routines, and HTTP application.
pub fn app() -> cadre::App {
    app_with_schemas(PRIMARY_SCHEMA, ANALYTICS_SCHEMA)
}

fn app_with_schemas(primary: cadre::Schema, analytics: cadre::Schema) -> cadre::App {
    let app = cadre::app!()
        .database::<cadre::PrimaryDb>(primary)
        .database::<AnalyticsDb>(analytics)
        .module::<Billing>();
    let app = app.module::<Shipping>();
    let app = app
        .module::<Notifications>()
        .module::<Reporting>()
        .module::<Audit>();
    app.routine::<shipping::TrackingSweep>(Cadence::every_minutes(5))
        .routine::<DailyRollupTrigger>(Cadence::daily_at(2, 0, "America/New_York"))
        .routine::<PruneAuditTrail>(Cadence::daily_at(3, 0, "Europe/Paris"))
        .auth_managed::<DispatchIdentity>()
        .error_type::<DispatchError>()
        .extend::<DispatchHttp>()
        .bind_routes(|r: AppRoutes| {
            let cors = crate::routes::portal_cors();
            RouteSet::new(&r.root)
                .mount(r.health.clone().public())
                .mount(r.login())
                .mount(r.login_submit())
                .mount(r.logout())
                .mount(r.tenants.clone())
                .mount(r.create_shipment(cors.clone()))
                .mount(r.api_refund_invoice(cors))
                .mount(r.api_tenant_analytics())
                .mount(
                    r.payment_webhook()
                        .webhook_from(PaymentGateway::webhook_verifier),
                )
        })
}

struct Billing;

impl define::Module for Billing {
    type Registrations = (
        Service<PaymentGateway>,
        Concurrency<
            Payments,
            2,
            (
                High<ProcessPaymentWebhook>,
                High<IssueRefund>,
                Normal<ChargeInvoice>,
            ),
        >,
    );
}

struct Notifications;

impl define::Module for Notifications {
    type Registrations = (
        Service<MailerService>,
        Concurrency<Mailer, 2, (High<SendShipmentAlert>, Normal<SendInvoiceEmail>)>,
    );
}

struct Reporting;

impl define::Module for Reporting {
    type Registrations = Capped<Job<RollupDayMetrics>, 1>;
}

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod test_postgres;

#[cfg(test)]
#[path = "../tests/support/catalog_sqlite.rs"]
mod catalog_sqlite;
