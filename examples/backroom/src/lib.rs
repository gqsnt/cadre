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
pub use jobs::{ArchiveOrder, MailQueue};

use std::{path::Path, sync::Arc};

use cadre::{
    ErrorMapper, PasswordHasher, ScheduleExpr, Secret, SignedUrlConfig,
    auth::{PasswordHasherConfig, SignedUrlKeyRing},
    prelude::*,
};
use jiff::SignedDuration;

use crate::{
    auth::{BackroomAuth, SESSION_COOKIE_BASE},
    handlers::BackroomError,
    jobs::{BackroomDelegatedAuth, MailProvider, NotifyRefund, SendWelcomeEmail},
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
        Profile::Production => panic!("use build_production_app for production"),
    };
    let origin = PublicOrigin::parse(origin).expect("valid Backroom public origin");
    let mut key = [0; 32];
    getrandom::fill(&mut key).expect("generate Backroom's ephemeral signed URL key");

    configure_app(db, profile, clock, mail, origin, Secret::new(key)).build_or_panic()
}

/// Production signing keys and public origin. Secret values are redacted in Debug output.
#[derive(Debug)]
pub struct ProductionKeys {
    pub cursor_key: Secret<[u8; 32]>,
    pub flash_key: Secret<[u8; 32]>,
    pub signed_url_key: Secret<[u8; 32]>,
    pub public_origin: PublicOrigin,
}

/// Builds Backroom for production with persistent signing keys.
pub fn build_production_app(
    db: Db,
    keys: ProductionKeys,
    clock: Option<Arc<dyn Clock>>,
    mail: MailProvider,
) -> App {
    configure_app(
        db,
        Profile::Production,
        clock,
        mail,
        keys.public_origin,
        keys.signed_url_key,
    )
    .cursor_key(*keys.cursor_key.expose())
    .flash_key(*keys.flash_key.expose())
    .build_or_panic()
}

fn configure_app(
    db: Db,
    profile: Profile,
    clock: Option<Arc<dyn Clock>>,
    mail: MailProvider,
    public_origin: PublicOrigin,
    signed_url_key: Secret<[u8; 32]>,
) -> AppBuilder {
    let password_config = match profile {
        Profile::Test => PasswordHasherConfig::fast_for_test(),
        Profile::Development | Profile::Production => PasswordHasherConfig::default(),
    };
    let password_hasher =
        PasswordHasher::new(password_config).expect("configure Backroom password hashing");
    let signed_url_keys =
        SignedUrlKeyRing::new("k1", signed_url_key).expect("valid Backroom signed URL key ID");
    let signed_urls =
        SignedUrlConfig::new("backroom", signed_url_keys, SignedDuration::from_hours(1))
            .expect("valid Backroom signed URL configuration");
    let delegated_auth = BackroomDelegatedAuth::new(db.clone());
    let app = App::builder(db, profile);
    let app = match clock {
        Some(clock) => app.shared_clock(clock),
        None => app,
    };
    app.public_origin(public_origin)
        .signed_urls(signed_urls)
        .password_hasher(password_hasher)
        .auth(BackroomAuth::new, SESSION_COOKIE_BASE)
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
}
