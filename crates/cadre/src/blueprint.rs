//! Declarative application assembly on top of the Cadre runtime.

use std::{
    any::{TypeId, type_name},
    collections::BTreeSet,
    marker::PhantomData,
    num::NonZeroU32,
    path::Path,
    sync::Arc,
};

use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use topcoat::router::TrustedProxies;

use crate::{
    AuthBackend, Clock, Config, ConfigDocument, ConfigRuntimeBuilder, CronSchedule, Database, Db,
    DefaultQueue, DelegatedAuthBackend, Error, ErrorMapper, ErrorObserver, Get, HtmlErrorRenderer,
    IdentityLoader, IntoProblem, Job, JobRegistryBuilder, MissedTickPolicy, PrimaryDb, Profile,
    PurgeExpiredFlash, PurgeExpiredIdempotency, Queue, RateLimiter, Result, RouteTree, RouteUrl,
    Router, Runtime, ScheduleExpr, Service, ServiceGraph, ServiceInputs, ServiceOverrides,
    ServiceResolver, StartupErrors, SystemClock,
    app::DatabaseDeclaration,
    forms::FlashErrorObserver,
    jobs::{BackoffPolicy, CronPattern},
    service::{ScopedDatabases, ServiceConfig},
};

type AuthStep = Box<dyn FnOnce(ConfigRuntimeBuilder, Db) -> ConfigRuntimeBuilder>;
type BuilderStep = Box<dyn FnOnce(ConfigRuntimeBuilder) -> ConfigRuntimeBuilder>;
type BootStep = Box<dyn FnOnce(&Boot<'_>) -> Result<BuilderStep>>;

/// Application models and backend-specific migrations for the primary database.
#[derive(Clone, Copy)]
pub struct Schema {
    pub models: fn() -> toasty::ModelSet,
    pub migrations: fn(crate::DatabaseDriver) -> crate::MigrationSet,
}

impl Default for Schema {
    fn default() -> Self {
        Self {
            models: PrimaryDb::models,
            migrations: PrimaryDb::migrations,
        }
    }
}

/// An I/O-free set of declarations for an application runtime.
#[derive(Default)]
#[must_use]
pub struct App {
    debug_fallback_dir: Option<&'static str>,
    pub(crate) databases: Vec<DatabaseDeclaration>,
    pub(crate) services: ServiceGraph,
    queues: Vec<QueueDeclaration>,
    cron: Vec<Cron>,
    auth: Option<AuthStep>,
    duplicate_auth: bool,
    http: Vec<BootStep>,
    extension_services: Vec<(&'static str, TypeId, &'static str)>,
    extension_databases: Vec<(&'static str, TypeId, &'static str)>,
    http_sections: Vec<&'static str>,
}

impl App {
    pub fn new() -> Self {
        Self::default()
    }

    #[doc(hidden)]
    pub fn with_debug_fallback_dir(dir: Option<&'static str>) -> Self {
        Self {
            debug_fallback_dir: dir,
            ..Self::default()
        }
    }

    /// The declaring crate's manifest directory when captured in a debug build.
    pub fn debug_fallback_dir(&self) -> Option<&Path> {
        self.debug_fallback_dir.map(Path::new)
    }

    /// Declares the schema for the primary database, named `main`.
    pub fn primary(mut self, schema: Schema) -> Self {
        self.databases
            .insert(0, DatabaseDeclaration::primary(schema));
        self
    }

    /// Declares a secondary database.
    pub fn database<D: Database>(mut self) -> Self {
        self.databases.push(DatabaseDeclaration::new::<D>());
        self
    }

    /// Declares a service available to routes, extensions, and peer services.
    pub fn service<S: Service>(mut self) -> Self {
        self.services.register::<S>();
        self
    }

    /// Declares a queue and the jobs it owns.
    pub fn queue<Q: Queue>(mut self, configure: impl FnOnce(QueueSpec<Q>) -> QueueSpec<Q>) -> Self {
        self.queues.push(configure(QueueSpec::new()).erase());
        self
    }

    /// Declares scheduled work.
    pub fn cron(mut self, cron: Cron) -> Self {
        self.cron.push(cron);
        self
    }

    /// Configures managed HTTP and delegated job authentication.
    pub fn auth_managed<L: IdentityLoader>(self) -> Self {
        self.with_auth(Box::new(|builder, _| builder.auth_managed::<L>()))
    }

    /// Configures application-owned authentication.
    pub fn auth<B: AuthBackend>(self, auth: AuthSpec<B>) -> Self {
        self.with_auth(Box::new(move |builder, db| {
            (auth.install)(builder, (auth.make)(db))
        }))
    }

    fn with_auth(mut self, auth: AuthStep) -> Self {
        self.duplicate_auth |= self.auth.replace(auth).is_some();
        self
    }

    /// Installs the problem mapping for an application error type.
    pub fn error_type<E: IntoProblem>(mut self) -> Self {
        self.http.push(Box::new(|_| {
            Ok(Box::new(ConfigRuntimeBuilder::error_type::<E>))
        }));
        self
    }

    /// Installs HTTP policies using typed startup dependencies.
    pub fn extend<X: HttpExtension>(mut self) -> Self {
        let owner = type_name::<X>();
        self.extension_services.extend(
            X::Inputs::named_dependencies()
                .into_iter()
                .map(|(id, name)| (owner, id, name)),
        );
        self.extension_databases.extend(
            X::Inputs::database_dependencies()
                .into_iter()
                .map(|(id, name)| (owner, id, name)),
        );
        self.http_sections.extend(X::Inputs::sections());
        self.http.push(Box::new(|boot| {
            let mut policies = HttpPolicies::default();
            X::Inputs::resolve(&boot.services)
                .and_then(|inputs| X::install(inputs, &mut policies))
                .map_err(|error| {
                    Error::msg(format!("HTTP extension `{}`: {error}", type_name::<X>()))
                })?;
            Ok(Box::new(move |builder| {
                policies
                    .apply(builder.with_policy_owner(type_name::<X>()))
                    .with_policy_owner("RuntimeBuilder")
            }))
        }));
        self
    }

    /// Builds a route tree using typed startup dependencies.
    pub fn routes<R: RouteTree + 'static>(
        mut self,
        routes: impl FnOnce(&Boot<'_>) -> Result<R> + 'static,
    ) -> Self {
        self.http.push(Box::new(move |boot| {
            let routes = routes(boot)?;
            Ok(Box::new(move |builder| builder.routes(routes)))
        }));
        self
    }

    /// Assembles a runtime from already resolved configuration.
    pub async fn build_with_config(
        self,
        config: Config,
        overrides: ServiceOverrides,
    ) -> std::result::Result<Runtime, StartupErrors> {
        self.build(config, overrides, Arc::new(SystemClock)).await
    }

    /// Assembles a runtime with a supplied clock and all declared services.
    pub async fn build_with_document(
        self,
        document: &ConfigDocument<'_>,
        overrides: ServiceOverrides,
        clock: Arc<dyn Clock>,
    ) -> std::result::Result<Runtime, StartupErrors> {
        let names = document.database_names().map_err(startup_error)?;
        let unknown: Vec<_> = names
            .iter()
            .filter(|name| !self.databases.iter().any(|db| db.name == *name))
            .map(|name| format!("database `{name}` in config.databases has no matching Rust declaration via .database::<D>()"))
            .collect();
        if !unknown.is_empty() {
            return Err(unknown.into());
        }
        let config = self
            .resolve_config(document, &overrides)
            .map_err(startup_error)?;
        self.build(config, overrides, clock).await
    }

    pub(crate) fn resolve_config(
        &self,
        document: &ConfigDocument<'_>,
        overrides: &ServiceOverrides,
    ) -> std::result::Result<Config, crate::ConfigError> {
        let (active, skipped) = self.services.section_usage(overrides, &self.http_sections);
        document.framework_config(&active, &skipped)
    }

    pub(crate) fn validate_inputs(
        &self,
        overrides: &ServiceOverrides,
    ) -> std::result::Result<(), StartupErrors> {
        let mut errors = self
            .services
            .validate(overrides)
            .err()
            .map_or_else(Vec::new, |error| error.errors().to_vec());
        for &(owner, id, name) in &self.extension_services {
            if !self.services.contains(id, overrides) {
                errors.push(format!(
                    "HTTP extension `{owner}` requires undeclared service `{name}`"
                ));
            }
        }
        for (owner, id, name) in self
            .services
            .database_inputs(overrides)
            .chain(self.extension_databases.iter().copied())
        {
            if !self.databases.iter().any(|db| db.marker == id) {
                errors.push(format!(
                    "`{owner}` requires undeclared database input `{name}`"
                ));
            }
        }
        if self.duplicate_auth {
            errors.push("duplicate App authentication declaration".into());
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.into())
        }
    }

    fn prepare_jobs(
        &mut self,
        settings: &mut crate::JobsConfig,
        flash_enabled: bool,
    ) -> std::result::Result<PreparedJobs, StartupErrors> {
        let mut errors = Vec::new();
        let housekeeping = self.cron.iter().any(|cron| cron.housekeeping);
        if housekeeping {
            if !self
                .queues
                .iter()
                .any(|queue| queue.name == DefaultQueue::NAME)
            {
                self.queues.push(QueueSpec::<DefaultQueue>::new().erase());
            } else if !self
                .queues
                .iter()
                .any(|queue| queue.marker == TypeId::of::<DefaultQueue>())
            {
                errors.push(format!(
                    "housekeeping requires queue `{}` to use DefaultQueue",
                    DefaultQueue::NAME
                ));
            }
        }

        let flash = housekeeping && flash_enabled;
        let jobs = register_jobs(
            JobRegistryBuilder::default(),
            &self.queues,
            housekeeping,
            flash,
        );
        let mut schedules = Schedules::default();
        for cron in std::mem::take(&mut self.cron) {
            for configure in cron.configure {
                configure(&mut schedules);
            }
        }
        let interval = ScheduleExpr::Every {
            interval: SignedDuration::from_secs(15 * 60),
            anchor_utc: Timestamp::UNIX_EPOCH,
        };
        if flash {
            schedules.add(PurgeExpiredFlash::NAME, Ok(interval.clone()), |_| {
                PurgeExpiredFlash
            });
        }
        if housekeeping {
            schedules.add(PurgeExpiredIdempotency::NAME, Ok(interval), |_| {
                PurgeExpiredIdempotency
            });
        }
        let mut schedule_ids = BTreeSet::new();
        for schedule in &schedules.entries {
            if !schedule_ids.insert(schedule.id()) {
                errors.push(format!("duplicate cron schedule id `{}`", schedule.id()));
            }
        }
        errors.append(&mut schedules.errors);

        let mut worker_steps = Vec::new();
        let mut names = BTreeSet::new();
        for queue in &self.queues {
            if !names.insert(queue.name) {
                errors.push(format!("duplicate queue name `{}`", queue.name));
            }
            let settings = settings.queues.entry(queue.name.to_owned()).or_default();
            match settings.to_worker_config(queue.name) {
                Ok(mut worker) => {
                    if let Some(backoff) = queue.backoff {
                        if backoff.base <= SignedDuration::ZERO || backoff.base > backoff.max {
                            errors.push(format!(
                                "queue `{}` backoff must satisfy 0 < base <= max",
                                queue.name
                            ));
                        }
                        worker.backoff = backoff;
                    }
                    if let Err(error) = worker.validate() {
                        errors.push(format!("queue `{}`: {error}", queue.name));
                    }
                    worker_steps.push((queue.install, worker));
                }
                Err(error) => errors.push(error.to_string()),
            }
        }
        for name in settings.queues.keys() {
            if !names.contains(name.as_str()) {
                errors.push(format!(
                    "queue `{name}` in jobs.queues has no matching Rust declaration"
                ));
            }
        }
        let cron = schedules
            .entries
            .into_iter()
            .fold(crate::CronScheduleBuilder::new(), |builder, schedule| {
                builder.schedule(schedule)
            });
        if let Err(error) = cron.validate_targets(&jobs) {
            errors.push(error.to_string());
        }
        if let Err(error) = jobs.validate() {
            errors.push(error.to_string());
        }
        if !errors.is_empty() {
            return Err(errors.into());
        }

        Ok(PreparedJobs {
            jobs,
            cron,
            workers: worker_steps,
        })
    }

    pub(crate) fn prepare_scope_jobs(
        &mut self,
        document: &ConfigDocument<'_>,
    ) -> Result<JobRegistryBuilder> {
        let flash_enabled =
            self.cron.iter().any(|cron| cron.housekeeping) && document.flash_enabled()?;
        Ok(self
            .prepare_jobs(&mut document.jobs_config()?, flash_enabled)?
            .jobs)
    }

    pub(crate) async fn build(
        mut self,
        mut config: Config,
        overrides: ServiceOverrides,
        clock: Arc<dyn Clock>,
    ) -> std::result::Result<Runtime, StartupErrors> {
        self.validate_inputs(&overrides)?;
        let plan = self.prepare_jobs(&mut config.jobs, config.flash.enabled)?;
        let Self {
            databases,
            services,
            auth,
            http,
            ..
        } = self;
        let profile = config.profile();
        let service_config = config.clone();
        let mut builder = Runtime::from_config(config).shared_clock(Arc::clone(&clock));
        for declare in databases {
            builder = builder.register_database(declare);
        }
        for (install, worker) in plan.workers {
            builder = install(builder, worker);
        }
        builder = builder.jobs(|_| plan.jobs).cron(|_| plan.cron);
        builder
            .build_with_setup(move |mut builder, databases| {
                if let Some(auth) = auth {
                    builder = auth(builder, databases.primary());
                }
                let resolver = ServiceResolver::from_source(
                    &services,
                    ServiceConfig::Resolved(&service_config),
                    ScopedDatabases::full(databases),
                    Arc::clone(&clock),
                    &overrides,
                );
                resolver.resolve_all()?;
                let boot = Boot {
                    profile,
                    clock,
                    services: resolver,
                };
                let mut errors = Vec::new();
                for step in http {
                    match step(&boot) {
                        Ok(apply) => builder = apply(builder),
                        Err(error) => errors.push(error.to_string()),
                    }
                }
                if !errors.is_empty() {
                    return Err(errors.into());
                }
                Ok(boot.services.install(builder))
            })
            .await
    }

    pub(crate) fn default_queue_configs(&self, config: &mut Config) {
        for queue in &self.queues {
            config.jobs.queues.entry(queue.name.into()).or_default();
        }
        if self.cron.iter().any(|cron| cron.housekeeping) {
            config
                .jobs
                .queues
                .entry(DefaultQueue::NAME.into())
                .or_default();
        }
    }
}

