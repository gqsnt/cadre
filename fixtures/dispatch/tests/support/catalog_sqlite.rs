//! Exercise worker resource selection without a PostgreSQL server.
use std::time::Duration;

use crate::{
    ANALYTICS_SCHEMA, AnalyticsDb, DailyMetric, PRIMARY_SCHEMA, RollupDayMetrics, Shipment,
    ShipmentStatus, SyncShipment, Tenant,
};
use cadre::{
    App, ConfigDocument, Result, Schema,
    data::{CronCursor, OutboxEntry, OutboxState},
    define::Job as _,
};

fn app() -> App {
    crate::app_with_schemas(
        Schema::sqlite(|| PRIMARY_SCHEMA.models(), Default::default()),
        Schema::sqlite(|| ANALYTICS_SCHEMA.models(), Default::default()),
    )
}

#[tokio::test]
async fn checked_router_mounts_every_dispatch_endpoint() -> Result<()> {
    // Opening the real app verifies every endpoint against its original scope's route IDs.
    let config =
        ConfigDocument::from_toml_str_with_env(include_str!("../../cadre.toml"), None, |_| None)?;
    let runtime = app().test().config_document(config).open().await?;
    for path in ["/livez", "/readyz"] {
        let request = http::Request::get(path).body(topcoat::router::Body::empty())?;
        assert_eq!(
            runtime.router().handle(request).await.status(),
            http::StatusCode::OK
        );
    }
    Ok(())
}

#[tokio::test]
async fn selected_worker_and_tracking_sweep_resolve_only_their_inputs() -> Result<()> {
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
    let tenant = Tenant::create()
        .name("analytics tenant")
        .exec(&mut main)
        .await?;
    let mut tx = main.begin().await?;
    let id = scope
        .jobs()?
        .enqueue_in(
            &mut tx,
            RollupDayMetrics {
                end: "2026-03-05T00:00:00Z".parse()?,
            },
        )
        .await?;
    tx.commit().await?;

    let args = ["dispatch", "--config", config.to_str().unwrap()];
    let worker = app().run_with(
        args.into_iter()
            .chain(["worker", "--only", RollupDayMetrics::NAME]),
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
    let shipment = Shipment::create()
        .tenant_id(tenant.id)
        .reference("SHIP-1")
        .status(ShipmentStatus::Labeled)
        .created_at(jiff::Timestamp::UNIX_EPOCH)
        .exec(&mut main)
        .await?;
    crate::enqueue_sync(scope.db()?, scope.jobs()?, shipment.id).await?;
    let worker = app().run_with(
        args.into_iter()
            .chain(["worker", "--only", SyncShipment::NAME]),
        Vec::new(),
    );
    let delivery = async {
        let fields = OutboxEntry::fields();
        while OutboxEntry::filter(fields.job_name().eq(SyncShipment::NAME))
            .filter(fields.state().eq(OutboxState::Done))
            .count()
            .exec(&mut main)
            .await?
            == 0
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<(), cadre::Error>(())
    };
    tokio::select! {
        result = worker => panic!("tracking worker exited before delivery: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(10), delivery) => result??,
    }
    let sweep = app().run_with(
        args.into_iter()
            .chain(["worker", "--only", "dispatch.tracking_sweep"]),
        Vec::new(),
    );
    let cursor = async {
        while CronCursor::all().count().exec(&mut main).await? == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<(), cadre::Error>(())
    };
    tokio::select! {
        result = sweep => panic!("tracking sweep exited before persisting a cursor: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(10), cursor) => result??,
    }
    assert!(!unused.exists());
    Ok(())
}
