//! Unified HTTP, worker, and cron application assembly.

use std::{
    any::{Any, TypeId, type_name},
    collections::{BTreeMap, BTreeSet, HashMap, btree_map, hash_map},
    fmt,
    future::Future,
    io,
    sync::Arc,
    time::Duration,
};

use cadre_auth::{AuthBackend, PasswordHasher, PasswordHasherConfig, SignedUrlConfig};
use cadre_core::{Clock, Profile, PublicOrigin, SharedClock, SystemClock};
pub use cadre_data::StartupErrors;
use cadre_data::{
    CadreApp, Database, DatabaseHandle, DatabaseMap, IdentityLoader, ManagedAuth, PrimaryDb,
    with_framework_models,
};
use cadre_forms::{ErrorMapper, ErrorObserver, FlashErrorObserver, HtmlErrorRenderer, IntoProblem};
use cadre_http::{HstsPolicy, RateLimiter};
use cadre_jobs::{
    AdmissionArbiter, AdmissionConfig, CronConfig, CronSchedule, CronScheduleBuilder,
    CronScheduler, DEFAULT_DRAIN_TIMEOUT, DefaultQueue, DelegatedAuthBackend, JobRegistry,
    JobRegistryBuilder, Queue, RoutineRegistry, RoutineRunner, ShutdownReport, Supervisor,
    SupervisorHandle, WorkerConfig, WorkerPool,
};
use cadre_route::{Get, Mountable, Params, RouteTree, RouteUrl, Scope};
use jiff::SignedDuration;
use toasty::Db;
use topcoat::router::{Listener, Router, RouterBuilder, TrustedProxies};

use crate::{
    Error, Schema,
    config::{Config, DEFAULT_BIND_ADDR, DatabaseConfig},
    database::{
        MigrationReport, MigrationSet, migrate_database_locked, migrate_primary_database_locked,
        prepare_database_handle, prepare_database_schema, prepare_primary_database_schema,
    },
    describe::QueueDescription,
};

fn positive_seconds(seconds: u64) -> Option<SignedDuration> {
    let seconds = i64::try_from(seconds).ok().filter(|&seconds| seconds > 0)?;
    Some(SignedDuration::from_secs(seconds))
}

type HttpApp = CadreApp<SharedClock>;
type HttpStep = Box<dyn FnOnce(HttpApp) -> HttpApp>;
type DbJobStep = Box<dyn FnOnce(JobRegistryBuilder, Db) -> JobRegistryBuilder>;

enum HttpAssembly {
    Ready(Box<HttpApp>),
    Deferred(Vec<HttpStep>),
}

pub(crate) struct DatabaseDeclaration {
    pub(crate) name: &'static str,
    pub(crate) marker: TypeId,
    pub(crate) schema: Schema,
    pub(crate) is_primary: bool,
    register_jobs: fn(JobRegistryBuilder, Db) -> JobRegistryBuilder,
    register: fn(HttpApp, Db) -> HttpApp,
    pub(crate) register_map: fn(DatabaseMap, Db) -> DatabaseMap,
}

impl DatabaseDeclaration {
    pub(crate) fn new<D: Database>(schema: Schema) -> Self {
        Self {
            name: D::NAME,
            marker: TypeId::of::<D>(),
            schema,
            is_primary: TypeId::of::<D>() == TypeId::of::<PrimaryDb>(),
            register_jobs: JobRegistryBuilder::with_database::<D>,
            register: HttpApp::with_database::<D>,
            register_map: DatabaseMap::with_database::<D>,
        }
    }

    pub(crate) async fn prepare(
        &self,
        mut config: DatabaseConfig,
        read_only: bool,
    ) -> crate::Result<(OpenDatabase, cadre_data::DatabaseActivation)> {
        let mut models = self.schema.models();
        if self.is_primary {
            models = with_framework_models(models)?;
        }
        let (db, activation) =
            prepare_database_handle(self.schema.driver(), &config, models, read_only).await?;
        if read_only {
            config.auto_schema = false;
        }
        let migrations = self.schema.migrations();
        Ok((
            OpenDatabase {
                is_primary: self.is_primary,
                driver: self.schema.driver(),
                db,
                config,
                migrations,
            },
            activation,
        ))
    }
}

pub(crate) struct OpenDatabase {
    driver: crate::Driver,
    is_primary: bool,
    pub(crate) db: Db,
    config: DatabaseConfig,
    migrations: MigrationSet,
}

impl OpenDatabase {
    pub(crate) async fn activate(
        &self,
        activation: cadre_data::DatabaseActivation,
        schema_profile: Option<Profile>,
    ) -> crate::Result<()> {
        activation.activate().await?;
        let Some(profile) = schema_profile else {
            return Ok(());
        };

        if self.is_primary {
            prepare_primary_database_schema(
                self.driver,
                &self.db,
                &self.config,
                profile,
                &self.migrations,
            )
            .await
        } else {
            prepare_database_schema(
                self.driver,
                &self.db,
                &self.config,
                profile,
                &self.migrations,
            )
            .await
        }
    }

    pub(crate) async fn migrate(&self) -> crate::Result<MigrationReport> {
        if self.is_primary {
            migrate_primary_database_locked(self.driver, &self.config, &self.db, &self.migrations)
                .await
        } else {
            migrate_database_locked(self.driver, &self.config, &self.db, &self.migrations).await
        }
    }
}

/// Configures the HTTP router and the background runtime before startup.
#[must_use]
pub struct RuntimeBuilder<const OPEN_DATABASES: bool = false> {
    metadata: crate::describe::Metadata,
    http: HttpAssembly,
    databases: Vec<DatabaseDeclaration>,
    config: Option<Config>,
    configured_signed_urls: Option<SignedUrlConfig>,
    pub(crate) work_plans: Option<Vec<crate::blueprint::AdmissionPlan>>,
    pub(crate) routines: BTreeMap<u64, RoutineRegistry>,
    jobs: JobRegistryBuilder,
    db_job_steps: Vec<DbJobStep>,
    services: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
    queues: BTreeMap<&'static str, (&'static str, WorkerConfig)>,
    errors: Vec<String>,
    policy_owner: &'static str,
    singleton_owners: BTreeMap<&'static str, &'static str>,
    cron: CronScheduleBuilder,
    cron_config: CronConfig,
    drain_timeout: Duration,
    readiness_grace: Duration,
    hsts_policy: HstsPolicy,
}

