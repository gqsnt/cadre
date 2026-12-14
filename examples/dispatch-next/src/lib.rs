//! Dispatch • merchant fulfillment desk.
#![recursion_limit = "512"]
pub mod assets;
pub mod auth;
pub mod button;
mod domain;
pub mod extensions;
mod handlers;
mod jobs;
pub mod models;
mod ops;
mod pages;
mod routes;
pub mod services;

pub use auth::*;
use cadre::prelude::*;
pub use extensions::*;
use jobs::*;
pub use models::*;
pub use ops::*;
pub use routes::AppRoutes;
pub use services::*;

pub fn app() -> cadre::App {
    cadre::app!()
        .database::<PrimaryDb>(PRIMARY_SCHEMA)
        .database::<AnalyticsDb>(ANALYTICS_SCHEMA)
        .register::<(
            Service<Provider>,
            Service<AuditSink>,
            Service<FraudScorer>,
            Concurrency<Carrier, 3, (High<Buy>, Normal<SyncShipment>)>,
            Concurrency<Payments, 2, (High<IssueRefund>, Normal<Payment>)>,
            Capped<Job<Project>, 1>,
        )>()
        .routine::<Sweep>(Cadence::every_minutes(5))
        .auth_managed::<DispatchIdentity>()
        .error_type::<DispatchError>()
        .extend::<DispatchHttp>()
        .routes::<AppRoutes>()
}
