#![cfg(unix)]

use std::{
    fs, io,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Command, Output},
    time::Duration,
};

use cadre::{
    Access, AuthBackend, AuthRecheck, CancellationToken, Clock, CredentialGrant, CronConfig,
    CronSchedule, CronScheduler, Database, DatabaseConfig, Decision, Driver, Guard,
    JobEnqueueOptions, JobRegistry, MigrationFile, MigrationSet, Profile, PurgeExpiredFlash,
    ResolvedConfig, Router, Runtime, ScheduleExpr, SharedClock, TestClock, WorkerConfig,
    WorkerPool,
    auth::Auth as StaticAuth,
    auth::Write,
    auth::{
        BearerHash, BearerRecord, NewSession, RotateOutcome, SessionRecord, TenantAction,
        TenantScope,
    },
    connect_database,
    data::{CronTick, DEFAULT_QUEUE, Data, OutboxEntry, OutboxState, ToastyFlashStore},
    db, db_for,
    forms::{FlashStore, NewFlashEntry},
    jiff::{SignedDuration, Timestamp},
    jobs::{ClaimOutcome, FencedOutcome, ProcessOutcome},
    migrate_database_locked, migrate_primary_database_locked,
    prelude::*,
    prepare_database_schema, prepare_primary_database_schema,
    toasty::Db as RawDb,
    toasty::{self, ModelSet, sql, stmt::Value},
    topcoat::{
        router::{Body, StatusCode, response::Response},
        session::TokenHash,
    },
    verify_framework_migrations_applied, verify_migrations_applied, with_framework_models,
};
use http_body_util::BodyExt;

#[path = "support/framework_migrations.rs"]
mod framework_migrations;

const PG_BIN: &str = "/usr/lib/postgresql/18/bin";
const ACCOUNTS: MigrationSet = MigrationSet::new(&[MigrationFile::new(
    1,
    "create_accounts",
    "CREATE TABLE accounts (id BIGINT PRIMARY KEY);",
)]);

struct Cluster(PathBuf);

impl Cluster {
    fn start() -> Option<Self> {
        // Keep the socket path short even when the checkout path exceeds sun_path.
        let nonce = getrandom::u64().expect("random socket directory name");
        let root = PathBuf::from(format!("/tmp/cadre-pg18-{nonce:016x}"));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let cluster = Self(root);
        let mut init = cluster.command("initdb");
        let init = init
            .args(["-U", "postgres", "--auth=trust", "--no-sync"])
            .output();
        if !cluster.check_startup("initdb", init) {
            return None;
        }
        let options = format!("-k {} -h \"\" -F", cluster.0.display());
        let start = cluster
            .command("pg_ctl")
            .args(["-l", "pg.log", "-o", &options, "-t", "10", "start"])
            .output();
        let started = cluster.check_startup("pg_ctl start", start);
        started.then_some(cluster)
    }

    fn command(&self, name: &str) -> Command {
        let mut command = Command::new(format!("{PG_BIN}/{name}"));
        command.current_dir(&self.0).args(["-D", "data"]);
        command
    }

    fn check_startup(&self, step: &str, result: io::Result<Output>) -> bool {
        let log = fs::read_to_string(self.0.join("pg.log")).unwrap_or_default();
        let (missing, stderr) = match result {
            Ok(output) if output.status.success() => return true,
            Ok(output) => (false, String::from_utf8_lossy(&output.stderr).into_owned()),
            Err(error) => (error.kind() == io::ErrorKind::NotFound, error.to_string()),
        };
        let message = format!("PostgreSQL 18 {step} failed: {stderr}\npg.log:\n{log}");
        let blocked = [
            "Permission denied",
            "Operation not permitted",
            "could not create Unix-domain socket",
        ]
        .iter()
        .any(|marker| stderr.contains(marker) || log.contains(marker));
        if (missing || blocked) && std::env::var("CADRE_REQUIRE_POSTGRES").as_deref() != Ok("1") {
            eprintln!("Skipping live suite: {message}");
            return false;
        }
        panic!("{message}");
    }

    fn config(&self, name: &str) -> DatabaseConfig {
        let sock = self.0.display();
        let url = format!("postgresql:///{name}?host={sock}&user=postgres");
        DatabaseConfig {
            url: Some(url.into()),
            auto_schema: true,
            ..DatabaseConfig::default()
        }
    }

