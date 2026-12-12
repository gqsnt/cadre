//! Declarative application assembly on top of the Cadre runtime.

use std::{
    any::{TypeId, type_name},
    collections::BTreeSet,
    marker::PhantomData,
    path::Path,
    sync::Arc,
};

use crate::RouterBuilderExt;
use cadre_jobs::{JobInputs, JobSchedules};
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
    jobs::{Catalog, CatalogVisitor, Housekeeping},
    service::{ScopedDatabases, ServiceConfig},
};

use crate::env::{AuthKey, Cons, DbKey, InputNeeds, List, Nil, Satisfies, SvcKey};
use cadre_jobs::{Limit, Priority, RoutineRegistry, WorkPlan};

/// The third parameter is inferred from the final dependency proof and the
/// result of each shared group. This keeps the turbofish free for user types.
#[must_use]
pub struct AppBuilder<Provided = Nil, Required = Nil, Proof = Nil> {
    app: App,
    state: PhantomData<(Provided, Required, Proof)>,
}

impl<I> AppBuilder<Nil, Nil, I> {
    #[doc(hidden)]
    pub fn with_debug_fallback_dir(dir: Option<&'static str>) -> Self {
        Self::wrap(App::with_debug_fallback_dir(dir))
    }
}
type WithService<P, R, I, S> =
    AppBuilder<Cons<SvcKey<S>, P>, WithInputs<R, <S as Service>::Inputs>, I>;
type WithInputs<R, T> = <R as List>::Join<<T as InputNeeds>::Needs>;
impl<P, R: List, I> AppBuilder<P, R, I> {
    fn wrap(app: App) -> Self {
        Self {
            app,
            state: PhantomData,
        }
    }

    pub fn database<D: Database>(
        self,
        schema: crate::Schema,
    ) -> AppBuilder<Cons<DbKey<D>, P>, R, I> {
        AppBuilder::wrap(self.app.database::<D>(schema))
    }
    pub fn service<S: Service>(self) -> WithService<P, R, I, S>
    where
        S::Inputs: InputNeeds,
    {
        AppBuilder::wrap(self.app.service::<S>())
    }
    pub fn provide<S: Clone + Send + Sync + 'static>(
        mut self,
        fake: S,
    ) -> AppBuilder<Cons<SvcKey<S>, P>, R, I> {
        self.app.services.provide(fake);
        AppBuilder::wrap(self.app)
    }
    pub fn auth_managed<L: IdentityLoader>(
        self,
    ) -> AppBuilder<Cons<AuthKey<crate::ManagedAuth<L>>, P>, R, I> {
        AppBuilder::wrap(self.app.auth_managed::<L>())
    }
    pub fn extend<E: HttpExtension>(self) -> AppBuilder<P, WithInputs<R, E::Inputs>, I>
    where
        E::Inputs: InputNeeds,
    {
        AppBuilder::wrap(self.app.extend::<E>())
    }
    pub fn error_type<E: IntoProblem>(self) -> Self {
        Self::wrap(self.app.error_type::<E>())
    }
    /// Legacy catalogs supply their own housekeeping jobs and schedules.
    pub fn work<C: Catalog>(mut self, housekeeping: Housekeeping) -> Self {
        self.app
            .routine_housekeeping
            .get_or_insert(Housekeeping::Disabled);
        Self::wrap(self.app.work::<C>(housekeeping))
    }
    pub fn housekeeping(mut self, setting: Housekeeping) -> Self {
        self.app.housekeeping = false;
        self.app.routine_housekeeping = Some(setting);
        self
    }
    pub fn job<J: Job>(mut self) -> AppBuilder<P, WithInputs<R, J::Inputs>, I>
    where
        J::Inputs: InputNeeds,
    {
        self.app.record_job::<J>();
        self.app.work_plan = self.app.work_plan.job::<J>();
        AppBuilder::wrap(self.app)
    }
    pub fn job_max<J: Job>(mut self, max: usize) -> AppBuilder<P, WithInputs<R, J::Inputs>, I>
    where
        J::Inputs: InputNeeds,
    {
        self.app.record_job::<J>();
        self.app.work_plan = self.app.work_plan.job_max::<J>(max);
        AppBuilder::wrap(self.app)
    }
    pub fn routine<T: cadre_jobs::Routine>(mut self) -> AppBuilder<P, WithInputs<R, T::Inputs>, I>
    where
        T::Inputs: InputNeeds,
    {
        self.app.routines = self.app.routines.register::<T>();
        AppBuilder::wrap(self.app)
    }
}
impl<P, R: List, I> AppBuilder<P, R, I>
where
    P: Satisfies<R, I>,
{
    pub fn routes<T: RouteTree + Default + 'static>(self) -> App {
        self.routes_with(|_| Ok(T::default()))
    }
    pub fn routes_with<T: RouteTree + 'static>(
        mut self,
        make: impl FnOnce(&Boot<'_>) -> Result<T> + 'static,
    ) -> App {
        if self.app.routine_housekeeping != Some(Housekeeping::Disabled) {
            self.app.routines = self
                .app
                .routines
                .register_default::<PurgeExpiredFlash>()
                .register_default::<PurgeExpiredIdempotency>();
        }
        self.app.routes_with(make)
    }
    pub fn debug_fallback_dir(&self) -> Option<&Path> {
        self.app.debug_fallback_dir()
    }
}

