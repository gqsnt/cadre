use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use cadre::{
    Access, Action, ActorId, App, AppClock, Auth, AuthSpec, AuthUser, BindingFormatExt,
    BindingPolicyExt, CancellationToken, Clock, Config, ConfigDocument, ConfigSection,
    CredentialGrant, Cron, Cx, Database, DatabaseHandle, DatabaseInput, Db, Decision, DefaultQueue,
    DelegatedAction, Delivery, Error, Format, Guard, HttpExtension, HttpPolicies, IdentityLoader,
    Job, JobCx, JobEnqueueOptions, JobError, ManagedAuth, MissedTickPolicy, Mountable,
    OptionalSection, PrimaryDb, Profile, PurgeExpiredFlash, PurgeExpiredIdempotency, Queue,
    QueueConfig, Read, Resource, Result, RouteTree, RouterBuilderExt, ScheduleExpr, Scope, Secret,
    Section, Service, ServiceOverrides, Shared, TestClock, app,
    jiff::{SignedDuration, Timestamp},
    jobs::ProcessOutcome,
    toasty::{Executor, ModelSet},
    topcoat::{
        context::context,
        router::{Body, RouterBuilder, StatusCode, request::Request},
    },
};
use serde::{Deserialize, Serialize};

const CONFIG: &str = r#"
[app]
profile = "test"
public_origin = "https://app.test"
[databases.main]
memory = true
max_pool_size = 1
auto_schema = true
"#;

fn test_clock() -> Arc<TestClock> {
    Arc::new(TestClock::new("2026-07-01T10:00:00Z".parse().unwrap()))
}

#[test]
fn blueprint_macro_captures_the_declaring_crate_in_debug_builds() {
    let bp = app!();
    if cfg!(debug_assertions) {
        assert_eq!(
            bp.debug_fallback_dir(),
            Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")))
        );
    } else {
        assert!(bp.debug_fallback_dir().is_none());
    }
}

#[derive(Deserialize)]
struct AuditConfig {
    label: Secret<String>,
}

impl ConfigSection for AuditConfig {
    const PATH: &'static str = "services.audit";
}

#[derive(Clone)]
struct Audit {
    label: Arc<str>,
    clock: Arc<dyn Clock>,
}

impl Service for Audit {
    type Inputs = (Section<AuditConfig>, AppClock);

    fn boot((config, clock): (AuditConfig, Arc<dyn Clock>)) -> Result<Self> {
        Ok(Self {
            label: config.label.into_inner().into(),
            clock,
        })
    }
}

#[derive(Deserialize)]
struct MailConfig {
    key: Secret<String>,
}

impl ConfigSection for MailConfig {
    const PATH: &'static str = "services.mail";
}

#[derive(Clone)]
struct Mailer(Arc<str>);

impl Service for Mailer {
    type Inputs = Section<MailConfig>;

    fn boot(config: MailConfig) -> Result<Self> {
        Ok(Self(config.key.expose().as_str().into()))
    }
}

#[derive(Deserialize)]
struct Options {
    enabled: bool,
}

impl ConfigSection for Options {
    const PATH: &'static str = "services.options";
}

struct ReportingDb;
impl Database for ReportingDb {
    const NAME: &'static str = "reporting";

    fn models() -> ModelSet {
        ModelSet::new()
    }
}

#[derive(Clone)]
struct Report {
    audit: Audit,
    mailer: Mailer,
    db: Db,
    enabled: Option<bool>,
}

impl Service for Report {
    type Inputs = (
        Shared<Audit>,
        OptionalSection<Options>,
        DatabaseInput<ReportingDb>,
        Shared<Mailer>,
    );

    fn boot(
        (audit, options, db, mailer): (Audit, Option<Options>, DatabaseHandle<ReportingDb>, Mailer),
    ) -> Result<Self> {
        Ok(Self {
            audit,
            mailer,
            db: db.db(),
            enabled: options.map(|options| options.enabled),
        })
    }
}