    async fn database(&self, admin: &mut RawDb, name: &str) -> Result<DatabaseConfig> {
        let create = sql::statement(format!("CREATE DATABASE {name}"));
        create.exec(admin).await?;
        Ok(self.config(name))
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        if self.0.join("data/postmaster.pid").exists() {
            let mut ctl = self.command("pg_ctl");
            let _ = ctl.args(["-m", "immediate", "stop"]).output();
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn postgres_18() -> Result<()> {
    let Some(cluster) = Cluster::start() else {
        return Ok(());
    };
    let mut admin = connect_database(
        Driver::Postgres,
        &cluster.config("postgres"),
        ModelSet::new(),
    )
    .await?;
    let version = sql::query("SELECT current_setting('server_version_num')::bigint / 10000");
    let rows = version.exec(&mut admin).await?;
    assert!(matches!(&rows[..], [Value::Record(row)] if row[..] == [Value::I64(18)]));
    let main = cluster.database(&mut admin, "app_main").await?;
    let analytics = cluster.database(&mut admin, "app_analytics").await?;
    multidb(main, analytics).await?;
    let push = cluster.database(&mut admin, "app_push").await?;
    let mut db = connect_database(
        Driver::Postgres,
        &push,
        with_framework_models(toasty::models!(Account))?,
    )
    .await?;
    for _ in 0..2 {
        prepare_primary_database_schema(
            Driver::Postgres,
            &db,
            &push,
            Profile::Test,
            &MigrationSet::default(),
        )
        .await?;
    }
    verify_framework_migrations_applied(&db).await?;
    Account::create().id(1).exec(&mut db).await?;
    sql::statement("ALTER TABLE accounts RENAME COLUMN id TO old_id")
        .exec(&mut db)
        .await?;
    let error = prepare_primary_database_schema(
        Driver::Postgres,
        &db,
        &push,
        Profile::Test,
        &MigrationSet::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("table accounts drifted"), "{error}");
    let cfg = cluster.database(&mut admin, "enums").await?;
    let mut db = connect_database(Driver::Postgres, &cfg, toasty::models!(Parcel)).await?;
    prepare_database_schema(
        Driver::Postgres,
        &db,
        &cfg,
        Profile::Test,
        &MigrationSet::default(),
    )
    .await?;
    // The independently existing enum must be reused when the table is recreated.
    sql::statement("DROP TABLE parcels").exec(&mut db).await?;
    for _ in 0..2 {
        prepare_database_schema(
            Driver::Postgres,
            &db,
            &cfg,
            Profile::Test,
            &MigrationSet::default(),
        )
        .await?;
    }
    Parcel::create()
        .id(1)
        .state(ParcelState::Ready)
        .exec(&mut db)
        .await?;
    sql::statement("ALTER TYPE parcel_state RENAME VALUE 'sent' TO 'old_sent'")
        .exec(&mut db)
        .await?;
    let error = prepare_database_schema(
        Driver::Postgres,
        &db,
        &cfg,
        Profile::Test,
        &MigrationSet::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("enum parcel_state drifted") && error.contains("sent"),
        "{error}"
    );
    cas(&cluster.database(&mut admin, "cas").await?).await?;
    let flash_db = framework_db(&cluster.database(&mut admin, "flash").await?).await?;
    let expiry = epoch().checked_add(SignedDuration::from_secs(30))?;
    framework_migrations::managed_auth(flash_db.clone(), epoch(), expiry).await?;
    flash(flash_db).await?;
    outbox(framework_db(&cluster.database(&mut admin, "outbox").await?).await?).await?;
    cron(framework_db(&cluster.database(&mut admin, "cron").await?).await?).await?;
    migrations(&cluster.database(&mut admin, "migrations").await?).await
}

async fn framework_db(config: &DatabaseConfig) -> Result<RawDb> {
    let mut db = connect_database(
        Driver::Postgres,
        config,
        with_framework_models(toasty::models!(Account))?,
    )
    .await?;
    let report = migrate_primary_database_locked(Driver::Postgres, config, &db, &ACCOUNTS).await?;
    assert_eq!(report.applied(), 1);
    verify_framework_migrations_applied(&db).await?;
    verify_migrations_applied(&db, &ACCOUNTS).await?;
    framework_migrations::assert_framework_tables(&db).await?;
    Account::create().id(1).exec(&mut db).await?;
    Ok(db)
}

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

#[derive(Debug, Clone, Copy, toasty::Embed)]
enum ParcelState {
    Ready,
    Sent,
}

#[derive(Debug, toasty::Model)]
#[table = "parcels"]
struct Parcel {
    #[key]
    id: i64,
    #[index]
    state: ParcelState,
}

const PRIMARY_SCHEMA: cadre::Schema =
    cadre::Schema::postgres(|| toasty::models!(Account), ACCOUNTS);

struct PgAnalyticsDb;
impl Database for PgAnalyticsDb {
    const NAME: &'static str = "analytics";
}

async fn multidb(main: DatabaseConfig, analytics: DatabaseConfig) -> Result<()> {
    async fn visit(cx: &Cx) -> Result<String> {
        let mut analytics = db_for::<PgAnalyticsDb>(cx)?;
        Ok(Visit::get_by_id(&mut analytics, 7).await?.id.to_string())
    }

    let config = ResolvedConfig::from_toml_str_with_env(
        "[app]\nname = 'pg18'\nprofile = 'test'",
        None,
        |_| None,
    )?
    .with_database("main", main)
    .with_database("analytics", analytics);
    let endpoint = Scope::root().lit("visit").get();
    let app = Runtime::from_config(config)
        .database::<PrimaryDb>(PRIMARY_SCHEMA)
        .database::<PgAnalyticsDb>(Schema::postgres(
            || toasty::models!(Visit),
            Default::default(),
        ))
        .mount(endpoint.route(visit).format(Format::Html))
        .build()
        .await?;
    assert_eq!(app.database_names(), ["analytics", "main"]);
    let mut main = app.db().raw()?;
    let mut analytics = app.db_for::<PgAnalyticsDb>()?.raw()?;
    verify_framework_migrations_applied(&main).await?;
    verify_migrations_applied(&main, &ACCOUNTS).await?;
    assert!(
        verify_framework_migrations_applied(&analytics)
            .await
            .is_err()
    );
    assert_eq!(app.migrate_all().await?["main"].skipped(), 1);
    let tables = "SELECT tablename::text FROM pg_tables WHERE tablename IN ('accounts', 'visits') AND schemaname = 'public'";
    for (db, table) in [(&mut main, "accounts"), (&mut analytics, "visits")] {
        let rows = sql::query(tables).exec(db).await?;
        assert!(matches!(&rows[..], [Value::Record(r)] if r[..] == [Value::from(table)]));
    }
    Account::create().id(13).exec(&mut main).await?;
    Visit::create().id(7).exec(&mut analytics).await?;
    let request = endpoint
        .url_static()
        .request("https://app.test")
        .body(Body::empty())
        .unwrap();
    assert_body(app.router().handle(request).await, "7").await;
    secondary_proof(main, analytics).await?;
    Ok(())
}

async fn assert_body(response: Response, expected: &str) {
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = String::from_utf8_lossy(&bytes);
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(bytes.as_ref(), expected.as_bytes());
}

struct CasAuth;
struct Seat(i64);
impl MemberOf<(), i64> for Seat {
    fn tenant_for(&self, _: &()) -> Option<&i64> {
        Some(&self.0)
    }
}

impl AuthBackend for CasAuth {
    type User = ();
    type TenantId = i64;
    type Membership = Seat;
    type BearerGrant = ();
    type SessionMeta = ();

    async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<()>>> {
        Ok(None)
    }
    async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<(), (), i64>>> {
        Ok(Some(BearerRecord {
            binding: Default::default(),
            user: (),
            grant: (),
            expires_at: None,
            revoked_at: None,
        }))
    }
    async fn load_membership(&self, tenant: &i64, _: &()) -> Result<Option<Seat>> {
        Ok(Some(Seat(*tenant)))
    }
    async fn create_session(&self, _: NewSession<'_, ()>) -> Result<()> {
        unreachable!()
    }
    async fn rotate_session(
        &self,
        _: &TokenHash,
        _: NewSession<'_, ()>,
        _: Timestamp,
    ) -> Result<RotateOutcome> {
        unreachable!()
    }
    async fn revoke_session(&self, _: &TokenHash, _: Timestamp) -> Result<bool> {
        unreachable!()
    }
}

impl AuthRecheck<Tx<'_>> for CasAuth {
    async fn recheck_session_in_tx(
        &self,
        _: &mut Tx<'_>,
        hash: &TokenHash,
    ) -> Result<Option<SessionRecord<()>>> {
        self.load_session(hash).await
    }
    async fn recheck_bearer_in_tx(
        &self,
        _: &mut Tx<'_>,
        hash: &BearerHash,
    ) -> Result<Option<BearerRecord<(), (), i64>>> {
        self.load_bearer(hash).await
    }
    async fn load_membership_in_tx(
        &self,
        _: &mut Tx<'_>,
        tenant: &i64,
        user: &(),
    ) -> Result<Option<Seat>> {
        // Simulate a custom loader returning a valid membership for another tenant.
        if *tenant == 8 {
            return Ok(Some(Seat(7)));
        }
        self.load_membership(tenant, user).await
    }
}

#[derive(Clone, Copy)]
struct UpdateVersion;
impl TenantAction for UpdateVersion {
    type Backend = CasAuth;
    type Kind = Write;

    fn decide(self, _: &(), _: &Seat, _: CredentialGrant<'_, ()>) -> Decision {
        Decision::Allow
    }
}

impl AuthRecheck<Tx<'_, PgAnalyticsDb>> for CasAuth {
    async fn recheck_session_in_tx(
        &self,
        _: &mut Tx<'_, PgAnalyticsDb>,
        _: &TokenHash,
    ) -> Result<Option<SessionRecord<()>>> {
        unreachable!()
    }
    async fn recheck_bearer_in_tx(
        &self,
        tx: &mut Tx<'_, PgAnalyticsDb>,
        hash: &BearerHash,
    ) -> Result<Option<BearerRecord<(), (), i64>>> {
        // This table only exists on the secondary database.
        Visit::get_by_id(tx, 7).await?;
        self.load_bearer(hash).await
    }
    async fn load_membership_in_tx(
        &self,
        _: &mut Tx<'_, PgAnalyticsDb>,
        _: &i64,
        _: &(),
    ) -> Result<Option<Seat>> {
        unreachable!()
    }
}
impl cadre::Resource for Visit {
    type TenantId = i64;
    fn tenant_id(&self) -> Option<&i64> {
        None
    }
}
#[derive(Clone, Copy)]
struct AddVisit;
impl Action for AddVisit {
    type On = cadre::Write<Global<CasAuth, Visit>>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.target.id == 8)
    }
}
async fn secondary_proof(main: RawDb, mut analytics: RawDb) -> Result<()> {
    async fn add(cx: &Cx) -> Result<String> {
        let auth = <Auth<CasAuth> as cadre::FromCx>::from_cx(cx)?;
        let mut db = db_for::<PgAnalyticsDb>(cx)?;
        let mut tx = db.begin().await?;
        let grant: Proof<'_, '_, AddVisit, PgAnalyticsDb> = auth
            .write(cx, &mut tx, AddVisit.on(Visit { id: 8 }))
            .await?;
        let (writer, row, _) = grant.into_parts();
        Visit::create().id(row.id).exec(writer).await?;
        tx.commit().await?;
        Ok(row.id.to_string())
    }
    let endpoint = Scope::root().lit("add-visit").post();
    let router = Router::builder()
        .mount(Data::new(main).with_database::<PgAnalyticsDb>(analytics.clone()))
        .mount(&StaticAuth::new(CasAuth, Profile::Test, "pg18"))
        .mount(
            endpoint
                .route(add)
                .protected(Guard::Bearer, Access::Authenticated)
                .format(Format::Json),
        )
        .build();
    let request = endpoint
        .url_static()
        .request("https://app.test")
        .header("origin", "https://app.test")
        .header("authorization", "Bearer pg18")
        .body(Body::empty())
        .unwrap();
    assert_body(router.handle(request).await, "8").await;
    assert_eq!(Visit::get_by_id(&mut analytics, 8).await?.id, 8);
    Ok(())
}