type GroupStep = Box<dyn FnOnce(&mut App, &mut cadre_jobs::ShareGroup<'_>)>;
/// Return the completed group from the closure so its inputs are checked.
#[must_use]
pub struct JobGroup<R> {
    steps: Vec<GroupStep>,
    state: PhantomData<R>,
}
impl<R: List> JobGroup<R> {
    pub fn job<J: Job>(self, priority: Priority) -> JobGroup<WithInputs<R, J::Inputs>>
    where
        J::Inputs: InputNeeds,
    {
        self.add::<J>(priority, None)
    }
    pub fn job_max<J: Job>(
        self,
        priority: Priority,
        max: usize,
    ) -> JobGroup<WithInputs<R, J::Inputs>>
    where
        J::Inputs: InputNeeds,
    {
        self.add::<J>(priority, Some(max))
    }
    fn add<J: Job>(
        mut self,
        priority: Priority,
        max: Option<usize>,
    ) -> JobGroup<WithInputs<R, J::Inputs>>
    where
        J::Inputs: InputNeeds,
    {
        self.steps.push(Box::new(move |app, group| {
            app.record_job::<J>();
            match max {
                Some(max) => group.job_max::<J>(priority, max),
                None => group.job::<J>(priority),
            };
        }));
        JobGroup {
            steps: self.steps,
            state: PhantomData,
        }
    }
}
impl<P, R: List, N: List, I> AppBuilder<P, R, (N, I)> {
    pub fn share<L: Limit>(
        mut self,
        max: usize,
        configure: impl FnOnce(JobGroup<Nil>) -> JobGroup<N>,
    ) -> AppBuilder<P, R::Join<N>, I> {
        let group = configure(JobGroup {
            steps: vec![],
            state: PhantomData,
        });
        let plan = std::mem::take(&mut self.app.work_plan);
        self.app.work_plan = plan.share::<L>(max, |g| {
            for step in group.steps {
                step(&mut self.app, g);
            }
        });
        AppBuilder::wrap(self.app)
    }
}

trait AuthSetup {
    fn full(self: Box<Self>, builder: ConfigRuntimeBuilder, db: Db) -> ConfigRuntimeBuilder;
    fn jobs(self: Box<Self>, jobs: JobRegistryBuilder, db: Db) -> JobRegistryBuilder;
    fn delegated_backend(&self) -> Option<TypeId>;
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
    work_plan: WorkPlan,
    routines: RoutineRegistry,
    routine_housekeeping: Option<Housekeeping>,
    queues: Vec<QueueDeclaration>,
    housekeeping: bool,
    schedules: Vec<crate::CronSchedule>,
    schedule_errors: Vec<String>,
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

    fn record_job<J: Job>(&mut self) {
        if !self
            .queues
            .iter()
            .any(|q| q.marker == TypeId::of::<DefaultQueue>())
        {
            let mut queue = QueueDeclaration::new::<DefaultQueue>();
            queue.implicit = true;
            self.queues.push(queue);
        }
        WorkVisitor(self).job::<DefaultQueue, J>();
    }

    /// Registers the queues, handlers, producers and schedules of a work catalog.
    pub fn work<C: Catalog>(mut self, housekeeping: Housekeeping) -> Self {
        let registry = std::mem::take(self.work_plan.registry_mut());
        let jobs = registry.register_catalog::<C>(&mut WorkVisitor(&mut self));
        *self.work_plan.registry_mut() = jobs;
        if housekeeping == Housekeeping::Enabled {
            self.housekeeping = true;
        }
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
    pub fn routes_with<R: RouteTree + 'static>(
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
        let housekeeping = self.housekeeping;
        if housekeeping {
            if !self
                .queues
                .iter()
                .any(|queue| queue.name == DefaultQueue::NAME)
            {
                self.queues.push(QueueDeclaration::new::<DefaultQueue>());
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
            std::mem::take(self.work_plan.registry_mut()),
            &self.queues,
            housekeeping,
            flash,
        );
        let mut entries = std::mem::take(&mut self.schedules);
        let mut schedule_errors = std::mem::take(&mut self.schedule_errors);
        let interval =
            crate::ScheduleExpr::every(SignedDuration::from_secs(900)).expect("positive interval");
        if flash {
            entries.push(crate::CronSchedule::new(
                PurgeExpiredFlash::NAME,
                interval.clone(),
                |_| PurgeExpiredFlash,
            ));
        }
        if housekeeping {
            entries.push(crate::CronSchedule::new(
                PurgeExpiredIdempotency::NAME,
                interval,
                |_| PurgeExpiredIdempotency,
            ));
        }
        let mut schedule_ids = BTreeSet::new();
        for schedule in &entries {
            if !schedule_ids.insert(schedule.id()) {
                errors.push(format!("duplicate cron schedule id `{}`", schedule.id()));
            }
        }
        errors.append(&mut schedule_errors);

        let mut needs = crate::JobNeeds::default();
        let mut worker_steps = Vec::new();
        let mut names = BTreeSet::new();
        for queue in &self.queues {
            if !names.insert(queue.name) {
                errors.push(format!("duplicate queue name `{}`", queue.name));
            }
            if !selected(queue.name) {
                continue;
            }
            for job in &queue.jobs {
                (job.needs)(&mut needs);
            }
            let settings = settings.queues.entry(queue.name.to_owned()).or_default();
            match settings.to_worker_config(queue.name) {
                Ok(worker) => {
                    if let Err(error) = worker.validate() {
                        errors.push(format!("queue `{}`: {error}", queue.name));
                    }
                    worker_steps.push((queue.install, worker));
                }
                Err(error) => errors.push(error.to_string()),
            }
        }
        for (id, name) in &needs.delegated_auth {
            if self.auth.as_ref().and_then(|auth| auth.delegated_backend()) != Some(*id) {
                errors.push(format!(
                    "selected jobs require delegated authentication for backend `{name}`"
                ));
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
            needs,
        })
    }

    fn metadata(&self) -> crate::describe::Metadata {
        let mut extensions = self.extensions.clone();
        extensions.sort_unstable();
        crate::describe::Metadata {
            services: self.services.descriptions(),
            auth: crate::AuthDescription {
                mode: self.auth_mode.unwrap_or("none"),
                delegated: self
                    .auth
                    .as_ref()
                    .is_some_and(|auth| auth.delegated_backend().is_some()),
            },
            extensions,
        }
    }

    fn document_jobs(
        &mut self,
        document: &ConfigDocument<'_>,
        selected: impl Fn(&str) -> bool,
    ) -> Result<PreparedJobs> {
        let flash = self.housekeeping && document.flash_enabled()?;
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
        let mut needs = plan.needs;
        if queues.is_none() {
            self.routines.describe_inputs(&mut needs);
        }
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
        if !needs.delegated_auth.is_empty() {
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
                if worker.queue == DefaultQueue::NAME && !self.work_plan.is_empty() {
                    supervisor = supervisor.admission(cadre_jobs::AdmissionArbiter::bind(
                        db.clone(),
                        clock.clone(),
                        std::mem::take(&mut self.work_plan),
                        registry.clone(),
                        cadre_jobs::AdmissionConfig {
                            worker,
                            ..Default::default()
                        },
                    )?);
                    continue;
                }
                supervisor = supervisor.workers(crate::WorkerPool::from_shared_clock(
                    db.clone(),
                    clock.clone(),
                    registry.clone(),
                    worker,
                )?);
            }
        } else {
            let config = document.setting("cron", crate::CronSectionConfig::default())?;
            if !config.enabled || (schedules.is_empty() && self.routines.is_empty()) {
                return Err(Error::msg("no cron schedules configured"));
            }
            let lease = i64::try_from(config.lease_duration_secs)
                .map_err(|_| Error::msg("cron lease duration out of range"))?;
            let config = crate::CronConfig {
                lease_duration: SignedDuration::from_secs(lease),
                poll_interval: Duration::from_millis(config.poll_interval_ms),
                ..Default::default()
            };
            if !self.routines.is_empty() {
                supervisor = supervisor.routines(cadre_jobs::RoutineRunner::from_shared_clock(
                    db.clone(),
                    clock.clone(),
                    registry.clone(),
                    self.routines,
                    config.clone(),
                )?);
            }
            if !schedules.is_empty() {
                supervisor = supervisor.cron(crate::CronScheduler::from_shared_clock(
                    db, clock, registry, schedules, config,
                )?);
            }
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
        builder.work_plan = self.work_plan;
        builder.routines = self.routines;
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
        if self.housekeeping {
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
        $crate::AppBuilder::with_debug_fallback_dir(dir)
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
    let on_default = |id| {
        queues
            .iter()
            .filter(|queue| queue.marker == TypeId::of::<DefaultQueue>())
            .flat_map(|queue| &queue.jobs)
            .any(|job| job.marker == id)
    };
    if flash && !on_default(TypeId::of::<PurgeExpiredFlash>()) {
        registry = registry.register_on::<DefaultQueue, PurgeExpiredFlash>();
    }
    if housekeeping && !on_default(TypeId::of::<PurgeExpiredIdempotency>()) {
        registry = registry.register_on::<DefaultQueue, PurgeExpiredIdempotency>();
    }
    registry
}

struct WorkVisitor<'a>(&'a mut App);

impl CatalogVisitor for WorkVisitor<'_> {
    fn queue<Q: Queue<Db = PrimaryDb>>(&mut self) {
        // An earlier standalone job may have already created this queue.
        if let Some(queue) = self
            .0
            .queues
            .iter_mut()
            .find(|q| q.implicit && q.marker == TypeId::of::<Q>())
        {
            queue.implicit = false;
        } else {
            self.0.queues.push(QueueDeclaration::new::<Q>());
        }
    }

    fn job<Q: Queue<Db = PrimaryDb>, J: Job>(&mut self) {
        let queue = self
            .0
            .queues
            .iter_mut()
            .rfind(|q| q.marker == TypeId::of::<Q>())
            .expect("queue visited before its members");
        queue.jobs.push(JobDeclaration {
            marker: TypeId::of::<J>(),
            needs: J::Inputs::describe,
        });
        let (entries, errors) = JobSchedules::<J>::collect();
        self.0.schedules.extend(entries);
        self.0.schedule_errors.extend(errors);
    }
}

type InstallQueue = fn(ConfigRuntimeBuilder, crate::WorkerConfig) -> ConfigRuntimeBuilder;

pub(crate) struct PreparedJobs {
    jobs: JobRegistryBuilder,
    cron: crate::CronScheduleBuilder,
    workers: Vec<(InstallQueue, crate::WorkerConfig)>,
    needs: crate::JobNeeds,
}

struct QueueDeclaration {
    implicit: bool,
    name: &'static str,
    marker: TypeId,
    install: InstallQueue,
    jobs: Vec<JobDeclaration>,
}

struct JobDeclaration {
    marker: TypeId,
    needs: fn(&mut crate::JobNeeds),
}

impl QueueDeclaration {
    fn new<Q: Queue<Db = PrimaryDb>>() -> Self {
        Self {
            implicit: false,
            name: Q::NAME,
            marker: TypeId::of::<Q>(),
            install: ConfigRuntimeBuilder::queue_with::<Q>,
            jobs: Vec::new(),
        }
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
    fn delegated_backend(&self) -> Option<TypeId> {
        (!matches!(self.delegation, Delegation::None)).then(TypeId::of::<B>)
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
