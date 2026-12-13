use std::{
    env, fs,
    path::Path,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use cadre::{
    AppClock, Clock, Config, ConfigDocument, ConfigSection, Database, Db, DefaultQueue, Delivery,
    JobCx, JobEnqueueOptions, MigrationFile, MigrationSet, Mountable, PrimaryDb, Profile, Result,
    RouteTree, RuntimeLoader, RuntimeScope, Scope, Secret, Service, TestClock, TestLoader,
    advanced::UncheckedAppBuilder,
    define,
    define::Job as _,
    toasty::{ModelSet, sql},
    topcoat::router::RouterBuilder,
    verify_framework_migrations_applied,
};
use serde::{Deserialize, Serialize};

#[path = "support/test_dir.rs"]
mod test_dir;
use test_dir::TestDir;

struct AnalyticsDb;

const PRIMARY_SCHEMA: cadre::Schema = cadre::Schema::sqlite(ModelSet::new, {
    const MIGRATIONS: &[MigrationFile] = &[MigrationFile::new(
        1,
        "accounts",
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY);",
    )];
    MigrationSet::new(MIGRATIONS)
});

impl Database for AnalyticsDb {
    const NAME: &'static str = "analytics";
}
const ANALYTICS_SCHEMA: cadre::Schema = cadre::Schema::sqlite(ModelSet::new, {
    const MIGRATIONS: &[MigrationFile] = &[MigrationFile::new(
        1,
        "visits",
        "CREATE TABLE visits (id INTEGER PRIMARY KEY);",
    )];
    MigrationSet::new(MIGRATIONS)
});

#[derive(Deserialize)]
struct MailConfig {
    key: Secret<String>,
}

impl ConfigSection for MailConfig {
    const PATH: &'static str = "services.mailer";
}

#[derive(Clone)]
struct Mailer(Secret<String>);

impl define::Service for Mailer {
    type Inputs = Config<MailConfig>;

    fn boot(config: Self::Inputs) -> Result<Self> {
        Ok(Self(config.into_inner().key))
    }
}

#[derive(Clone)]
struct Reporting {
    mailer: Mailer,
    clock: Arc<dyn Clock>,
}

impl define::Service for Reporting {
    type Inputs = (Service<Mailer>, Db<AnalyticsDb>, AppClock);

    fn boot(
        (mailer, _, clock): (Service<Mailer>, Db<AnalyticsDb>, Arc<dyn Clock>),
    ) -> Result<Self> {
        Ok(Self {
            mailer: mailer.into_inner(),
            clock,
        })
    }
}

struct EmptyRoutes(Scope<()>);

impl Mountable for EmptyRoutes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder
    }
}

impl RouteTree for EmptyRoutes {
    fn root_scope(&self) -> &Scope<()> {
        &self.0
    }
}

fn blueprint() -> UncheckedAppBuilder {
    UncheckedAppBuilder::new()
        .database::<PrimaryDb>(PRIMARY_SCHEMA)
        .database::<AnalyticsDb>(ANALYTICS_SCHEMA)
        .service::<Mailer>()
        .service::<Reporting>()
}

fn clock() -> TestClock {
    TestClock::new("2026-07-01T10:00:00Z".parse().unwrap())
}

#[test]
fn cli_arguments_work_in_empty_directory() {
    let dir = TestDir::new();
    let result = Command::new(env::current_exe().unwrap())
        .args(["--exact", "cli_arguments_in_child"])
        .env("CADRE_TEST_RUNTIME_LOADER_CHILD", "1")
        .env_remove("CADRE_CONFIG")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

#[tokio::test]
async fn cli_arguments_in_child() {
    if env::var_os("CADRE_TEST_RUNTIME_LOADER_CHILD").is_none() {
        return;
    }
    assert!(!Path::new("cadre.toml").exists());

    let mut help = Vec::new();
    blueprint()
        .finish()
        .run_with(["app", "--help"], &mut help)
        .await
        .unwrap();
    let help = String::from_utf8(help).unwrap();
    for mode in [
        "serve",
        "serve-http",
        "worker",
        "cron",
        "migrate",
        "check",
        "describe",
    ] {
        assert!(
            help.lines()
                .any(|line| line.split_whitespace().next() == Some(mode)),
            "{help}"
        );
    }
    for command in ["seed", "cli", "routes"] {
        let error = blueprint()
            .finish()
            .run_with(["app", command], &mut Vec::new())
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("unrecognized subcommand"), "{error}");
        assert!(error.contains(command), "{error}");
    }
    let error = blueprint()
        .finish()
        .run_with(["app"], &mut Vec::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("base configuration file"), "{error}");
}