#[derive(Clone, Copy)]
struct ChangeVersion;
impl Action for ChangeVersion {
    type On = cadre::Write<Within<CasAuth>>;
    fn decide(self, _: &Check<Self>) -> Decision {
        Decision::Allow
    }
}

async fn cas(config: &DatabaseConfig) -> Result<()> {
    async fn update(cx: &Cx, _: i64) -> Result<String> {
        let mut db = db(cx)?;
        let mut tx = db.begin().await?;
        let proof =
            StaticAuth::<CasAuth>::authorize_tenant_in_tx(cx, &mut tx, UpdateVersion).await?;
        let update = "UPDATE versions SET version = version + 1 WHERE tenant_id = {tenant} AND version = {1}";
        let cas = || cadre::sql(&proof, update).bind(1_i64);
        let live = cas().exec(&mut tx).await?;
        let stale = cas().exec(&mut tx).await?;
        tx.commit().await?;
        Ok(format!("{live}, {stale}"))
    }

    async fn retry(cx: &Cx, _: i64) -> Result<String> {
        let auth = <Auth<CasAuth> as cadre::FromCx>::from_cx(cx)?;
        let mut db = db(cx)?;
        let mut tx = db.begin().await?;
        let grant = auth.write(cx, &mut tx, ChangeVersion).await?;
        let key = || cadre::IdempotencyKey::new("retry-version");
        let failed: Result<i64> = grant
            .idempotent(key()?, &7, async |g| {
                let (writer, tenant, _) = g.into_parts();
                sql::statement("UPDATE versions SET version = 99 WHERE tenant_id=$1")
                    .bind(tenant)
                    .exec(writer)
                    .await?;
                Err(cadre::Error::msg("reject after update"))
            })
            .await;
        assert!(
            failed
                .unwrap_err()
                .to_string()
                .contains("reject after update")
        );
        let grant = auth.write(cx, &mut tx, ChangeVersion).await?;
        let result = grant
            .idempotent(key()?, &7, async |g| {
                let (writer, tenant, _) = g.into_parts();
                let rows = sql::query("SELECT version FROM versions WHERE tenant_id=$1")
                    .bind(tenant)
                    .exec(writer)
                    .await?;
                assert!(matches!(&rows[..],[Value::Record(r)] if r[..]==[Value::I64(2)]));
                Ok(2_i64)
            })
            .await?;
        tx.commit().await?;
        Ok(result.to_string())
    }
    let mut db = connect_database(
        Driver::Postgres,
        config,
        with_framework_models(ModelSet::new())?,
    )
    .await?;
    cadre::migrate_framework_migrations(&db, Driver::Postgres).await?;
    let create = sql::statement(
        "CREATE TABLE versions (tenant_id BIGINT PRIMARY KEY, version BIGINT NOT NULL)",
    );
    create.exec(&mut db).await?;
    let seed = sql::statement("INSERT INTO versions VALUES (7, 1), (8, 1)");
    seed.exec(&mut db).await?;
    let scope = Scope::root().lit("tenant").param::<i64>("tenant_id");
    let policy = TenantScope::new(&scope);
    let endpoint = scope.lit("cas").post();
    let replay = scope.lit("retry").post();
    let route = endpoint
        .route(update)
        .protected(Guard::Bearer, Access::tenant(&policy));
    let router = Router::builder()
        .mount(Data::new(db.clone()))
        .mount(&StaticAuth::new(CasAuth, Profile::Test, "pg18"))
        .mount(route.format(Format::Json))
        .mount(
            replay
                .route(retry)
                .protected(Guard::Bearer, Access::tenant(&policy))
                .format(Format::Json),
        )
        .build();
    let request = endpoint
        .url(7)?
        .request("https://app.test")
        .header("origin", "https://app.test")
        .header("authorization", "Bearer pg18")
        .body(Body::empty())
        .unwrap();
    assert_body(router.handle(request).await, "1, 0").await;
    for id in [8, 7] {
        let request = replay
            .url(id)?
            .request("https://app.test")
            .header("origin", "https://app.test")
            .header("authorization", "Bearer pg18")
            .body(Body::empty())
            .unwrap();
        let reply = router.handle(request).await;
        if id == 8 {
            assert_eq!(reply.status(), StatusCode::NOT_FOUND);
        } else {
            assert_body(reply, "2").await;
        }
    }
    let versions = sql::query("SELECT version FROM versions ORDER BY tenant_id");
    let rows = versions.exec(&mut db).await?;
    assert!(matches!(&rows[..], [Value::Record(a), Value::Record(b)]
        if a[..] == [Value::I64(2)] && b[..] == [Value::I64(1)]));
    Ok(())
}

