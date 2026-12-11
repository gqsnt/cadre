//! Dispatch fulfillment and billing example.

pub mod auth;
pub mod cli;
pub mod extensions;
pub mod handlers;
pub mod jobs;
pub mod models;
pub mod routes;
pub mod services;

pub use auth::*;
pub use cli::*;
pub use extensions::*;
pub use handlers::*;
pub use jobs::*;
pub use models::*;
pub use routes::*;
pub use services::*;

use std::sync::Arc;

use cadre::{Db, PasswordHasher, Result, auth::PasswordHasherConfig, begin_write_raw};
use jiff::{Timestamp, tz::TimeZone};

/// Assembles the Dispatch HTTP app, databases, jobs, and durable schedules.
pub fn app_builder_from_config(
    config: cadre::Config,
    services: DispatchServices,
) -> Result<cadre::ConfigAppBuilder> {
    let critical = critical_worker_config(&config)?;
    let routes = AppRoutes::new(config.profile, &services.payments);
    let route_check = routes.clone();
    Ok(cadre::App::from_config(config)
        .database::<MainDb>()
        .database::<AnalyticsDb>()
        .auth_from_config(DispatchAuth::new)
        .delegated_auth_from_db::<DispatchAuth, _, _>(DispatchAuth::new)
        .rate_limiter(Arc::new(ObservingRateLimiter::new(services.audit.clone())))
        .error_type::<DispatchError>()
        .error_mapper(CarrierErrorMapper)
        .html_error_renderer(BrandedHtmlErrorRenderer)
        .error_observer(AuditErrorObserver::new(services.audit.clone()))
        .flash_error_observer(AuditFlashObserver::new(services.audit.clone()))
        .html_unauthorized_redirect(routes.login.url_static())
        .service(services.mailer)
        .service(services.payments)
        .service(services.carrier)
        .service(services.fraud)
        .service(services.audit)
        .queue::<DefaultQueue>()
        .queue_with::<CriticalQueue>(critical)
        .queue::<NotificationsQueue>()
        .queue::<AnalyticsQueue>()
        .jobs(register_jobs)
        .cron(register_cron)
        .startup_check(move |router, errors| {
            use cadre::RouteTree;
            if let Err(error) = route_check.root_scope().verify_mounted(router) {
                errors.push(error.to_string());
            }
        })
        .seeder(|app| {
            let main = app.db_for::<MainDb>();
            let analytics = app.db_for::<AnalyticsDb>();
            let now = app.clock().now_utc();
            async move { seed_demo(main?, analytics?, now).await }
        })
        .routes(routes))
}