#[tokio::test]
async fn check_validates_the_runtime_and_describe_reads_declarations() {
    let dir = TestDir::new();
    let config = dir.write(
        "app.toml",
        &format!(
            r#"
[app]
profile = "development"
[databases.main]
path = '{}'
auto_schema = true
[databases.analytics]
path = '{}'
auto_schema = true
[services.mailer]
key = '${{secret:mailer_key}}'
"#,
            dir.path().join("main.db").display(),
            dir.path().join("analytics.db").display()
        ),
    );
    let secrets = dir.write("secrets.toml", "mailer_key = 'test mailer'");
    let args = [
        "app",
        "--config",
        config.to_str().unwrap(),
        "--secrets",
        secrets.to_str().unwrap(),
    ];
    let declare = || {
        blueprint()
            .work::<(cadre::On<DefaultQueue, (ReportJob,)>,)>(cadre::Housekeeping::Disabled)
            .routes_with(|boot| {
                assert_eq!(
                    boot.service::<Reporting>()?.mailer.0.expose(),
                    "test mailer"
                );
                Ok(EmptyRoutes(Scope::root()))
            })
            .finish()
    };

    let mut output = Vec::new();
    declare()
        .run_with(args.into_iter().chain(["migrate"]), Vec::new())
        .await
        .unwrap();
    declare()
        .run_with(args.into_iter().chain(["check"]), &mut output)
        .await
        .unwrap();
    assert_eq!(output, b"OK\n");

    let mut output = Vec::new();
    declare()
        .run_with(args.into_iter().chain(["describe", "--json"]), &mut output)
        .await
        .unwrap();
    let description: cadre::serde_json::Value = cadre::serde_json::from_slice(&output).unwrap();
    assert_eq!(
        description["databases"],
        cadre::serde_json::json!(["analytics", "main"])
    );
    assert_eq!(description["jobs"][0]["name"], ReportJob::NAME);
    assert_eq!(
        description["runtime_route_trees"][0],
        std::any::type_name::<EmptyRoutes>()
    );
}

const PRODUCTION_CONFIG: &str = r#"
[app]
profile = "production"
public_origin = "https://app.test"
[databases.main]
url = '${secret:main_url}'
[databases.analytics]
path = 'analytics.db'
[services.mailer]
key = '${secret:mailer_key}'
[services.payment]
key = '${secret:payment_key}'
"#;