fn epoch() -> Timestamp {
    "2026-06-01T12:00:00Z".parse().unwrap()
}

async fn flash(db: RawDb) -> Result<()> {
    let store = ToastyFlashStore::new(db);
    let now = epoch();
    let expiry = now.checked_add(SignedDuration::from_secs(30))?;
    let later = expiry.checked_add(SignedDuration::from_micros(1))?;
    for (nonce, expires_at) in [("once", expiry), ("expired", expiry), ("fresh", later)] {
        let entry = NewFlashEntry {
            nonce_hash: nonce.into(),
            recipient_hash: "guest".into(),
            destination: "/".into(),
            payload_json: "{}".into(),
            created_at: now,
            expires_at,
        };
        store.put(entry).await?;
    }
    let take = || store.consume("once", "guest", "/", now);
    let (a, b) = tokio::try_join!(take(), take())?;
    let payloads = [a, b].into_iter().flatten().collect::<Vec<_>>();
    assert_eq!(payloads, ["{}"]);
    assert_eq!(store.consume("expired", "guest", "/", expiry).await?, None);
    assert_eq!(store.purge_expired(expiry).await?, 1);
    let fresh = store.consume("fresh", "guest", "/", expiry).await?;
    assert_eq!(fresh.as_deref(), Some("{}"));
    Ok(())
}

