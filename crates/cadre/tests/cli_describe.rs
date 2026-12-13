use std::{num::NonZeroU32, sync::Arc, time::Duration};

use cadre::{
    Access, AuthUser, ConfigDocument, CorsPolicy, Database, DatabaseConfig, DefaultQueue, Guard,
    MigrationFile, MigrationSet, On, PurgeExpiredFlash, Queue, RateLimit, ResolvedConfig, Runtime,
    ScheduleExpr, Secret, SystemClock, WebhookVerifier,
    jiff::SignedDuration,
    prelude::*,
    toasty::Db as RawDb,
    toasty::{Executor, ModelSet},
    topcoat::router::RouterBuilder,
    verify_framework_migrations_applied, verify_migrations_applied, with_framework_models,
};

const EMPTY_SCHEMA: cadre::Schema =
    cadre::Schema::sqlite(ModelSet::new, cadre::MigrationSet::new(&[]));

#[path = "support/test_dir.rs"]
mod test_dir;
use test_dir::TestDir;

const TEST_CONFIG: &str = r#"
[app]
profile = "test"

[databases.main]
memory = true
auto_schema = true
"#;

async fn db_fixture() -> RawDb {
    RawDb::builder()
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

#[tokio::test]
async fn help_lists_the_seven_builtin_modes_without_loading_config() {
    let mut output = Vec::new();
    cadre::advanced::UncheckedAppBuilder::new()
        .finish()
        .run_with(["app", "--config", "missing.toml", "--help"], &mut output)
        .await
        .unwrap();
    let help = String::from_utf8(output).unwrap();
    let commands = help
        .split_once("Commands:\n")
        .unwrap()
        .1
        .lines()
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_whitespace().next())
        .collect::<Vec<_>>();
    assert_eq!(
        commands,
        [
            "serve",
            "serve-http",
            "worker",
            "cron",
            "migrate",
            "check",
            "describe"
        ]
    );
}

#[derive(Clone)]
struct WebhookKey;

impl cadre::define::Service for WebhookKey {
    type Inputs = ();
    fn boot(_: ()) -> Result<Self> {
        Ok(Self)
    }
}

struct Routes(Scope);

impl RouteTree for Routes {
    fn root_scope(&self) -> &Scope {
        &self.0
    }
}

impl Mountable for Routes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder
            .mount(
                self.0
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
                self.0
                    .lit("hook")
                    .post()
                    .route(ok)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Json)
                    .webhook(
                        WebhookVerifier::new(Secret::new(
                            b"private-hook-key-at-least-32-bytes".to_vec(),
                        ))
                        .unwrap(),
                    ),
            )
            .mount(
                self.0
                    .lit("lazy-hook")
                    .post()
                    .route(ok)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Json)
                    .webhook_from::<WebhookKey>(|_| {
                        panic!("verifier resolves only at request time")
                    }),
            )
    }
}