fn startup_error(error: impl std::fmt::Display) -> StartupErrors {
    vec![error.to_string()].into()
}

/// Declares an App and captures the calling crate's manifest directory in debug builds.
#[macro_export]
macro_rules! app {
    () => {{
        #[cfg(debug_assertions)]
        let dir = ::core::option::Option::Some(::core::env!("CARGO_MANIFEST_DIR"));
        #[cfg(not(debug_assertions))]
        let dir = ::core::option::Option::None;
        $crate::App::with_debug_fallback_dir(dir)
    }};
}

/// Startup context for route factories.
pub struct Boot<'a> {
    profile: Profile,
    clock: Arc<dyn Clock>,
    services: ServiceResolver<'a>,
}

impl Boot<'_> {
    pub fn profile(&self) -> Profile {
        self.profile
    }

    pub fn clock(&self) -> Arc<dyn Clock> {
        Arc::clone(&self.clock)
    }

    pub fn service<S: Clone + Send + Sync + 'static>(&self) -> Result<S> {
        self.services.service()
    }
}

fn register_jobs(
    mut registry: JobRegistryBuilder,
    queues: &[QueueDeclaration],
    housekeeping: bool,
    flash: bool,
) -> JobRegistryBuilder {
    let jobs = queues.iter().flat_map(|queue| &queue.jobs);
    let has_job = |id| jobs.clone().any(|job| job.marker == id);
    if flash && !has_job(TypeId::of::<PurgeExpiredFlash>()) {
        registry = registry.register::<PurgeExpiredFlash>();
    }
    if housekeeping && !has_job(TypeId::of::<PurgeExpiredIdempotency>()) {
        registry = registry.register::<PurgeExpiredIdempotency>();
    }
    jobs.fold(registry, |registry, job| (job.register)(registry))
}