/// Application builder that opens the declared databases from configuration at startup.
pub type ConfigRuntimeBuilder = RuntimeBuilder<true>;

impl<const OPEN_DATABASES: bool> RuntimeBuilder<OPEN_DATABASES> {
    fn new(http: HttpAssembly) -> Self {
        Self {
            metadata: Default::default(),
            http,
            databases: Vec::new(),
            config: None,
            configured_signed_urls: None,
            work_plans: None,
            routines: BTreeMap::new(),
            jobs: JobRegistry::builder(),
            db_job_steps: Vec::new(),
            services: HashMap::new(),
            queues: BTreeMap::new(),
            errors: Vec::new(),
            policy_owner: "RuntimeBuilder",
            singleton_owners: BTreeMap::new(),
            cron: CronScheduleBuilder::new(),
            cron_config: CronConfig::default(),
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
            readiness_grace: Duration::ZERO,
            hsts_policy: HstsPolicy::Disabled,
        }
    }

    fn configure_http(mut self, step: impl FnOnce(HttpApp) -> HttpApp + 'static) -> Self {
        self.http = match self.http {
            HttpAssembly::Ready(http) => HttpAssembly::Ready(Box::new(step(*http))),
            HttpAssembly::Deferred(mut steps) => {
                steps.push(Box::new(step));
                HttpAssembly::Deferred(steps)
            }
        };
        self
    }

    /// Shares a clock across HTTP, the job registry, workers, and cron.
    pub fn clock(self, clock: impl Clock) -> Self {
        self.shared_clock(Arc::new(clock))
    }

    /// Installs an existing shared clock across HTTP, workers, and cron.
    pub fn shared_clock(self, clock: Arc<dyn Clock>) -> Self {
        self.configure_http(move |http| http.with_clock(SharedClock(clock)))
    }

