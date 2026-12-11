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

pub use auth::*;
pub use extensions::*;
pub use handlers::*;
pub use jobs::*;
pub use models::*;
pub use ops::*;
pub use routes::*;
pub use services::*;

use cadre::{AuthSpec, Cron, Db, DbAuth};

/// Declares Dispatch's databases, services, job queues, schedules, and HTTP application.
pub fn app() -> cadre::Blueprint {
    cadre::blueprint!()
        .database::<MainDb>()
        .database::<AnalyticsDb>()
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
        .auth(
            AuthSpec::custom(
                (|db| DbAuth::new(db, DispatchAuth)) as fn(Db) -> DbAuth<DispatchAuth>,
            )
            .delegated(),
        )
        .extend::<DispatchHttp>()
        .routes(|boot| Ok(AppRoutes::for_profile(boot.profile())))
}