type InstallQueue = fn(ConfigRuntimeBuilder, crate::WorkerConfig) -> ConfigRuntimeBuilder;

struct PreparedJobs {
    jobs: JobRegistryBuilder,
    cron: crate::CronScheduleBuilder,
    workers: Vec<(InstallQueue, crate::WorkerConfig)>,
}

struct QueueDeclaration {
    name: &'static str,
    marker: TypeId,
    install: InstallQueue,
    jobs: Vec<JobDeclaration>,
    backoff: Option<BackoffPolicy>,
}

struct JobDeclaration {
    marker: TypeId,
    register: fn(JobRegistryBuilder) -> JobRegistryBuilder,
}

/// Jobs and retry policy for one declared queue.
#[must_use]
pub struct QueueSpec<Q: Queue> {
    jobs: Vec<JobDeclaration>,
    backoff: Option<BackoffPolicy>,
    marker: PhantomData<Q>,
}

impl<Q: Queue> QueueSpec<Q> {
    fn new() -> Self {
        Self {
            jobs: Vec::new(),
            backoff: None,
            marker: PhantomData,
        }
    }

    /// Registers a job whose associated queue is this queue.
    ///
    /// ```compile_fail,E0271
    /// use cadre::{DefaultQueue, Delivery, Job, JobCx, PrimaryDb, Queue, QueueSpec, Result};
    ///
    /// struct OtherQueue;
    /// impl Queue for OtherQueue {
    ///     type Db = PrimaryDb;
    ///     const NAME: &'static str = "other";
    /// }
    ///
    /// #[derive(cadre::serde::Serialize, cadre::serde::Deserialize)]
    /// struct OtherQueueJob;
    /// impl Job for OtherQueueJob {
    ///     type Queue = OtherQueue;
    ///     const NAME: &'static str = "other_job";
    ///     async fn run(self, _: &JobCx, _: Delivery) -> Result<()> { Ok(()) }
    /// }
    ///
    /// fn wrong_queue(spec: QueueSpec<DefaultQueue>) {
    ///     spec.job::<OtherQueueJob>();
    /// }
    /// ```
    pub fn job<J: Job<Queue = Q>>(mut self) -> Self {
        self.jobs.push(JobDeclaration {
            marker: TypeId::of::<J>(),
            register: JobRegistryBuilder::register::<J>,
        });
        self
    }