    /// Installs a typed service for HTTP handlers and job handlers.
    ///
    /// Services that share mutable state should hold that state in a shared handle.
    /// Duplicate types are reported at build time.
    pub fn service<T: Clone + Send + Sync + 'static>(mut self, service: T) -> Self {
        match self.services.entry(TypeId::of::<T>()) {
            hash_map::Entry::Vacant(entry) => {
                self.metadata.services.push(crate::ServiceDescription {
                    name: type_name::<T>(),
                    dependencies: vec![],
                });
                entry.insert(Arc::new(service.clone()));
                return self.configure_http(move |http| http.with(service));
            }
            hash_map::Entry::Occupied(_) => self.errors.push(format!(
                "duplicate application service registered via RuntimeBuilder::service: `{}`",
                type_name::<T>()
            )),
        }
        self
    }

    /// Declares a queue using its configured settings or the worker defaults.
    pub fn queue<Q: Queue>(mut self) -> Self {
        let configured = self
            .config
            .as_ref()
            .and_then(|config| config.jobs.queues.get(Q::NAME));
        let worker = match configured.map(|queue| queue.to_worker_config(Q::NAME)) {
            Some(Ok(worker)) => worker,
            Some(Err(error)) => {
                self.errors.push(error.to_string());
                WorkerConfig::default()
            }
            None => WorkerConfig::default(),
        };
        self.queue_with::<Q>(worker)
    }

    /// Declares a queue with custom worker settings. The queue type supplies its name.
    pub fn queue_with<Q: Queue>(mut self, mut config: WorkerConfig) -> Self {
        match self.queues.entry(Q::NAME) {
            btree_map::Entry::Vacant(entry) => {
                config.queue = Q::NAME.to_owned();
                entry.insert((Q::Db::NAME, config));
            }
            btree_map::Entry::Occupied(_) => self
                .errors
                .push(format!("duplicate queue name `{}`", Q::NAME)),
        }
        self
    }

    /// Adds job registrations to the shared registry.
    pub fn jobs(
        mut self,
        configure: impl FnOnce(JobRegistryBuilder) -> JobRegistryBuilder,
    ) -> Self {
        self.jobs = configure(self.jobs);
        self
    }

    /// Installs the backend used when jobs reauthorize delegated work.
    pub fn delegated_auth<B, D>(mut self, backend: D) -> Self
    where
        B: AuthBackend,
        D: DelegatedAuthBackend<B>,
    {
        self.metadata.auth.delegated = true;
        self.jobs = self.jobs.with_delegated_auth::<B, D>(backend);
        self
    }

    /// Adds explicit schedules. Scheduling flash or idempotency purge registers the
    /// corresponding job and requires the default queue to be declared.
    pub fn cron(
        mut self,
        configure: impl FnOnce(CronScheduleBuilder) -> CronScheduleBuilder,
    ) -> Self {
        self.cron = configure(self.cron);
        self
    }

    /// Sets scheduler configuration for the explicit schedules.
    pub fn cron_config(mut self, config: CronConfig) -> Self {
        self.cron_config = config;
        self
    }

    /// Sets the time allowed for admitted work to finish during shutdown.
    pub fn drain_timeout(mut self, timeout: Duration) -> Self {
        self.drain_timeout = timeout;
        self
    }

    /// Sets the delay between failing readiness and stopping HTTP admission.
    pub fn readiness_grace(mut self, grace: Duration) -> Self {
        self.readiness_grace = grace;
        self
    }

    /// Configures the public origin used by HTTP.
    pub fn public_origin(self, origin: PublicOrigin) -> Self {
        self.configure_http(move |http| http.with_public_origin(origin))
    }

    pub fn signed_urls(mut self, config: SignedUrlConfig) -> Self {
        self.configured_signed_urls = None;
        self.configure_http(move |http| http.with_signed_urls(config))
    }

    pub fn password_hasher(self, hasher: PasswordHasher) -> Self {
        self.configure_http(move |http| http.with_password_hasher(hasher))
    }

    pub(crate) fn with_policy_owner(mut self, owner: &'static str) -> Self {
        self.policy_owner = owner;
        self
    }

    fn claim_policy(mut self, name: &'static str) -> Self {
        match self.singleton_owners.entry(name) {
            btree_map::Entry::Vacant(entry) => {
                entry.insert(self.policy_owner);
            }
            btree_map::Entry::Occupied(first) => self.errors.push(format!(
                "duplicate HTTP policy `{name}` claimed by `{}` and `{}`",
                first.get(),
                self.policy_owner
            )),
        }
        self
    }

    pub fn rate_limiter(self, limiter: Arc<dyn RateLimiter>) -> Self {
        self.claim_policy("rate_limiter")
            .configure_http(move |http| http.with_rate_limiter(limiter))
    }

    pub fn hsts_policy(mut self, policy: HstsPolicy) -> Self {
        self.hsts_policy = policy;
        self.configure_http(move |http| http.with_hsts_policy(policy))
    }

    pub fn trusted_proxies(self, proxies: TrustedProxies) -> Self {
        self.claim_policy("trusted_proxies")
            .configure_http(move |http| http.with_trusted_proxies(proxies))
    }

    pub fn cursor_key(self, key: [u8; 32]) -> Self {
        self.configure_http(move |http| http.with_cursor_key(key))
    }

    pub fn flash_key(self, key: [u8; 32]) -> Self {
        self.configure_http(move |http| http.with_flash_key(key))
    }

    pub fn flash_ttl(self, ttl: SignedDuration) -> Self {
        self.configure_http(move |http| http.with_flash_ttl(ttl))
    }

    pub fn flash_max_payload_bytes(self, max_bytes: usize) -> Self {
        self.configure_http(move |http| http.with_flash_max_payload_bytes(max_bytes))
    }

    pub fn flash_error_observer(self, observer: impl FlashErrorObserver) -> Self {
        self.claim_policy("flash_error_observer")
            .configure_http(move |http| http.with_flash_error_observer(observer))
    }

    pub fn without_flash(self) -> Self {
        self.configure_http(move |http| http.without_flash())
    }

    pub fn error_mapper(self, mapper: impl ErrorMapper) -> Self {
        self.configure_http(move |http| http.with_error_mapper(mapper))
    }

    /// Registers a domain error type for conversion to a response problem.
    pub fn error_type<E: IntoProblem>(self) -> Self {
        self.configure_http(|http| http.with_error_type::<E>())
    }

    pub fn without_default_data_error_mapper(self) -> Self {
        self.configure_http(move |http| http.without_default_data_error_mapper())
    }

    pub fn html_error_renderer(self, renderer: impl HtmlErrorRenderer) -> Self {
        self.claim_policy("html_error_renderer")
            .configure_http(move |http| http.with_html_error_renderer(renderer))
    }

    pub fn error_observer(self, observer: impl ErrorObserver) -> Self {
        self.claim_policy("error_observer")
            .configure_http(move |http| http.with_error_observer(observer))
    }

    pub fn html_unauthorized_redirect(self, login_url: RouteUrl<Get>) -> Self {
        self.claim_policy("login_redirect")
            .configure_http(move |http| http.with_html_unauthorized_redirect(login_url))
    }

    #[track_caller]
    pub fn auth<B, F>(self, make_backend: F, cookie_base_name: &str) -> Self
    where
        B: AuthBackend,
        F: FnOnce(Db) -> B + 'static,
    {
        self.auth_ttl(make_backend, cookie_base_name, None)
    }

    /// Registers an application-owned authentication backend for HTTP.
    #[track_caller]
    pub fn auth_custom<B, F>(self, make_backend: F, cookie_base_name: &str) -> Self
    where
        B: AuthBackend,
        F: FnOnce(Db) -> B + 'static,
    {
        self.auth(make_backend, cookie_base_name)
    }

    /// Installs managed HTTP and delegated job authentication on the primary database.
    /// Without app configuration, uses the `cadre_session` cookie base and the default session TTL.
    pub fn auth_managed<L: IdentityLoader>(self) -> Self {
        let make_backend = |db| ManagedAuth::new(db, L::default());
        let mut builder = if self.config.is_some() {
            self.auth_from_config(make_backend)
        } else {
            self.auth(make_backend, "cadre_session")
        };
        builder.metadata.auth.mode = "managed";
        builder.metadata.auth.delegated = true;
        builder.db_job_steps.push(Box::new(move |jobs, db| {
            jobs.with_delegated_auth::<ManagedAuth<L>, _>(make_backend(db))
        }));
        builder
    }

    #[track_caller]
    pub fn auth_ttl<B, F>(
        mut self,
        make_backend: F,
        cookie_base_name: &str,
        session_ttl: Option<SignedDuration>,
    ) -> Self
    where
        B: AuthBackend,
        F: FnOnce(Db) -> B + 'static,
    {
        self.metadata.auth.mode = "custom";
        let signed_urls = self.configured_signed_urls.take();
        let cookie_base_name = cookie_base_name.to_owned();
        self.configure_http(move |mut http| {
            if let Some(config) = signed_urls {
                http = http.with_signed_urls(config);
            }
            http.with_auth_ttl(make_backend, &cookie_base_name, session_ttl)
        })
    }

    /// Registers auth using the cookie base name and session TTL from the loaded configuration.
    pub fn auth_from_config<B, F>(mut self, make_backend: F) -> Self
    where
        B: AuthBackend,
        F: FnOnce(Db) -> B + 'static,
    {
        let Some(config) = &self.config else {
            self.errors.push(
                "auth_from_config requires Runtime::from_config or Runtime::from_config_with_db"
                    .into(),
            );
            return self;
        };
        let cookie_base = config
            .auth
            .cookie_base
            .clone()
            .unwrap_or_else(|| format!("{}_session", config.app().name));
        if cookie_base.is_empty()
            || cookie_base.starts_with("__Host-")
            || cookie_base.starts_with("cadre_dev_")
            || !cookie_base
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            self.errors.push("auth.cookie_base must be an unprefixed cookie name using ASCII letters, digits, underscores, or hyphens".into());
            return self;
        }
        let session_ttl = match config.auth.session_ttl_secs {
            Some(seconds) => match positive_seconds(seconds) {
                Some(ttl) => Some(ttl),
                None => {
                    self.errors.push(
                        "auth.session_ttl_secs must be a positive signed duration in seconds"
                            .into(),
                    );
                    return self;
                }
            },
            None => None,
        };
        self.auth_ttl(make_backend, &cookie_base, session_ttl)
    }

    pub fn routes(self, routes: impl RouteTree + 'static) -> Self {
        self.configure_http(move |http| http.routes(routes))
    }

    pub fn mount(self, mountable: impl Mountable + 'static) -> Self {
        self.configure_http(move |http| http.mount(mountable))
    }

    pub fn verify_scope<P: Params>(self, scope: &Scope<P>) -> Self {
        let scope = scope.clone();
        self.configure_http(move |http| http.verify_scope(&scope))
    }

    pub fn mount_raw(self, mount: impl FnOnce(RouterBuilder) -> RouterBuilder + 'static) -> Self {
        self.configure_http(move |http| http.mount_raw(mount))
    }

    pub fn startup_check(self, check: impl FnOnce(&Router, &mut Vec<String>) + 'static) -> Self {
        self.configure_http(move |http| http.with_startup_check(check))
    }

    fn configure(self, config: Config) -> Self {
        let mut builder = self
            .cursor_key(*config.derived_keys().cursor_key.expose())
            .flash_key(*config.derived_keys().flash_key.expose())
            .hsts_policy(config.server.hsts_policy())
            .drain_timeout(Duration::from_secs(config.server.drain_timeout_secs))
            .readiness_grace(Duration::from_secs(config.server.readiness_grace_secs));

        if let Some(origin) = config.public_origin() {
            match PublicOrigin::parse(origin) {
                Ok(origin) => builder = builder.public_origin(origin),
                Err(_) => builder.errors.push(
                    "invalid public origin in app.public_origin or server.public_origin".into(),
                ),
            }
        }

        let audience = config
            .auth
            .signed_url_audience
            .as_deref()
            .unwrap_or(&config.app().name);
        let max_ttl = positive_seconds(config.auth.signed_url_max_ttl_secs.unwrap_or(3600));
        match max_ttl {
            Some(ttl) => match SignedUrlConfig::new(
                audience,
                config.derived_keys().signed_url_keys.clone(),
                ttl,
            ) {
                Ok(signed_urls) => builder.configured_signed_urls = Some(signed_urls),
                Err(error) => builder
                    .errors
                    .push(format!("signed URL configuration: {error}")),
            },
            None => builder.errors.push(
                "auth.signed_url_max_ttl_secs must be a positive signed duration in seconds".into(),
            ),
        }

        if config.flash.enabled {
            match positive_seconds(config.flash.ttl_secs) {
                Some(ttl) => builder = builder.flash_ttl(ttl),
                None => builder
                    .errors
                    .push("flash.ttl_secs must be a positive signed duration in seconds".into()),
            }
            match config.flash.max_payload_bytes {
                Some(0) => builder
                    .errors
                    .push("flash.max_payload_bytes must be positive".into()),
                Some(bytes) => builder = builder.flash_max_payload_bytes(bytes),
                None => {}
            }
        } else {
            builder = builder.without_flash();
        }

        let hasher_config = match config.profile() {
            Profile::Test => PasswordHasherConfig::fast_for_test(),
            Profile::Development | Profile::Production => PasswordHasherConfig::default(),
        };
        match PasswordHasher::new(hasher_config) {
            Ok(hasher) => builder = builder.password_hasher(hasher),
            Err(error) => builder
                .errors
                .push(format!("password hasher configuration: {error}")),
        }

        // Routines share the poll interval even when cron schedules are disabled.
        builder.cron_config.poll_interval = Duration::from_millis(config.cron.poll_interval_ms);
        if config.cron.enabled {
            match positive_seconds(config.cron.lease_duration_secs) {
                Some(lease_duration) => {
                    builder.cron_config.lease_duration = lease_duration;
                }
                None => builder.errors.push(
                    "cron.lease_duration_secs must be a positive signed duration in seconds".into(),
                ),
            }
        }
        builder.config = Some(config);
        builder
    }

    fn finish(self, mut http: HttpApp) -> Result<Runtime, StartupErrors> {
        let Self {
            mut metadata,
            policy_owner: _,
            singleton_owners: _,
            http: _,
            databases: _,
            config,
            configured_signed_urls: _,
            mut jobs,
            work_plans,
            routines,
            db_job_steps,
            services,
            queues,
            mut errors,
            cron,
            cron_config,
            drain_timeout,
            readiness_grace,
            hsts_policy,
        } = self;
        let primary_name = PrimaryDb::NAME;
        if let Some(config) = &config {
            // Only a blueprint has the typed declarations needed to resolve
            // named v2 settings. Low-level builders must not ignore them.
            if work_plans.is_none() {
                for name in config.jobs.policy.keys() {
                    errors.push(format!("unknown job in jobs.policy.{name}"));
                }
                for name in config.limits.keys() {
                    errors.push(format!("unknown limit in limits.{name}"));
                }
                for name in config.routines.entries.keys() {
                    errors.push(format!("unknown routine in routines.{name}"));
                }
            }
            for name in config.jobs.queues.keys() {
                if !queues.contains_key(name.as_str()) {
                    errors.push(format!(
                        "queue `{name}` in jobs.queues has no matching Rust declaration via RuntimeBuilder::queue"
                    ));
                }
            }
            for &name in queues.keys() {
                if !OPEN_DATABASES && !config.jobs.queues.contains_key(name) {
                    errors.push(format!(
                        "queue `{name}` declared in Rust is missing from jobs.queues"
                    ));
                }
            }
        }
        let cron_enabled = config.as_ref().is_none_or(|config| config.cron.enabled);
        let db = http.db();
        for step in db_job_steps {
            jobs = step(jobs, db.clone());
        }
        let profile = http.profile();
        let clock = http.clock().0;
        let handle = SupervisorHandle::new();
        let mut pools = BTreeMap::new();
        let mut scheduler = None;
        let mut admission = Admissions::default();
        let mut runners = Vec::new();
        let mut cron_schedules = Vec::new();
        let mut queue_descriptions = Vec::new();
        let service_ids: BTreeSet<_> = services.keys().copied().collect();
        http = http.with_startup_check(move |router, errors| {
            let mut missing = Vec::new();
            for route in router.routes() {
                if let Some(resolver) = route.context().get::<crate::WebhookResolver>() {
                    let (id, name) = resolver.required_service();
                    if !service_ids.contains(&id) {
                        missing.push(format!(
                            "webhook_from route `{}` requires undeclared service `{name}`",
                            route.path().as_str()
                        ));
                    }
                }
            }
            missing.sort();
            errors.extend(missing);
        });
        let registry = match cron.build_with_registry(jobs.with_shared_services(Arc::new(services)))
        {
            Ok((schedules, registry)) => {
                for (job, version, queue) in registry.registered_jobs() {
                    if !queues.contains_key(queue) {
                        errors.push(format!(
                            "job `{job}@v{version}` uses undeclared queue `{queue}`; declare it with RuntimeBuilder::queue"
                        ));
                    }
                }
                for (queue, (db_name, config)) in queues {
                    if db_name != primary_name {
                        errors.push(format!(
                            "queue `{queue}` uses database `{db_name}` but workers require the primary database `{primary_name}`"
                        ));
                        continue;
                    }
                    queue_descriptions.push(QueueDescription {
                        name: queue.to_owned(),
                        concurrency: config.concurrency,
                    });
                    match WorkerPool::from_shared_clock(
                        db.clone(),
                        clock.clone(),
                        registry.clone(),
                        config,
                    ) {
                        Ok(pool) => {
                            pools.insert(queue, pool);
                        }
                        Err(err) => errors.push(format!("queue `{queue}`: {err}")),
                    }
                }
                match Admissions::bind(work_plans.unwrap_or_default(), &db, &clock, &registry) {
                    Ok((bound, producer)) => {
                        admission = bound;
                        http = http.with(producer);
                    }
                    Err(e) => errors.push(format!("admission: {e}")),
                }
                for (lease, routines) in routines {
                    let mut routine_config = cron_config.clone();
                    routine_config.lease_duration = SignedDuration::from_secs(lease as i64);
                    match RoutineRunner::from_shared_clock(
                        db.clone(),
                        clock.clone(),
                        registry.clone(),
                        routines,
                        routine_config,
                    ) {
                        Ok(r) => runners.push(r),
                        Err(err) => errors.push(format!("routine configuration: {err}")),
                    }
                }
                if cron_enabled && !schedules.is_empty() {
                    match CronScheduler::from_shared_clock(
                        db.clone(),
                        clock.clone(),
                        registry.clone(),
                        schedules.clone(),
                        cron_config,
                    ) {
                        Ok(cron) => scheduler = Some(cron),
                        Err(err) => errors.push(format!("cron configuration: {err}")),
                    }
                    cron_schedules = schedules;
                }
                http = http.with(registry.clone());
                Some(registry)
            }
            Err(err) => {
                errors.push(err.to_string());
                None
            }
        };
        // Feed runtime errors into the existing startup checks so callers receive them together
        // with HTTP errors through the same StartupErrors type.
        let slot = crate::cx_ext::BackgroundSlot::default();
        let router = http
            .with(slot.clone())
            .with(handle.clone())
            .with_startup_check(move |_, startup_errors| startup_errors.extend(errors))
            .build()?;
        let supervisor = Supervisor::with_handle(router.clone(), handle.clone());
        let background = slot.get_or_init(|| supervisor.background()).clone();
        metadata.services.sort_by_key(|s| s.name);
        Ok(Runtime {
            test_schemas: Vec::new(),
            metadata,
            router,
            config,
            handles: DatabaseMap::new(db),
            databases: BTreeMap::new(),
            profile,
            clock,
            handle,
            pools,
            admission,
            runners,
            supervisor: std::sync::Mutex::new(Some(supervisor)),
            background,
            queue_descriptions,
            scheduler,
            cron_schedules,
            drain_timeout,
            readiness_grace,
            hsts_policy,
            jobs: registry.expect("successful startup requires a job registry"),
        })
    }
}

