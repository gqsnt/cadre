//! Declarative application assembly on top of the Cadre runtime.

use std::{
    any::{TypeId, type_name},
    collections::BTreeSet,
    marker::PhantomData,
    path::Path,
    sync::Arc,
};

use crate::RouterBuilderExt;
pub use cadre_jobs::{SchedulePolicy, Schedules};
use jiff::SignedDuration;
use topcoat::router::TrustedProxies;

use crate::{
    AuthBackend, Clock, Config, ConfigDocument, ConfigRuntimeBuilder, Database, Db, DefaultQueue,
    DelegatedAuthBackend, Error, ErrorMapper, ErrorObserver, Get, HtmlErrorRenderer,
    IdentityLoader, IntoProblem, Job, JobRegistryBuilder, PrimaryDb, Profile, PurgeExpiredFlash,
    PurgeExpiredIdempotency, Queue, RateLimiter, Result, RouteTree, RouteUrl, Router, Runtime,
    Service, ServiceGraph, ServiceInputs, ServiceOverrides, ServiceResolver, StartupErrors,
    SystemClock,
    app::DatabaseDeclaration,
    forms::FlashErrorObserver,
    jobs::{BackoffPolicy, Catalog, CatalogVisitor, Housekeeping},
    service::{ScopedDatabases, ServiceConfig},
};

trait AuthSetup {
    fn full(self: Box<Self>, builder: ConfigRuntimeBuilder, db: Db) -> ConfigRuntimeBuilder;
    fn jobs(self: Box<Self>, jobs: JobRegistryBuilder, db: Db) -> JobRegistryBuilder;
    fn has_delegated(&self) -> bool;
}

type RouteFactory = Box<dyn FnOnce(&Boot<'_>) -> Result<DeclaredRoutes>>;
struct DeclaredRoutes {
    root: crate::Scope,
    mount: Box<dyn FnOnce(topcoat::router::RouterBuilder) -> topcoat::router::RouterBuilder>,
}
impl crate::Mountable for DeclaredRoutes {
    fn mount_into(self, builder: topcoat::router::RouterBuilder) -> topcoat::router::RouterBuilder {
        (self.mount)(builder)
    }
}
impl RouteTree for DeclaredRoutes {
    fn root_scope(&self) -> &crate::Scope {
        &self.root
    }
}
#[derive(Debug)]
struct RuntimeServiceRequired;
impl std::fmt::Display for RuntimeServiceRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("route factory requires a runtime service")
    }
}
impl std::error::Error for RuntimeServiceRequired {}