struct Routes(Scope<()>);

impl Mountable for Routes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder.mount(
            self.0
                .lit("check")
                .get()
                .route(check_auth)
                .protected(Guard::None, Access::Public)
                .format(Format::Html),
        )
    }
}

impl RouteTree for Routes {
    fn root_scope(&self) -> &Scope<()> {
        &self.0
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

#[tokio::test]
async fn resolves_transitive_services_once_per_runtime_and_skips_overridden_secrets() {
    let source = format!(
        "{CONFIG}
[databases.reporting]
memory = true
auto_schema = true
[services.audit]
label = '${{secret:label}}'
[services.mail]
key = '${{secret:unavailable}}'
"
    );
    let lookups = AtomicUsize::new(0);
    let doc = ConfigDocument::from_toml_str_with_env(&source, None, |name| match name {
        "CADRE_SECRET_LABEL" => {
            lookups.fetch_add(1, Ordering::SeqCst);
            Some("audit".into())
        }
        "CADRE_SECRET_UNAVAILABLE" => panic!("overridden secrets must not be looked up"),
        _ => None,
    })
    .unwrap();
    let clock: Arc<dyn Clock> = test_clock();

    for _ in 0..2 {
        let clock_for_routes = Arc::clone(&clock);
        let app = app!()
            .primary(cadre::Schema::default())
            .database::<ReportingDb>()
            .service::<Report>()
            .service::<Mailer>()
            .service::<Audit>()
            .routes(move |boot| {
                assert_eq!(boot.profile(), Profile::Test);
                let report = boot.service::<Report>()?;
                let again = boot.service::<Report>()?;
                assert!(Arc::ptr_eq(&report.audit.label, &again.audit.label));
                assert_eq!(&*report.audit.label, "audit");
                assert_eq!(&*report.mailer.0, "test replacement");
                assert!(report.enabled.is_none());
                assert!(Arc::ptr_eq(&boot.clock(), &clock_for_routes));
                assert!(Arc::ptr_eq(&report.audit.clock, &clock_for_routes));
                assert!(report.db.schema().app.models.is_empty());
                Ok(EmptyRoutes(Scope::root()))
            })
            .build_with_document(
                &doc,
                ServiceOverrides::new().replace(Mailer("test replacement".into())),
                Arc::clone(&clock),
            )
            .await
            .unwrap();
        let config = app.config().unwrap();
        assert_eq!(
            config.require::<AuditConfig>().unwrap().label.expose(),
            "audit"
        );
        assert_eq!(
            config.optional::<MailConfig>().err().unwrap().path(),
            "services.mail.key"
        );
        assert_eq!(app.database_names(), ["main", "reporting"]);
    }
    assert_eq!(lookups.load(Ordering::SeqCst), 2);

    // A script with no requested services skips all their inputs.
    app!()
        .primary(cadre::Schema::default())
        .database::<ReportingDb>()
        .service::<Report>()
        .service::<Mailer>()
        .service::<Audit>()
        .runtime()
        .config_document(doc)
        .open()
        .await
        .unwrap();
    assert_eq!(lookups.load(Ordering::SeqCst), 2);
}

#[derive(Clone)]
struct Left;

#[derive(Clone)]
struct Right;

impl Service for Left {
    type Inputs = Shared<Right>;

    fn boot(_: Right) -> Result<Self> {
        Ok(Self)
    }
}

impl Service for Right {
    type Inputs = Shared<Left>;

    fn boot(_: Left) -> Result<Self> {
        Ok(Self)
    }
}

#[tokio::test]
async fn reports_duplicate_services_and_deterministic_cycles() {
    let error = app!()
        .service::<Left>()
        .service::<Right>()
        .service::<Left>()
        .build_with_config(Config::test(), ServiceOverrides::new())
        .await
        .unwrap_err();
    assert_eq!(
        error.errors(),
        [
            "duplicate service declaration for `blueprint::Left`",
            "service dependency cycle: blueprint::Left -> blueprint::Right -> blueprint::Left",
        ]
    );

    let mut graph = cadre::ServiceGraph::new();
    graph.register::<Left>();
    graph.register::<Right>();
    graph
        .validate(&ServiceOverrides::new().replace(Left))
        .unwrap();
}

struct MailQueue;

impl Queue for MailQueue {
    type Db = PrimaryDb;
    const NAME: &'static str = "mail";
}

#[derive(Deserialize, Serialize)]
struct RetryMail;

impl Job for RetryMail {
    type Queue = MailQueue;
    const NAME: &'static str = "blueprint.retry_mail";

    async fn run(self, _: &JobCx, _: Delivery) -> Result<()> {
        Err(JobError::retryable("test backoff").into())
    }
}

#[tokio::test]
async fn lowers_typed_queues_and_applies_retry_backoff() {
    let clock = test_clock();
    let doc = ConfigDocument::from_toml_str_with_env(CONFIG, None, |_| None).unwrap();
    let delay = SignedDuration::from_millis(750);
    let app = app!()
        .primary(cadre::Schema::default())
        .queue::<MailQueue>(|queue| queue.job::<RetryMail>().backoff(delay, delay))
        .build_with_document(&doc, ServiceOverrides::new(), clock.clone())
        .await
        .unwrap();

    let mut db = app.db();
    let mut tx = db.begin().await.unwrap();
    app.jobs()
        .enqueue_in(&mut tx, RetryMail, JobEnqueueOptions::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let outcome = app
        .worker_pool_for::<MailQueue>()
        .unwrap()
        .process_one(CancellationToken::new())
        .await
        .unwrap();
    let ProcessOutcome::Retried { next_run_at, .. } = outcome else {
        panic!("registered job must retry, got {outcome:?}");
    };
    assert_eq!(next_run_at, clock.now_utc().checked_add(delay).unwrap());
    assert_eq!(
        app.config().unwrap().jobs().queues["mail"].concurrency,
        QueueConfig::default().concurrency
    );
}

#[tokio::test]
async fn rejects_unknown_toml_queue() {
    let config = Config::from_toml_str(&format!("{CONFIG}\n[jobs.queues.unknown]"), None).unwrap();
    let error = app!()
        .primary(cadre::Schema::default())
        .build_with_config(config, ServiceOverrides::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("queue `unknown`"));
}

#[tokio::test]
async fn rejects_undeclared_databases_before_resolving_their_secrets() {
    let source = format!("{CONFIG}\n[databases.unknown]\nurl = '${{secret:unavailable}}'");
    let document = ConfigDocument::from_toml_str_with_env(&source, None, |name| {
        assert_ne!(name, "CADRE_SECRET_UNAVAILABLE");
        None
    })
    .unwrap();
    let error = app!()
        .primary(cadre::Schema::default())
        .build_with_document(&document, ServiceOverrides::new(), test_clock())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("database `unknown`"));
}

#[tokio::test]
async fn housekeeping_merges_with_default_queue_and_checked_schedules() {
    let config = Config::from_toml_str(CONFIG, None).unwrap();
    let app = app!()
        .primary(cadre::Schema::default())
        .queue::<DefaultQueue>(|queue| queue.job::<PurgeExpiredIdempotency>())
        .queue::<MailQueue>(|queue| queue.job::<RetryMail>())
        .cron(Cron::housekeeping().with(|schedules| {
            schedules
                .every_minutes("mail_retry", 5, |_| RetryMail)
                .skip_missed();
            schedules
                .cron("mail_digest", "0 9 * * *", "UTC", |_| RetryMail)
                .catch_up(3);
        }))
        .cron(Cron::housekeeping())
        .build_with_config(config, ServiceOverrides::new())
        .await
        .unwrap();
    assert_eq!(app.queue_names(), ["default", "mail"]);
    let schedules = app.cron_scheduler().unwrap().schedules();
    assert_eq!(schedules.len(), 4);
    assert_eq!(schedules[0].policy(), MissedTickPolicy::Skip);
    assert_eq!(
        schedules[1].policy(),
        MissedTickPolicy::CatchUp {
            max: 3.try_into().unwrap()
        }
    );
    for job in [PurgeExpiredFlash::NAME, PurgeExpiredIdempotency::NAME] {
        let schedule = schedules
            .iter()
            .find(|schedule| schedule.id() == job)
            .unwrap();
        assert!(
            matches!(schedule.expr(), ScheduleExpr::Every { interval, .. }
            if *interval == SignedDuration::from_secs(900))
        );
        assert_eq!(
            app.jobs()
                .registered_jobs()
                .iter()
                .filter(|(name, _, _)| *name == job)
                .count(),
            1
        );
    }

    let config =
        Config::from_toml_str(&format!("{CONFIG}\n[flash]\nenabled = false"), None).unwrap();
    let app = app!()
        .primary(cadre::Schema::default())
        .cron(Cron::housekeeping())
        .build_with_config(config, ServiceOverrides::new())
        .await
        .unwrap();
    assert_eq!(app.queue_names(), ["default"]);
    let schedules = app.cron_scheduler().unwrap().schedules();
    assert_eq!(schedules.len(), 1);
    assert_eq!(schedules[0].id(), PurgeExpiredIdempotency::NAME);
}

#[tokio::test]
async fn invalid_schedules_report_all_errors_without_panicking() {
    let config = Config::from_toml_str(CONFIG, None).unwrap();
    let error = app!()
        .primary(cadre::Schema::default())
        .cron(Cron::custom(|schedules| {
            schedules
                .every_minutes("bad_interval", 0, |_| RetryMail)
                .run_latest();
            schedules
                .cron("bad_expression", "incorrect", "Unknown/Zone", |_| RetryMail)
                .catch_up(0);
        }))
        .build_with_config(config, ServiceOverrides::new())
        .await
        .unwrap_err();
    let errors = error.to_string();
    assert_eq!(error.errors().len(), 4, "{errors}");
    for message in [
        "bad_interval",
        "unknown IANA timezone",
        "bad_expression",
        "catch_up max",
    ] {
        assert!(errors.contains(message), "{errors}");
    }
}

#[derive(Clone)]
struct User(u64);

impl AuthUser for User {
    type Id = u64;

    fn id(&self) -> u64 {
        self.0
    }
}

#[derive(Clone, Default)]
struct Loader;

impl IdentityLoader for Loader {
    type User = User;
    type TenantId = u64;
    type Membership = ();
    type BearerGrant = ();
    type SessionMeta = ();

    async fn load_user(&self, _: &mut dyn Executor, id: u64) -> Result<Option<User>> {
        Ok(Some(User(id)))
    }

    async fn load_membership(&self, _: &mut dyn Executor, _: &u64, _: &User) -> Result<Option<()>> {
        Ok(None)
    }
}

type Backend = ManagedAuth<Loader>;

fn make_backend(db: Db) -> Backend {
    ManagedAuth::new(db, Loader)
}

async fn check_auth(cx: &Cx) -> Result<&'static str> {
    Auth::<Backend>::backend(cx)?;
    assert_eq!(&*context::<Audit>(cx).label, "http");
    Ok("ready")
}

struct Record;

impl Resource for Record {
    type TenantId = u64;