#[tokio::test]
async fn describe_reads_materialized_route_and_service_metadata() {
    let dir = TestDir::new();
    let config = dir.write("cadre.toml", TEST_CONFIG);
    let args = ["app", "--config", config.to_str().unwrap()];
    let declare = || {
        cadre::advanced::UncheckedAppBuilder::new()
            .database::<PrimaryDb>(EMPTY_SCHEMA)
            .auth_managed::<Users>()
            .service::<WebhookKey>()
            .work::<()>(Housekeeping::Enabled)
            .routes_with(|_| Ok(Routes(Scope::root())))
            .finish()
    };
    let document = ConfigDocument::load_files(&config, None).unwrap();
    let app = declare()
        .build_with_document(&document, Default::default(), Arc::new(SystemClock))
        .await
        .unwrap();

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
    declare()
        .run_with(args.into_iter().chain(["describe", "--json"]), &mut output)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(json, serde_json::to_value(&description).unwrap());
    assert_eq!(json["primary_database"], "main");
    assert_eq!(
        json["auth"],
        serde_json::json!({"mode":"managed","delegated":true})
    );
    assert_eq!(
        json["services"][0]["name"],
        std::any::type_name::<WebhookKey>()
    );
    assert_eq!(json["crons"][0]["job"], PurgeExpiredFlash::NAME);
    assert_eq!(json["crons"][0]["version"], PurgeExpiredFlash::VERSION);
    assert_eq!(json["crons"][0]["expression"]["kind"], "every");
    assert_eq!(json["crons"][0]["missed_tick_policy"]["kind"], "run_latest");
    assert!(
        !String::from_utf8(output)
            .unwrap()
            .contains("private-hook-key")
    );

    let mut output = Vec::new();
    declare()
        .run_with(args.into_iter().chain(["describe"]), &mut output)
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

#[tokio::test]
async fn check_and_worker_use_the_builtin_runner() {
    let dir = TestDir::new();
    let config = dir.write(
        "cadre.toml",
        &TEST_CONFIG.replace(
            "memory = true",
            &format!("path = '{}'", dir.path().join("check.db").display()),
        ),
    );
    let args = ["app", "--config", config.to_str().unwrap()];
    let declare =
        || cadre::advanced::UncheckedAppBuilder::new().database::<PrimaryDb>(EMPTY_SCHEMA);
    let mut output = Vec::new();
    let error = declare()
        .work::<(On<DefaultQueue, (PurgeExpiredFlash,)>,)>(Housekeeping::Disabled)
        .finish()
        .run_with(
            args.into_iter()
                .chain(["worker", "--queues", "default,unknown"]),
            Vec::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("undeclared queue `unknown`"));
    assert!(!dir.path().join("check.db").exists());
    declare()
        .finish()
        .run_with(args.into_iter().chain(["check"]), Vec::new())
        .await
        .unwrap_err();
    assert!(!dir.path().join("check.db").exists());
    std::fs::write(dir.path().join("check.db"), []).unwrap();
    let error = declare()
        .finish()
        .run_with(args.into_iter().chain(["check"]), Vec::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("unapplied migrations"));
    assert!(
        std::fs::read(dir.path().join("check.db"))
            .unwrap()
            .is_empty()
    );
    declare()
        .finish()
        .run_with(args.into_iter().chain(["migrate"]), Vec::new())
        .await
        .unwrap();
    let before = std::fs::read(dir.path().join("check.db")).unwrap();
    declare()
        .finish()
        .run_with(args.into_iter().chain(["check"]), &mut output)
        .await
        .unwrap();
    assert_eq!(output, b"OK\n");

    assert_eq!(std::fs::read(dir.path().join("check.db")).unwrap(), before);
}

#[tokio::test]
async fn removed_commands_are_rejected_before_loading_config() {
    for command in ["seed", "cli", "routes"] {
        let mut output = Vec::new();
        let error = cadre::advanced::UncheckedAppBuilder::new()
            .finish()
            .run_with(["app", "--config", "missing.toml", command], &mut output)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("unrecognized subcommand '{command}'")),
            "{error}"
        );
        assert!(output.is_empty());
    }
}

#[tokio::test]
async fn describe_omits_disabled_cron_schedules() {
    let mut config = ResolvedConfig::test();
    config.cron_mut().enabled = false;
    let app = Runtime::from_config_with_db(config, db_fixture().await)
        .queue::<DefaultQueue>()
        .cron(|cron| cron.flash_purge(ScheduleExpr::every(SignedDuration::from_secs(60)).unwrap()))
        .build_or_panic();
    assert!(app.cron_scheduler().is_none());
    assert!(app.describe().crons.is_empty());
}

#[tokio::test]
async fn worker_requires_queues() {
    let dir = TestDir::new();
    let config = dir.write("cadre.toml", TEST_CONFIG);
    let error = tokio::time::timeout(
        Duration::from_secs(1),
        cadre::advanced::UncheckedAppBuilder::new()
            .database::<PrimaryDb>(EMPTY_SCHEMA)
            .finish()
            .run_with(
                ["app", "--config", config.to_str().unwrap(), "worker"],
                Vec::new(),
            ),
    )
    .await
    .expect("worker without queues must exit immediately")
    .unwrap_err();
    assert!(error.to_string().contains("no worker queues configured"));
}

const CREATE_LEDGER: MigrationFile = MigrationFile::new(
    1,
    "create_ledger",
    "CREATE TABLE ledger (id INTEGER PRIMARY KEY);",
);
const MIGRATIONS: MigrationSet = MigrationSet::new(&[CREATE_LEDGER]);

const PRIMARY_SCHEMA: cadre::Schema = cadre::Schema::sqlite(ModelSet::new, MIGRATIONS);

