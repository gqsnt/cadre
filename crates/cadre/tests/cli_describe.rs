use std::{
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use cadre::{
    Access, Guard, PurgeExpiredFlash, RateLimit, ScheduleExpr, Secret, Supervisor, clap,
    jiff::SignedDuration,
    prelude::*,
    toasty::{Executor, ModelSet},
};

fn parse<const N: usize>(args: [&str; N]) -> Cli {
    Cli::try_parse_from(args).unwrap()
}

async fn db_fixture() -> Db {
    Db::builder()
        .models(with_framework_models(ModelSet::new()).unwrap())
        .connect("sqlite::memory:")
        .await
        .unwrap()
}

async fn ok(_: &Cx) -> Result<&'static str> {
    Ok("ok")
}

#[derive(Clone)]
struct User;

impl AuthUser for User {
    type Id = u64;

    fn id(&self) -> u64 {
        1
    }

    fn session_auth_hash(&self) -> &[u8] {
        b"test"
    }
}

#[derive(Default)]
struct Users;

impl IdentityLoader for Users {
    type User = User;
    type TenantId = u64;
    type Membership = ();
    type BearerGrant = ();
    type SessionMeta = ();

    async fn load_user(&self, _: &mut dyn Executor, _: u64) -> Result<Option<User>> {
        Ok(None)
    }

    async fn load_membership(&self, _: &mut dyn Executor, _: &u64, _: &User) -> Result<Option<()>> {
        Ok(None)
    }
}

#[test]
fn help_and_worker_arguments_parse_without_config_or_database() {
    let help = Cli::<NoCliCommands>::try_parse_from(["app", "--help"]).unwrap_err();
    assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
    for command in [
        "serve",
        "serve-http",
        "worker",
        "cron",
        "migrate",
        "seed",
        "check",
        "describe",
    ] {
        assert!(
            help.to_string()
                .lines()
                .any(|line| line.split_whitespace().next() == Some(command))
        );
    }

    let cli = parse([
        "app",
        "--config",
        "app.toml",
        "worker",
        "--queues",
        "mail,fast",
        "--secrets",
        "app.secrets.toml",
    ]);
    assert_eq!(cli.config.unwrap().to_str(), Some("app.toml"));
    assert_eq!(cli.secrets.unwrap().to_str(), Some("app.secrets.toml"));
    assert!(matches!(cli.command, CadreCommand::Worker { queues } if queues == ["mail", "fast"]));
}

