use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use cadre::{
    prelude::*,
    toasty::{self, ModelSet, sql, stmt::Value},
    topcoat::router::{Body, StatusCode, request::Request},
};
use http_body_util::BodyExt;

#[derive(Debug, toasty::Model)]
#[table = "accounts"]
struct Account {
    #[key]
    id: i64,
}

#[derive(Debug, toasty::Model)]
#[table = "visits"]
struct Visit {
    #[key]
    id: i64,
}

struct MainDb;
struct AnalyticsDb;

impl Database for MainDb {
    const NAME: &'static str = "main";

    fn models() -> ModelSet {
        toasty::models!(Account)
    }
}

impl Database for AnalyticsDb {
    const NAME: &'static str = "analytics";

    fn models() -> ModelSet {
        toasty::models!(Visit)
    }
}

fn config() -> Config {
    Config::from_toml_str_with_env(
        r#"
[app]
name = "multidb"
profile = "test"

[databases.main]
memory = true
max_pool_size = 1
auto_schema = true
"#,
        None,
        |_| None,
    )
    .unwrap()
}

fn analytics_config() -> DatabaseConfig {
    DatabaseConfig {
        memory: true,
        auto_schema: true,
        table_name_prefix: Some("stats_".into()),
        ..DatabaseConfig::default()
    }
}

#[tokio::test]
async fn postgresql_requires_a_url() {
    let cfg = DatabaseConfig {
        driver: DatabaseDriver::Postgres,
        ..DatabaseConfig::default()
    };
    let err = connect_database(&cfg, ModelSet::new()).await.unwrap_err();
    assert!(
        err.to_string()
            .contains("PostgreSQL database requires a url")
    );
}

async fn get_visit(cx: &Cx) -> Result<String> {
    let mut analytics = db_for::<AnalyticsDb>(cx)?;
    let visit = Visit::get_by_id(&mut analytics, 7).await?;
    let mut main = db_for::<MainDb>(cx)?;
    let mut primary = db_for::<PrimaryDb>(cx)?;
    assert_eq!(Account::get_by_id(&mut main, 13).await?.id, 13);
    assert_eq!(Account::get_by_id(&mut primary, 13).await?.id, 13);
    Ok(visit.id.to_string())
}