#[tokio::test]
async fn production_migrate_only_resolves_database_secrets() {
    let dir = TestDir::new();
    let config = dir.write("cadre.toml", PRODUCTION_CONFIG);
    let main_file = dir.path().join("main.db");
    let secrets = dir.write("secrets.toml", "");
    let args = [
        "app",
        "--config",
        config.to_str().unwrap(),
        "--secrets",
        secrets.to_str().unwrap(),
    ];
    let mut output = Vec::new();
    let blueprint = || {
        blueprint().routes_with(|_| -> Result<EmptyRoutes> { panic!("migrate built HTTP routes") })
    };
    blueprint()
        .finish()
        .run_with(
            args.into_iter()
                .chain(["migrate", "--database", "analytics"]),
            &mut output,
        )
        .await
        .unwrap();
    assert!(!main_file.exists());
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "analytics: 1 app migrations applied, 0 skipped\n"
    );

    fs::write(
        &config,
        PRODUCTION_CONFIG.replace("url = '${secret:main_url}'", "path = 'main.db'"),
    )
    .unwrap();
    let mut output = Vec::new();
    blueprint()
        .finish()
        .run_with(args.into_iter().chain(["migrate"]), &mut output)
        .await
        .unwrap();
    let output = String::from_utf8(output).unwrap();
    assert!(
        output.contains("main: 1 app migrations applied"),
        "{output}"
    );
    assert!(
        output.contains("framework migrations up to date"),
        "{output}"
    );
    assert!(
        output.contains("analytics: 0 app migrations applied, 1 skipped"),
        "{output}"
    );

    let runtime: RuntimeScope = blueprint()
        .finish()
        .runtime()
        .config_path(&config)
        .secrets_path(&secrets)
        .all_databases()
        .open()
        .await
        .unwrap();
    let mut main = runtime.primary_db().unwrap();
    let mut analytics = runtime.db_for::<AnalyticsDb>().unwrap();
    verify_framework_migrations_applied(&main).await.unwrap();
    assert!(
        verify_framework_migrations_applied(&analytics.raw().unwrap())
            .await
            .is_err()
    );
    sql::query("SELECT id FROM accounts")
        .exec(&mut main)
        .await
        .unwrap();
    sql::query("SELECT id FROM visits")
        .exec(&mut analytics)
        .await
        .unwrap();

    let error = blueprint()
        .finish()
        .run_with(args.into_iter().chain(["serve"]), &mut Vec::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("secrets.master_key"), "{error}");
}

const SELECTIVE_CONFIG: &str = r#"
[app]
profile = "test"
[secrets]
master_key = '${secret:missing_master_key}'
[databases.main]
url = '${secret:missing_main}'
[databases.analytics]
memory = true
auto_schema = true
[services.mailer]
key = '${secret:mailer_key}'
[services.payment]
key = '${secret:missing_payment}'
"#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RelayConfig {
    host: String,
    token: Secret<String>,
}

impl define::Config for RelayConfig {
    const PATH: &'static str = "services.notifications.relay";
}

#[derive(Clone)]
struct Relay(Option<(String, Secret<String>)>);

impl define::Service for Relay {
    type Inputs = Option<Config<RelayConfig>>;

    fn boot(config: Self::Inputs) -> Result<Self> {
        Ok(Self(config.map(|Config(relay)| (relay.host, relay.token))))
    }
}

#[tokio::test]
async fn full_boot_rejects_unknown_fields_in_an_optional_section() {
    let source = r#"
[app]
profile = "test"
[databases.main]
memory = true
auto_schema = true
[services.notifications.relay]
host = "smtp"
token = "test"
typo = true
"#;
    let config = cadre::ResolvedConfig::from_toml_str_with_env(source, None, |_| None).unwrap();
    let error = UncheckedAppBuilder::new()
        .database::<PrimaryDb>(PRIMARY_SCHEMA)
        .service::<Relay>()
        .finish()
        .build_with_config(config, cadre::ServiceOverrides::new())
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("services.notifications.relay.typo"),
        "{message}"
    );
    assert!(message.contains("unknown field"), "{message}");
}

