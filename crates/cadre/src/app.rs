//! Unified HTTP, worker, and cron application assembly.

use std::{
    any::{Any, TypeId, type_name},
    collections::{BTreeMap, BTreeSet, HashMap, btree_map, hash_map},
    fmt,
    future::Future,
    io,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use cadre_auth::{AuthBackend, PasswordHasher, PasswordHasherConfig, SignedUrlConfig};
use cadre_core::{Clock, Profile, PublicOrigin, SharedClock, SystemClock};
pub use cadre_data::StartupErrors;
use cadre_data::{
    CadreApp, Database, DatabaseDriver, DatabaseMap, IdentityLoader, ManagedAuth, PrimaryDb,
    with_framework_models,
};
use cadre_forms::{ErrorMapper, ErrorObserver, FlashErrorObserver, HtmlErrorRenderer, IntoProblem};
use cadre_http::{HstsPolicy, RateLimiter};
use cadre_jobs::{
    CronConfig, CronSchedule, CronScheduleBuilder, CronScheduler, DEFAULT_DRAIN_TIMEOUT,
    DelegatedAuthBackend, JobRegistry, JobRegistryBuilder, Queue, ShutdownReport, Supervisor,
    SupervisorHandle, WorkerConfig, WorkerPool,
};
use cadre_route::{Get, Mountable, Params, RouteTree, RouteUrl, Scope};
use jiff::SignedDuration;
use toasty::{Db, ModelSet};
use topcoat::router::{Listener, Router, RouterBuilder, TrustedProxies};

use crate::{
    Error,
    cli::{CadreCommand, Cli, CliCommands},
    config::{Config, DEFAULT_BIND_ADDR, DatabaseConfig},
    database::{
        MigrationReport, MigrationSet, connect_database, migrate_database_locked,
        migrate_primary_database_locked, prepare_database_schema, prepare_primary_database_schema,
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
type Seeder =
    Box<dyn Fn(&App) -> Pin<Box<dyn Future<Output = crate::Result<()>> + Send>> + Send + Sync>;

enum HttpAssembly {
    Ready(Box<HttpApp>),
    Deferred(Vec<HttpStep>),
}

pub(crate) struct DatabaseDeclaration {
    pub(crate) name: &'static str,
    pub(crate) marker: TypeId,
    models: fn() -> ModelSet,
    migrations_for: fn(DatabaseDriver) -> MigrationSet,
    register_jobs: fn(JobRegistryBuilder, Db) -> JobRegistryBuilder,
    register: fn(HttpApp, Db) -> HttpApp,
    pub(crate) register_map: fn(DatabaseMap, Db) -> DatabaseMap,
}

impl DatabaseDeclaration {
    pub(crate) fn new<D: Database>() -> Self {
        Self {
            name: D::NAME,
            marker: TypeId::of::<D>(),
            models: D::models,
            migrations_for: D::migrations_for,
            register_jobs: JobRegistryBuilder::with_database::<D>,
            register: HttpApp::with_database::<D>,
            register_map: DatabaseMap::with_database::<D>,
        }
    }

    pub(crate) async fn open(
        &self,
        config: DatabaseConfig,
        is_primary: bool,
        schema_profile: Option<Profile>,
    ) -> crate::Result<OpenDatabase> {
        self.open_inner(config, is_primary, schema_profile)
            .await
            .map_err(|error| Error::msg(format!("database `{}`: {error}", self.name)))
    }

    async fn open_inner(
        &self,
        config: DatabaseConfig,
        is_primary: bool,
        schema_profile: Option<Profile>,
    ) -> crate::Result<OpenDatabase> {
        let mut models = (self.models)();
        if is_primary {
            models = with_framework_models(models)?;
        }
        let db = connect_database(&config, models).await?;
        let migrations = (self.migrations_for)(config.driver);
        if let Some(profile) = schema_profile {
            if is_primary {
                prepare_primary_database_schema(&db, &config, profile, &migrations).await?;
            } else {
                prepare_database_schema(&db, &config, profile, &migrations).await?;
            }
        }
        Ok(OpenDatabase {
            marker: self.marker,
            is_primary,
            db,
            config,
            migrations,
        })
    }
}

pub(crate) struct OpenDatabase {
    marker: TypeId,
    is_primary: bool,
    pub(crate) db: Db,
    config: DatabaseConfig,
    migrations: MigrationSet,
}

impl OpenDatabase {
    pub(crate) async fn migrate(&self) -> crate::Result<MigrationReport> {
        if self.is_primary {
            migrate_primary_database_locked(&self.config, &self.db, &self.migrations).await
        } else if self.migrations.migrations().is_empty() {
            Ok(MigrationReport::default())
        } else {
            migrate_database_locked(&self.config, &self.db, &self.migrations).await
        }
    }
}

/// Configures the HTTP router and the background runtime before startup.
#[must_use]
pub struct AppBuilder<const OPEN_DATABASES: bool = false> {
    http: HttpAssembly,
    databases: Vec<DatabaseDeclaration>,
    config: Option<Config>,
    configured_signed_urls: Option<SignedUrlConfig>,
    jobs: JobRegistryBuilder,
    db_job_steps: Vec<DbJobStep>,
    services: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
    queues: BTreeMap<&'static str, (&'static str, WorkerConfig)>,
    errors: Vec<String>,
    cron: CronScheduleBuilder,
    cron_config: CronConfig,
    seeder: Option<Seeder>,
    drain_timeout: Duration,
    readiness_grace: Duration,
    hsts_policy: HstsPolicy,
}

/// Application builder that opens the declared databases from configuration at startup.
pub type ConfigAppBuilder = AppBuilder<true>;

impl<const OPEN_DATABASES: bool> AppBuilder<OPEN_DATABASES> {
    fn new(http: HttpAssembly) -> Self {
        Self {
            http,
            databases: Vec::new(),
            config: None,
            configured_signed_urls: None,
            jobs: JobRegistry::builder(),
            db_job_steps: Vec::new(),
            services: HashMap::new(),
            queues: BTreeMap::new(),
            errors: Vec::new(),
            cron: CronScheduleBuilder::new(),
            cron_config: CronConfig::default(),
            seeder: None,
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
                entry.insert(Arc::new(service.clone()));
                return self.configure_http(move |http| http.with(service));
            }
            hash_map::Entry::Occupied(_) => self.errors.push(format!(
                "duplicate application service registered via AppBuilder::service: `{}`",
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
    pub fn queue_with<Q: Queue>(self, config: WorkerConfig) -> Self {
        self.queue_on::<Q>(Q::Db::NAME, config)
    }

    fn queue_on<Q: Queue>(mut self, database: &'static str, mut config: WorkerConfig) -> Self {
        match self.queues.entry(Q::NAME) {
            btree_map::Entry::Vacant(entry) => {
                config.queue = Q::NAME.to_owned();
                entry.insert((database, config));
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

    /// Registers the callback for the `seed` command.
    ///
    /// Obtain owned service or database handles from the app before returning the future.
    pub fn seeder<F, Fut>(mut self, seed: F) -> Self
    where
        F: Fn(&App) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = crate::Result<()>> + Send + 'static,
    {
        self.seeder = Some(Box::new(move |app| Box::pin(seed(app))));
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

    pub fn rate_limiter(self, limiter: Arc<dyn RateLimiter>) -> Self {
        self.configure_http(move |http| http.with_rate_limiter(limiter))
    }

    pub fn hsts_policy(mut self, policy: HstsPolicy) -> Self {
        self.hsts_policy = policy;
        self.configure_http(move |http| http.with_hsts_policy(policy))
    }

    pub fn trusted_proxies(self, proxies: TrustedProxies) -> Self {
        self.configure_http(move |http| http.with_trusted_proxies(proxies))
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
        self.configure_http(move |http| http.with_flash_error_observer(observer))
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
        self.configure_http(move |http| http.with_html_error_renderer(renderer))
    }

    pub fn error_observer(self, observer: impl ErrorObserver) -> Self {
        self.configure_http(move |http| http.with_error_observer(observer))
    }

    pub fn html_unauthorized_redirect(self, login_url: RouteUrl<Get>) -> Self {
        self.configure_http(move |http| http.with_html_unauthorized_redirect(login_url))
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
                "auth_from_config requires App::from_config or App::from_config_with_db".into(),
            );
            return self;
        };
        let cookie_base = config
            .auth
            .cookie_base
            .clone()
            .unwrap_or_else(|| format!("{}_session", config.app.name));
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
            .cursor_key(*config.derived_keys.cursor_key.expose())
            .flash_key(*config.derived_keys.flash_key.expose())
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
            .unwrap_or(&config.app.name);
        let max_ttl = positive_seconds(config.auth.signed_url_max_ttl_secs.unwrap_or(3600));
        match max_ttl {
            Some(ttl) => match SignedUrlConfig::new(
                audience,
                config.derived_keys.signed_url_keys.clone(),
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

        let hasher_config = match config.profile {
            Profile::Test => PasswordHasherConfig::fast_for_test(),
            Profile::Development | Profile::Production => PasswordHasherConfig::default(),
        };
        match PasswordHasher::new(hasher_config) {
            Ok(hasher) => builder = builder.password_hasher(hasher),
            Err(error) => builder
                .errors
                .push(format!("password hasher configuration: {error}")),
        }

        if config.cron.enabled {
            match positive_seconds(config.cron.lease_duration_secs) {
                Some(lease_duration) => {
                    builder.cron_config.lease_duration = lease_duration;
                    builder.cron_config.poll_interval =
                        Duration::from_millis(config.cron.poll_interval_ms);
                }
                None => builder.errors.push(
                    "cron.lease_duration_secs must be a positive signed duration in seconds".into(),
                ),
            }
        }
        builder.config = Some(config);
        builder
    }

    fn finish(self, mut http: HttpApp) -> Result<App, StartupErrors> {
        let Self {
            http: _,
            databases,
            config,
            configured_signed_urls: _,
            mut jobs,
            db_job_steps,
            services,
            queues,
            mut errors,
            cron,
            cron_config,
            seeder,
            drain_timeout,
            readiness_grace,
            hsts_policy,
        } = self;
        let primary_name = databases.first().map_or(PrimaryDb::NAME, |db| db.name);
        if let Some(config) = &config {
            for name in config.jobs.queues.keys() {
                if !queues.contains_key(name.as_str()) {
                    errors.push(format!(
                        "queue `{name}` in jobs.queues has no matching Rust declaration via AppBuilder::queue"
                    ));
                }
            }
            for &name in queues.keys() {
                if !config.jobs.queues.contains_key(name) {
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
        let mut cron_schedules = Vec::new();
        let mut queue_descriptions = Vec::new();
        let registry = match cron.build_with_registry(jobs.with_shared_services(Arc::new(services)))
        {
            Ok((schedules, registry)) => {
                for (job, version, queue) in registry.registered_jobs() {
                    if !queues.contains_key(queue) {
                        errors.push(format!(
                            "job `{job}@v{version}` uses undeclared queue `{queue}`; declare it with AppBuilder::queue"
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
        let router = http
            .with(handle.clone())
            .with_startup_check(move |_, startup_errors| startup_errors.extend(errors))
            .build()?;
        Ok(App {
            router,
            config,
            db,
            databases: BTreeMap::new(),
            profile,
            clock,
            handle,
            pools,
            queue_descriptions,
            scheduler,
            cron_schedules,
            seeder,
            drain_timeout,
            readiness_grace,
            hsts_policy,
            jobs: registry.expect("successful startup requires a job registry"),
        })
    }
}

impl AppBuilder {
    /// Builds the router and background components, aggregating startup errors.
    pub fn build(mut self) -> Result<App, StartupErrors> {
        let HttpAssembly::Ready(http) =
            std::mem::replace(&mut self.http, HttpAssembly::Deferred(Vec::new()))
        else {
            unreachable!("AppBuilder has an existing database")
        };
        self.finish(*http)
    }

    /// Builds the application or panics with the startup diagnostics.
    #[track_caller]
    pub fn build_or_panic(self) -> App {
        self.build().unwrap_or_else(|err| panic!("{err}"))
    }
}

impl ConfigAppBuilder {
    pub(crate) fn blueprint_queue<Q: Queue>(self, config: WorkerConfig) -> Self {
        let database = if TypeId::of::<Q::Db>() == TypeId::of::<PrimaryDb>() {
            self.databases.first().map_or(PrimaryDb::NAME, |db| db.name)
        } else {
            Q::Db::NAME
        };
        self.queue_on::<Q>(database, config)
    }

    /// Registers a delegated job auth backend built from the primary database at startup.
    pub fn delegated_auth_from_db<B, D, F>(mut self, make_backend: F) -> Self
    where
        B: AuthBackend,
        D: DelegatedAuthBackend<B>,
        F: FnOnce(Db) -> D + 'static,
    {
        self.db_job_steps.push(Box::new(move |jobs, db| {
            jobs.with_delegated_auth::<B, D>(make_backend(db))
        }));
        self
    }

    /// Declares a configured database. The first declaration is the primary database.
    pub fn database<D: Database>(self) -> Self {
        self.register_database(DatabaseDeclaration::new::<D>())
    }

    pub(crate) fn register_database(mut self, declaration: DatabaseDeclaration) -> Self {
        self.databases.push(declaration);
        self
    }

    /// Opens the declared databases and builds the application.
    pub async fn build(self) -> Result<App, StartupErrors> {
        self.build_with_schema_check(true).await
    }

    /// Builds the application and dispatches a CLI command.
    ///
    /// Use this entry point for `migrate` so it can apply migrations to a database
    /// that would fail the regular startup schema check.
    pub async fn run<C: CliCommands>(self, cli: Cli<C>) -> crate::Result<()> {
        let check_schema = !matches!(&cli.command, CadreCommand::Migrate);
        self.build_with_schema_check(check_schema)
            .await?
            .run(cli)
            .await
    }

    async fn build_with_schema_check(self, check_schema: bool) -> Result<App, StartupErrors> {
        let schema_profile = check_schema.then(|| self.config.as_ref().unwrap().profile);
        self.build_with_setup(schema_profile, |builder, _| Ok(builder))
            .await
    }

    pub(crate) async fn build_with_setup(
        mut self,
        schema_profile: Option<Profile>,
        setup: impl FnOnce(Self, DatabaseMap) -> Result<Self, StartupErrors>,
    ) -> Result<App, StartupErrors> {
        let config = self
            .config
            .as_ref()
            .expect("ConfigAppBuilder has configuration");
        let mut declared = BTreeSet::new();
        for (index, db) in self.databases.iter().enumerate() {
            if !declared.insert(db.name) {
                self.errors
                    .push(format!("duplicate database declaration for `{}`", db.name));
            }
            if index != 0 && db.marker == TypeId::of::<PrimaryDb>() {
                self.errors
                    .push("PrimaryDb is reserved for the first database declaration".into());
            }
            if !config.databases.contains_key(db.name) {
                self.errors.push(format!(
                    "database `{}` declared in Rust is missing from config.databases",
                    db.name
                ));
            }
        }
        for name in config.databases.keys() {
            if !declared.contains(name.as_str()) {
                self.errors.push(format!(
                    "database `{name}` in config.databases has no matching Rust declaration via .database::<D>()"
                ));
            }
        }
        if self.databases.is_empty() {
            self.errors
                .push("declare a primary database via .database::<D>()".into());
        }
        if !self.errors.is_empty() {
            return Err(self.errors.into());
        }

        let mut opened = BTreeMap::new();
        let mut http = None;
        for (index, declaration) in self.databases.iter().enumerate() {
            let name = declaration.name;
            let database = declaration
                .open(config.databases[name].clone(), index == 0, schema_profile)
                .await
                .map_err(|error| StartupErrors::from(vec![error.to_string()]))?;
            let db = &database.db;
            let http_app = http.take().unwrap_or_else(|| {
                CadreApp::new(db.clone(), config.profile)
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
        self = setup(self, databases)?;
        let HttpAssembly::Deferred(steps) =
            std::mem::replace(&mut self.http, HttpAssembly::Deferred(Vec::new()))
        else {
            unreachable!("ConfigAppBuilder defers HTTP setup until databases are open")
        };
        for step in steps {
            http = step(http);
        }
        let mut app = self.finish(http)?;
        app.databases = opened;
        Ok(app)
    }

    /// Opens the configured databases and panics with startup diagnostics on failure.
    pub async fn build_or_panic(self) -> App {
        self.build().await.unwrap_or_else(|err| panic!("{err}"))
    }
}

/// A built Cadre application with a shared HTTP router, job registry, and shutdown handle.
///
/// Each serving mode consumes the application because supervisor shutdown is one-shot.
pub struct App {
    router: Router,
    config: Option<Config>,
    db: Db,
    databases: BTreeMap<&'static str, OpenDatabase>,
    profile: Profile,
    clock: Arc<dyn Clock>,
    jobs: JobRegistry,
    handle: SupervisorHandle,
    pools: BTreeMap<&'static str, WorkerPool>,
    pub(crate) queue_descriptions: Vec<QueueDescription>,
    scheduler: Option<CronScheduler>,
    pub(crate) cron_schedules: Vec<CronSchedule>,
    pub(crate) seeder: Option<Seeder>,
    drain_timeout: Duration,
    readiness_grace: Duration,
    hsts_policy: HstsPolicy,
}

impl fmt::Debug for App {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("App")
            .field("profile", &self.profile)
            .field("queues", &self.queue_names())
            .field("cron", &self.scheduler)
            .finish_non_exhaustive()
    }
}

impl App {
    /// Starts app configuration with an explicit profile and the system clock.
    pub fn builder(db: Db, profile: Profile) -> AppBuilder {
        AppBuilder::new(HttpAssembly::Ready(Box::new(
            CadreApp::new(db, profile).with_clock(SharedClock(Arc::new(SystemClock))),
        )))
    }

    /// Starts an application that opens its databases from typed settings at build time.
    /// The primary database uses Cadre's fixed framework table names.
    pub fn from_config(config: Config) -> ConfigAppBuilder {
        ConfigAppBuilder::new(HttpAssembly::Deferred(Vec::new())).configure(config)
    }

    /// Starts an application from typed settings and an already connected database.
    pub fn from_config_with_db(config: Config, db: Db) -> AppBuilder {
        Self::builder(db, config.profile).configure(config)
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

    pub fn db(&self) -> Db {
        self.db.clone()
    }

    /// Returns a handle to the database registered for the given marker.
    pub fn db_for<D: Database>(&self) -> crate::Result<Db> {
        if TypeId::of::<D>() == TypeId::of::<PrimaryDb>() {
            return Ok(self.db());
        }
        self.databases
            .get(D::NAME)
            .filter(|database| database.marker == TypeId::of::<D>())
            .map(|database| database.db.clone())
            .ok_or_else(|| Error::msg(format!("database `{}` is not registered on App", D::NAME)))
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
            return probe(PrimaryDb::NAME, self.db()).await;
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
        let supervisor = self
            .configure_supervisor(Supervisor::with_handle(
                self.router.clone(),
                self.handle.clone(),
            ))
            .worker_pools(self.pools.values().cloned());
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
        self.configure_supervisor(Supervisor::with_handle(
            self.router.clone(),
            self.handle.clone(),
        ))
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
        let supervisor =
            self.configure_supervisor(Supervisor::background_only(self.handle.clone()));
        let pools = self
            .pools
            .iter()
            .filter(|(name, _)| queues_filter.is_none_or(|names| names.contains(name)))
            .map(|(_, pool)| pool.clone());
        Ok(supervisor.worker_pools(pools).run_until(signal).await)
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
        let supervisor =
            self.configure_supervisor(Supervisor::background_only(self.handle.clone()));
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