    /// Overrides the configured retry backoff with signed durations.
    pub fn backoff(mut self, base: SignedDuration, max: SignedDuration) -> Self {
        self.backoff = Some(BackoffPolicy { base, max });
        self
    }

    fn erase(self) -> QueueDeclaration {
        QueueDeclaration {
            name: Q::NAME,
            marker: TypeId::of::<Q>(),
            install: ConfigRuntimeBuilder::queue_with::<Q>,
            jobs: self.jobs,
            backoff: self.backoff,
        }
    }
}

type ConfigureSchedules = Box<dyn FnOnce(&mut Schedules)>;

/// A declaration of framework housekeeping and/or application schedules.
#[must_use]
pub struct Cron {
    housekeeping: bool,
    configure: Vec<ConfigureSchedules>,
}

impl Cron {
    /// Enables the 15-minute framework purge jobs on the default queue.
    pub fn housekeeping() -> Self {
        Self {
            housekeeping: true,
            configure: Vec::new(),
        }
    }

    /// Declares application schedules.
    pub fn custom(configure: impl FnOnce(&mut Schedules) + 'static) -> Self {
        Self {
            housekeeping: false,
            configure: vec![Box::new(configure)],
        }
    }

    /// Adds application schedules to this cron declaration.
    pub fn with(mut self, configure: impl FnOnce(&mut Schedules) + 'static) -> Self {
        self.configure.push(Box::new(configure));
        self
    }
}