#[tokio::test]
async fn configured_databases_are_isolated_and_available_in_http() {
    let settings = config().with_database("analytics", analytics_config());
    let app = App::from_config(settings)
        .database::<MainDb>()
        .database::<AnalyticsDb>()
        .mount(
            Scope::root()
                .lit("visit")
                .get()
                .route(get_visit)
                .format(Format::Html),
        )
        .build()
        .await
        .unwrap();

    assert_eq!(app.database_names(), ["analytics", "main"]);
    let mut main = app.db_for::<MainDb>().unwrap();
    let mut analytics = app.db_for::<AnalyticsDb>().unwrap();
    let primary = app.db_for::<PrimaryDb>().unwrap();
    assert!(
        primary
            .schema()
            .db
            .tables
            .iter()
            .any(|t| t.name == "cadre_outbox")
    );
    assert!(
        !main
            .schema()
            .db
            .tables
            .iter()
            .any(|t| t.name == "stats_visits")
    );
    let analytics_tables: Vec<_> = analytics
        .schema()
        .db
        .tables
        .iter()
        .map(|t| t.name.as_str())
        .collect();
    assert_eq!(analytics_tables, ["stats_visits"]);

    sql::statement("INSERT INTO accounts (id) VALUES (13)")
        .exec(&mut main)
        .await
        .unwrap();
    sql::statement("INSERT INTO stats_visits (id) VALUES (7)")
        .exec(&mut analytics)
        .await
        .unwrap();

    let response = app
        .router()
        .handle(
            Request::builder()
                .uri("/visit")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(bytes.as_ref(), b"7");

    let reports = app.migrate_all().await.unwrap();
    assert_eq!(
        reports.keys().map(String::as_str).collect::<Vec<_>>(),
        ["analytics", "main"]
    );
    assert!(
        reports
            .values()
            .all(|report| *report == MigrationReport::default())
    );
}

#[derive(serde::Serialize, serde::Deserialize)]
struct RecordVisit;

impl Job for RecordVisit {
    type Queue = DefaultQueue;
    const NAME: &'static str = "test.record_visit";

    async fn run(self, cx: &JobCx, _delivery: Delivery) -> Result<()> {
        let mut analytics = cx.db_for::<AnalyticsDb>()?;
        let mut tx = cx.begin_write_for::<AnalyticsDb>(&mut analytics).await?;
        sql::statement("INSERT INTO stats_visits (id) VALUES (9)")
            .exec(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[tokio::test]
async fn configured_app_workers_use_the_open_secondary_database() {
    let settings = config()
        .with_database("analytics", analytics_config())
        .with_queue("default", QueueConfig::default());
    let app = App::from_config(settings)
        .database::<MainDb>()
        .database::<AnalyticsDb>()
        .queue::<DefaultQueue>()
        .jobs(|jobs| jobs.register::<RecordVisit>())
        .build()
        .await
        .unwrap();

    let mut db = app.db();
    let mut tx = Tx::begin_write_detached(&mut db, cadre::SystemClock)
        .await
        .unwrap();
    let id = app
        .jobs()
        .enqueue_in(&mut tx, RecordVisit, JobEnqueueOptions::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let outcome = app
        .worker_pool_for::<DefaultQueue>()
        .unwrap()
        .process_one(cadre::CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(outcome, cadre::jobs::ProcessOutcome::Acked { id });

    let mut analytics = app.db_for::<AnalyticsDb>().unwrap();
    assert_eq!(Visit::get_by_id(&mut analytics, 9).await.unwrap().id, 9);
}

#[tokio::test]
async fn database_mirror_rejects_configuration_without_a_declaration() {
    let settings = config().with_database("analytics", analytics_config());
    let err = App::from_config(settings)
        .database::<MainDb>()
        .build()
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("database `analytics` in config.databases has no matching Rust declaration")
    );
}

#[tokio::test]
async fn database_mirror_rejects_declaration_without_configuration() {
    let err = App::from_config(config())
        .database::<MainDb>()
        .database::<AnalyticsDb>()
        .build()
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("database `analytics` declared in Rust is missing from config.databases")
    );
}

const CREATE_LEDGER: MigrationFile = MigrationFile::new(
    1,
    "create_ledger",
    "CREATE TABLE ledger (id BIGINT PRIMARY KEY, title TEXT NOT NULL);",
);
const ADD_CATEGORY: MigrationFile = MigrationFile::new(
    2,
    "add_category",
    "ALTER TABLE ledger ADD COLUMN category TEXT NOT NULL DEFAULT 'general';",
);
const V1: MigrationSet = MigrationSet::new(&[CREATE_LEDGER]);
const V2: MigrationSet = MigrationSet::new(&[CREATE_LEDGER, ADD_CATEGORY]);

#[tokio::test]
async fn migration_verification_rejects_a_renamed_applied_id() {
    const RENAMED: MigrationSet = MigrationSet::new(&[MigrationFile::new(
        1,
        "create_records",
        "CREATE TABLE ledger (id BIGINT PRIMARY KEY, title TEXT NOT NULL);",
    )]);
    let cfg = DatabaseConfig {
        memory: true,
        ..DatabaseConfig::default()
    };
    let db = connect_database(&cfg, ModelSet::new()).await.unwrap();
    migrate_database(&db, &V1).await.unwrap();
    let error = verify_migrations_applied(&db, &RENAMED)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("name mismatch for ID 1"), "{error}");
    assert!(
        error.contains("create_records") && error.contains("create_ledger"),
        "{error}"
    );
}

#[tokio::test]
async fn migrations_upgrade_a_populated_database() {
    let cfg = DatabaseConfig {
        url: Some("sqlite::memory:".to_owned().into()),
        ..DatabaseConfig::default()
    };
    let mut db = connect_database(&cfg, ModelSet::new()).await.unwrap();
    assert_eq!(migrate_database(&db, &V1).await.unwrap().applied(), 1);
    sql::statement("INSERT INTO ledger (id, title) VALUES (42, 'first')")
        .exec(&mut db)
        .await
        .unwrap();
    let report = migrate_database(&db, &V2).await.unwrap();
    assert_eq!((report.applied(), report.skipped()), (1, 1));
    verify_migrations_applied(&db, &V2).await.unwrap();
    let rows = sql::query("SELECT id, title, category FROM ledger")
        .exec(&mut db)
        .await
        .unwrap();
    assert!(
        matches!(rows.as_slice(), [Value::Record(row)] if row[..] == [
            Value::I64(42), Value::from("first"), Value::from("general"),
        ])
    );
}

struct LedgerDb;

impl Database for LedgerDb {
    const NAME: &'static str = "main";

    fn models() -> ModelSet {
        ModelSet::new()
    }

    fn migrations() -> MigrationSet {
        V2
    }
}

struct TempDb(PathBuf);

impl TempDb {
    fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        Self(std::env::temp_dir().join(format!(
            "cadre-migrations-{}-{nanos}.sqlite",
            std::process::id()
        )))
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[tokio::test]
async fn startup_rejects_missing_migration_history_and_pending_migrations() {
    let file = TempDb::new();
    let cfg = DatabaseConfig {
        path: Some(file.0.clone()),
        ..DatabaseConfig::default()
    };
    let settings = config().with_database("main", cfg.clone());
    let start = || {
        App::from_config(settings.clone())
            .database::<LedgerDb>()
            .build()
    };
    let db = connect_database(&cfg, LedgerDb::models()).await.unwrap();

    let err = start().await.unwrap_err().to_string();
    assert!(
        err.contains("1 (create_ledger)") && err.contains("2 (add_category)"),
        "{err}"
    );
    assert!(
        sql::query("SELECT id FROM __toasty_migrations")
            .exec(&mut db.clone())
            .await
            .is_err()
    );

    migrate_database(&db, &V1).await.unwrap();
    let err = start().await.unwrap_err().to_string();
    assert!(err.contains("2 (add_category)"), "{err}");
    assert!(!err.contains("1 (create_ledger)"), "{err}");

    migrate_database(&db, &V2).await.unwrap();
    let app = start().await.unwrap();
    let report = app.migrate_all().await.unwrap()["main"];
    assert_eq!((report.applied(), report.skipped()), (0, 2));
}

#[tokio::test]
async fn auto_schema_applies_migrations_and_is_rejected_in_production() {
    let app = App::from_config(config())
        .database::<LedgerDb>()
        .build()
        .await
        .unwrap();
    let db = app.db_for::<LedgerDb>().unwrap();
    verify_migrations_applied(&db, &V2).await.unwrap();

    let err = prepare_database_schema(&db, &config().databases["main"], Profile::Production, &V2)
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("auto_schema must be false in Production")
    );
}
