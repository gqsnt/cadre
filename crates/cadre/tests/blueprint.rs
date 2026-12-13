use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use cadre::{
    Access, Action, ActorId, AppClock, AuthSpec, AuthUser, BindingFormatExt, BindingPolicyExt,
    CancellationToken, Clock, Config, ConfigDocument, ConfigSection, CredentialGrant, Cx,
    CxUntypedExt, Database, Db, Decision, DefaultQueue, DelegatedAction, Delivery, Error, Format,
    Guard, Housekeeping, HttpExtension, HttpPolicies, IdentityLoader, JobCx, JobEnqueueOptions,
    JobError, JobSchedules, ManagedAuth, MissedTickPolicy, Mountable, On, PrimaryDb, Profile,
    PurgeExpiredFlash, PurgeExpiredIdempotency, Queue, QueueConfig, Read, ResolvedConfig, Resource,
    Result, RouteTree, RouterBuilderExt, ScheduleExpr, Scope, Secret, Service, ServiceOverrides,
    TestClock,
    advanced::UncheckedAppBuilder,
    app,
    auth::Auth as StaticAuth,
    define,
    define::Job as _,
    jiff::{SignedDuration, Timestamp},
    jobs::ProcessOutcome,
    toasty::Db as RawDb,
    toasty::{Executor, ModelSet},
    topcoat::router::{Body, RouterBuilder, StatusCode, request::Request},
};
use serde::{Deserialize, Serialize};

#[test]
fn public_health_is_explicit_and_preserves_both_json_probes() {
    use cadre::{HealthRoutes, Nil, RouteDescription, RouteSet, Router, TypedMountable};

    fn check(probes: impl TypedMountable<Needs = Nil> + 'static, public: bool) {
        let router = probes.mount_into_builder(Router::builder()).build();
        let mut routes: Vec<_> = router.routes().map(RouteDescription::from).collect();
        routes.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(routes.len(), 2);
        for (route, path) in routes.iter().zip(["/ops/livez", "/ops/readyz"]) {
            assert_eq!(route.path, path);
            assert_eq!(route.method, "GET");
            assert_eq!(route.format, Some("json"));
            assert_eq!(route.guard, public.then_some("none"));
            assert_eq!(route.access, public.then_some("public"));
        }
    }

    let root = Scope::root();
    let health = HealthRoutes::under(&root.lit("ops"));
    check(RouteSet::new(&root).mount(health.clone().public()), true);
    check(health, false);
}

const EMPTY_SCHEMA: cadre::Schema =
    cadre::Schema::sqlite(ModelSet::new, cadre::MigrationSet::new(&[]));

#[path = "support/test_dir.rs"]
mod test_dir;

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

impl define::Service for Audit {
    type Inputs = (Config<AuditConfig>, AppClock);

