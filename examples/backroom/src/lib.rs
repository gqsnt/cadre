//! Backroom reference app built on the Cadre facade.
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
pub use handlers::order_receipt;
pub use jobs::{ArchiveOrder, MailConfig, MailProvider, MailQueue};

use std::{path::Path, sync::Arc};

use cadre::{ErrorMapper, ScheduleExpr, prelude::*};
use jiff::SignedDuration;

use crate::{
    auth::{BackroomAuth, SESSION_COOKIE_BASE},
    handlers::BackroomError,
    jobs::{BackroomDelegatedAuth, NotifyRefund, SendWelcomeEmail},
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
    connect_file_with_auto_schema(path, true).await
}

/// Opens Backroom's SQLite database, with optional first-start schema creation.
pub async fn connect_file_with_auto_schema(
    path: &Path,
    auto_schema: bool,
) -> toasty::Result<toasty::Db> {
    let models = with_framework_models(toasty::models!(crate::*))
        .expect("Backroom models must merge cleanly with Cadre framework models");
    let url = format!("sqlite://{}", path.display());
    let mut db = toasty::Db::builder().models(models).connect(&url).await?;
    if auto_schema {
        let initialized = toasty::sql::query(
            "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'orders'",
        )
        .exec(&mut db)
        .await?;
        if initialized.is_empty() {
            db.push_schema().await?;
        }
    }
    Ok(db)
}

/// Builds Backroom in the test profile with the system clock and a fresh mail provider.
pub fn build_app(db: Db) -> App {
    build_app_with(db, Profile::Test, None, MailProvider::new())
}

/// Builds Backroom for tests or development with an optional clock override.
pub fn build_app_with(
    db: Db,
    profile: Profile,
    clock: Option<Arc<dyn Clock>>,
    mail: MailProvider,
) -> App {
    let origin = match profile {
        Profile::Test => "https://backroom.test",
        Profile::Development => "http://127.0.0.1:3000",
        Profile::Production => panic!("use build_app_from_config for production"),
    };
    let mut config = Config::test().with_queue(
        MailQueue::NAME,
        QueueConfig {
            concurrency: 2,
            lease_duration_secs: 60,
            ..QueueConfig::default()
        },
    );
    config.profile = profile;
    config.app.profile = Some(profile);
    config.app.name = "backroom".into();
    config.app.public_origin = Some(origin.into());
    config.auth.cookie_base = Some(SESSION_COOKIE_BASE.into());
    build_app_from_config(db, config, clock, mail).expect("valid Backroom test configuration")
}

/// Builds Backroom with loaded settings and an optional clock override.
pub fn build_app_from_config(
    db: Db,
    config: Config,
    clock: Option<Arc<dyn Clock>>,
    mail: MailProvider,
) -> cadre::Result<cadre::App> {
    let delegated_auth = BackroomDelegatedAuth::new(db.clone());
    let app = App::from_config_with_db(config, db);
    let app = match clock {
        Some(clock) => app.shared_clock(clock),
        None => app,
    };
    app.auth_from_config(BackroomAuth::new)
        .error_mapper(BackroomErrorMapper)
        .service(mail)
        .queue::<DefaultQueue>()
        .queue::<MailQueue>()
        .jobs(|jobs| {
            jobs.register::<NotifyRefund>()
                .register::<SendWelcomeEmail>()
                .register::<ArchiveOrder>()
        })
        .delegated_auth::<BackroomAuth, _>(delegated_auth)
        .cron(|cron| {
            cron.flash_purge(
                ScheduleExpr::every(SignedDuration::from_mins(15))
                    .expect("valid flash purge interval"),
            )
        })
        .routes(AppRoutes::new())
        .build()
        .map_err(Into::into)
}
