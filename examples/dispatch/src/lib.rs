//! Dispatch fulfillment and billing example.

pub mod auth;
pub mod cli;
pub mod jobs;
pub mod models;
pub mod services;

pub use auth::*;
pub use cli::*;
pub use jobs::*;
pub use models::*;
pub use services::*;

/// Assembles the Dispatch databases, job services, workers, and durable schedules.
pub fn app_builder_from_config(
    config: cadre::Config,
    services: DispatchServices,
) -> cadre::Result<cadre::ConfigAppBuilder> {
    let critical = critical_worker_config(&config)?;
    Ok(cadre::App::from_config(config)
        .database::<MainDb>()
        .database::<AnalyticsDb>()
        .delegated_auth_from_db::<DispatchAuth, _, _>(DispatchAuth::new)
        .service(services.mailer)
        .service(services.payments)
        .service(services.carrier)
        .service(services.audit)
        .queue::<DefaultQueue>()
        .queue_with::<CriticalQueue>(critical)
        .queue::<NotificationsQueue>()
        .queue::<AnalyticsQueue>()
        .jobs(register_jobs)
        .cron(register_cron))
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
