//! Backroom reference app built on the Cadre facade.
//!
pub mod auth;
pub mod branding;
pub mod handlers;
pub mod jobs;
pub mod models;
pub mod routes;

pub use auth::{
    AppAuth, ArchiveOrderAction, BackroomAuth, BackroomIdentity, BearerScopes, RefundOrder,
    SessionMeta,
};
pub use branding::{BrandConfig, BrandService};
pub use handlers::{BackroomError, login_page, order_receipt, session_reset};
pub use jobs::{ArchiveOrder, MailConfig, MailProvider, MailQueue};

use cadre::{
    Cron, PasswordHasher,
    auth::PasswordHasherConfig,
    data::{OutboxEntry, OutboxState},
    prelude::*,
};

use crate::{
    jobs::{NotifyRefund, SendWelcomeEmail},
    models::{Membership, Order, OrderStatus, Org, Role, User},
    routes::AppRoutes,
};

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

pub fn app() -> cadre::Blueprint {
    cadre::blueprint!()
        .database::<MainDb>()
        .service::<MailProvider>()
        .service::<BrandService>()
        .queue::<DefaultQueue>(|q| q.job::<ArchiveOrder>())
        .queue::<MailQueue>(|q| q.job::<NotifyRefund>().job::<SendWelcomeEmail>())
        .cron(Cron::housekeeping())
        .auth_managed::<BackroomIdentity>()
        .error_type::<BackroomError>()
        .routes(|boot| Ok(AppRoutes::for_profile(boot.profile())))
}

/// Installs the demo organization, administrator, and order once.
pub async fn seed_demo(mut db: Db, now: jiff::Timestamp) -> Result<()> {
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

/// Requeues dead jobs whose original delivery deadlines still permit another attempt.
pub async fn reconcile_dead(mut db: Db, now: jiff::Timestamp, limit: usize) -> Result<()> {
    if limit == 0 {
        return Ok(());
    }

    let mut tx = begin_write_raw(&mut db).await?;
    let fields = OutboxEntry::fields();
    let rows = OutboxEntry::filter(fields.state().eq(OutboxState::Dead))
        .filter(
            fields
                .deadline_utc()
                .is_none()
                .or(fields.deadline_utc().gt(Some(now))),
        )
        .order_by(fields.id().asc())
        .limit(limit.min(i64::MAX as usize))
        .exec(&mut tx)
        .await?;

    for mut row in rows {
        row.update()
            .state(OutboxState::Ready)
            .attempt(1)
            .run_at(now)
            .lease_until(None)
            .last_error(None)
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}