#[tokio::test]
async fn describe_reads_materialized_route_and_service_metadata() {
    let app = App::builder(db_fixture().await, Profile::Test)
        .auth_managed::<Users>()
        .queue::<DefaultQueue>()
        .cron(|cron| cron.flash_purge(ScheduleExpr::every(SignedDuration::from_secs(60)).unwrap()))
        .mount(
            Scope::root()
                .lit("api")
                .post()
                .route(ok)
                .protected(Guard::Bearer, Access::Authenticated)
                .format(Format::Json)
                .rate_limited("api", RateLimit::per_min(NonZeroU32::new(60).unwrap()))
                .body_limit(4097)
                .cors(CorsPolicy::origins(["HTTPS://CLIENT.TEST:443"])),
        )
        .mount(
            Scope::root()
                .lit("hook")
                .post()
                .route(ok)
                .protected(Guard::None, Access::Public)
                .format(Format::Json)
                .webhook(WebhookVerifier::new(Secret::new(
                    b"private-hook-key".to_vec(),
                ))),
        )
        .mount(
            Scope::root()
                .lit("lazy-hook")
                .post()
                .route(ok)
                .protected(Guard::None, Access::Public)
                .format(Format::Json)
                .webhook_from::<Secret<Vec<u8>>>(|_| {
                    panic!("verifier resolves only at request time")
                }),
        )
        .build_or_panic();

    let description = app.describe();
    let api = description
        .routes
        .iter()
        .find(|route| route.path == "/api")
        .unwrap();
    assert_eq!(api.method, "POST");
    assert_eq!(api.guard, Some("bearer"));
    assert_eq!(api.access, Some("authenticated"));
    assert_eq!(api.security_class, Some("authenticated"));
    assert_eq!(api.format, Some("json"));
    assert_eq!(api.rate_limit.as_deref(), Some("60/min by IP (burst 1)"));
    assert_eq!(api.body_limit_bytes, Some(4097));
    assert_eq!(api.cors_origins, ["https://client.test"]);
    assert!(!api.webhook);
    assert!(
        description
            .routes
            .iter()
            .any(|route| route.path == "/hook" && route.webhook)
    );
    assert!(
        description
            .routes
            .iter()
            .any(|route| route.path == "/lazy-hook" && route.webhook)
    );
    assert_eq!(description.databases, [PrimaryDb::NAME]);
    assert_eq!(description.queues[0].name, DefaultQueue::NAME);
    assert_eq!(description.jobs[0].name, PurgeExpiredFlash::NAME);
    assert_eq!(description.crons[0].id, PurgeExpiredFlash::NAME);

    let mut output = Vec::new();
    app.run_with_output(parse(["app", "describe", "--json"]), &mut output)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(json, serde_json::to_value(&description).unwrap());
    assert!(
        !String::from_utf8(output)
            .unwrap()
            .contains("private-hook-key")
    );

    let mut output = Vec::new();
    app.run_with_output(parse(["app", "routes"]), &mut output)
        .await
        .unwrap();
    let table = String::from_utf8(output).unwrap();
    assert_eq!(table, description.to_string());
    assert_eq!(
        table
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        [
            "METHOD",
            "PATH",
            "GUARD",
            "ACCESS",
            "CLASS",
            "FORMAT",
            "LIMIT",
            "BODY",
            "CORS/WEBHOOK"
        ]
    );
}

#[derive(Debug, clap::Subcommand)]
enum Commands {
    Seed { count: usize },
}

impl CliCommands for Commands {
    async fn run(self, app: &App) -> Result<()> {
        let Self::Seed { count } = self;
        assert_eq!(app.profile(), Profile::Test);
        assert_eq!(count, 42);
        Ok(())
    }
}

#[tokio::test]
async fn operations_check_seed_worker_and_custom_dispatch() {
    let seeded = Arc::new(AtomicUsize::new(0));
    for profile in [Profile::Production, Profile::Test] {
        let db = db_fixture().await;
        let builder = || {
            App::builder(db.clone(), profile)
                .public_origin(PublicOrigin::parse("https://app.test").unwrap())
                .cursor_key([1; 32])
                .flash_key([2; 32])
        };
        let calls_in_seed = seeded.clone();
        let app = builder()
            .seeder(move |app| {
                let profile = app.profile();
                let calls = calls_in_seed.clone();
                async move {
                    assert_eq!(profile, Profile::Test);
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            })
            .build_or_panic();
        let result = app.run(parse(["app", "seed"])).await;
        if profile == Profile::Production {
            assert!(result.unwrap_err().to_string().contains("Production"));
            let error = builder()
                .build_or_panic()
                .run(parse(["app", "seed"]))
                .await
                .unwrap_err();
            assert!(error.to_string().contains("Production"));
            assert_eq!(seeded.load(Ordering::SeqCst), 0);
        } else {
            result.unwrap();
            assert_eq!(seeded.load(Ordering::SeqCst), 1);
            let mut output = Vec::new();
            app.run_with_output(parse(["app", "check"]), &mut output)
                .await
                .unwrap();
            assert_eq!(output, b"OK\n");

            let worker = parse(["app", "worker", "--queues", "unknown"]);
            assert!(
                app.run(worker)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("undeclared queue `unknown`")
            );

            let cli = Cli::<Commands>::try_parse_from(["app", "cli", "seed", "42"]).unwrap();
            app.run(cli).await.unwrap();
        }
    }
}

#[tokio::test]
async fn describe_omits_disabled_cron_schedules() {
    let mut config = Config::test();
    config.cron.enabled = false;
    let app = App::from_config_with_db(config, db_fixture().await)
        .queue::<DefaultQueue>()
        .cron(|cron| cron.flash_purge(ScheduleExpr::every(SignedDuration::from_secs(60)).unwrap()))
        .build_or_panic();
    assert!(app.cron_scheduler().is_none());
    assert!(app.describe().crons.is_empty());
}

#[tokio::test]
async fn worker_requires_queues_and_supervisor_commands_reject_a_draining_app() {
    let app = App::builder(db_fixture().await, Profile::Test).build_or_panic();
    let error = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        app.run(parse(["app", "worker"])),
    )
    .await
    .expect("worker without queues must exit immediately")
    .unwrap_err();
    assert!(error.to_string().contains("no worker queues configured"));

    let handle = app.supervisor_handle();
    Supervisor::background_only(handle.clone())
        .run_until(std::future::ready(()))
        .await;
    assert!(handle.is_draining());
    for command in ["serve", "serve-http", "worker", "cron"] {
        let error = app.run(parse(["app", command])).await.unwrap_err();
        assert!(
            error.to_string().contains("already draining"),
            "{command}: {error}"
        );
    }
    app.run_with_output(parse(["app", "describe"]), Vec::new())
        .await
        .unwrap();
}