impl RuntimeBuilder {
    /// Builds the router and background components, aggregating startup errors.
    pub fn build(mut self) -> Result<Runtime, StartupErrors> {
        let HttpAssembly::Ready(http) =
            std::mem::replace(&mut self.http, HttpAssembly::Deferred(Vec::new()))
        else {
            unreachable!("RuntimeBuilder has an existing database")
        };
        self.finish(*http)
    }

    /// Builds the application or panics with the startup diagnostics.
    #[track_caller]
    pub fn build_or_panic(self) -> Runtime {
        self.build().unwrap_or_else(|err| panic!("{err}"))
    }
}

impl ConfigRuntimeBuilder {
    /// Registers a delegated job auth backend built from the primary database at startup.
    pub fn delegated_auth_from_db<B, D, F>(mut self, make_backend: F) -> Self
    where
        B: AuthBackend,
        D: DelegatedAuthBackend<B>,
        F: FnOnce(Db) -> D + 'static,
    {
        self.metadata.auth.delegated = true;
        self.db_job_steps.push(Box::new(move |jobs, db| {
            jobs.with_delegated_auth::<B, D>(make_backend(db))
        }));
        self
    }

    /// Declares a configured database.
    pub fn database<D: Database>(self, schema: Schema) -> Self {
        self.register_database(DatabaseDeclaration::new::<D>(schema))
    }