    fn boot((Config(config), clock): (Config<AuditConfig>, Arc<dyn Clock>)) -> Result<Self> {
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

impl define::Service for Mailer {
    type Inputs = Config<MailConfig>;

    fn boot(config: Self::Inputs) -> Result<Self> {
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
}

#[derive(Clone)]
struct Report {
    audit: Audit,
    mailer: Mailer,
    db: RawDb,
    enabled: Option<bool>,
}

impl define::Service for Report {
    type Inputs = (
        Service<Audit>,
        Option<Config<Options>>,
        Db<ReportingDb>,
        Service<Mailer>,
    );

    fn boot((audit, options, db, mailer): Self::Inputs) -> Result<Self> {
        Ok(Self {
            audit: audit.into_inner(),
            mailer: mailer.into_inner(),
            db: db.raw()?,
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
                .route(submit_reviews)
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
            .database::<PrimaryDb>(EMPTY_SCHEMA)
            .database::<ReportingDb>(EMPTY_SCHEMA)
            .service::<Report>()
            .service::<Mailer>()
            .service::<Audit>()
            .routes_unchecked_with(move |boot| {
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
        let description = app.describe();
        for (name, section) in [
            (std::any::type_name::<Audit>(), "services.audit"),
            (std::any::type_name::<Report>(), "services.options"),
        ] {
            let service = description
                .services
                .iter()
                .find(|s| s.name == name)
                .unwrap();
            assert!(service.dependencies.contains(&section));
        }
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
    UncheckedAppBuilder::new()
        .database::<PrimaryDb>(EMPTY_SCHEMA)
        .database::<ReportingDb>(EMPTY_SCHEMA)
        .service::<Report>()
        .service::<Mailer>()
        .service::<Audit>()
        .finish()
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

impl define::Service for Left {
    type Inputs = Service<Right>;

    fn boot(_: Self::Inputs) -> Result<Self> {
        Ok(Self)
    }
}

impl define::Service for Right {
    type Inputs = Service<Left>;

    fn boot(_: Self::Inputs) -> Result<Self> {
        Ok(Self)
    }
}

#[tokio::test]
async fn reports_duplicate_services_and_deterministic_cycles() {
    let error = UncheckedAppBuilder::new()
        .service::<Left>()
        .service::<Right>()
        .service::<Left>()
        .finish()
        .build_with_config(ResolvedConfig::test(), ServiceOverrides::new())
        .await
        .unwrap_err();
    assert_eq!(
        error.errors(),
        [
            "duplicate service declaration for `blueprint::Left`: service registration #1 in root via .service() and service registration #3 in root via .service()",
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

#[tokio::test]
async fn unused_duplicate_reports_both_providers_in_service_order() {
    type Notifications = (Service<Mailer>,);

    let error = cadre::app!()
        .database::<PrimaryDb>(EMPTY_SCHEMA)
        .register::<Notifications>()
        .provide(42u32)
        .provide(Mailer("test".into()))
        .routes_unchecked_with(|_| Ok(EmptyRoutes(Scope::root())))
        .build_with_config(ResolvedConfig::test(), ServiceOverrides::new())
        .await
        .unwrap_err();
    assert_eq!(
        error.errors(),
        [format!(
            "duplicate service declaration for `{}`: service registration #1 in root via .register() and service registration #3 in root via .provide()",
            std::any::type_name::<Mailer>(),
        )]
    );
}

#[tokio::test]
async fn duplicate_services_keep_methods_and_order_across_domains() {
    type Notifications = (Service<Mailer>,);
    let error = cadre::app!()
        .database::<PrimaryDb>(EMPTY_SCHEMA)
        .service::<Mailer>()
        .domain("mail::outbound", |app| app.register::<Notifications>())
        .provide(Mailer("test".into()))
        .routes_unchecked_with(|_| Ok(EmptyRoutes(Scope::root())))
        .build_with_config(ResolvedConfig::test(), ServiceOverrides::new())
        .await
        .unwrap_err();
    let first = format!(
        "duplicate service declaration for `{}`: service registration #1 in root via .service()",
        std::any::type_name::<Mailer>()
    );
    assert_eq!(
        error.errors(),
        [
            format!("{first} and service registration #2 in mail::outbound via .register()"),
            format!("{first} and service registration #3 in root via .provide()"),
        ]
    );
}

struct MailQueue;

impl Queue for MailQueue {
    type Db = PrimaryDb;
    const NAME: &'static str = "mail";
}

#[derive(Deserialize, Serialize)]
struct RetryMail;

impl define::Job for RetryMail {
    type Inputs = ();
    const NAME: &'static str = "blueprint.retry_mail";

    fn schedules(schedules: &mut JobSchedules<Self>) {
        schedules
            .every_minutes("mail_retry", 5, |_| RetryMail)
            .skip_missed();
        schedules
            .cron("mail_digest", "0 9 * * *", "UTC", |_| RetryMail)
            .catch_up(3);
    }
    async fn run(self, _: &JobCx, _: Delivery, _: ()) -> Result<()> {
        Err(JobError::retryable("test backoff").into())
    }
}

#[derive(Deserialize, Serialize)]
struct ScheduledMail;

type ScheduledWork = (On<MailQueue, (ScheduledMail,)>,);

impl define::Job for ScheduledMail {
    type Inputs = ();
    const NAME: &'static str = "scheduled_mail";

    fn schedules(s: &mut JobSchedules<Self>) {
        s.every_minutes("minutes", 10, |_| Self).skip_missed();
        s.every_seconds("seconds", 30, |_| Self).run_latest();
        s.daily_at("daily", 9, 0, 0, "UTC", |_| Self).catch_up(2);
        s.cron("weekly", "0 9 * * 1", "UTC", |_| Self);
    }

    async fn run(self, cx: &JobCx, _: Delivery, _: ()) -> Result<()> {
        cx.jobs::<ScheduledWork>()?;
        Ok(())
    }
}

#[tokio::test]
async fn work_catalog_places_scheduled_jobs_and_installs_only_its_producer() {
    fn has_mail<C: cadre::ContainsQueue<MailQueue, P>, P>() {}
    has_mail::<ScheduledWork, _>();
    let app = || {
        UncheckedAppBuilder::new()
            .database::<PrimaryDb>(EMPTY_SCHEMA)
            .work::<ScheduledWork>(Housekeeping::Disabled)
            .finish()
    };
    let runtime = app().test().open().await.unwrap();
    let description = runtime.describe();
    assert_eq!(description.jobs.len(), 1);
    assert_eq!(description.jobs[0].queue, MailQueue::NAME);
    assert_eq!(description.crons.len(), 4);
    assert!(
        description
            .crons
            .iter()
            .all(|cron| cron.job == ScheduledMail::NAME)
    );

    let mut db = runtime.db();
    let mut tx = db.begin().await.unwrap();
    runtime
        .jobs()
        .jobs_for::<ScheduledWork>()
        .unwrap()
        .enqueue_in(&mut tx, ScheduledMail, Default::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let result = runtime
        .worker_pool_for::<MailQueue>()
        .unwrap()
        .process_one(CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(result, ProcessOutcome::Acked { .. }));

    let doc = ConfigDocument::from_toml_str_with_env(CONFIG, None, |_| None).unwrap();
    let scope = app()
        .runtime()
        .config_document(doc)
        .jobs()
        .skip_schema_check()
        .open()
        .await
        .unwrap();
    scope.jobs_for::<ScheduledWork>().unwrap();
    assert!(
        scope
            .jobs_for::<(On<DefaultQueue, (ScheduledMail,)>,)>()
            .is_err()
    );
}

#[tokio::test]
async fn lowers_typed_queues_and_applies_retry_backoff() {
    let clock = test_clock();
    let source = format!("{CONFIG}\n[jobs.queues.mail]\nbackoff_base_secs=2\nbackoff_max_secs=2");
    let doc = ConfigDocument::from_toml_str_with_env(&source, None, |_| None).unwrap();
    let delay = SignedDuration::from_secs(2);
    let app = UncheckedAppBuilder::new()
        .database::<PrimaryDb>(EMPTY_SCHEMA)
        .work::<(cadre::On<MailQueue, (RetryMail,)>,)>(cadre::Housekeeping::Disabled)
        .finish()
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
    let config =
        ResolvedConfig::from_toml_str(&format!("{CONFIG}\n[jobs.queues.unknown]"), None).unwrap();
    let error = UncheckedAppBuilder::new()
        .database::<PrimaryDb>(EMPTY_SCHEMA)
        .finish()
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
    let error = UncheckedAppBuilder::new()
        .database::<PrimaryDb>(EMPTY_SCHEMA)
        .finish()
        .build_with_document(&document, ServiceOverrides::new(), test_clock())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("database `unknown`"));
}

#[tokio::test]
async fn housekeeping_merges_with_default_queue_and_checked_schedules() {
    let config = ResolvedConfig::from_toml_str(CONFIG, None).unwrap();
    let app = UncheckedAppBuilder::new()
        .database::<PrimaryDb>(EMPTY_SCHEMA)
        .work::<(cadre::On<DefaultQueue, (PurgeExpiredIdempotency,)>,)>(
            cadre::Housekeeping::Disabled,
        )
        .work::<(cadre::On<MailQueue, (RetryMail,)>,)>(cadre::Housekeeping::Disabled)
        .work::<()>(cadre::Housekeeping::Enabled)
        .finish()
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
        ResolvedConfig::from_toml_str(&format!("{CONFIG}\n[flash]\nenabled = false"), None)
            .unwrap();
    let app = UncheckedAppBuilder::new()
        .database::<PrimaryDb>(EMPTY_SCHEMA)
        .work::<()>(cadre::Housekeeping::Enabled)
        .finish()
        .build_with_config(config, ServiceOverrides::new())
        .await
        .unwrap();
    assert_eq!(app.queue_names(), ["default"]);
    let schedules = app.cron_scheduler().unwrap().schedules();
    assert_eq!(schedules.len(), 1);
    assert_eq!(schedules[0].id(), PurgeExpiredIdempotency::NAME);
}

#[derive(Deserialize, Serialize)]
struct InvalidSchedules;
impl define::Job for InvalidSchedules {
    type Inputs = ();
    const NAME: &'static str = "invalid";
    async fn run(self, _: &JobCx, _: Delivery, _: ()) -> Result<()> {
        Ok(())
    }
    fn schedules(schedules: &mut JobSchedules<Self>) {
        schedules
            .every_minutes("bad_interval", 0, |_| Self)
            .run_latest();
        schedules
            .cron("bad_expression", "incorrect", "Unknown/Zone", |_| Self)
            .catch_up(0);
    }
}

#[tokio::test]
async fn invalid_schedules_report_all_errors_without_panicking() {
    let config = ResolvedConfig::from_toml_str(CONFIG, None).unwrap();
    let error = UncheckedAppBuilder::new()
        .database::<PrimaryDb>(EMPTY_SCHEMA)
        .work::<(On<MailQueue, (InvalidSchedules,)>,)>(Housekeeping::Disabled)
        .finish()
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
struct Loader<const ID: u8 = 0>;

impl<const ID: u8> IdentityLoader for Loader<ID> {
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

fn make_backend(db: RawDb) -> Backend {
    ManagedAuth::new(db, Loader)
}

async fn check_auth(cx: &Cx) -> Result<&'static str> {
    StaticAuth::<Backend>::backend(cx)?;
    assert_eq!(&*cx.service::<Audit>()?.label, "http");
    Ok("ready")
}

async fn submit_reviews(cx: &Cx) -> Result<&'static str> {
    use cadre::FromCx;

    let response = check_auth(cx).await?;
    let reviews = cadre::Job::<Review>::from_cx(cx)?.delegated(ActorId::new("7"));
    let mut db = cx.db()?;
    let mut tx = db.begin().await?;
    reviews.enqueue(&mut tx, Review).await?;
    tx.rollback().await?;

    let mut tx = db.begin().await?;
    reviews.enqueue(&mut tx, Review).await?;
    // Inspect denies actor 8. Both committed reviews must execute as actor 7.
    let opts = JobEnqueueOptions::default()
        .delegated(ActorId::new("8"))
        .max_attempts(2);
    reviews.enqueue_with(&mut tx, Review, opts).await?;
    tx.commit().await?;
    Ok(response)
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

impl Action for Inspect {
    type Backend = Backend;
    type Resource = Record;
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

impl DelegatedAction for Inspect {}

#[derive(Serialize, Deserialize)]
struct Review;

impl define::Job for Review {
    type Inputs = (cadre::Service<Audit>, cadre::Delegated<Backend>);
    const NAME: &'static str = "blueprint.review";

    async fn run(self, _: &JobCx, _: Delivery, (audit, auth): Self::Inputs) -> Result<()> {
        let proof = auth.authorize_action(Inspect, &Record).await?;
        assert_eq!(proof.user().id(), 7);
        assert_eq!(&*audit.label, "http");
        Ok(())
    }
}

#[test]
fn producing_a_delegated_job_does_not_require_delegation() {
    #[derive(Serialize, Deserialize)]
    struct Forward;

    impl define::Job for Forward {
        type Inputs = (
            (),
            Db,
            (Service<Audit>, (cadre::jobs::Shared<String>,)),
            cadre::Job<Review>,
        );
        const NAME: &'static str = "blueprint.forward";

        async fn run(
            self,
            _: &JobCx,
            _: Delivery,
            _: <Self::Inputs as cadre::JobInputs>::Values,
        ) -> Result<()> {
            Ok(())
        }
    }

    fn accepts_plain<J: cadre::jobs::PlainJob>() {}
    accepts_plain::<Forward>();
}

struct Extension;

impl HttpExtension for Extension {
    type Inputs = (AppClock, Service<Audit>, Option<Config<Options>>);

    fn install(
        (clock, audit, options): (Arc<dyn Clock>, Service<Audit>, Option<Config<Options>>),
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
async fn delegated_input_requires_the_declared_backend() {
    let error = UncheckedAppBuilder::new()
        .database::<PrimaryDb>(EMPTY_SCHEMA)
        .auth_managed::<Loader<1>>()
        .service::<Audit>()
        .work::<(On<DefaultQueue, (Review,)>,)>(Housekeeping::Disabled)
        .finish()
        .test()
        .open()
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains(std::any::type_name::<Backend>()),
        "{error}"
    );
}

#[tokio::test]
async fn custom_auth_infers_backend_and_extension_receives_injected_inputs() {
    let source =
        format!("{CONFIG}\n[services.audit]\nlabel = 'http'\n[services.options]\nenabled = true");
    let doc = ConfigDocument::from_toml_str_with_env(&source, None, |_| None).unwrap();
    let clock = test_clock();
    let make_once: Box<dyn FnOnce(RawDb) -> Backend> = Box::new(make_backend);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = calls.clone();
    for blueprint in [
        UncheckedAppBuilder::new().auth(
            AuthSpec::custom(move |db| {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                make_backend(db)
            })
            .delegated(),
        ),
        UncheckedAppBuilder::new().auth(AuthSpec::custom(make_once).delegated_with(make_backend)),
        UncheckedAppBuilder::new().auth_managed::<Loader>(),
    ] {
        let declaration: cadre::App = blueprint
            .database::<PrimaryDb>(EMPTY_SCHEMA)
            .service::<Audit>()
            .work::<(cadre::On<DefaultQueue, (Review,)>,)>(cadre::Housekeeping::Disabled)
            .extend::<Extension>()
            .routes_with(|_| Ok(Routes(Scope::root())))
            .finish();
        let app = declaration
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
        let worker = app.worker_pool_for::<DefaultQueue>().unwrap();
        // Two checked deliveries plus the low-level enqueue above.
        for _ in 0..3 {
            let outcome = worker.process_one(CancellationToken::new()).await.unwrap();
            assert!(
                matches!(outcome, ProcessOutcome::Acked { .. }),
                "{outcome:?}"
            );
        }
        assert!(matches!(
            worker.process_one(CancellationToken::new()).await.unwrap(),
            ProcessOutcome::Idle
        ));
    }
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn both_full_builds_require_inputs_for_unreferenced_services() {
    let blueprint = || {
        UncheckedAppBuilder::new()
            .database::<PrimaryDb>(EMPTY_SCHEMA)
            .service::<Mailer>()
            .finish()
    };
    let config = ResolvedConfig::from_toml_str(CONFIG, None).unwrap();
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

#[derive(Deserialize, Serialize)]
struct OtherRetryMail;

impl define::Job for OtherRetryMail {
    type Inputs = ();
    const NAME: &'static str = RetryMail::NAME;
    const VERSION: u32 = RetryMail::VERSION;

    async fn run(self, _: &JobCx, _: Delivery, _: ()) -> Result<()> {
        Ok(())
    }
}

struct WebhookRoutes {
    root: Scope<()>,
    static_verifier: bool,
}

impl Mountable for WebhookRoutes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        use cadre::{RouteWebhookExt, WebhookVerifier};
        let hook = self
            .root
            .lit("hook")
            .post()
            .route(check_auth)
            .webhook_from::<Mailer>(|_| WebhookVerifier::new(vec![1; 32]).unwrap());
        builder.mount(if self.static_verifier {
            hook.webhook(WebhookVerifier::new(vec![2; 32]).unwrap())
        } else {
            hook
        })
    }
}

impl RouteTree for WebhookRoutes {
    fn root_scope(&self) -> &Scope<()> {
        &self.root
    }
}

struct ProxyPolicy;
struct SecondProxyPolicy;

impl HttpExtension for ProxyPolicy {
    type Inputs = ();
    fn install(_: (), policies: &mut HttpPolicies) -> Result<()> {
        policies.trusted_proxies(cadre::topcoat::router::TrustedProxies::new());
        Ok(())
    }
}

impl HttpExtension for SecondProxyPolicy {
    type Inputs = ();
    fn install(_: (), policies: &mut HttpPolicies) -> Result<()> {
        ProxyPolicy::install((), policies)
    }
}

#[tokio::test]
async fn bad_declarations_leave_the_database_directory_empty() {
    let fixture = test_dir::TestDir::new();
    let dir = fixture.path().join("databases");
    std::fs::create_dir(&dir).unwrap();
    let config = CONFIG.replace(
        "memory = true",
        &format!("path = '{}'", dir.join("main.sqlite").display()),
    );
    let base = || UncheckedAppBuilder::new().database::<PrimaryDb>(EMPTY_SCHEMA);
    let backoff = || base().work::<(On<MailQueue, (RetryMail,)>,)>(Housekeeping::Disabled);
    let webhook = |both| {
        base().routes_with(move |_| {
            Ok(WebhookRoutes {
                root: Scope::root(),
                static_verifier: both,
            })
        })
    };
    for (app, settings, expected) in [
        (
            base().work::<(On<MailQueue, (RetryMail,)>, On<MailQueue, (Review,)>)>(
                Housekeeping::Disabled,
            ),
            "",
            "duplicate queue name `mail`",
        ),
        (
            base().work::<(On<DefaultQueue, (RetryMail,)>, On<MailQueue, (RetryMail,)>)>(
                Housekeeping::Disabled,
            ),
            "",
            "duplicate job registration",
        ),
        (
            base().work::<(On<MailQueue, (RetryMail, OtherRetryMail)>,)>(Housekeeping::Disabled),
            "",
            "duplicate job registration",
        ),
        (
            base().service::<Left>(),
            "",
            "requires undeclared service `blueprint::Right`",
        ),
        (
            base().service::<Left>().service::<Right>(),
            "",
            "blueprint::Left -> blueprint::Right -> blueprint::Left",
        ),
        (
            base()
                .service::<Report>()
                .service::<Audit>()
                .service::<Mailer>(),
            "",
            "undeclared database input `blueprint::ReportingDb`",
        ),
        (
            base().extend::<Extension>(),
            "",
            "HTTP extension `blueprint::Extension` requires undeclared service `blueprint::Audit`",
        ),
        (base(), "[jobs.queues.typo]", "queue `typo` in jobs.queues"),
        (
            backoff(),
            "[jobs.queues.mail]\nbackoff_base_secs = 0",
            "jobs.queues.mail.backoff_base_secs",
        ),
        (
            backoff(),
            "[jobs.queues.mail]\nbackoff_base_secs = 6\nbackoff_max_secs = 2",
            "jobs.queues.mail.backoff_base_secs",
        ),
        (
            base().routes_with(|_| Ok(Routes(Scope::root()))),
            "",
            "protected route `/check` requires authentication",
        ),
        (
            webhook(false),
            "",
            "webhook_from route `/hook` requires undeclared service `blueprint::Mailer`",
        ),
        (
            webhook(true),
            "",
            "route `/hook` has both webhook and webhook_from",
        ),
        (
            base().extend::<ProxyPolicy>().extend::<SecondProxyPolicy>(),
            "",
            "duplicate HTTP policy `trusted_proxies` claimed by `blueprint::ProxyPolicy` and `blueprint::SecondProxyPolicy`",
        ),
    ] {
        let path = fixture.write("cadre.toml", &format!("{config}\n{settings}"));
        let document = ConfigDocument::load_files(&path, None).unwrap();
        let error = app
            .finish()
            .build_with_document(&document, ServiceOverrides::new(), test_clock())
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains(expected),
            "expected {expected:?}, got {error}"
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "{expected}");
    }
}

#[test]
fn low_level_schedules_reject_missing_and_mismatched_target_types() {
    for registry in [
        cadre::JobRegistryBuilder::default(),
        cadre::JobRegistryBuilder::default().register_on::<MailQueue, OtherRetryMail>(),
    ] {
        let expr = ScheduleExpr::every(SignedDuration::from_secs(60)).unwrap();
        let schedules = cadre::CronScheduleBuilder::new().schedule(cadre::CronSchedule::new(
            "mail",
            expr,
            |_| RetryMail,
        ));
        let error = schedules.validate_targets(&registry).unwrap_err();
        assert!(
            error.to_string().contains(
                "cron schedule `mail` targets unregistered job `blueprint.retry_mail@v1`"
            )
        );
    }
}

#[tokio::test]
async fn script_and_worker_housekeeping_follow_flash_configuration() {
    for enabled in [false, true] {
        let source = format!("{CONFIG}\n[flash]\nenabled = {enabled}");
        let blueprint = || {
            UncheckedAppBuilder::new()
                .database::<PrimaryDb>(EMPTY_SCHEMA)
                .work::<()>(cadre::Housekeeping::Enabled)
                .finish()
        };
        let doc = ConfigDocument::from_toml_str_with_env(&source, None, |_| None).unwrap();
        let script = blueprint()
            .runtime()
            .jobs()
            .config_document(doc)
            .open()
            .await
            .unwrap();
        let worker = blueprint()
            .build_with_config(
                ResolvedConfig::from_toml_str(&source, None).unwrap(),
                ServiceOverrides::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            script.jobs().unwrap().registered_jobs(),
            worker.jobs().registered_jobs()
        );
        assert_eq!(
            script.jobs().unwrap().is_registered::<PurgeExpiredFlash>(),
            enabled
        );
    }
}