    fn tenant_id(&self) -> Option<&u64> {
        None
    }
}

#[derive(Clone, Copy)]
struct Inspect;

impl Action<Backend, Record> for Inspect {
    type Kind = Read;

    fn decide(
        self,
        user: &User,
        _: Option<&()>,
        _: CredentialGrant<'_, ()>,
        _: &Record,
    ) -> Decision {
        if user.id() == 7 {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

impl DelegatedAction<Record> for Inspect {
    type Backend = Backend;
}

#[derive(Serialize, Deserialize)]
struct Review;

impl Job for Review {
    type Queue = DefaultQueue;
    const NAME: &'static str = "blueprint.review";

    async fn run(self, cx: &JobCx, _: Delivery) -> Result<()> {
        let proof = cx.authorize_action(Inspect, &Record).await?;
        assert_eq!(proof.user().id(), 7);
        assert_eq!(&*cx.service::<Audit>()?.label, "http");
        Ok(())
    }
}

struct Extension;

impl HttpExtension for Extension {
    type Inputs = (AppClock, Shared<Audit>, OptionalSection<Options>);

    fn install(
        (clock, audit, options): (Arc<dyn Clock>, Audit, Option<Options>),
        policies: &mut HttpPolicies,
    ) -> Result<()> {
        if !Arc::ptr_eq(&clock, &audit.clock) || !options.is_some_and(|options| options.enabled) {
            return Err(Error::msg("extension dependencies were not installed"));
        }
        policies.startup_check(move |_, errors| {
            if clock.now_utc() != "2026-07-01T10:00:00Z".parse::<Timestamp>().unwrap()
                || &*audit.label != "http"
            {
                errors.push("extension did not receive the runtime clock and audit service".into());
            }
        });
        Ok(())
    }
}

#[tokio::test]
async fn custom_auth_infers_backend_and_extension_receives_injected_inputs() {
    let source =
        format!("{CONFIG}\n[services.audit]\nlabel = 'http'\n[services.options]\nenabled = true");
    let doc = ConfigDocument::from_toml_str_with_env(&source, None, |_| None).unwrap();
    let clock = test_clock();
    let make_once: Box<dyn FnOnce(Db) -> Backend> = Box::new(make_backend);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = calls.clone();
    for blueprint in [
        App::new().auth(
            AuthSpec::custom(move |db| {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                make_backend(db)
            })
            .delegated(),
        ),
        App::new().auth(AuthSpec::custom(make_once).delegated_with(make_backend)),
        App::new().auth_managed::<Loader>(),
    ] {
        let app = blueprint
            .primary(cadre::Schema::default())
            .service::<Audit>()
            .queue::<DefaultQueue>(|queue| queue.job::<Review>())
            .extend::<Extension>()
            .routes(|_| Ok(Routes(Scope::root())))
            .build_with_document(&doc, ServiceOverrides::new(), clock.clone())
            .await
            .unwrap();

        let response = app
            .router()
            .handle(
                Request::builder()
                    .uri("/check")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);

        let mut db = app.db();
        let mut tx = db.begin().await.unwrap();
        app.jobs()
            .enqueue_in(
                &mut tx,
                Review,
                JobEnqueueOptions::default().delegated(ActorId::from_display(7)),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let outcome = app
            .worker_pool_for::<DefaultQueue>()
            .unwrap()
            .process_one(CancellationToken::new())
            .await
            .unwrap();
        assert!(
            matches!(outcome, ProcessOutcome::Acked { .. }),
            "{outcome:?}"
        );
    }
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn both_full_builds_require_inputs_for_unreferenced_services() {
    let blueprint = || {
        App::new()
            .primary(cadre::Schema::default())
            .service::<Mailer>()
    };
    let config = Config::from_toml_str(CONFIG, None).unwrap();
    let document = ConfigDocument::from_toml_str_with_env(CONFIG, None, |_| None).unwrap();
    let from_config = blueprint()
        .build_with_config(config, ServiceOverrides::new())
        .await
        .unwrap_err();
    let from_document = blueprint()
        .build_with_document(&document, ServiceOverrides::new(), test_clock())
        .await
        .unwrap_err();
    for error in [from_config, from_document] {
        assert!(error.to_string().contains("services.mail"), "{error}");
    }
}
