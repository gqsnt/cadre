//! Backroom reference app adopting Cadre modules one at a time.
//!
//! Currently on **Module #1 (`cadre-route`), Module #2 (`cadre-auth`), Module #3 (`cadre-forms`),
//! Module #4 (`cadre-data`), and Module #5 (`cadre-jobs`)**: typed path scopes, compile-time checked URLs/links/forms/redirects, reusable
//! double-mounted `OrdersRoutes`, deny-by-default route policies, explicit
//! session/bearer guards, constant-time CSRF with `_csrf` stripping, unforgeable
//! single-step transactional authorization proofs, `Validated<T>` input proofs & extractors,
//! format-aware `ErrorLayer` (HTML + RFC 9457 Problem Details + 500 redaction),
//! guarded `Data` / `Tx` transactions with active-tx escape guard, proof-bound tenant SQL/CAS,
//! transactional outbox persistence (`cadre_outbox`), bound HMAC cursor pagination,
//! delegated jobs, durable cron, and supervised shutdown
//! over Topcoat 0.12.1 + Toasty 0.11.0.

pub mod auth;
pub mod handlers;
pub mod jobs;
pub mod models;
pub mod routes;

pub use auth::ArchiveOrderAction;
pub use jobs::ArchiveOrder;

use std::path::Path;

use cadre_auth::{Clock, Profile, SystemClock};
use cadre_data::{CadreApp, with_framework_models};
use cadre_forms::{ErrorMapper, Problem};
use cadre_jobs::{CadreAppJobsExt, JobRegistry, Secret, SupervisorHandle};
use topcoat::{Error, context::Cx, router::Router};

use crate::{
    auth::{BackroomAuth, SESSION_COOKIE_BASE},
    handlers::BackroomError,
    jobs::{MailProvider, build_job_registry},
    routes::AppRoutes,
};

struct BackroomErrorMapper;

impl ErrorMapper for BackroomErrorMapper {
    fn map(&self, _cx: &Cx, error: &Error) -> Option<Problem> {
        match error.downcast_ref::<BackroomError>()? {
            BackroomError::EmailTaken => Some(
                Problem::unprocessable("email_taken", "Validation failed")
                    .with_field_error("email", "This email is already registered"),
            ),
            BackroomError::InvalidCredentials => Some(Problem::unprocessable(
                "invalid_credentials",
                "Email or password is wrong",
            )),
            BackroomError::RefundExceedsTotal => Some(Problem::conflict(
                "refund_exceeds_total",
                "Refund exceeds order total",
            )),
            BackroomError::OrderConflict => Some(Problem::conflict(
                "order_conflict",
                "Concurrent order update detected",
            )),
        }
    }
}

pub async fn connect_memory() -> toasty::Result<toasty::Db> {
    let models = with_framework_models(toasty::models!(crate::*))
        .expect("Backroom models must merge cleanly with Cadre framework models");
    let db = toasty::Db::builder()
        .models(models)
        .connect("sqlite::memory:")
        .await?;
    db.push_schema().await?;
    Ok(db)
}

/// Opens Backroom's SQLite database and creates the schema on first startup.
pub async fn connect_file(path: &Path) -> toasty::Result<toasty::Db> {
    let models = with_framework_models(toasty::models!(crate::*))
        .expect("Backroom models must merge cleanly with Cadre framework models");
    let url = format!("sqlite://{}", path.display());
    let mut db = toasty::Db::builder().models(models).connect(&url).await?;
    let initialized =
        toasty::sql::query("SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'orders'")
            .exec(&mut db)
            .await?;
    if initialized.is_empty() {
        db.push_schema().await?;
    }
    Ok(db)
}

/// Builds Backroom in `Profile::Test` using [`CadreApp`] (ephemeral signing keys allowed in
/// Test/Development; all 6 startup checks run automatically inside `build_or_panic`).
pub fn build_app(db: toasty::Db) -> (Router, AppRoutes) {
    build_app_with(db, Profile::Test, SystemClock)
}

/// Builds Backroom with explicit `profile` and `clock`.
///
/// Note: in `Profile::Production`, `CadreApp` refuses to boot with ephemeral random keys —
/// use [`build_production_app`] with persistent secret keys loaded from your environment.
pub fn build_app_with<C: Clock + Clone>(
    db: toasty::Db,
    profile: Profile,
    clock: C,
) -> (Router, AppRoutes) {
    let (router, routes, _supervisor, _jobs) =
        build_app_with_runtime(db, profile, clock, MailProvider::new());
    (router, routes)
}

/// Builds Backroom returning the full runtime bundle (`Router`, `AppRoutes`, `SupervisorHandle`,
/// and registered `JobRegistry`) wired with `MailProvider` and explicit `/livez` + `/readyz`.
pub fn build_app_with_runtime<C: Clock + Clone>(
    db: toasty::Db,
    profile: Profile,
    clock: C,
    mail: MailProvider,
) -> (Router, AppRoutes, SupervisorHandle, JobRegistry) {
    build_runtime(
        CadreApp::new(db.clone(), profile).with_clock(clock),
        db,
        mail,
    )
}

/// Persistent production signing keys with redacted debug output.
#[derive(Debug)]
pub struct ProductionKeys {
    pub cursor_key: Secret<[u8; 32]>,
    pub flash_key: Secret<[u8; 32]>,
}

/// Builds Backroom for `Profile::Production` with persistent cursor and flash keys.
pub fn build_production_app(db: toasty::Db, keys: ProductionKeys) -> (Router, AppRoutes) {
    let (router, routes, _, _) =
        build_production_app_with_runtime(db, keys, SystemClock, MailProvider::new());
    (router, routes)
}

/// Builds Backroom's production router, routes, supervisor handle, and job registry.
pub fn build_production_app_with_runtime<C: Clock + Clone>(
    db: toasty::Db,
    keys: ProductionKeys,
    clock: C,
    mail: MailProvider,
) -> (Router, AppRoutes, SupervisorHandle, JobRegistry) {
    let app = CadreApp::new(db.clone(), Profile::Production)
        .with_clock(clock)
        .with_cursor_key(*keys.cursor_key.expose())
        .with_flash_key(*keys.flash_key.expose());
    build_runtime(app, db, mail)
}

fn build_runtime<C: Clock + Clone>(
    app: CadreApp<C>,
    db: toasty::Db,
    mail: MailProvider,
) -> (Router, AppRoutes, SupervisorHandle, JobRegistry) {
    let routes = AppRoutes::new();
    let supervisor = SupervisorHandle::new();
    let jobs =
        build_job_registry(db.clone(), mail).expect("Backroom JobRegistry must configure cleanly");
    let router = app
        .with_auth(BackroomAuth::new, SESSION_COOKIE_BASE)
        .with_error_mapper(BackroomErrorMapper)
        .with_jobs(jobs.clone())
        .with_supervisor(supervisor.clone())
        .routes(routes.clone())
        .build_or_panic();
    (router, routes, supervisor, jobs)
}