    pub(crate) fn register_database(mut self, declaration: DatabaseDeclaration) -> Self {
        if declaration.is_primary {
            self.databases.insert(0, declaration);
        } else {
            self.databases.push(declaration);
        }
        self
    }

    /// Opens the declared databases and builds the application.
    pub async fn build(self) -> Result<Runtime, StartupErrors> {
        self.build_with_setup(false, |builder, _| Ok(builder)).await
    }

    pub(crate) async fn build_with_setup(
        mut self,
        read_only: bool,
        setup: impl FnOnce(Self, DatabaseMap) -> Result<Self, StartupErrors>,
    ) -> Result<Runtime, StartupErrors> {
        let config = self
            .config
            .as_ref()
            .expect("ConfigRuntimeBuilder has configuration");
        for name in config.jobs.queues.keys() {
            if !self.queues.contains_key(name.as_str()) {
                self.errors.push(format!(
                    "queue `{name}` in jobs.queues has no matching Rust declaration"
                ));
            }
        }
        if let Err(error) = self.cron.validate_targets(&self.jobs) {
            self.errors.push(error.to_string());
        }
        let mut declared = BTreeSet::new();
        for db in &self.databases {
            if !declared.insert(db.name) {
                self.errors
                    .push(format!("duplicate database declaration for `{}`", db.name));
            }
            if !db.is_primary && db.name == PrimaryDb::NAME {
                self.errors
                    .push("database `main` is reserved for .database::<PrimaryDb>(schema)".into());
            }
            if !config.databases.contains_key(db.name) {
                self.errors.push(format!(
                    "database `{}` declared in Rust is missing from config.databases",
                    db.name
                ));
            }
        }
        for (name, settings) in &config.databases {
            if let Err(error) = crate::config::validate_auto_schema(
                config.profile(),
                &format!("databases.{name}"),
                settings.auto_schema,
            ) {
                self.errors.push(error.to_string());
            }
            if !declared.contains(name.as_str()) {
                self.errors.push(format!(
                    "database `{name}` in config.databases has no matching Rust declaration via .database::<D>(schema)"
                ));
            }
        }
        if !self.databases.iter().any(|db| db.is_primary) {
            self.errors
                .push("declare a primary database via .database::<PrimaryDb>(schema)".into());
        }
        if !self.errors.is_empty() {
            return Err(self.errors.into());
        }

        crate::database::validate_database_targets(
            self.databases
                .iter()
                .map(|db| (db.name, db.schema.driver(), &config.databases[db.name])),
        )
        .map_err(|error| StartupErrors::from(vec![error.to_string()]))?;
        let profile = config.profile();
        let mut activations = Vec::new();
        let mut opened = BTreeMap::new();
        let mut http = None;
        for declaration in &self.databases {
            let name = declaration.name;
            let (database, activation) = declaration
                .prepare(config.databases[name].clone(), read_only)
                .await
                .map_err(|error| {
                    StartupErrors::from(vec![format!("database `{name}`: {error}")])
                })?;
            activations.push((name, activation));
            let db = &database.db;
            let http_app = http.take().unwrap_or_else(|| {
                CadreApp::new(db.clone(), config.profile())
                    .with_clock(SharedClock(Arc::new(SystemClock)))
            });
            http = Some((declaration.register)(http_app, db.clone()));
            self.jobs = (declaration.register_jobs)(self.jobs, db.clone());
            opened.insert(name, database);
        }
        let mut http = http.expect("database mirror validation requires a primary database");
        let databases = self
            .databases
            .iter()
            .fold(DatabaseMap::new(http.db()), |map, declaration| {
                (declaration.register_map)(map, opened[declaration.name].db.clone())
            });
        self = setup(self, databases.clone())?;
        let HttpAssembly::Deferred(steps) =
            std::mem::replace(&mut self.http, HttpAssembly::Deferred(Vec::new()))
        else {
            unreachable!("ConfigRuntimeBuilder defers HTTP setup until databases are open")
        };
        for step in steps {
            http = step(http);
        }
        let mut app = self.finish(http)?;
        for (name, activation) in activations {
            opened[name]
                .activate(activation, Some(profile))
                .await
                .map_err(|error| {
                    StartupErrors::from(vec![format!("database `{name}`: {error}")])
                })?;
        }
        app.databases = opened;
        app.handles = databases;
        Ok(app)
    }

