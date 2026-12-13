use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use cadre::{
    CronConfig, CronSchedule, CronScheduler, Database, DatabaseConfig, DefaultQueue, Driver,
    FromCx, JobEnqueueOptions, JobRegistry, MigrationFile, MigrationReport, MigrationSet, Profile,
    PurgeExpiredFlash, QueueConfig, ResolvedConfig, Runtime, ScheduleExpr, TestClock,
    connect_database,
    data::{CronTick, OutboxEntry, ToastyFlashStore},
    db, db_for,
    forms::{FlashStore, NewFlashEntry},
    jiff::{SignedDuration, Timestamp},
    migrate_database, migrate_framework_migrations, migrate_primary_database_locked,
    prelude::*,
    prepare_database_schema, prepare_primary_database_schema,
    toasty::{self, ModelSet, sql, stmt::Value},
    topcoat::router::{Body, StatusCode, request::Request},
    verify_framework_migrations_applied, verify_migrations_applied, with_framework_models,
};
use http_body_util::BodyExt;

#[path = "support/framework_migrations.rs"]
mod framework_migrations;

#[path = "support/test_dir.rs"]
mod test_dir;
use test_dir::TestDir;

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

struct AnalyticsDb;

const PRIMARY_SCHEMA: cadre::Schema =
    cadre::Schema::sqlite(|| toasty::models!(Account), cadre::MigrationSet::new(&[]));

const ANALYTICS_SCHEMA: Schema = Schema::sqlite(|| toasty::models!(Visit), MigrationSet::new(&[]));

impl Database for AnalyticsDb {
    const NAME: &'static str = "analytics";
}

fn config() -> ResolvedConfig {
    ResolvedConfig::from_toml_str_with_env(
        r#"
[app]
name = "multidb"
profile = "test"
public_origin = "https://app.test"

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
    let cfg = DatabaseConfig::default();
    let err = connect_database(Driver::Postgres, &cfg, ModelSet::new())
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("PostgreSQL database requires a url")
    );
}

async fn get_visit(cx: &Cx, (mut main_db, mut stats): (Db, Db<AnalyticsDb>)) -> Result<String> {
    let mut stats_peer = db_for::<AnalyticsDb>(cx)?;
    let analytics_tx: Tx<'_, AnalyticsDb> = stats.begin().await?;
    assert_eq!(analytics_tx.now_utc(), Timestamp::UNIX_EPOCH);
    assert!(
        Db::<AnalyticsDb>::from_cx(cx)
            .unwrap_err()
            .to_string()
            .contains("while transaction")
    );
    assert!(
        stats_peer
            .begin_read()
            .await
            .unwrap_err()
            .to_string()
            .contains("nested")
    );
    assert!(Visit::get_by_id(&mut stats_peer, 7).await.is_err());

    let mut main_peer = Db::<PrimaryDb>::from_cx(cx)?;
    assert_eq!(Account::get_by_id(&mut main_peer, 13).await?.id, 13);
    let mut tx: Tx<'_> = main_db.begin().await?;
    assert!(db(cx).is_err());
    assert!(
        main_peer
            .begin()
            .await
            .unwrap_err()
            .to_string()
            .contains("nested")
    );
    assert!(Account::get_by_id(&mut main_peer, 13).await.is_err());

    analytics_tx.rollback().await?;
    let mut fresh_stats = Db::<AnalyticsDb>::from_cx(cx)?;
    assert_eq!(Visit::get_by_id(&mut fresh_stats, 7).await?.id, 7);
    stats_peer.begin_read().await?.commit().await?;
    assert_eq!(Account::get_by_id(&mut tx, 13).await?.id, 13);
    tx.commit().await?;
    assert_eq!(Visit::get_by_id(&mut stats, 7).await?.id, 7);
    let mut analytics = db_for::<AnalyticsDb>(cx)?;
    let visit = Visit::get_by_id(&mut analytics, 7).await?;
    let mut main = db(cx)?;
    let mut primary = db_for::<PrimaryDb>(cx)?;
    assert_eq!(Account::get_by_id(&mut main, 13).await?.id, 13);
    assert_eq!(Account::get_by_id(&mut primary, 13).await?.id, 13);
    Ok(visit.id.to_string())
}