fn registry() -> Result<JobRegistry> {
    JobRegistry::builder()
        .register_on::<cadre::DefaultQueue, PurgeExpiredFlash>()
        .build()
}

async fn outbox(mut db: RawDb) -> Result<()> {
    let clock = TestClock::new(epoch());
    let registry = registry()?;
    let config = WorkerConfig::default();
    let pool = WorkerPool::new(db.clone(), clock.clone(), registry.clone(), config)?;
    let engine = pool.engine();
    let lease = SignedDuration::from_secs(30);
    let delay = SignedDuration::from_secs(5);
    let mut handle =
        Db::<PrimaryDb>::new(db.clone(), SharedClock(std::sync::Arc::new(clock.clone())));
    let mut tx = handle.begin().await?;
    let job = PurgeExpiredFlash;
    let normal = JobEnqueueOptions::default();
    let deadline = normal.clone().max_age(delay);
    let id = registry.enqueue_in(&mut tx, job, normal.clone()).await?;
    let peer = registry.enqueue_in(&mut tx, job, normal).await?;
    let expired = registry.enqueue_in(&mut tx, job, deadline).await?;
    tx.commit().await?;

    // A competing transaction holds the first row. Claim must skip to the second.
    let mut lock = db.transaction().await?;
    let select = sql::query("SELECT id FROM cadre_outbox WHERE id = $1 FOR UPDATE");
    select.bind(id.get()).exec(&mut lock).await?;
    let claim = || engine.claim_next(DEFAULT_QUEUE, lease);
    let timeout = Duration::from_secs(5);
    let ClaimOutcome::Claimed(job) = tokio::time::timeout(timeout, claim()).await?? else {
        panic!("expected the second job while the first was locked");
    };
    assert_eq!((job.id, job.generation), (peer, 1));
    let renewed = engine.renew(peer, 1, lease).await?;
    assert!(matches!(renewed, FencedOutcome::Applied(_)));
    assert_eq!(engine.ack(peer, 0).await?, FencedOutcome::FenceLost);
    assert_eq!(engine.ack(peer, 1).await?, FencedOutcome::Applied(()));
    lock.rollback().await?;

    let ClaimOutcome::Claimed(job) = claim().await? else {
        panic!("expected the first job after releasing its lock");
    };
    assert_eq!((job.id, job.generation), (id, 1));
    let retry_at = epoch().checked_add(delay)?;
    let retry = engine.retry(id, 1, retry_at, "transient").await?;
    assert_eq!(retry, FencedOutcome::Applied(()));
    assert_eq!(engine.ack(id, 1).await?, FencedOutcome::FenceLost);
    clock.advance(delay);
    let process = || pool.process_one(CancellationToken::new());
    assert_eq!(process().await?, ProcessOutcome::Acked { id });
    assert_eq!(
        process().await?,
        ProcessOutcome::DeadLetteredAtClaim { id: expired }
    );
    let row = OutboxEntry::get_by_id(&mut db, expired).await?;
    assert_eq!(row.state, OutboxState::Dead);
    Ok(())
}