    /// Opens the configured databases and panics with startup diagnostics on failure.
    pub async fn build_or_panic(self) -> Runtime {
        self.build().await.unwrap_or_else(|err| panic!("{err}"))
    }
}

#[derive(Default)]
pub(crate) struct Admissions {
    all: Vec<AdmissionArbiter>,
    native: Vec<AdmissionArbiter>,
    budgets: BTreeMap<&'static str, SharedBudget>,
}

impl Admissions {
    pub(crate) fn bind(
        plans: Vec<crate::blueprint::AdmissionPlan>,
        db: &Db,
        clock: &Arc<dyn Clock>,
        registry: &JobRegistry,
    ) -> crate::Result<(Self, crate::JobProducer)> {
        let mut result = Self::default();
        let mut producer = crate::JobProducer::new(registry.clone());
        for plan in plans {
            let poll = plan.worker.poll_interval;
            let arbiter = AdmissionArbiter::bind(
                db.clone(),
                clock.clone(),
                plan.work,
                registry.clone(),
                AdmissionConfig {
                    worker: plan.worker,
                    ..Default::default()
                },
            )?;
            let wake = if let Some((name, max, priority)) = plan.shared {
                let budget = result.budgets.entry(name).or_insert_with(|| SharedBudget {
                    max,
                    poll,
                    lanes: Vec::new(),
                    wake: Default::default(),
                });
                for _ in 0..priority.weight() {
                    budget.lanes.push(arbiter.clone());
                }
                Some(budget.wake.clone())
            } else {
                result.native.push(arbiter.clone());
                None
            };
            for name in plan.names {
                Arc::make_mut(&mut producer.routes).insert(
                    name,
                    crate::cx_ext::ProducerRoute {
                        producer: arbiter.producer(),
                        wake: wake.clone(),
                    },
                );
            }
            result.all.push(arbiter);
        }
        Ok((result, producer))
    }

    pub(crate) fn install(&self, mut supervisor: Supervisor) -> io::Result<Supervisor> {
        for a in &self.native {
            supervisor = supervisor.admission(a.clone());
        }
        if !self.budgets.is_empty() {
            let handle = supervisor.handle();
            let budgets = self.budgets.clone();
            supervisor
                .background()
                .spawn("shared admission", async move {
                    let mut tasks = tokio::task::JoinSet::new();
                    for (name, budget) in budgets {
                        tasks.spawn(budget.run(name, handle.clone()));
                    }
                    while let Some(join) = tasks.join_next().await {
                        if join.is_err() {
                            eprintln!("shared admission coordinator failed");
                        }
                    }
                    Ok(())
                })
                .map_err(io::Error::other)?;
        }
        Ok(supervisor)
    }
}