/// Checked schedule declarations. Input errors are collected during startup.
#[derive(Default)]
pub struct Schedules {
    entries: Vec<CronSchedule>,
    errors: Vec<String>,
}

impl Schedules {
    /// Schedules a job on a positive whole-minute interval.
    pub fn every_minutes<J>(
        &mut self,
        id: impl Into<String>,
        mins: i64,
        make_job: impl Fn(Timestamp) -> J + Send + Sync + 'static,
    ) -> SchedulePolicy<'_>
    where
        J: Job<Queue: Queue<Db = PrimaryDb>>,
    {
        let expr = mins
            .checked_mul(60)
            .ok_or_else(|| Error::msg("minute interval is out of range"))
            .and_then(|seconds| ScheduleExpr::every(SignedDuration::from_secs(seconds)));
        self.add(id, expr, make_job)
    }

    /// Schedules a job with a five-field cron expression and an IANA timezone.
    pub fn cron<J>(
        &mut self,
        id: impl Into<String>,
        expr: &str,
        tz: &str,
        make_job: impl Fn(Timestamp) -> J + Send + Sync + 'static,
    ) -> SchedulePolicy<'_>
    where
        J: Job<Queue: Queue<Db = PrimaryDb>>,
    {
        let id = id.into();
        let pattern = CronPattern::parse(expr);
        let zone = TimeZone::get(tz);
        if let Err(error) = &zone {
            self.errors.push(format!(
                "cron schedule `{id}`: unknown IANA timezone `{tz}`: {error}"
            ));
        }
        let expr = pattern.map(|pattern| zone.ok().map(|tz| ScheduleExpr::Cron { pattern, tz }));
        self.add_checked(id, expr, make_job)
    }