async fn cron(mut db: RawDb) -> Result<()> {
    let clock = TestClock::new(epoch());
    let interval = SignedDuration::from_mins(1);
    let expr = ScheduleExpr::every(interval)?;
    let schedule = CronSchedule::new("flash", expr, |_| PurgeExpiredFlash);
    let schedules = vec![schedule.clone()];
    let config = CronConfig::default();
    let scheduler = CronScheduler::new(db.clone(), clock.clone(), registry()?, schedules, config)?;
    scheduler.seed_cursor("flash", epoch()).await?;
    clock.advance(interval);
    let tick = clock.now_utc();

    let abort = |_| async { Err(Error::msg("abort before commit")) };
    let result = scheduler
        .commit_single_tick_with_hook(&schedule, tick, tick, abort)
        .await;
    let err = result.unwrap_err();
    assert!(err.to_string().contains("abort before commit"), "{err}");
    assert!(CronTick::all().exec(&mut db).await?.is_empty());
    assert!(OutboxEntry::all().exec(&mut db).await?.is_empty());
    let cursor = || scheduler.load_cursor("flash");
    let saved = cursor().await?.unwrap();
    assert_eq!(saved.last_scheduled_for_utc, Some(epoch()));

    let report = scheduler.tick_once().await?;
    let [(name, scheduled_for, outbox_id)] = report.committed.as_slice() else {
        panic!("expected one committed tick: {report:?}");
    };
    assert_eq!((name.as_str(), *scheduled_for), ("flash", tick));
    assert!(scheduler.tick_once().await?.committed.is_empty());
    let ticks = CronTick::all().exec(&mut db).await?;
    let jobs = OutboxEntry::all().exec(&mut db).await?;
    let ([record], [job]) = (ticks.as_slice(), jobs.as_slice()) else {
        panic!("expected a single durable tick and outbox row");
    };
    assert_eq!(record.scheduled_for_utc, tick);
    assert_eq!((record.outbox_id, job.id), (*outbox_id, *outbox_id));
    let saved = cursor().await?.unwrap();
    assert_eq!(saved.last_scheduled_for_utc, Some(tick));
    Ok(())
}