// A native arbiter owns one timing policy. Across policies, count each
// outstanding process_one (claim through persistence) against the same limit.
#[derive(Clone)]
struct SharedBudget {
    max: usize,
    poll: Duration,
    lanes: Vec<AdmissionArbiter>,
    wake: Arc<tokio::sync::Notify>,
}
impl SharedBudget {
    async fn run(self, name: &'static str, handle: SupervisorHandle) {
        let stop = handle.drain_token();
        let cutoff = handle.cutoff_token();
        let mut tasks = tokio::task::JoinSet::new();
        let mut next = 0;
        let mut misses = 0;
        let config = AdmissionConfig::default();
        let mut sweep = tokio::time::interval(config.reconcile_interval);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            // Bound speculative claims even when a configured limit is huge.
            while tasks.len() < self.max
                && misses < self.lanes.len()
                && !stop.is_cancelled()
                && !cutoff.is_cancelled()
            {
                let lane = self.lanes[next].clone();
                next = (next + 1) % self.lanes.len();
                misses += 1;
                let token = cutoff.clone();
                tasks.spawn(async move { lane.process_one(token).await });
            }
            tokio::select! {
                biased;
                ()=stop.cancelled()=>break,
                ()=cutoff.cancelled()=>break,
                _=sweep.tick()=>{
                    if self.lanes[0].engine().reconcile_expired(config.reconcile_limit).await.is_err(){
                        eprintln!("shared admission {name} sweep failed, will retry");
                    }
                }
                Some(join)=tasks.join_next()=>match join{
                    Ok(Ok(cadre_jobs::ProcessOutcome::Idle))=>{},
                    Ok(Ok(_))=>misses=0,
                    Ok(Err(_))=>eprintln!("shared admission {name} claim or execution failed, will retry"),
                    Err(_)=>eprintln!("shared admission {name} task failed, will retry"),
                },
                ()=self.wake.notified()=>misses=0,
                ()=tokio::time::sleep(self.poll)=>misses=0,
            }
        }
        while let Some(join) = tasks.join_next().await {
            if !matches!(join, Ok(Ok(_))) {
                eprintln!("shared admission {name} task failed during drain");
            }
        }
    }
}

/// A built Cadre application with a shared HTTP router, job registry, and shutdown handle.
///
/// Each serving mode consumes the application because supervisor shutdown is one-shot.
pub struct Runtime {
    pub(crate) metadata: crate::describe::Metadata,
    router: Router,
    config: Option<Config>,
    handles: DatabaseMap,
    databases: BTreeMap<&'static str, OpenDatabase>,
    profile: Profile,
    clock: Arc<dyn Clock>,
    jobs: JobRegistry,
    handle: SupervisorHandle,
    admission: Admissions,
    runners: Vec<RoutineRunner>,
    supervisor: std::sync::Mutex<Option<Supervisor>>,
    background: crate::Background,
    pools: BTreeMap<&'static str, WorkerPool>,
    pub(crate) queue_descriptions: Vec<QueueDescription>,
    scheduler: Option<CronScheduler>,
    pub(crate) cron_schedules: Vec<CronSchedule>,
    drain_timeout: Duration,
    readiness_grace: Duration,
    hsts_policy: HstsPolicy,
    pub(crate) test_schemas: Vec<crate::runtime::TestSchema>,
}

impl fmt::Debug for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runtime")
            .field("profile", &self.profile)
            .field("queues", &self.queue_names())
            .field("cron", &self.scheduler)
            .finish_non_exhaustive()
    }
}

impl Runtime {
    /// Starts app configuration with an explicit profile and the system clock.
    pub fn builder(db: Db, profile: Profile) -> RuntimeBuilder {
        RuntimeBuilder::new(HttpAssembly::Ready(Box::new(
            CadreApp::new(db, profile).with_clock(SharedClock(Arc::new(SystemClock))),
        )))
    }

    /// Starts an application that opens its databases from typed settings at build time.
    /// The primary database uses Cadre's fixed framework table names.
    pub fn from_config(config: Config) -> ConfigRuntimeBuilder {
        ConfigRuntimeBuilder::new(HttpAssembly::Deferred(Vec::new())).configure(config)
    }

    /// Starts an application from typed settings and an already connected database.
    pub fn from_config_with_db(config: Config, db: Db) -> RuntimeBuilder {
        Self::builder(db, config.profile()).configure(config)
    }

    /// Returns the loaded settings for applications assembled from configuration.
    pub fn config(&self) -> Option<&Config> {
        self.config.as_ref()
    }

    /// Returns the configured HTTP bind address or the framework default.
    pub fn bind_addr(&self) -> &str {
        self.config
            .as_ref()
            .map_or(DEFAULT_BIND_ADDR, |config| &config.server.bind)
    }

    pub fn router(&self) -> &Router {
        &self.router
    }

    pub fn into_router(self) -> Router {
        self.router
    }

    pub fn db(&self) -> DatabaseHandle<PrimaryDb> {
        DatabaseHandle::new(self.handles.primary(), SharedClock(self.clock.clone()))
    }

    /// Returns a handle to the database registered for the given marker.
    pub fn db_for<D: Database>(&self) -> crate::Result<DatabaseHandle<D>> {
        self.handles
            .handle::<D>(SharedClock(self.clock.clone()))
            .ok_or_else(|| {
                Error::msg(format!(
                    "database `{}` is not registered on Runtime",
                    D::NAME
                ))
            })
    }

    /// Returns database names in lexicographic order.
    pub fn database_names(&self) -> Vec<&str> {
        if self.databases.is_empty() {
            return vec![PrimaryDb::NAME];
        }
        self.databases.keys().copied().collect()
    }

    /// Applies pending migrations for the declared databases and returns their reports.
    pub async fn migrate_all(&self) -> crate::Result<BTreeMap<String, MigrationReport>> {
        let mut reports = BTreeMap::new();
        for (&name, database) in &self.databases {
            let report = database
                .migrate()
                .await
                .map_err(|error| error.context(format!("database `{name}`")))?;
            reports.insert(name.to_owned(), report);
        }
        Ok(reports)
    }

    pub(crate) async fn check_databases(&self) -> crate::Result<()> {
        async fn probe(name: &str, mut db: Db) -> crate::Result<()> {
            toasty::sql::query("SELECT 1")
                .exec(&mut db)
                .await
                .map_err(|error| Error::from(error).context(format!("database `{name}`")))?;
            Ok(())
        }

        if self.databases.is_empty() {
            return probe(PrimaryDb::NAME, self.handles.primary()).await;
        }
        for (&name, database) in &self.databases {
            probe(name, database.db.clone()).await?;
        }
        Ok(())
    }