#[tokio::test]
async fn optional_config_only_skips_absent_sections_in_scoped_boot() {
    use cadre::ServiceInputs;

    fn check_input<T: ServiceInputs<Values = T> + cadre::env::InputNeeds<Needs = cadre::Nil>>() {
        assert_eq!(T::sections(), ["services.notifications.relay"]);
    }
    check_input::<Config<RelayConfig>>();
    check_input::<Option<Config<RelayConfig>>>();

    async fn boot(settings: &str) -> Result<RuntimeScope> {
        let source = format!("{SELECTIVE_CONFIG}\n{settings}");
        let doc = ConfigDocument::from_toml_str_with_env(&source, None, |name| match name {
            "CADRE_SECRET_RELAY" => Some("resolved".into()),
            "CADRE_SECRET_UNAVAILABLE" => None,
            name if name.starts_with("CADRE_SECRET_") => panic!("unexpected lookup {name}"),
            _ => None,
        })?;
        blueprint()
            .service::<Relay>()
            .finish()
            .runtime()
            .config_document(doc)
            .service::<Relay>()
            .clock(clock())
            .open()
            .await
    }

    let absent = boot("[services.notifications.other]").await.unwrap();
    assert!(absent.service::<Relay>().unwrap().0.is_none());
    let present = boot("[services.notifications.relay]\nhost = 'smtp'\ntoken = '${secret:relay}'")
        .await
        .unwrap();
    let (host, token) = present.service::<Relay>().unwrap().0.as_ref().unwrap();
    assert_eq!(host, "smtp");
    assert_eq!(token.expose(), "resolved");

    for (body, path) in [
        ("host = 'smtp'", "services.notifications.relay.token"),
        (
            "host = 1\ntoken = 'test'",
            "services.notifications.relay.host",
        ),
        (
            "host = 'smtp'\ntoken = '${secret:unavailable}'",
            "services.notifications.relay.token",
        ),
        (
            "host = 'smtp'\ntoken = 'test'\nextra = true",
            "services.notifications.relay.extra",
        ),
    ] {
        let error = boot(&format!("[services.notifications.relay]\n{body}"))
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains(path), "{error}");
    }
    let error = boot("[services]\nnotifications = false")
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains(RelayConfig::PATH), "{error}");
}

