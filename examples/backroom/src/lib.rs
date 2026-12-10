//! Backroom reference app built on the Cadre facade.
//!
pub mod auth;
pub mod cli;
pub mod handlers;
pub mod jobs;
pub mod models;
pub mod routes;

pub use auth::{
    AppAuth, ArchiveOrderAction, BackroomAuth, BackroomIdentity, BearerScopes, RefundOrder,
    SessionMeta,
};
pub use cli::BackroomCli;
pub use handlers::{login_page, order_receipt, session_reset};
pub use jobs::{ArchiveOrder, MailConfig, MailProvider, MailQueue};

use std::{path::Path, sync::Arc};

use cadre::{
    ErrorMapper, PasswordHasher, ScheduleExpr, SystemClock, auth::PasswordHasherConfig, prelude::*,
};
use jiff::SignedDuration;

use crate::{
    auth::SESSION_COOKIE_BASE,
    handlers::BackroomError,
    jobs::{NotifyRefund, SendWelcomeEmail},
    models::{Membership, Order, OrderStatus, Org, Role, User},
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

/// Backroom's primary database.
pub struct MainDb;

impl Database for MainDb {
    const NAME: &'static str = "main";

    fn models() -> toasty::ModelSet {
        // Toasty 0.11 discovers models by crate. Backroom's models all live in `models`.
        toasty::models!(crate::*)
    }

    fn migrations() -> MigrationSet {
        const INITIAL: MigrationFile =
            MigrationFile::new(1, "initial", include_str!("../migrations/0001_initial.sql"));
        MigrationSet::new(&[INITIAL])
    }
}

pub async fn connect_memory() -> toasty::Result<Db> {
    let db = connect("sqlite::memory:").await?;
    db.push_schema().await?;
    Ok(db)
}

/// Opens Backroom's SQLite database and creates the schema on first startup.
pub async fn connect_file(path: &Path) -> toasty::Result<Db> {
    connect_file_with_auto_schema(path, true).await
}

/// Opens Backroom's SQLite database, with optional first-start schema creation.
pub async fn connect_file_with_auto_schema(path: &Path, auto_schema: bool) -> toasty::Result<Db> {
    let db = connect(&format!("sqlite://{}", path.display())).await?;
    if auto_schema {
        MainDb::migrations().apply(&db).await?;
    }
    Ok(db)
}

async fn connect(url: &str) -> toasty::Result<Db> {
    let models = with_framework_models(MainDb::models()).expect("distinct Backroom model IDs");
    Db::builder().models(models).connect(url).await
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
    configure_app(App::from_config_with_db(config, db), profile, mail)
        .shared_clock(clock.unwrap_or_else(|| Arc::new(SystemClock)))
        .build_or_panic()
}

/// Builds Backroom with loaded settings and an optional clock override.
pub async fn build_app_from_config(
    config: Config,
    clock: Option<Arc<dyn Clock>>,
    mail: MailProvider,
) -> Result<App> {
    let profile = config.profile;
    configure_app(App::from_config(config).database::<MainDb>(), profile, mail)
        .shared_clock(clock.unwrap_or_else(|| Arc::new(SystemClock)))
        .build()
        .await
        .map_err(Into::into)
}

fn configure_app<const OPEN_DATABASES: bool>(
    app: AppBuilder<OPEN_DATABASES>,
    profile: Profile,
    mail: MailProvider,
) -> AppBuilder<OPEN_DATABASES> {
    app.auth_managed::<BackroomIdentity>()
        .error_mapper(BackroomErrorMapper)
        .seeder(|app| seed_demo(app.db(), app.clock().now_utc()))
        .service(mail)
        .queue::<DefaultQueue>()
        .queue::<MailQueue>()
        .jobs(|jobs| {
            jobs.register::<NotifyRefund>()
                .register::<SendWelcomeEmail>()
                .register::<ArchiveOrder>()
        })
        .cron(|cron| {
            let interval =
                ScheduleExpr::every(SignedDuration::from_mins(15)).expect("valid purge interval");
            cron.flash_purge(interval.clone())
                .idempotency_purge(interval)
        })
        .routes(AppRoutes::for_profile(profile))
}

async fn seed_demo(mut db: Db, now: jiff::Timestamp) -> Result<()> {
    const ORG_NAME: &str = "Backroom Demo";
    const ADMIN_EMAIL: &str = "admin@backroom.test";
    const ORDER_REFERENCE: &str = "DEMO-1001";

    let mut tx = begin_write_raw(&mut db).await?;
    let org = match Org::filter(Org::fields().name().eq(ORG_NAME))
        .first()
        .exec(&mut tx)
        .await?
    {
        Some(org) => org,
        None => Org::create().name(ORG_NAME).exec(&mut tx).await?,
    };
    let admin = match User::filter(User::fields().email().eq(ADMIN_EMAIL))
        .first()
        .exec(&mut tx)
        .await?
    {
        Some(user) => user,
        None => {
            let hasher = PasswordHasher::new(PasswordHasherConfig::default())?;
            // Demo credentials are installed only by the development/test seed command.
            let password_hash = hasher.hash_password("backroom-demo").await?;
            User::create()
                .email(ADMIN_EMAIL)
                .name("Demo Admin")
                .password_hash(password_hash)
                .exec(&mut tx)
                .await?
        }
    };
    let membership = Membership::filter(Membership::fields().org_id().eq(org.id))
        .filter(Membership::fields().user_id().eq(admin.id));
    if membership.first().exec(&mut tx).await?.is_none() {
        Membership::create()
            .org_id(org.id)
            .user_id(admin.id)
            .role(Role::Admin)
            .exec(&mut tx)
            .await?;
    }
    let order = Order::filter(Order::fields().org_id().eq(org.id))
        .filter(Order::fields().reference().eq(ORDER_REFERENCE));
    if order.first().exec(&mut tx).await?.is_none() {
        Order::create()
            .org_id(org.id)
            .reference(ORDER_REFERENCE)
            .status(OrderStatus::Paid)
            .total_cents(1_000)
            .version(1)
            .created_at(now)
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}