struct MainDb;
const CREATE_LEDGER: MigrationFile = MigrationFile::new(
    1,
    "create_ledger",
    "CREATE TABLE ledger (id INTEGER PRIMARY KEY);",
);
const MIGRATIONS: MigrationSet = MigrationSet::new(&[CREATE_LEDGER]);

impl Database for MainDb {
    const NAME: &'static str = "main";

    fn models() -> ModelSet {
        ModelSet::new()
    }

    fn migrations() -> MigrationSet {
        MIGRATIONS
    }
}

#[tokio::test]
async fn queue_must_use_the_primary_database() {
    struct ReportsDb;
    impl Database for ReportsDb {
        const NAME: &'static str = "reports";

        fn models() -> ModelSet {
            ModelSet::new()
        }
    }

    let mut config = Config::test();
    config.databases.get_mut("main").unwrap().auto_schema = true;
    let config = config.with_database(
        ReportsDb::NAME,
        DatabaseConfig {
            memory: true,
            auto_schema: true,
            ..DatabaseConfig::default()
        },
    );
    let error = App::from_config(config)
        .database::<ReportsDb>()
        .database::<MainDb>()
        .queue::<DefaultQueue>()
        .build()
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("queue `default` uses database `main`")
            && error.contains("primary database `reports`"),
        "{error}"
    );
}

#[tokio::test]
async fn production_migrate_can_apply_pending_migrations_before_regular_startup() {
    let path =
        std::env::temp_dir().join(format!("cadre-cli-migrate-{}.sqlite", std::process::id()));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let file = Cleanup(path);
    let config = Config::from_toml_str_with_env(
        r#"
[app]
name = "ledger"
profile = "production"
public_origin = "https://app.test"
[secrets]
master_key = "${secret:master}"
[jobs.queues.default]
"#,
        "master = '0123456789abcdef0123456789abcdef'",
        |_| None,
    )
    .unwrap()
    .with_database(
        "main",
        DatabaseConfig {
            path: Some(file.0.clone()),
            ..DatabaseConfig::default()
        },
    );
    let builder = || {
        App::from_config(config.clone())
            .database::<MainDb>()
            .queue::<DefaultQueue>()
    };

    let error = builder().build().await.unwrap_err();
    assert!(error.to_string().contains("create_ledger"));
    let error = builder().run(parse(["app", "check"])).await.unwrap_err();
    assert!(error.to_string().contains("create_ledger"));
    builder().run(parse(["app", "migrate"])).await.unwrap();
    let app = builder().build().await.unwrap();
    verify_framework_migrations_applied(&app.db())
        .await
        .unwrap();
    verify_migrations_applied(&app.db(), &MIGRATIONS)
        .await
        .unwrap();
}