    fn add<J>(
        &mut self,
        id: impl Into<String>,
        expr: Result<ScheduleExpr>,
        make_job: impl Fn(Timestamp) -> J + Send + Sync + 'static,
    ) -> SchedulePolicy<'_>
    where
        J: Job<Queue: Queue<Db = PrimaryDb>>,
    {
        self.add_checked(id.into(), expr.map(Some), make_job)
    }

    fn add_checked<J>(
        &mut self,
        id: String,
        expr: Result<Option<ScheduleExpr>>,
        make_job: impl Fn(Timestamp) -> J + Send + Sync + 'static,
    ) -> SchedulePolicy<'_>
    where
        J: Job<Queue: Queue<Db = PrimaryDb>>,
    {
        let valid_id = !id.trim().is_empty();
        if !valid_id {
            self.errors
                .push("cron schedule id must not be empty".into());
        }
        let index = match expr {
            Ok(Some(expr)) if valid_id => {
                let index = self.entries.len();
                self.entries
                    .push(CronSchedule::new(id.clone(), expr, make_job));
                Some(index)
            }
            Err(error) => {
                self.errors.push(format!("cron schedule `{id}`: {error}"));
                None
            }
            Ok(_) => None,
        };
        SchedulePolicy {
            schedules: self,
            id,
            index,
        }
    }
}

/// Sets the missed-tick policy for a schedule.
pub struct SchedulePolicy<'a> {
    schedules: &'a mut Schedules,
    id: String,
    index: Option<usize>,
}

impl SchedulePolicy<'_> {
    pub fn skip_missed(self) {
        self.set(MissedTickPolicy::Skip);
    }

    pub fn run_latest(self) {
        self.set(MissedTickPolicy::RunLatest);
    }

    pub fn catch_up(self, max: u32) {
        match NonZeroU32::new(max) {
            Some(max) => self.set(MissedTickPolicy::CatchUp { max }),
            None => self.schedules.errors.push(format!(
                "cron schedule `{}`: catch_up max must be positive",
                self.id
            )),
        }
    }

    fn set(self, policy: MissedTickPolicy) {
        if let Some(index) = self.index {
            let schedule = &mut self.schedules.entries[index];
            *schedule = schedule.clone().missed_policy(policy);
        }
    }
}

type InstallAuth<B> = Box<dyn FnOnce(ConfigRuntimeBuilder, B) -> ConfigRuntimeBuilder>;

