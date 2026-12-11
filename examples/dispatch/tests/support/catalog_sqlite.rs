//! Exercise worker resource selection without a PostgreSQL server.
use std::time::Duration;

use crate::{
    ANALYTICS_SCHEMA, AnalyticsDb, DailyMetric, DispatchWork, PRIMARY_SCHEMA, RollupDailyMetrics,
    Tenant,
};
use cadre::{
    App, ConfigDocument, JobEnqueueOptions, Result, Schema,
    data::{CronCursor, OutboxEntry, OutboxState},
};

fn app() -> App {
    crate::app_with_schemas(
        Schema::sqlite(|| PRIMARY_SCHEMA.models(), Default::default()),
        Schema::sqlite(|| ANALYTICS_SCHEMA.models(), Default::default()),
    )
}

#[tokio::test]
async fn selected_worker_and_cron_resolve_only_their_inputs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("cadre.toml");
    let source = include_str!("../../cadre.toml")
        .replace(
            "url = 'postgresql://localhost/dispatch_main'",
            &format!("path = {:?}", dir.path().join("main.db")),
        )
        .replace(
            "url = 'postgresql://localhost/dispatch_analytics'",
            &format!("path = {:?}", dir.path().join("analytics.db")),
        )
        .replace("dev-payments-key", "${secret:unused_payment_key}");
    std::fs::write(&config, &source)?;
    let document = ConfigDocument::from_toml_str_with_env(&source, None, |_| None)?;
    let scope = app()
        .runtime()
        .config_document(document)
        .database::<AnalyticsDb>()
        .jobs()
        .open()
        .await?;
    let mut main = scope.db()?;
    Tenant::create()
        .name("analytics tenant")
        .exec(&mut main)
        .await?;
    let mut tx = main.begin().await?;
    let id = scope
        .jobs_for::<DispatchWork>()?
        .enqueue_in(&mut tx, RollupDailyMetrics, JobEnqueueOptions::default())
        .await?;
    tx.commit().await?;

    let args = ["dispatch", "--config", config.to_str().unwrap()];
    let worker = app().run_with(
        args.into_iter().chain(["worker", "--queues", "analytics"]),
        Vec::new(),
    );
    let delivery = async {
        while OutboxEntry::get_by_id(&mut main, id).await?.state != OutboxState::Done {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<(), cadre::Error>(())
    };
    tokio::select! {
        result = worker => panic!("worker exited before delivery: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(10), delivery) => result??,
    }
    assert_eq!(
        DailyMetric::all()
            .count()
            .exec(&mut scope.database::<AnalyticsDb>()?)
            .await?,
        1
    );

    // Opening the analytics database now would create this file.
    let unused = dir.path().join("unused.db");
    std::fs::write(&config, source.replace("analytics.db", "unused.db"))?;
    let cron = app().run_with(args.into_iter().chain(["cron"]), Vec::new());
    let cursor = async {
        while CronCursor::all().count().exec(&mut main).await? == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<(), cadre::Error>(())
    };
    tokio::select! {
        result = cron => panic!("cron exited before persisting a cursor: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(10), cursor) => result??,
    }
    assert!(!unused.exists());
    Ok(())
}