#[tokio::test]
async fn selective_scope_does_not_open_or_resolve_unrequested_resources() {
    let document = ConfigDocument::from_toml_str_with_env(SELECTIVE_CONFIG, None, |name| {
        assert!(
            !name.starts_with("CADRE_SECRET_"),
            "unexpected lookup {name}"
        );
        None
    })
    .unwrap();
    let rt = blueprint()
        .finish()
        .runtime()
        .database::<AnalyticsDb>()
        .config_document(document)
        .open()
        .await
        .unwrap();
    assert!(rt.primary_db().is_err());
    assert!(rt.db().is_err());
    assert!(rt.primary_db().is_err());
    assert!(rt.jobs().is_err());
    assert!(
        rt.service::<Mailer>()
            .err()
            .unwrap()
            .to_string()
            .contains("not requested")
    );
    let mut analytics = rt.database::<AnalyticsDb>().unwrap().raw().unwrap();
    sql::query("SELECT id FROM visits")
        .exec(&mut analytics)
        .await
        .unwrap();
    assert!(
        verify_framework_migrations_applied(&analytics)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn requested_service_opens_transitive_database_and_peer_inputs() {
    let lookups = AtomicUsize::new(0);
    let source_guard = Arc::new(());
    let weak_guard = Arc::downgrade(&source_guard);
    let document = ConfigDocument::from_toml_str_with_env(SELECTIVE_CONFIG, None, {
        let lookups = &lookups;
        move |name| match name {
            "CADRE_SECRET_MAILER_KEY" => {
                let _ = &source_guard;
                lookups.fetch_add(1, Ordering::Relaxed);
                Some("test mailer".into())
            }
            name if name.starts_with("CADRE_SECRET_") => panic!("unexpected lookup {name}"),
            _ => None,
        }
    })
    .unwrap();
    let clock = clock();
    let rt: RuntimeScope = blueprint()
        .finish()
        .runtime()
        .config_document(document)
        .service::<Reporting>()
        .service::<Mailer>()
        .clock(clock.clone())
        .open()
        .await
        .unwrap();
    assert!(weak_guard.upgrade().is_none());
    assert_eq!(lookups.load(Ordering::Relaxed), 1);
    let reporting = rt.service::<Reporting>().unwrap();
    assert_eq!(reporting.mailer.0.expose(), "test mailer");
    assert_eq!(rt.service::<Mailer>().unwrap().0.expose(), "test mailer");
    assert_eq!(reporting.clock.now_utc(), clock.now_utc());
    assert!(rt.db_for::<AnalyticsDb>().is_ok());
    assert!(rt.primary_db().is_err());
}

#[derive(Deserialize, Serialize)]
struct ReportJob;

impl define::Job for ReportJob {
    type Inputs = ();
    const NAME: &'static str = "runtime.report";

    async fn run(self, _: &JobCx, _: Delivery, _: ()) -> Result<()> {
        panic!("enqueue startup must not start a worker");
    }
}

#[tokio::test]
async fn jobs_use_primary_and_stamp_detached_transactions() {
    let settings = r#"
[app]
profile = "test"
[databases.main]
memory = true
auto_schema = true
"#;
    let document = ConfigDocument::from_toml_str_with_env(settings, None, |_| None).unwrap();
    let clock = clock();
    let rt = blueprint()
        .work::<(cadre::On<DefaultQueue, (ReportJob,)>,)>(cadre::Housekeeping::Disabled)
        .routes_with(|_| -> Result<EmptyRoutes> { panic!("scoped startup built HTTP routes") })
        .finish()
        .runtime()
        .database::<PrimaryDb>()
        .jobs()
        .clock(clock.clone())
        .config_document(document)
        .open()
        .await
        .unwrap();
    assert_eq!(rt.clock().now_utc(), clock.now_utc());
    assert_eq!(rt.shared_clock().now_utc(), clock.now_utc());
    let mut db = rt.db().unwrap();
    let mut tx = db.begin().await.unwrap();
    assert_eq!(tx.now_utc(), clock.now_utc());
    rt.jobs()
        .unwrap()
        .enqueue_with(&mut tx, ReportJob, JobEnqueueOptions::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut primary = rt.primary_db().unwrap();
    let rows = sql::query("SELECT id FROM cadre_outbox")
        .exec(&mut primary)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
}

#[tokio::test]
async fn production_guard_uses_document_profile() {
    for (name, profile) in [
        ("production", Profile::Production),
        ("development", Profile::Development),
        ("test", Profile::Test),
    ] {
        let source = format!("[app]\nprofile = '{name}'");
        let document = ConfigDocument::from_toml_str_with_env(&source, None, |_| None).unwrap();
        let rt = UncheckedAppBuilder::new()
            .finish()
            .runtime()
            .config_document(document)
            .open()
            .await
            .unwrap();
        assert_eq!(rt.profile(), profile);
        assert_eq!(
            rt.require_non_production().is_err(),
            profile == Profile::Production
        );
    }
}

#[test]
fn script_wrapper_skips_schema_checks_on_request() {
    let document = ConfigDocument::from_toml_str_with_env(
        "[app]\nprofile = 'test'\n[databases.main]\nmemory = true",
        None,
        |_| None,
    )
    .unwrap();
    let loader: RuntimeLoader<'_> = blueprint()
        .finish()
        .runtime()
        .config_document(document)
        .database::<PrimaryDb>()
        .skip_schema_check();
    loader
        .run(|rt| async move {
            assert!(rt.db().is_ok());
            assert!(rt.db_for::<AnalyticsDb>().is_err());
            assert!(
                verify_framework_migrations_applied(&rt.primary_db()?)
                    .await
                    .is_err()
            );
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn test_loader_synthesizes_databases_and_queues_and_injects_dependencies() {
    let clock = clock();
    let route_clock = clock.clone();
    let dir = TestDir::new();
    let analytics = dir.path().join("analytics.db");
    let bind = "127.0.0.1:0".to_owned();
    let loader: TestLoader<'_> = blueprint()
        .work::<()>(cadre::Housekeeping::Enabled)
        .routes_with(move |boot| {
            assert_eq!(boot.profile(), Profile::Test);
            assert_eq!(boot.clock().now_utc(), route_clock.now_utc());
            assert_eq!(boot.service::<Mailer>()?.0.expose(), "replacement");
            assert_eq!(
                boot.service::<Reporting>()?.clock.now_utc(),
                route_clock.now_utc()
            );
            Ok(EmptyRoutes(Scope::root()))
        })
        .finish()
        .test()
        .profile(Profile::Test)
        .clock(clock.clone())
        .replace(Mailer(Secret::new("replacement".to_owned())))
        .database_at::<AnalyticsDb>(&analytics)
        .config(|config| {
            assert!(config.databases()["main"].memory);
            assert!(config.databases()["main"].auto_schema);
            assert!(config.jobs().queues.contains_key("default"));
            config.server_mut().bind.clone_from(&bind);
        });
    let app = loader.open().await.unwrap();
    assert_eq!(app.profile(), Profile::Test);
    assert_eq!(app.bind_addr(), bind);
    assert_eq!(app.clock().now_utc(), clock.now_utc());
    assert_eq!(app.database_names(), ["analytics", "main"]);
    assert_eq!(app.queue_names(), ["default"]);
    assert!(analytics.exists());
    let mut main = app.db_for::<PrimaryDb>().unwrap();
    let mut analytics = app.db_for::<AnalyticsDb>().unwrap();
    sql::query("SELECT id FROM accounts")
        .exec(&mut main)
        .await
        .unwrap();
    sql::query("SELECT id FROM visits")
        .exec(&mut analytics)
        .await
        .unwrap();
}

#[tokio::test]
async fn test_loader_checks_production_keys_and_schema() {
    let error = UncheckedAppBuilder::new()
        .finish()
        .test()
        .profile(Profile::Production)
        .open()
        .await
        .unwrap_err();
    assert!(error.to_string().contains("secrets.master_key"));
    let document = ConfigDocument::from_toml_str_with_env(
        "[secrets]\nmaster_key = '${secret:master}'",
        "master = '0123456789abcdef0123456789abcdef'",
        |_| None,
    )
    .unwrap();
    let error = UncheckedAppBuilder::new()
        .database::<PrimaryDb>(PRIMARY_SCHEMA)
        .finish()
        .test()
        .config_document(document)
        .config(|config| config.databases_mut().get_mut("main").unwrap().auto_schema = true)
        .open()
        .await
        .unwrap_err();
    assert!(error.to_string().contains("auto_schema"), "{error}");
}

#[tokio::test]
async fn test_loader_accepts_typed_section_bodies() {
    let runtime = blueprint()
        .finish()
        .test()
        .section_toml::<MailConfig>("key = 'mailer'")
        .unwrap()
        .open()
        .await
        .unwrap();
    let section = runtime.config().unwrap().require::<MailConfig>().unwrap();
    assert_eq!(section.key.expose(), "mailer");
}

#[tokio::test]
async fn postgres_loader_requires_server_before_opening_sqlite() {
    // Remove the server setting in a subprocess so parallel tests keep their environment.
    if env::var_os("CADRE_TEST_POSTGRES_URL").is_some() {
        let result = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "postgres_loader_requires_server_before_opening_sqlite",
            ])
            .env_remove("CADRE_TEST_POSTGRES_URL")
            .status()
            .unwrap();
        assert!(result.success());
        return;
    }
    let dir = TestDir::new();
    let blueprint = || {
        UncheckedAppBuilder::new()
            .database::<PrimaryDb>(PRIMARY_SCHEMA)
            .database::<AnalyticsDb>(cadre::Schema::postgres(
                ModelSet::new,
                MigrationSet::new(&[]),
            ))
    };
    let loader = || {
        blueprint()
            .finish()
            .test()
            .database_at::<PrimaryDb>(dir.path().join("main.db"))
    };
    let error = loader().open().await.unwrap_err().to_string();
    assert!(
        error.contains("analytics") && error.contains("CADRE_TEST_POSTGRES_URL"),
        "{error}"
    );
    let error = loader()
        .database_at::<AnalyticsDb>(dir.path().join("analytics.db"))
        .open()
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("analytics") && error.contains("database_at"),
        "{error}"
    );
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}