async fn migrations(config: &DatabaseConfig) -> Result<()> {
    const CREATE: &str = "CREATE TABLE ledger (id BIGINT PRIMARY KEY);";
    const ADD: &str = "ALTER TABLE ledger ADD COLUMN label TEXT;";
    const FIRST: MigrationFile = MigrationFile::new(1, "create_ledger", CREATE);
    const SECOND: MigrationFile = MigrationFile::new(2, "add_label", ADD);
    let initial = MigrationSet::new(&[FIRST]);
    let latest = MigrationSet::new(&[FIRST, SECOND]);
    let mut db = connect_database(
        Driver::Postgres,
        config,
        with_framework_models(ModelSet::new())?,
    )
    .await?;
    db.push_schema().await?;
    let report = migrate_database_locked(Driver::Postgres, config, &db, &initial).await?;
    assert_eq!(report.applied(), 1);
    let pending = verify_migrations_applied(&db, &latest).await;
    let drift = pending.unwrap_err().to_string();
    assert!(drift.contains("2 (add_label)"), "{drift}");
    let report = migrate_database_locked(Driver::Postgres, config, &db, &latest).await?;
    assert_eq!((report.applied(), report.skipped()), (1, 1));
    verify_migrations_applied(&db, &latest).await?;
    let mut production = config.clone();
    production.auto_schema = false;
    let prepare = || {
        prepare_primary_database_schema(
            Driver::Postgres,
            &db,
            &production,
            Profile::Production,
            &latest,
        )
    };
    let missing = prepare().await.unwrap_err().to_string();
    assert!(missing.contains("__cadre_migrations"), "{missing}");
    let migrate = || migrate_primary_database_locked(Driver::Postgres, &production, &db, &latest);
    let (a, b) = tokio::try_join!(migrate(), migrate())?;
    for report in [a, b] {
        assert_eq!((report.applied(), report.skipped()), (0, 2));
    }
    prepare().await?;
    framework_migrations::assert_framework_tables(&db).await?;
    let insert = sql::statement("INSERT INTO ledger (id, label) VALUES (1, 'live')");
    insert.exec(&mut db).await?;
    Ok(())
}