#[tokio::test]
async fn configured_databases_are_isolated_and_available_in_http() {
    let settings = config().with_database("analytics", analytics_config());
    let app = Runtime::from_config(settings)
        .database::<PrimaryDb>(PRIMARY_SCHEMA)
        .database::<AnalyticsDb>(ANALYTICS_SCHEMA)
        .clock(TestClock::new(Timestamp::UNIX_EPOCH))
        .mount(
            Scope::root()
                .lit("visit")
                .get()
                .route_deps(get_visit)
                .format(Format::Html),
        )
        .build()
        .await
        .unwrap();

    assert_eq!(app.database_names(), ["analytics", "main"]);
    let mut main = app.db_for::<PrimaryDb>().unwrap().raw().unwrap();
    let mut analytics = app.db_for::<AnalyticsDb>().unwrap().raw().unwrap();
    let primary = app.db().raw().unwrap();
    verify_framework_migrations_applied(&primary).await.unwrap();
    assert!(
        verify_framework_migrations_applied(&analytics)
            .await
            .is_err()
    );
    assert!(
        sql::query("SELECT id FROM cadre_outbox")
            .exec(&mut analytics)
            .await
            .is_err()
    );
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

impl define::Job for RecordVisit {
    type Inputs = (Db, Db<AnalyticsDb>);
    const NAME: &'static str = "test.record_visit";

    async fn run(
        self,
        cx: &JobCx,
        _delivery: Delivery,
        (mut main, mut analytics): Self::Inputs,
    ) -> Result<()> {
        assert!(main.raw().is_err());
        assert!(
            toasty::Executor::schema(&mut main)
                .db
                .tables
                .iter()
                .any(|table| table.name == "accounts")
        );
        let mut peer = cx.db();
        let primary = main.begin().await?;
        assert!(peer.begin_read().await.is_err());
        assert!(Account::all().count().exec(&mut cx.db()).await.is_err());
        let mut tx = analytics.begin().await?;
        sql::statement("INSERT INTO stats_visits (id) VALUES (9)")
            .exec(&mut tx)
            .await?;
        tx.commit().await?;
        primary.rollback().await?;
        peer.begin_read().await?.commit().await?;
        Ok(())
    }
}

#[tokio::test]
async fn configured_app_workers_use_the_open_secondary_database() {
    let settings = config()
        .with_database("analytics", analytics_config())
        .with_queue("default", QueueConfig::default());
    let app = Runtime::from_config(settings)
        .database::<PrimaryDb>(PRIMARY_SCHEMA)
        .database::<AnalyticsDb>(ANALYTICS_SCHEMA)
        .queue::<DefaultQueue>()
        .jobs(|jobs| jobs.register_on::<DefaultQueue, RecordVisit>())
        .build()
        .await
        .unwrap();

    let mut db = app.db();
    let mut tx = db.begin().await.unwrap();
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
async fn primary_declaration_reserves_the_main_database() {
    struct OtherMain;
    impl Database for OtherMain {
        const NAME: &'static str = "main";
    }

    for app in [
        cadre::advanced::UncheckedAppBuilder::new()
            .database::<PrimaryDb>(PRIMARY_SCHEMA)
            .database::<OtherMain>(PRIMARY_SCHEMA),
        cadre::advanced::UncheckedAppBuilder::new().database::<OtherMain>(PRIMARY_SCHEMA),
        cadre::advanced::UncheckedAppBuilder::new()
            .database::<PrimaryDb>(PRIMARY_SCHEMA)
            .database::<PrimaryDb>(PRIMARY_SCHEMA),
    ] {
        let error = app.finish().test().open().await.unwrap_err().to_string();
        assert!(
            error.contains("database `main` is reserved")
                || error.contains("duplicate database declaration for `main`"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn database_mirror_rejects_configuration_without_a_declaration() {
    let settings = config().with_database("analytics", analytics_config());
    let err = Runtime::from_config(settings)
        .database::<PrimaryDb>(PRIMARY_SCHEMA)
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
    let err = Runtime::from_config(config())
        .database::<PrimaryDb>(PRIMARY_SCHEMA)
        .database::<AnalyticsDb>(ANALYTICS_SCHEMA)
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
    let db = connect_database(Driver::Sqlite, &cfg, ModelSet::new())
        .await
        .unwrap();
    migrate_database(&db, &V1).await.unwrap();
    let error = verify_migrations_applied(&db, &RENAMED)
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(
        error,
        migrate_database(&db, &RENAMED)
            .await
            .unwrap_err()
            .to_string()
    );
    assert!(error.contains("name mismatch for ID 1"), "{error}");
    assert!(
        error.contains("create_records") && error.contains("create_ledger"),
        "{error}"
    );
}

#[tokio::test]
async fn migrations_upgrade_a_populated_database() {
    let cfg = DatabaseConfig {
        memory: true,
        ..DatabaseConfig::default()
    };
    let mut db = connect_database(Driver::Sqlite, &cfg, ModelSet::new())
        .await
        .unwrap();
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

const LEDGER_SCHEMA: cadre::Schema = cadre::Schema::sqlite(ModelSet::new, V2);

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
    let settings = ResolvedConfig::from_toml_str_with_env(
        "[app]\npublic_origin = 'https://app.test'\n[secrets]\nmaster_key = '${secret:master}'",
        "master = '0123456789abcdef0123456789abcdef'",
        |_| None,
    )
    .unwrap()
    .with_database("main", cfg.clone());
    let start = || {
        Runtime::from_config(settings.clone())
            .database::<PrimaryDb>(LEDGER_SCHEMA)
            .build()
    };
    let db = connect_database(Driver::Sqlite, &cfg, LEDGER_SCHEMA.models())
        .await
        .unwrap();

    let err = start().await.unwrap_err().to_string();
    assert!(err.contains("__cadre_migrations"), "{err}");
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
    verify_migrations_applied(&db, &V2).await.unwrap();
    let err = start().await.unwrap_err().to_string();
    assert!(err.contains("__cadre_migrations"), "{err}");

    let report = migrate_primary_database_locked(Driver::Sqlite, &cfg, &db, &V2)
        .await
        .unwrap();
    assert_eq!((report.applied(), report.skipped()), (0, 2));
    verify_framework_migrations_applied(&db).await.unwrap();
    let app = start().await.unwrap();
    let report = app.migrate_all().await.unwrap()["main"];
    assert_eq!((report.applied(), report.skipped()), (0, 2));
}

#[tokio::test]
async fn auto_schema_applies_migrations_and_is_rejected_in_production() {
    let app = Runtime::from_config(config())
        .database::<PrimaryDb>(LEDGER_SCHEMA)
        .build()
        .await
        .unwrap();
    let db = app.db().raw().unwrap();
    verify_framework_migrations_applied(&db).await.unwrap();
    verify_migrations_applied(&db, &V2).await.unwrap();

    let err = prepare_database_schema(
        Driver::Sqlite,
        &db,
        &config().databases()["main"],
        Profile::Production,
        &V2,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("auto_schema must be false in Production")
    );
}

#[tokio::test]
async fn domain_only_migrations_support_framework_writes() -> Result<()> {
    let settings = config();
    let cfg = &settings.databases()["main"];
    let mut db =
        connect_database(Driver::Sqlite, cfg, with_framework_models(ModelSet::new())?).await?;
    let report = migrate_primary_database_locked(Driver::Sqlite, cfg, &db, &V1).await?;
    assert_eq!((report.applied(), report.skipped()), (1, 0));
    verify_framework_migrations_applied(&db).await?;
    verify_migrations_applied(&db, &V1).await?;
    framework_migrations::assert_framework_tables(&db).await?;
    sql::statement("INSERT INTO ledger (id, title) VALUES (7, 'domain')")
        .exec(&mut db)
        .await?;

    let now: Timestamp = "2026-06-01T12:00:00Z".parse()?;
    let interval = SignedDuration::from_mins(1);
    let expiry = now.checked_add(interval)?;
    let store = ToastyFlashStore::new(db.clone());
    store
        .put(NewFlashEntry {
            nonce_hash: "once".into(),
            recipient_hash: "guest".into(),
            destination: "/".into(),
            payload_json: "{}".into(),
            created_at: now,
            expires_at: expiry,
        })
        .await?;
    assert_eq!(
        store.consume("once", "guest", "/", now).await?.as_deref(),
        Some("{}")
    );
    framework_migrations::managed_auth(db.clone(), now, expiry).await?;

    let jobs = JobRegistry::builder()
        .register_on::<cadre::DefaultQueue, PurgeExpiredFlash>()
        .build()?;
    let clock = TestClock::new(now);
    let schedule = CronSchedule::new("flash", ScheduleExpr::every(interval)?, |_| {
        PurgeExpiredFlash
    });
    let cron = CronScheduler::new(
        db.clone(),
        clock.clone(),
        jobs,
        vec![schedule],
        CronConfig::default(),
    )?;
    cron.seed_cursor("flash", now).await?;
    clock.advance(interval);
    assert_eq!(cron.tick_once().await?.committed.len(), 1);
    let ticks = CronTick::all().exec(&mut db).await?;
    let outbox = OutboxEntry::all().exec(&mut db).await?;
    assert_eq!(ticks.len(), 1);
    assert_eq!(outbox.len(), 1);
    assert_eq!(ticks[0].outbox_id, outbox[0].id);
    Ok(())
}

#[tokio::test]
async fn adopts_existing_framework_tables_and_pushes_missing_domain_schema() -> Result<()> {
    let settings = config();
    let cfg = &settings.databases()["main"];
    let mut db = connect_database(
        Driver::Sqlite,
        cfg,
        with_framework_models(PRIMARY_SCHEMA.models())?,
    )
    .await?;
    sql::statement(
        "CREATE TABLE cadre_cron_cursors (schedule_id TEXT PRIMARY KEY, last_scheduled_for_utc TEXT,
         lease_owner TEXT, lease_until TEXT, updated_at TEXT NOT NULL)",
    )
    .exec(&mut db)
    .await?;
    sql::statement("INSERT INTO cadre_cron_cursors VALUES ('legacy', NULL, NULL, NULL, '2026-06-01T12:00:00Z')")
        .exec(&mut db)
        .await?;
    assert!(verify_framework_migrations_applied(&db).await.is_err());
    migrate_framework_migrations(&db, Driver::Sqlite).await?;
    migrate_framework_migrations(&db, Driver::Sqlite).await?;
    for _ in 0..2 {
        prepare_primary_database_schema(
            Driver::Sqlite,
            &db,
            cfg,
            Profile::Test,
            &MigrationSet::default(),
        )
        .await?;
    }
    verify_framework_migrations_applied(&db).await?;
    let cursor = sql::query("SELECT schedule_id FROM cadre_cron_cursors")
        .exec(&mut db)
        .await?;
    assert!(matches!(&cursor[..], [Value::Record(row)] if row[..] == [Value::from("legacy")]));
    Account::create().id(13).exec(&mut db).await?;
    Ok(())
}

#[tokio::test]
async fn production_migrate_records_framework_history_without_app_migrations() -> Result<()> {
    let dir = TestDir::new();
    let config_file = dir.write(
        "cadre.toml",
        &format!(
            r#"
[app]
profile = "production"
public_origin = "https://app.test"
[secrets]
master_key = "${{secret:master}}"
[databases.main]
path = '{}'
"#,
            dir.path().join("main.sqlite").display(),
        ),
    );
    let secrets_file = dir.write(
        "secrets.toml",
        "master = '0123456789abcdef0123456789abcdef'",
    );
    let config = ResolvedConfig::load_files(&config_file, Some(&secrets_file))?;
    let builder = || {
        Runtime::from_config(config.clone()).database::<PrimaryDb>(cadre::Schema::sqlite(
            toasty::ModelSet::new,
            Default::default(),
        ))
    };
    let error = builder().build().await.unwrap_err();
    assert!(error.to_string().contains("__cadre_migrations"), "{error}");
    cadre::advanced::UncheckedAppBuilder::new()
        .database::<PrimaryDb>(cadre::Schema::sqlite(
            toasty::ModelSet::new,
            Default::default(),
        ))
        .finish()
        .run_with(
            [
                "app",
                "--config",
                config_file.to_str().unwrap(),
                "--secrets",
                secrets_file.to_str().unwrap(),
                "migrate",
            ],
            Vec::new(),
        )
        .await?;
    let app = builder().build().await?;
    verify_framework_migrations_applied(&app.db().raw()?).await?;
    framework_migrations::assert_framework_tables(&app.db().raw()?).await?;
    assert_eq!(app.migrate_all().await?["main"], MigrationReport::default());
    Ok(())
}

#[tokio::test]
async fn bearer_metadata_migration_preserves_existing_v1_rows() -> Result<()> {
    use cadre::data::CadreBearerToken;

    let settings = config();
    let cfg = &settings.databases()["main"];
    let mut db =
        connect_database(Driver::Sqlite, cfg, with_framework_models(ModelSet::new())?).await?;
    for statement in [
        "CREATE TABLE __cadre_migrations (id BIGINT PRIMARY KEY, name TEXT NOT NULL)",
        "INSERT INTO __cadre_migrations (id, name) VALUES (1, 'initial')",
        "CREATE TABLE cadre_bearer_tokens (
            id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
            token_hash TEXT NOT NULL,
            user_id TEXT NOT NULL,
            grant_json TEXT NOT NULL,
            expires_at TEXT,
            revoked_at TEXT,
            created_at TEXT NOT NULL
        )",
        "INSERT INTO cadre_bearer_tokens (token_hash, user_id, grant_json, created_at)
         VALUES ('preserved', '7', 'null', '2026-06-01T12:00:00Z')",
    ] {
        sql::statement(statement).exec(&mut db).await?;
    }

    assert!(verify_framework_migrations_applied(&db).await.is_err());
    for _ in 0..2 {
        cadre::migrate_framework_migrations(&db, Driver::Sqlite).await?;
        verify_framework_migrations_applied(&db).await?;
    }
    let tokens = CadreBearerToken::all().exec(&mut db).await?;
    let [token] = tokens.as_slice() else {
        panic!("expected the original bearer row after migration");
    };
    assert_eq!(token.token_hash, "preserved");
    assert_eq!(
        (token.label.as_deref(), token.tenant_id.as_deref()),
        (None, None)
    );
    Ok(())
}

#[tokio::test]
async fn secondary_auto_schema_reopens_and_detects_drift() -> Result<()> {
    let dir = TestDir::new();
    let cfg = DatabaseConfig {
        path: Some(dir.path().join("analytics.sqlite")),
        memory: false,
        ..analytics_config()
    };
    let start = || {
        Runtime::from_config(config().with_database("analytics", cfg.clone()))
            .database::<PrimaryDb>(PRIMARY_SCHEMA)
            .database::<AnalyticsDb>(ANALYTICS_SCHEMA)
            .build()
    };
    for boot in 0..3 {
        let runtime = start().await?;
        let mut db = runtime.db_for::<AnalyticsDb>()?.raw()?;
        if boot == 0 {
            Visit::create().id(7).exec(&mut db).await?;
        } else {
            assert_eq!(Visit::get_by_id(&mut db, 7).await?.id, 7);
        }
        if boot == 2 {
            sql::statement("ALTER TABLE stats_visits RENAME COLUMN id TO legacy_id")
                .exec(&mut db)
                .await?;
        }
    }
    let error = start().await.unwrap_err().to_string();
    assert!(
        error.contains("table stats_visits drifted") && error.contains("missing id"),
        "{error}"
    );
    Ok(())
}

#[tokio::test]
async fn unknown_applied_ids_fail_verification_and_migrate() -> Result<()> {
    let db = connect_database(
        Driver::Sqlite,
        &config().databases()["main"],
        ModelSet::new(),
    )
    .await?;
    migrate_database(&db, &V2).await?;
    for set in [&V1, &MigrationSet::default()] {
        let error = verify_migrations_applied(&db, set)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown applied migration ID"), "{error}");
        assert!(
            migrate_database(&db, set)
                .await
                .unwrap_err()
                .to_string()
                .contains("unknown applied migration ID")
        );
    }
    Ok(())
}

#[tokio::test]
async fn primary_prefix_and_duplicate_targets_fail_before_opening() {
    let dir = TestDir::new();
    for cfg in [
        DatabaseConfig {
            path: Some(dir.path().join("new.sqlite")),
            ..Default::default()
        },
        DatabaseConfig {
            url: Some(String::from("postgres://unused.invalid/test").into()),
            ..Default::default()
        },
    ] {
        let schema = if cfg.url.is_some() {
            cadre::Schema::postgres(ModelSet::new, Default::default())
        } else {
            PRIMARY_SCHEMA
        };
        let mut secondary = cfg.clone();
        if let Some(path) = &mut secondary.path {
            *path = dir.path().join("./new.sqlite");
        }
        let err = Runtime::from_config(
            config()
                .with_database("main", cfg.clone())
                .with_database("analytics", secondary),
        )
        .database::<PrimaryDb>(schema)
        .database::<AnalyticsDb>(schema)
        .build()
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("same database target")
                && err.contains("analytics")
                && err.contains("main"),
            "{err}"
        );
        let primary = DatabaseConfig {
            table_name_prefix: Some("bad_".into()),
            ..cfg
        };
        let err = Runtime::from_config(config().with_database("main", primary))
            .database::<PrimaryDb>(PRIMARY_SCHEMA)
            .build()
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("table_name_prefix"), "{err}");
    }
    assert!(!dir.path().join("new.sqlite").exists());
}

#[tokio::test]
async fn driver_field_mismatches_fail_before_any_pool_opens() {
    let dir = TestDir::new();
    let main_file = dir.path().join("main.db");
    let primary = DatabaseConfig {
        path: Some(main_file.clone()),
        ..Default::default()
    };
    for (schema, secondary, expected) in [
        (
            cadre::Schema::postgres(ModelSet::new, V1),
            primary.clone(),
            "path",
        ),
        (
            cadre::Schema::postgres(ModelSet::new, V1),
            DatabaseConfig {
                memory: true,
                ..Default::default()
            },
            "memory",
        ),
        (
            cadre::Schema::sqlite(ModelSet::new, V1),
            DatabaseConfig {
                url: Some(String::from("sqlite://unused").into()),
                ..Default::default()
            },
            "url",
        ),
    ] {
        let err = Runtime::from_config(
            config()
                .with_database("main", primary.clone())
                .with_database("analytics", secondary),
        )
        .database::<PrimaryDb>(PRIMARY_SCHEMA)
        .database::<AnalyticsDb>(schema)
        .build()
        .await
        .unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
        assert!(!main_file.exists());
    }
}

#[tokio::test]
async fn framework_models_match_sqlite_migrations() -> Result<()> {
    let schema = Schema::sqlite(ModelSet::new, MigrationSet::default());
    cadre::verify_schema_matches_migrations(&schema, &DatabaseConfig::default(), true).await
}

#[tokio::test]
async fn unmigrated_model_column_names_the_table_and_column() {
    #[derive(Debug, toasty::Model)]
    #[table = "accounts"]
    struct UpdatedAccount {
        #[key]
        id: i64,
        display_name: String,
    }

    const MIGRATIONS: MigrationSet = MigrationSet::new(&[MigrationFile::new(
        1,
        "initial",
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY)",
    )]);
    let schema = Schema::sqlite(|| toasty::models!(UpdatedAccount), MIGRATIONS);
    let err = cadre::verify_schema_matches_migrations(&schema, &DatabaseConfig::default(), false)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("accounts") && err.to_string().contains("display_name"),
        "{err}"
    );
}