#[tokio::test]
async fn queue_must_use_the_primary_database() {
    struct ReportsDb;
    impl Database for ReportsDb {
        const NAME: &'static str = "reports";
    }

    struct ReportsQueue;
    impl Queue for ReportsQueue {
        type Db = ReportsDb;
        const NAME: &'static str = "default";
    }

    let mut config = ResolvedConfig::test();
    config.databases_mut().get_mut("main").unwrap().auto_schema = true;
    let config = config.with_database(
        ReportsDb::NAME,
        DatabaseConfig {
            memory: true,
            auto_schema: true,
            ..DatabaseConfig::default()
        },
    );
    let error = Runtime::from_config(config)
        .database::<ReportsDb>(EMPTY_SCHEMA)
        .database::<PrimaryDb>(PRIMARY_SCHEMA)
        .queue::<ReportsQueue>()
        .build()
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("queue `default` uses database `reports`")
            && error.contains("primary database `main`"),
        "{error}"
    );
}

#[tokio::test]
async fn production_migrate_can_apply_pending_migrations_before_regular_startup() {
    let dir = TestDir::new();
    let config = dir.write(
        "cadre.toml",
        &format!(
            r#"
[app]
name = "ledger"
profile = "production"
public_origin = "https://app.test"
[secrets]
master_key = "${{secret:master}}"
[databases.main]
path = '{}'
[jobs.queues.default]
"#,
            dir.path().join("ledger.sqlite").display(),
        ),
    );
    let secrets = dir.write(
        "secrets.toml",
        "master = '0123456789abcdef0123456789abcdef'",
    );
    let args = [
        "app",
        "--config",
        config.to_str().unwrap(),
        "--secrets",
        secrets.to_str().unwrap(),
    ];
    let declare = || {
        cadre::advanced::UncheckedAppBuilder::new()
            .database::<PrimaryDb>(PRIMARY_SCHEMA)
            .work::<(On<DefaultQueue, (PurgeExpiredFlash,)>,)>(Housekeeping::Disabled)
            .finish()
    };
    let document = ConfigDocument::load_files(&config, Some(&secrets)).unwrap();
    let build =
        || declare().build_with_document(&document, Default::default(), Arc::new(SystemClock));

    let error = build().await.unwrap_err();
    assert!(error.to_string().contains("create_ledger"));
    let error = declare()
        .run_with(args.into_iter().chain(["check"]), Vec::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("create_ledger"));

    let mut output = Vec::new();
    declare()
        .run_with(args.into_iter().chain(["migrate"]), &mut output)
        .await
        .unwrap();
    assert!(
        String::from_utf8(output)
            .unwrap()
            .contains("main: 1 app migrations applied")
    );

    let app = build().await.unwrap();
    verify_framework_migrations_applied(&app.db().raw().unwrap())
        .await
        .unwrap();
    verify_migrations_applied(&app.db().raw().unwrap(), &MIGRATIONS)
        .await
        .unwrap();
}

#[tokio::test]
async fn production_describe_loads_the_overlay_without_secrets_or_database_files() {
    let dir = TestDir::new();
    let path = dir.path().join("missing.sqlite");
    let config = dir.write("cadre.toml", &format!("[app]\nprofile='production'\n[databases.main]\npath='{}'\n[secrets]\nmaster_key='${{secret:missing}}'", path.display()));
    dir.write(
        "cadre.production.toml",
        "[jobs.queues.default]\nconcurrency=3",
    );
    dir.write("cadre.secrets.toml", "invalid TOML [[[");
    let mut output = Vec::new();
    cadre::advanced::UncheckedAppBuilder::new()
        .database::<PrimaryDb>(EMPTY_SCHEMA)
        .work::<(On<DefaultQueue, (PurgeExpiredFlash,)>,)>(Housekeeping::Disabled)
        .finish()
        .run_with(
            [
                "app",
                "--config",
                config.to_str().unwrap(),
                "describe",
                "--json",
            ],
            &mut output,
        )
        .await
        .unwrap();
    let plan: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(plan["profile"], "production");
    assert_eq!(plan["queues"][0]["concurrency"], 3);
    assert!(!path.exists());
}

mod billing {
    pub(super) struct Module;
    impl cadre::define::Module for Module {
        type Registrations = cadre::Service<super::WebhookKey>;
    }
}