async fn seed_demo(mut main: Db, mut analytics: Db, now: Timestamp) -> Result<()> {
    const TENANT_NAME: &str = "Dispatch Demo";
    const OWNER_EMAIL: &str = "admin@dispatch.example";
    const SHIPMENT_REFERENCE: &str = "DEMO-SHIPMENT";
    const INVOICE_REFERENCE: &str = "DEMO-INVOICE";
    const TOTAL_CENTS: i64 = 10_000;

    let mut tx = begin_write_raw(&mut main).await?;
    let tenant = match Tenant::filter(Tenant::fields().name().eq(TENANT_NAME))
        .order_by(Tenant::fields().id().asc())
        .first()
        .exec(&mut tx)
        .await?
    {
        Some(tenant) => tenant,
        None => Tenant::create().name(TENANT_NAME).exec(&mut tx).await?,
    };
    let owner = match Account::filter(Account::fields().email().eq(OWNER_EMAIL))
        .first()
        .exec(&mut tx)
        .await?
    {
        Some(owner) => owner,
        None => {
            let hasher = PasswordHasher::new(PasswordHasherConfig::default())?;
            let hash = hasher.hash_password("dispatch-demo").await?;
            Account::create()
                .email(OWNER_EMAIL)
                .name("Dispatch Demo Owner")
                .password_hash(hash)
                .exec(&mut tx)
                .await?
        }
    };
    if Membership::filter(Membership::fields().tenant_id().eq(tenant.id))
        .filter(Membership::fields().account_id().eq(owner.id))
        .first()
        .exec(&mut tx)
        .await?
        .is_none()
    {
        Membership::create()
            .tenant_id(tenant.id)
            .account_id(owner.id)
            .role(Role::Owner)
            .exec(&mut tx)
            .await?;
    }
    if Shipment::filter(Shipment::fields().tenant_id().eq(tenant.id))
        .filter(Shipment::fields().reference().eq(SHIPMENT_REFERENCE))
        .first()
        .exec(&mut tx)
        .await?
        .is_none()
    {
        Shipment::create()
            .tenant_id(tenant.id)
            .reference(SHIPMENT_REFERENCE)
            .status(ShipmentStatus::Labeled)
            .tracking_number(Some("DSP-DEMO".to_owned()))
            .version(1)
            .created_at(now)
            .exec(&mut tx)
            .await?;
    }
    let invoice = match Invoice::filter(Invoice::fields().tenant_id().eq(tenant.id))
        .filter(Invoice::fields().reference().eq(INVOICE_REFERENCE))
        .first()
        .exec(&mut tx)
        .await?
    {
        Some(invoice) => invoice,
        None => {
            Invoice::create()
                .tenant_id(tenant.id)
                .reference(INVOICE_REFERENCE)
                .status(InvoiceStatus::Paid)
                .total_cents(TOTAL_CENTS)
                .version(1)
                .created_at(now)
                .exec(&mut tx)
                .await?
        }
    };
    tx.commit().await?;

    // Use the persisted seed date so rerunning after a partial failure fills the same row.
    let day = invoice
        .created_at
        .to_zoned(TimeZone::UTC)
        .date()
        .to_string();
    let mut tx = begin_write_raw(&mut analytics).await?;
    if DailyMetric::filter(DailyMetric::fields().tenant_id().eq(tenant.id))
        .filter(DailyMetric::fields().day().eq(&day))
        .first()
        .exec(&mut tx)
        .await?
        .is_none()
    {
        DailyMetric::create()
            .tenant_id(tenant.id)
            .day(day)
            .shipment_count(1)
            .revenue_cents(invoice.total_cents)
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use cadre::{
        Config, Database, Result, connect_database, prepare_database_schema,
        verify_migrations_applied, with_framework_models,
    };

    use super::{AnalyticsDb, MainDb};
    use crate::DispatchServices;

    #[tokio::test]
    async fn development_config_and_both_migrations() -> Result<()> {
        let config = Config::from_toml_str_with_env(include_str!("../cadre.toml"), None, |_| None)?;
        let services = DispatchServices::from_config(&config)?;
        assert_eq!(services.mailer.config().from, "dispatch@dispatch.example");
        assert_eq!(services.audit.config().environment, "development");

        let temp = tempfile::tempdir()?;
        let mut main = config.databases[MainDb::NAME].clone();
        main.path = Some(temp.path().join(main.path.as_ref().unwrap()));
        let mut analytics = config.databases[AnalyticsDb::NAME].clone();
        analytics.path = Some(temp.path().join(analytics.path.as_ref().unwrap()));
        let main_db = connect_database(&main, with_framework_models(MainDb::models())?).await?;
        let analytics_db = connect_database(&analytics, AnalyticsDb::models()).await?;

        prepare_database_schema(&main_db, &main, config.profile, &MainDb::migrations()).await?;
        prepare_database_schema(
            &analytics_db,
            &analytics,
            config.profile,
            &AnalyticsDb::migrations(),
        )
        .await?;
        verify_migrations_applied(&main_db, &MainDb::migrations()).await?;
        verify_migrations_applied(&analytics_db, &AnalyticsDb::migrations()).await?;
        Ok(())
    }
}