/// Application-owned authentication factories for HTTP and optional delegated jobs.
#[must_use]
pub struct AuthSpec<B: AuthBackend> {
    make: Box<dyn FnOnce(Db) -> B>,
    install: InstallAuth<B>,
}

impl<B: AuthBackend> AuthSpec<B> {
    /// Builds the backend on the primary database at startup.
    pub fn custom(make: impl FnOnce(Db) -> B + 'static) -> Self {
        Self {
            make: Box::new(make),
            install: Box::new(|builder, backend| builder.auth_from_config(move |_| backend)),
        }
    }

    /// Shares the built backend with delegated jobs.
    pub fn delegated(mut self) -> Self
    where
        B: Clone + DelegatedAuthBackend<B>,
    {
        self.install = Box::new(|builder, backend| {
            let delegated = backend.clone();
            builder
                .auth_from_config(move |_| backend)
                .delegated_auth::<B, B>(delegated)
        });
        self
    }

    /// Uses a separate delegated backend factory on the primary database.
    pub fn delegated_with<D: DelegatedAuthBackend<B>>(
        mut self,
        make: impl FnOnce(Db) -> D + 'static,
    ) -> Self {
        self.install = Box::new(move |builder, backend| {
            builder
                .auth_from_config(move |_| backend)
                .delegated_auth_from_db::<B, D, _>(make)
        });
        self
    }
}

impl<E: crate::ExecAuthBackend> AuthSpec<crate::DbAuth<E>> {
    /// Adapts executor-based authentication storage to the primary database.
    pub fn exec(backend: E) -> Self {
        Self::custom(move |db| crate::DbAuth::new(db, backend))
    }
}

/// A set of HTTP policies installed with typed startup inputs.
pub trait HttpExtension {
    type Inputs: ServiceInputs;

    fn install(
        inputs: <Self::Inputs as ServiceInputs>::Values,
        policies: &mut HttpPolicies,
    ) -> Result<()>;
}

/// Collects policies exposed by the Cadre HTTP runtime.
#[derive(Default)]
pub struct HttpPolicies {
    steps: Vec<BuilderStep>,
}

impl HttpPolicies {
    pub fn rate_limiter(&mut self, limiter: Arc<dyn RateLimiter>) -> &mut Self {
        self.push(move |builder| builder.rate_limiter(limiter))
    }

    pub fn error_type<E: IntoProblem>(&mut self) -> &mut Self {
        self.push(ConfigRuntimeBuilder::error_type::<E>)
    }

    pub fn error_mapper(&mut self, mapper: impl ErrorMapper) -> &mut Self {
        self.push(move |builder| builder.error_mapper(mapper))
    }

    pub fn html_error_renderer(&mut self, renderer: impl HtmlErrorRenderer) -> &mut Self {
        self.push(move |builder| builder.html_error_renderer(renderer))
    }

    pub fn error_observer(&mut self, observer: impl ErrorObserver) -> &mut Self {
        self.push(move |builder| builder.error_observer(observer))
    }

    pub fn flash_error_observer(&mut self, observer: impl FlashErrorObserver) -> &mut Self {
        self.push(move |builder| builder.flash_error_observer(observer))
    }

    pub fn html_unauthorized_redirect(&mut self, login_url: RouteUrl<Get>) -> &mut Self {
        self.push(move |builder| builder.html_unauthorized_redirect(login_url))
    }

    pub fn trusted_proxies(&mut self, proxies: TrustedProxies) -> &mut Self {
        self.push(move |builder| builder.trusted_proxies(proxies))
    }

    pub fn startup_check(
        &mut self,
        check: impl FnOnce(&Router, &mut Vec<String>) + 'static,
    ) -> &mut Self {
        self.push(move |builder| builder.startup_check(check))
    }

    fn push(
        &mut self,
        step: impl FnOnce(ConfigRuntimeBuilder) -> ConfigRuntimeBuilder + 'static,
    ) -> &mut Self {
        self.steps.push(Box::new(step));
        self
    }

    fn apply(self, builder: ConfigRuntimeBuilder) -> ConfigRuntimeBuilder {
        self.steps
            .into_iter()
            .fold(builder, |builder, step| step(builder))
    }
}