mod shipping {
    pub(super) struct Module;
    impl cadre::define::Module for Module {
        type Registrations = cadre::Service<Client>;
    }

    #[derive(Clone)]
    pub(super) struct Client;
    impl cadre::define::Service for Client {
        type Inputs = cadre::Service<super::WebhookKey>;
        fn boot(_: Self::Inputs) -> cadre::Result<Self> {
            panic!("describe must not boot services")
        }
    }
}

#[tokio::test]
async fn tree_qualifies_colliding_modules_and_their_cross_domain_edge() -> Result<()> {
    let dir = TestDir::new();
    let config = dir.write("cadre.toml", TEST_CONFIG);
    let args = [
        "app",
        "--config",
        config.to_str().unwrap(),
        "describe",
        "--tree",
        "--json",
    ];
    let app = || {
        cadre::app!()
            .database::<PrimaryDb>(EMPTY_SCHEMA)
            .module::<shipping::Module>()
            .module::<billing::Module>()
            .domain("custom::Module", |app| app.provide(42u32))
            .routes_unchecked_with(|_| Ok(Routes(Scope::root())))
    };
    let shipping = std::any::type_name::<shipping::Module>();
    let billing = std::any::type_name::<billing::Module>();
    let mut output = Vec::new();
    app().run_with(args, &mut output).await?;
    let tree: serde_json::Value = serde_json::from_slice(&output)?;
    assert_eq!(tree["nodes"][1]["domain"], shipping);
    assert_eq!(tree["nodes"][2]["domain"], billing);
    assert_eq!(tree["nodes"][3]["domain"], "custom::Module");
    assert_eq!(tree["edges"][0]["owner_domain"], shipping);
    assert_eq!(tree["edges"][0]["target_domain"], billing);

    output.clear();
    app()
        .run_with(args[..5].iter().copied(), &mut output)
        .await?;
    let text = String::from_utf8(output)?;
    assert!(
        text.contains(&format!(
            "{shipping}\n  service Client\n    needs service {billing}::WebhookKey"
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!("{billing}\n  service WebhookKey")),
        "{text}"
    );
    Ok(())
}

#[tokio::test]
async fn tree_uses_checked_inputs_even_when_a_route_factory_needs_runtime_state() -> Result<()> {
    #[derive(Clone)]
    struct Client;
    impl define::Service for Client {
        type Inputs = Service<WebhookKey>;
        fn boot(_: Self::Inputs) -> Result<Self> {
            panic!("describe must not boot services")
        }
    }

    struct Typed(Scope);
    impl TypedRouteTree for Typed {
        type Needs = RouteNeeds<Service<Client>>;
        fn root_scope(&self) -> &Scope {
            &self.0
        }
        fn mount_typed(self, router: CheckedRouter<Self::Needs>) -> CheckedRouter<Self::Needs> {
            router
        }
    }

    let dir = TestDir::new();
    let config = dir.write("cadre.toml", TEST_CONFIG);
    let args = [
        "app",
        "--config",
        config.to_str().unwrap(),
        "describe",
        "--tree",
        "--json",
    ];
    macro_rules! declare {
        () => {
            cadre::app!()
                .database::<PrimaryDb>(EMPTY_SCHEMA)
                .domain("Outer", |app| {
                    app.domain("Inner", |app| app.provide(WebhookKey))
                        .service::<Client>()
                })
        };
    }
    let mut output = Vec::new();
    declare!()
        .routes_typed_with(|boot| {
            boot.service::<Client>()?;
            Ok(Typed(Scope::root()))
        })
        .run_with(args, &mut output)
        .await?;
    let tree: serde_json::Value = serde_json::from_slice(&output)?;
    let edges = tree["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 2);
    assert_eq!(edges[0]["owner"], std::any::type_name::<Client>());
    assert_eq!(edges[0]["owner_domain"], "Outer");
    assert_eq!(edges[0]["target_domain"], "Inner");
    assert_eq!(tree["nodes"][1]["kind"], "provided");
    assert_eq!(edges[1]["owner_domain"], "root");
    assert_eq!(edges[1]["target_domain"], "Outer");

    output.clear();
    declare!()
        .routes_unchecked_with(|_| Ok(Routes(Scope::root())))
        .run_with(args, &mut output)
        .await?;
    let raw: serde_json::Value = serde_json::from_slice(&output)?;
    assert_eq!(raw["edges"], serde_json::json!([edges[0]]));
    assert!(
        raw["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node["kind"] == "routes" && node["opaque"] == true)
    );

    // Both roles are tagged with Client in the proof. Neither can claim the edge.
    impl HttpExtension for Client {
        type Inputs = ();
        fn install(_: (), _: &mut cadre::HttpPolicies) -> Result<()> {
            Ok(())
        }
    }
    output.clear();
    declare!()
        .extend::<Client>()
        .routes_unchecked_with(|_| Ok(Routes(Scope::root())))
        .run_with(args, &mut output)
        .await?;
    let ambiguous: serde_json::Value = serde_json::from_slice(&output)?;
    assert_eq!(
        ambiguous["edges"][0]["owner"],
        std::any::type_name::<Client>()
    );
    assert!(ambiguous["edges"][0]["owner_domain"].is_null());
    Ok(())
}

mod inventory {
    use super::*;
    use serde_json::json;

    #[derive(Debug, Clone, toasty::Embed)]
    pub enum State {
        Ready,
        Pending,
    }

    #[derive(Debug, Clone, toasty::Model)]
    #[table = "ledger"]
    pub struct SharedEntry {
        #[key]
        pub id: u64,
        pub state: State,
    }

    // Same physical table as a registered model, different Toasty identity.
    #[derive(Debug, Clone, toasty::Model)]
    #[table = "ledger"]
    pub struct OmittedEntry {
        #[key]
        pub id: u64,
    }

    struct Reports;
    impl Database for Reports {
        const NAME: &'static str = "reports";
    }

    #[derive(Clone)]
    struct NeverBoot;
    impl define::Service for NeverBoot {
        type Inputs = ();
        fn boot(_: ()) -> Result<Self> {
            panic!("model discovery must not start services")
        }
    }

    const SHARED: cadre::Schema =
        cadre::Schema::sqlite(|| toasty::models!(SharedEntry), MIGRATIONS);

    #[tokio::test]
    async fn describe_models_compares_root_identity_without_activation() -> Result<()> {
        let dir = TestDir::new();
        let db = dir.path().join("missing.sqlite");
        let config = dir.write("cadre.toml", &format!(
            "[app]\nprofile='production'\n[databases.main]\npath='{}'\n[databases.reports]\nmemory=true\n[secrets]\nmaster_key='${{secret:private_key}}'",
            db.display()
        ));
        dir.write("cadre.secrets.toml", "invalid TOML [[[");
        let args = [
            "app",
            "--config",
            config.to_str().unwrap(),
            "describe",
            "--models",
        ];
        let declare = || {
            cadre::app!()
                .database::<Reports>(SHARED)
                .database::<PrimaryDb>(SHARED)
                .service::<NeverBoot>()
                .routes_unchecked_with(|_| Ok(Routes(Scope::root())))
        };
        let mut output = Vec::new();
        declare()
            .run_with(args.into_iter().chain(["--json"]), &mut output)
            .await?;
        let report: serde_json::Value = serde_json::from_slice(&output)?;
        assert_eq!(
            report,
            json!({
                "package":"cadre", "discovery":"available",
                "models":[
                    {"name":"OmittedEntry","table":"ledger","owners":[],"candidate":true,"advisory":"unassigned"},
                    {"name":"SharedEntry","table":"ledger","owners":["main","reports"],"candidate":true,"advisory":"multiple_owners"}
                ]
            })
        );
        let mut again = Vec::new();
        declare()
            .run_with(args.into_iter().chain(["--json"]), &mut again)
            .await?;
        assert_eq!(output, again);
        output.clear();
        declare().run_with(args, &mut output).await?;
        let text = String::from_utf8(output)?;
        assert!(text.contains("unassigned") && text.contains("multiple owners"));
        assert!(!text.contains("private_key") && !text.contains("missing.sqlite"));
        assert!(!db.exists());
        Ok(())
    }

    #[tokio::test]
    async fn describe_models_without_package_keeps_explicit_dependency_roots() -> Result<()> {
        let dir = TestDir::new();
        let config = dir.write("cadre.toml", TEST_CONFIG);
        let args = [
            "app",
            "--config",
            config.to_str().unwrap(),
            "describe",
            "--models",
        ];
        let declare = || {
            cadre::advanced::UncheckedAppBuilder::new()
                .database::<PrimaryDb>(cadre::Schema::sqlite(
                    || toasty::models!(cadre::IdempotencyEntry),
                    MIGRATIONS,
                ))
                .finish()
        };
        let mut output = Vec::new();
        declare()
            .run_with(args.into_iter().chain(["--json"]), &mut output)
            .await?;
        let report: serde_json::Value = serde_json::from_slice(&output)?;
        assert_eq!(report["discovery"], "unavailable");
        assert_eq!(
            report["models"],
            json!([{
                "name":"IdempotencyEntry","table":"cadre_idempotency","owners":["main"],"candidate":null,"advisory":null
            }])
        );
        output.clear();
        declare().run_with(args, &mut output).await?;
        assert!(String::from_utf8(output)?.contains("discovery unavailable"));
        Ok(())
    }

    #[tokio::test]
    async fn describe_models_conflicts_with_tree_before_config_loading() {
        let error = cadre::advanced::UncheckedAppBuilder::new()
            .finish()
            .run_with(
                [
                    "app",
                    "--config",
                    "missing.toml",
                    "describe",
                    "--tree",
                    "--models",
                ],
                Vec::new(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("--tree") && error.contains("--models"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn describe_only_reads_schemas_for_models_after_validation() -> Result<()> {
        let dir = TestDir::new();
        let config = dir.write("cadre.toml", TEST_CONFIG);
        let args = ["app", "--config", config.to_str().unwrap(), "describe"];
        let declare = || {
            cadre::advanced::UncheckedAppBuilder::new().database::<PrimaryDb>(
                cadre::Schema::sqlite(|| panic!("unexpected schema read"), MIGRATIONS),
            )
        };
        for flags in [
            vec![],
            vec!["--json"],
            vec!["--tree"],
            vec!["--tree", "--json"],
        ] {
            declare()
                .finish()
                .run_with(args.into_iter().chain(flags), Vec::new())
                .await?;
        }
        declare()
            .database::<PrimaryDb>(EMPTY_SCHEMA)
            .finish()
            .run_with(args.into_iter().chain(["--models"]), Vec::new())
            .await
            .unwrap_err();
        Ok(())
    }
}

#[tokio::test]
async fn tree_preserves_input_order_across_pages_with_late_providers() -> Result<()> {
    #[derive(Clone)]
    struct Consumer<const N: usize>;
    impl<const N: usize> define::Service for Consumer<N> {
        type Inputs = (Service<[u8; N]>, Service<String>);
        fn boot(_: Self::Inputs) -> Result<Self> {
            panic!("describe must not boot services")
        }
    }

    macro_rules! consumers {
        ($($n:literal),+) => {{
            let app = cadre::app!()
                .database::<PrimaryDb>(EMPTY_SCHEMA)
                .domain("Consumers", |app| app$(.service::<Consumer<$n>>())+)
                $(.provide([0u8; $n]))+
                .provide(String::new())
                .routes_unchecked_with(|_| Ok(Routes(Scope::root())));
            (app, [$(std::any::type_name::<Consumer<$n>>()),+])
        }};
    }
    let (app, owners) = consumers!(
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
        25, 26, 27, 28, 29, 30, 31, 32, 33
    );
    let dir = TestDir::new();
    let config = dir.write("cadre.toml", TEST_CONFIG);
    let mut output = Vec::new();
    app.run_with(
        [
            "app",
            "--config",
            config.to_str().unwrap(),
            "describe",
            "--tree",
            "--json",
        ],
        &mut output,
    )
    .await?;
    let tree: serde_json::Value = serde_json::from_slice(&output)?;
    let edges = tree["edges"].as_array().unwrap();
    assert_eq!(edges.len(), owners.len() * 2);
    for (n, owner) in owners.into_iter().enumerate() {
        assert_eq!(edges[2 * n]["owner"], owner);
        assert_eq!(edges[2 * n]["target"], format!("[u8; {n}]"));
        assert_eq!(edges[2 * n + 1]["owner"], owner);
        assert_eq!(edges[2 * n + 1]["target"], std::any::type_name::<String>());
    }
    Ok(())
}