    pub fn profile(&self) -> Profile {
        self.profile
    }

    pub fn clock(&self) -> &dyn Clock {
        self.clock.as_ref()
    }

    pub fn jobs(&self) -> &JobRegistry {
        &self.jobs
    }

    pub fn supervisor_handle(&self) -> SupervisorHandle {
        self.handle.clone()
    }

    /// Returns configured queue names in lexicographic order.
    pub fn queue_names(&self) -> Vec<&'static str> {
        self.pools.keys().copied().collect()
    }

    pub fn worker_pool(&self, name: &str) -> Option<&WorkerPool> {
        self.pools.get(name)
    }

    pub fn worker_pool_for<Q: Queue>(&self) -> Option<&WorkerPool> {
        self.worker_pool(Q::NAME)
    }

    pub fn routine_runner(&self) -> Option<&RoutineRunner> {
        self.runners.first()
    }

    pub fn admission(&self) -> Option<&AdmissionArbiter> {
        self.admission.all.first()
    }

    pub fn cron_scheduler(&self) -> Option<&CronScheduler> {
        self.scheduler.as_ref()
    }

    /// Serves HTTP and runs all configured worker pools and optional cron until shutdown.
    pub async fn serve_until(
        self,
        listener: impl Listener,
        signal: impl Future<Output = ()>,
    ) -> io::Result<ShutdownReport> {
        self.serve_until_ref(listener, signal).await
    }

    pub(crate) async fn serve_until_ref(
        &self,
        listener: impl Listener,
        signal: impl Future<Output = ()>,
    ) -> io::Result<ShutdownReport> {
        let supervisor = self.configure_supervisor(self.take_supervisor()?);
        let supervisor = self.with_workers(supervisor, None)?;
        let supervisor = self.with_routines(supervisor);
        let supervisor = match &self.scheduler {
            Some(cron) => supervisor.cron(cron.clone()),
            None => supervisor,
        };
        supervisor.serve_until(listener, signal).await
    }

    /// Serves HTTP without starting any background work.
    pub async fn serve_http_until(
        self,
        listener: impl Listener,
        signal: impl Future<Output = ()>,
    ) -> io::Result<ShutdownReport> {
        self.serve_http_until_ref(listener, signal).await
    }

    pub(crate) async fn serve_http_until_ref(
        &self,
        listener: impl Listener,
        signal: impl Future<Output = ()>,
    ) -> io::Result<ShutdownReport> {
        self.configure_supervisor(self.take_supervisor()?)
            .serve_until(listener, signal)
            .await
    }

    /// Runs all configured queues with `None`, or only the named queues with `Some`.
    ///
    /// Returns an error before starting workers if the filter names an undeclared queue.
    pub async fn run_workers_until(
        self,
        queues_filter: Option<&[&str]>,
        signal: impl Future<Output = ()>,
    ) -> io::Result<ShutdownReport> {
        self.run_workers_until_ref(queues_filter, signal).await
    }

    pub(crate) async fn run_workers_until_ref(
        &self,
        queues_filter: Option<&[&str]>,
        signal: impl Future<Output = ()>,
    ) -> io::Result<ShutdownReport> {
        if let Some(names) = queues_filter {
            for name in names {
                if !self.pools.contains_key(name) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("undeclared queue `{name}`"),
                    ));
                }
            }
        }
        let supervisor = self.configure_supervisor(self.take_supervisor()?);
        Ok(self
            .with_workers(supervisor, queues_filter)?
            .run_until(signal)
            .await)
    }

    fn with_routines(&self, supervisor: Supervisor) -> Supervisor {
        self.runners
            .iter()
            .cloned()
            .fold(supervisor, Supervisor::routines)
    }

    pub fn background(&self) -> crate::Background {
        self.background.clone()
    }
    pub fn admissions(&self) -> &[AdmissionArbiter] {
        &self.admission.all
    }
    pub fn routine_runners(&self) -> &[RoutineRunner] {
        &self.runners
    }

    fn take_supervisor(&self) -> io::Result<Supervisor> {
        self.supervisor
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| io::Error::other("supervisor already started"))
    }

    fn with_workers(
        &self,
        mut supervisor: Supervisor,
        queues_filter: Option<&[&str]>,
    ) -> io::Result<Supervisor> {
        if queues_filter.is_none_or(|names| names.contains(&DefaultQueue::NAME)) {
            supervisor = self.admission.install(supervisor)?;
        }
        let pools = self
            .pools
            .iter()
            .filter(|(name, _)| self.admission.all.is_empty() || **name != DefaultQueue::NAME)
            .filter(|(name, _)| queues_filter.is_none_or(|names| names.contains(name)))
            .map(|(_, pool)| pool.clone());
        Ok(supervisor.worker_pools(pools))
    }

    /// Runs only the declared queue named by `Q`.
    pub async fn run_queue_until<Q: Queue>(
        self,
        signal: impl Future<Output = ()>,
    ) -> io::Result<ShutdownReport> {
        self.run_workers_until(Some(&[Q::NAME]), signal).await
    }

    /// Runs only the configured scheduler.
    pub async fn run_cron_until(
        self,
        signal: impl Future<Output = ()>,
    ) -> io::Result<ShutdownReport> {
        self.run_cron_until_ref(signal).await
    }

    pub(crate) async fn run_cron_until_ref(
        &self,
        signal: impl Future<Output = ()>,
    ) -> io::Result<ShutdownReport> {
        let supervisor = self.configure_supervisor(self.take_supervisor()?);
        let supervisor = self.with_routines(supervisor);
        if self.scheduler.is_none() && !self.runners.is_empty() {
            return Ok(supervisor.run_until(signal).await);
        }
        let cron = self.scheduler.clone().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "no cron schedules configured")
        })?;
        Ok(supervisor.cron(cron).run_until(signal).await)
    }

    fn configure_supervisor(&self, supervisor: Supervisor) -> Supervisor {
        supervisor
            .with_profile(self.profile)
            .with_hsts_policy(self.hsts_policy)
            .drain(self.drain_timeout)
            .readiness_grace(self.readiness_grace)
    }
}