#[tokio::test]
async fn postgres_test_loader_isolates_and_removes_schemas() -> Result<()> {
    let cluster;
    let server = if let Ok(url) = std::env::var("CADRE_TEST_POSTGRES_URL") {
        url
    } else {
        let Some(local) = Cluster::start() else {
            return Ok(());
        };
        cluster = local;
        cluster.config("postgres").url.unwrap().expose().clone()
    };
    let config = DatabaseConfig {
        url: Some(server.clone().into()),
        ..Default::default()
    };
    let mut admin = connect_database(Driver::Postgres, &config, ModelSet::new()).await?;
    let version = sql::query("SELECT current_setting('server_version_num')::bigint / 10000")
        .exec(&mut admin)
        .await?;
    assert!(matches!(&version[..], [Value::Record(row)] if row[..] == [Value::I64(18)]));

    cadre::verify_schema_matches_migrations(&PRIMARY_SCHEMA, &config, true).await?;
    const INCOMPLETE_ENUM: MigrationSet = MigrationSet::new(&[MigrationFile::new(
        1,
        "initial",
        "CREATE TYPE parcel_state AS ENUM ('ready');
-- #[toasty::breakpoint]
CREATE TABLE parcels (id BIGINT PRIMARY KEY, state parcel_state NOT NULL);",
    )]);
    let incomplete = Schema::postgres(|| toasty::models!(Parcel), INCOMPLETE_ENUM);
    let error = cadre::verify_schema_matches_migrations(&incomplete, &config, false)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("enum parcel_state") && error.contains("sent"),
        "{error}"
    );

    assert_eq!(PRIMARY_SCHEMA.driver(), Driver::Postgres);
    let open = || {
        cadre::advanced::UncheckedAppBuilder::new()
            .database::<PgAnalyticsDb>(Schema::postgres(|| toasty::models!(Account), ACCOUNTS))
            .database::<PrimaryDb>(PRIMARY_SCHEMA)
            .finish()
            .test()
            .postgres(&server)
            .open()
    };
    let first = open().await?;
    let second = open().await?;
    let mut schemas = std::collections::HashSet::new();
    for runtime in [&first, &second] {
        let mut main = runtime.db().raw()?;
        let mut analytics = runtime.db_for::<PgAnalyticsDb>()?.raw()?;
        verify_framework_migrations_applied(&main).await?;
        assert!(
            verify_framework_migrations_applied(&analytics)
                .await
                .is_err()
        );
        for db in [&mut main, &mut analytics] {
            verify_migrations_applied(db, &ACCOUNTS).await?;
            Account::create().id(1).exec(db).await?;
            let rows = sql::query("SELECT current_schema()::text").exec(db).await?;
            assert!(
                matches!(&rows[..], [Value::Record(row)] if matches!(&row[..], [Value::String(name)] if schemas.insert(name.clone())))
            );
        }
    }
    let mut analytics = first.db_for::<PgAnalyticsDb>()?;
    let mut read: ReadTx<'_, PgAnalyticsDb> = analytics.begin_read().await?;
    assert_eq!(Account::all().count().exec(&mut read).await?, 1);
    let mut nested = read.savepoint().await?;
    let error = Account::create().id(2).exec(&mut nested).await.unwrap_err();
    assert!(error.is_read_only_transaction());
    // Rejection before dispatch leaves the Postgres transaction usable.
    assert_eq!(Account::all().count().exec(&mut nested).await?, 1);
    nested.rollback().await?;
    read.commit().await?;
    drop(analytics);
    drop((first, second));
    for name in schemas {
        assert!(
            sql::query("SELECT nspname::text FROM pg_namespace WHERE nspname::text = $1")
                .bind(name)
                .exec(&mut admin)
                .await?
                .is_empty()
        );
    }
    Ok(())
}