enum HttpDeclaration {
    Install(BootStep),
    Routes(&'static str, RouteFactory),
}

type BuilderStep = Box<dyn FnOnce(ConfigRuntimeBuilder) -> ConfigRuntimeBuilder>;
type BootStep = Box<dyn FnOnce(&Boot<'_>) -> Result<BuilderStep>>;

/// An I/O-free set of declarations for an application runtime.
#[derive(Default)]
#[must_use]
pub struct App {
    debug_fallback_dir: Option<&'static str>,
    pub(crate) databases: Vec<DatabaseDeclaration>,
    pub(crate) services: ServiceGraph,
    catalog_jobs: JobRegistryBuilder,
    queues: Vec<QueueDeclaration>,
    cron: Vec<Cron>,
    auth: Option<Box<dyn AuthSetup>>,
    auth_mode: Option<&'static str>,
    extensions: Vec<&'static str>,
    pub(crate) read_only: bool,
    duplicate_auth: bool,
    http: Vec<HttpDeclaration>,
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

    /// Declares the models, migrations and driver for database D.
    pub fn database<D: Database>(mut self, schema: crate::Schema) -> Self {
        let declaration = DatabaseDeclaration::new::<D>(schema);
        if declaration.is_primary {
            self.databases.insert(0, declaration);
        } else {
            self.databases.push(declaration);
        }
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

    /// Registers the queues, handlers, producers and schedules of a work catalog.
    pub fn work<C: Catalog>(mut self, housekeeping: Housekeeping) -> Self {
        let registry = std::mem::take(&mut self.catalog_jobs);
        self.catalog_jobs = registry.register_catalog::<C>(&mut WorkVisitor(&mut self));
        if housekeeping == Housekeeping::Enabled {
            self.cron.push(Cron::housekeeping());
        }
        self
    }

    /// Declares scheduled work.
    pub fn cron(mut self, cron: Cron) -> Self {
        self.cron.push(cron);
        self
    }

    /// Configures managed HTTP and delegated job authentication.
    pub fn auth_managed<L: IdentityLoader>(self) -> Self {
        let backend = |db| crate::ManagedAuth::<L>::new(db, L::default());
        self.with_auth(
            "managed",
            Box::new(AuthSpec::custom(backend).delegated_with(backend)),
        )
    }

    /// Configures application-owned authentication.
    pub fn auth<B: AuthBackend>(self, auth: AuthSpec<B>) -> Self {
        self.with_auth("custom", Box::new(auth))
    }

    fn with_auth(mut self, mode: &'static str, auth: Box<dyn AuthSetup>) -> Self {
        self.auth_mode = Some(mode);
        self.duplicate_auth |= self.auth.replace(auth).is_some();
        self
    }

    /// Installs the problem mapping for an application error type.
    pub fn error_type<E: IntoProblem>(mut self) -> Self {
        self.http.push(HttpDeclaration::Install(Box::new(|_| {
            Ok(Box::new(ConfigRuntimeBuilder::error_type::<E>))
        })));
        self
    }

    /// Installs HTTP policies using typed startup dependencies.
    pub fn extend<X: HttpExtension>(mut self) -> Self {
        let owner = type_name::<X>();
        self.extensions.push(owner);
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
        self.http.push(HttpDeclaration::Install(Box::new(|boot| {
            let mut policies = HttpPolicies::default();
            X::Inputs::resolve(boot.services.as_ref().expect("runtime service resolver"))
                .and_then(|inputs| X::install(inputs, &mut policies))
                .map_err(|error| {
                    Error::msg(format!("HTTP extension `{}`: {error}", type_name::<X>()))
                })?;
            Ok(Box::new(move |builder| {
                policies
                    .apply(builder.with_policy_owner(type_name::<X>()))
                    .with_policy_owner("RuntimeBuilder")
            }))
        })));
        self
    }

    /// Builds a route tree using typed startup dependencies.
    pub fn routes<R: RouteTree + 'static>(
        mut self,
        routes: impl FnOnce(&Boot<'_>) -> Result<R> + 'static,
    ) -> Self {
        self.http.push(HttpDeclaration::Routes(
            type_name::<R>(),
            Box::new(move |boot| {
                let routes = routes(boot)?;
                Ok(DeclaredRoutes {
                    root: routes.root_scope().clone(),
                    mount: Box::new(move |builder| builder.mount(routes)),
                })
            }),
        ));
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
            .map(|name| format!("database `{name}` in config.databases has no matching Rust declaration via .database::<D>(schema)"))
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
        selected: impl Fn(&str) -> bool,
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
            std::mem::take(&mut self.catalog_jobs),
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
        if flash {
            schedules.every_minutes(PurgeExpiredFlash::NAME, 15, |_| PurgeExpiredFlash);
        }
        if housekeeping {
            schedules.every_minutes(PurgeExpiredIdempotency::NAME, 15, |_| {
                PurgeExpiredIdempotency
            });
        }
        let (entries, mut schedule_errors) = schedules.into_parts();
        let mut schedule_ids = BTreeSet::new();
        for schedule in &entries {
            if !schedule_ids.insert(schedule.id()) {
                errors.push(format!("duplicate cron schedule id `{}`", schedule.id()));
            }
        }
        errors.append(&mut schedule_errors);

        let mut worker_steps = Vec::new();
        let mut names = BTreeSet::new();
        for queue in &self.queues {
            if queue.database != PrimaryDb::NAME {
                errors.push(format!(
                    "queue `{}` uses database `{}` but workers require the primary database `main`",
                    queue.name, queue.database
                ));
            }
            if !names.insert(queue.name) {
                errors.push(format!("duplicate queue name `{}`", queue.name));
            }
            if !selected(queue.name) {
                continue;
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
        let cron = entries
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

    fn metadata(&self) -> crate::describe::Metadata {
        let mut extensions = self.extensions.clone();
        extensions.sort_unstable();
        crate::describe::Metadata {
            services: self.services.descriptions(),
            auth: crate::AuthDescription {
                mode: self.auth_mode.unwrap_or("none"),
                delegated: self.auth.as_ref().is_some_and(|auth| auth.has_delegated()),
            },
            extensions,
        }
    }

    fn document_jobs(
        &mut self,
        document: &ConfigDocument<'_>,
        selected: impl Fn(&str) -> bool,
    ) -> Result<PreparedJobs> {
        let flash = self.cron.iter().any(|cron| cron.housekeeping) && document.flash_enabled()?;
        Ok(self.prepare_jobs(&mut document.jobs_config(&selected)?, flash, selected)?)
    }

    pub(crate) fn describe_plan(
        mut self,
        document: &ConfigDocument<'_>,
    ) -> Result<crate::AppDescription> {
        self.validate_inputs(&ServiceOverrides::new())?;
        self.validate_database_declarations()?;
        let plan = self.document_jobs(document, |_| true)?;
        let metadata = self.metadata();
        let boot = Boot {
            profile: document.profile(),
            clock: Arc::new(SystemClock),
            services: None,
        };
        let mut router = Router::builder();
        let mut runtime_route_trees = Vec::new();
        for declaration in self.http {
            if let HttpDeclaration::Routes(name, make) = declaration {
                match make(&boot) {
                    Ok(routes) => router = router.mount(routes),
                    Err(error) if error.downcast_ref::<RuntimeServiceRequired>().is_some() => {
                        runtime_route_trees.push(name)
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        let (mut schedules, jobs) = plan.cron.build_with_registry(plan.jobs)?;
        if !document.setting("cron.enabled", true)? {
            schedules.clear();
        }
        let mut description = crate::AppDescription::assemble(
            document.profile(),
            metadata,
            &router.build(),
            self.databases.iter().map(|db| db.name.to_owned()).collect(),
            plan.workers
                .into_iter()
                .map(|(_, config)| crate::QueueDescription {
                    name: config.queue,
                    concurrency: config.concurrency,
                })
                .collect(),
            &jobs,
            &schedules,
        );
        runtime_route_trees.sort_unstable();
        description.runtime_route_trees = runtime_route_trees;
        Ok(description)
    }

    pub(crate) async fn background(
        mut self,
        document: &ConfigDocument<'_>,
        queues: Option<&[String]>,
    ) -> Result<()> {
        use std::{collections::HashMap, time::Duration};
        let selected = |name: &str| {
            queues
                .is_some_and(|filter| filter.is_empty() || filter.iter().any(|queue| queue == name))
        };
        let plan = self.document_jobs(document, selected)?;
        let mut needs = crate::JobNeeds::default();
        needs.database::<PrimaryDb>();
        if let Some(filter) = queues {
            for name in filter {
                if !self.queues.iter().any(|q| q.name == name) {
                    return Err(Error::msg(format!("undeclared queue `{name}`")));
                }
            }
            if self.queues.is_empty() {
                return Err(Error::msg("no worker queues configured"));
            }
            for queue in self.queues.iter().filter(|q| selected(q.name)) {
                for job in &queue.jobs {
                    (job.needs)(&mut needs);
                }
            }
        }
        if needs.delegated_auth && !self.auth.as_ref().is_some_and(|auth| auth.has_delegated()) {
            return Err(Error::msg("selected jobs require delegated authentication"));
        }
        self.validate_database_declarations()?;
        let overrides = ServiceOverrides::new();
        let mut required: HashMap<_, _> = needs.databases.into_iter().collect();
        required.extend(
            self.services
                .requested_databases(&needs.services, &overrides)?,
        );
        for (marker, name) in &required {
            if !self.databases.iter().any(|d| d.marker == *marker) {
                return Err(Error::msg(format!("undeclared database `{name}`")));
            }
        }
        let mut opened = ScopedDatabases::default();
        for (declaration, database) in self
            .open_selected(document, Some(document.profile()), |d| {
                required.contains_key(&d.marker)
            })
            .await?
        {
            opened.register(declaration, database.db);
        }
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let resolver = ServiceResolver::from_source(
            &self.services,
            ServiceConfig::Document(document),
            opened,
            clock.clone(),
            &overrides,
        );
        for (id, name) in needs.services {
            resolver.value(id, name)?;
        }
        let (databases, services) = resolver.into_scope();
        let databases = databases.primary_map()?;
        let db = databases.primary();
        let mut jobs = plan
            .jobs
            .with_databases(databases.clone())
            .with_shared_services(Arc::new(services));
        if needs.delegated_auth {
            jobs = self
                .auth
                .expect("validated delegated authentication")
                .jobs(jobs, db.clone());
        }
        let (schedules, registry) = plan.cron.build_with_registry(jobs)?;
        let drain = document.setting(
            "server.drain_timeout_secs",
            crate::ServerConfig::default().drain_timeout_secs,
        )?;
        let mut supervisor = crate::Supervisor::background_only(crate::SupervisorHandle::new())
            .drain(Duration::from_secs(drain));
        if queues.is_some() {
            for (_, worker) in plan.workers {
                supervisor = supervisor.workers(crate::WorkerPool::from_shared_clock(
                    db.clone(),
                    clock.clone(),
                    registry.clone(),
                    worker,
                )?);
            }
        } else {
            let config = document.setting("cron", crate::CronSectionConfig::default())?;
            if !config.enabled || schedules.is_empty() {
                return Err(Error::msg("no cron schedules configured"));
            }
            let lease = i64::try_from(config.lease_duration_secs)
                .map_err(|_| Error::msg("cron lease duration out of range"))?;
            supervisor = supervisor.cron(crate::CronScheduler::from_shared_clock(
                db,
                clock,
                registry,
                schedules,
                crate::CronConfig {
                    lease_duration: SignedDuration::from_secs(lease),
                    poll_interval: Duration::from_millis(config.poll_interval_ms),
                    ..Default::default()
                },
            )?);
        }
        supervisor.run_until(crate::shutdown_signal()).await;
        Ok(())
    }

    pub(crate) fn prepare_scope_jobs(
        &mut self,
        document: &ConfigDocument<'_>,
    ) -> Result<JobRegistryBuilder> {
        Ok(self.document_jobs(document, |_| true)?.jobs)
    }

    async fn build(
        mut self,
        mut config: Config,
        overrides: ServiceOverrides,
        clock: Arc<dyn Clock>,
    ) -> std::result::Result<Runtime, StartupErrors> {
        let plan = self.prepare_build(&mut config, &overrides)?;
        self.build_prepared(config, overrides, clock, plan).await
    }

    pub(crate) fn prepare_build(
        &mut self,
        config: &mut Config,
        overrides: &ServiceOverrides,
    ) -> std::result::Result<PreparedJobs, StartupErrors> {
        self.validate_inputs(overrides)?;
        self.prepare_jobs(&mut config.jobs, config.flash.enabled, |_| true)
    }

    pub(crate) async fn build_prepared(
        self,
        config: Config,
        overrides: ServiceOverrides,
        clock: Arc<dyn Clock>,
        plan: PreparedJobs,
    ) -> std::result::Result<Runtime, StartupErrors> {
        let metadata = self.metadata();
        let Self {
            read_only,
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
        let mut runtime = builder
            .build_with_setup(read_only, move |mut builder, databases| {
                if let Some(auth) = auth {
                    builder = auth.full(builder, databases.primary());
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
                    services: Some(resolver),
                };
                let mut errors = Vec::new();
                for declaration in http {
                    match declaration {
                        HttpDeclaration::Routes(_, make) => match make(&boot) {
                            Ok(routes) => builder = builder.routes(routes),
                            Err(error) => errors.push(error.to_string()),
                        },
                        HttpDeclaration::Install(step) => match step(&boot) {
                            Ok(apply) => builder = apply(builder),
                            Err(error) => errors.push(error.to_string()),
                        },
                    }
                }
                if !errors.is_empty() {
                    return Err(errors.into());
                }
                Ok(boot
                    .services
                    .expect("runtime service resolver")
                    .install(builder))
            })
            .await?;
        runtime.metadata = metadata;
        Ok(runtime)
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
    services: Option<ServiceResolver<'a>>,
}

impl Boot<'_> {
    pub fn profile(&self) -> Profile {
        self.profile
    }

    pub fn clock(&self) -> Arc<dyn Clock> {
        Arc::clone(&self.clock)
    }

    pub fn service<S: Clone + Send + Sync + 'static>(&self) -> Result<S> {
        self.services
            .as_ref()
            .ok_or(RuntimeServiceRequired)?
            .service()
    }
}

fn register_jobs(
    mut registry: JobRegistryBuilder,
    queues: &[QueueDeclaration],
    housekeeping: bool,
    flash: bool,
) -> JobRegistryBuilder {
    let jobs = queues.iter().flat_map(|queue| &queue.jobs);
    let on_default = |id| {
        queues
            .iter()
            .filter(|queue| queue.marker == TypeId::of::<DefaultQueue>())
            .flat_map(|queue| &queue.jobs)
            .any(|job| job.marker == id)
    };
    if flash && !on_default(TypeId::of::<PurgeExpiredFlash>()) {
        registry = registry.register::<PurgeExpiredFlash>();
    }
    if housekeeping && !on_default(TypeId::of::<PurgeExpiredIdempotency>()) {
        registry = registry.register::<PurgeExpiredIdempotency>();
    }
    jobs.filter_map(|job| job.register)
        .fold(registry, |registry, register| register(registry))
}

struct WorkVisitor<'a>(&'a mut App);

impl CatalogVisitor for WorkVisitor<'_> {
    fn queue<Q: Queue<Db = PrimaryDb>>(&mut self) {
        self.0.queues.push(QueueSpec::<Q>::new().erase());
    }

    fn job<Q: Queue<Db = PrimaryDb>, J: Job>(&mut self) {
        let queue = self
            .0
            .queues
            .last_mut()
            .expect("queue visited before its members");
        queue.jobs.push(JobDeclaration {
            marker: TypeId::of::<J>(),
            needs: J::needs,
            register: None,
        });
        self.0.cron.push(Cron::custom(Schedules::for_job::<J>));
    }
}

type InstallQueue = fn(ConfigRuntimeBuilder, crate::WorkerConfig) -> ConfigRuntimeBuilder;

pub(crate) struct PreparedJobs {
    jobs: JobRegistryBuilder,
    cron: crate::CronScheduleBuilder,
    workers: Vec<(InstallQueue, crate::WorkerConfig)>,
}

struct QueueDeclaration {
    name: &'static str,
    marker: TypeId,
    install: InstallQueue,
    database: &'static str,
    jobs: Vec<JobDeclaration>,
    backoff: Option<BackoffPolicy>,
}

struct JobDeclaration {
    marker: TypeId,
    needs: fn(&mut crate::JobNeeds),
    register: Option<fn(JobRegistryBuilder) -> JobRegistryBuilder>,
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
            needs: J::needs,
            register: Some(JobRegistryBuilder::register::<J>),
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
            database: Q::Db::NAME,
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

type FromDatabase = Box<dyn FnOnce(JobRegistryBuilder, Db) -> JobRegistryBuilder>;
enum Delegation<B> {
    None,
    Shared(fn(JobRegistryBuilder, &B) -> JobRegistryBuilder),
    Separate(FromDatabase),
}

/// Application-owned authentication factories for HTTP and optional delegated jobs.
#[must_use]
pub struct AuthSpec<B: AuthBackend> {
    make: Box<dyn FnOnce(Db) -> B>,
    delegation: Delegation<B>,
}

impl<B: AuthBackend> AuthSpec<B> {
    pub fn custom(make: impl FnOnce(Db) -> B + 'static) -> Self {
        Self {
            make: Box::new(make),
            delegation: Delegation::None,
        }
    }

    pub fn delegated(mut self) -> Self
    where
        B: Clone + DelegatedAuthBackend<B>,
    {
        self.delegation =
            Delegation::Shared(|jobs, backend| jobs.with_delegated_auth::<B, B>(backend.clone()));
        self
    }

    pub fn delegated_with<D: DelegatedAuthBackend<B>>(
        mut self,
        make: impl FnOnce(Db) -> D + 'static,
    ) -> Self {
        self.delegation = Delegation::Separate(Box::new(move |jobs, db| {
            jobs.with_delegated_auth::<B, D>(make(db))
        }));
        self
    }
}

impl<B: AuthBackend> AuthSetup for AuthSpec<B> {
    fn full(self: Box<Self>, builder: ConfigRuntimeBuilder, db: Db) -> ConfigRuntimeBuilder {
        let Self { make, delegation } = *self;
        let backend = make(db.clone());
        builder
            .jobs(|jobs| match delegation {
                Delegation::None => jobs,
                Delegation::Shared(install) => install(jobs, &backend),
                Delegation::Separate(install) => install(jobs, db),
            })
            .auth_from_config(move |_| backend)
    }
    fn jobs(self: Box<Self>, jobs: JobRegistryBuilder, db: Db) -> JobRegistryBuilder {
        match self.delegation {
            Delegation::None => jobs,
            Delegation::Shared(install) => install(jobs, &(self.make)(db)),
            Delegation::Separate(install) => install(jobs, db),
        }
    }
    fn has_delegated(&self) -> bool {
        !matches!(self.delegation, Delegation::None)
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
