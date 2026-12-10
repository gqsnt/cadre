//! Unified HTTP, worker, and cron application assembly.

use std::{
    any::{Any, TypeId, type_name},
    collections::{BTreeMap, HashMap, btree_map, hash_map},
    fmt,
    future::Future,
    io,
    sync::Arc,
    time::Duration,
};

use cadre_auth::{AuthBackend, PasswordHasher, PasswordHasherConfig, SignedUrlConfig};
use cadre_core::{Clock, Profile, PublicOrigin, SystemClock};
use cadre_data::CadreApp;
pub use cadre_data::StartupErrors;
use cadre_forms::{ErrorMapper, ErrorObserver, FlashErrorObserver, HtmlErrorRenderer};
use cadre_http::{HstsPolicy, RateLimiter};
use cadre_jobs::{
    CronConfig, CronScheduleBuilder, CronScheduler, DEFAULT_DRAIN_TIMEOUT, DelegatedAuthBackend,
    JobRegistry, JobRegistryBuilder, Queue, ShutdownReport, Supervisor, SupervisorHandle,
    WorkerConfig, WorkerPool,
};
use cadre_route::{Get, Mountable, Params, RouteTree, RouteUrl, Scope};
use jiff::{SignedDuration, Timestamp};
use toasty::Db;
use topcoat::router::{Listener, Router, RouterBuilder, TrustedProxies};

use crate::config::{Config, DEFAULT_BIND_ADDR};

fn positive_seconds(seconds: u64) -> Option<SignedDuration> {
    let seconds = i64::try_from(seconds).ok().filter(|&seconds| seconds > 0)?;
    Some(SignedDuration::from_secs(seconds))
}

#[derive(Clone)]
struct SharedClock(Arc<dyn Clock>);

impl Clock for SharedClock {
    fn now_utc(&self) -> Timestamp {
        self.0.now_utc()
    }

    fn monotonic(&self) -> Duration {
        self.0.monotonic()
    }
}

/// Configures the HTTP router and the background runtime before startup.
#[must_use]
pub struct AppBuilder {
    http: CadreApp<SharedClock>,
    config: Option<Config>,
    configured_signed_urls: Option<SignedUrlConfig>,
    jobs: JobRegistryBuilder,
    services: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
    queues: BTreeMap<&'static str, WorkerConfig>,
    errors: Vec<String>,
    cron: CronScheduleBuilder,
    cron_config: CronConfig,
    drain_timeout: Duration,
    readiness_grace: Duration,
    hsts_policy: HstsPolicy,
}

impl AppBuilder {
    /// Shares a clock across HTTP, the job registry, workers, and cron.
    pub fn clock(self, clock: impl Clock) -> Self {
        self.shared_clock(Arc::new(clock))
    }

    /// Installs an existing shared clock across HTTP, workers, and cron.
    pub fn shared_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.http = self.http.with_clock(SharedClock(clock));
        self
    }

    /// Installs a typed service for HTTP handlers and job handlers.
    ///
    /// Services that share mutable state should hold that state in a shared handle.
    /// Duplicate types are reported at build time.
    pub fn service<T: Clone + Send + Sync + 'static>(mut self, service: T) -> Self {
        match self.services.entry(TypeId::of::<T>()) {
            hash_map::Entry::Vacant(entry) => {
                entry.insert(Arc::new(service.clone()));
                self.http = self.http.with(service);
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
    pub fn queue_with<Q: Queue>(mut self, mut config: WorkerConfig) -> Self {
        match self.queues.entry(Q::NAME) {
            btree_map::Entry::Vacant(entry) => {
                config.queue = Q::NAME.to_owned();
                entry.insert(config);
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

    /// Adds explicit schedules. Scheduling flash purge also registers its job on the default queue.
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
    pub fn public_origin(mut self, origin: PublicOrigin) -> Self {
        self.http = self.http.with_public_origin(origin);
        self
    }

    pub fn signed_urls(mut self, config: SignedUrlConfig) -> Self {
        self.configured_signed_urls = None;
        self.http = self.http.with_signed_urls(config);
        self
    }

    pub fn password_hasher(mut self, hasher: PasswordHasher) -> Self {
        self.http = self.http.with_password_hasher(hasher);
        self
    }

    pub fn rate_limiter(mut self, limiter: Arc<dyn RateLimiter>) -> Self {
        self.http = self.http.with_rate_limiter(limiter);
        self
    }

    pub fn hsts_policy(mut self, policy: HstsPolicy) -> Self {
        self.http = self.http.with_hsts_policy(policy);
        self.hsts_policy = policy;
        self
    }

    pub fn trusted_proxies(mut self, proxies: TrustedProxies) -> Self {
        self.http = self.http.with_trusted_proxies(proxies);
        self
    }

    pub fn cursor_key(mut self, key: [u8; 32]) -> Self {
        self.http = self.http.with_cursor_key(key);
        self
    }

    pub fn flash_key(mut self, key: [u8; 32]) -> Self {
        self.http = self.http.with_flash_key(key);
        self
    }

    pub fn flash_ttl(mut self, ttl: SignedDuration) -> Self {
        self.http = self.http.with_flash_ttl(ttl);
        self
    }

    pub fn flash_max_payload_bytes(mut self, max_bytes: usize) -> Self {
        self.http = self.http.with_flash_max_payload_bytes(max_bytes);
        self
    }

    pub fn flash_error_observer(mut self, observer: impl FlashErrorObserver) -> Self {
        self.http = self.http.with_flash_error_observer(observer);
        self
    }

    pub fn without_flash(mut self) -> Self {
        self.http = self.http.without_flash();
        self
    }

    pub fn error_mapper(mut self, mapper: impl ErrorMapper) -> Self {
        self.http = self.http.with_error_mapper(mapper);
        self
    }

    pub fn without_default_data_error_mapper(mut self) -> Self {
        self.http = self.http.without_default_data_error_mapper();
        self
    }

    pub fn html_error_renderer(mut self, renderer: impl HtmlErrorRenderer) -> Self {
        self.http = self.http.with_html_error_renderer(renderer);
        self
    }

    pub fn error_observer(mut self, observer: impl ErrorObserver) -> Self {
        self.http = self.http.with_error_observer(observer);
        self
    }

    pub fn html_unauthorized_redirect(mut self, login_url: RouteUrl<Get>) -> Self {
        self.http = self.http.with_html_unauthorized_redirect(login_url);
        self
    }

    #[track_caller]
    pub fn auth<B, F>(self, make_backend: F, cookie_base_name: &str) -> Self
    where
        B: AuthBackend,
        F: FnOnce(Db) -> B + 'static,
    {
        self.auth_ttl(make_backend, cookie_base_name, None)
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
        if let Some(config) = self.configured_signed_urls.take() {
            self.http = self.http.with_signed_urls(config);
        }
        self.http = self
            .http
            .with_auth_ttl(make_backend, cookie_base_name, session_ttl);
        self
    }

    /// Registers auth using the cookie base name and session TTL from the loaded configuration.
    pub fn auth_from_config<B, F>(mut self, make_backend: F) -> Self
    where
        B: AuthBackend,
        F: FnOnce(Db) -> B + 'static,
    {
        let Some(config) = &self.config else {
            self.errors
                .push("auth_from_config requires App::from_config_with_db".into());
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

    pub fn routes(mut self, routes: impl RouteTree + 'static) -> Self {
        self.http = self.http.routes(routes);
        self
    }

    pub fn mount(mut self, mountable: impl Mountable + 'static) -> Self {
        self.http = self.http.mount(mountable);
        self
    }

    pub fn verify_scope<P: Params>(mut self, scope: &Scope<P>) -> Self {
        self.http = self.http.verify_scope(scope);
        self
    }

    pub fn mount_raw(
        mut self,
        mount: impl FnOnce(RouterBuilder) -> RouterBuilder + 'static,
    ) -> Self {
        self.http = self.http.mount_raw(mount);
        self
    }

    pub fn startup_check(
        mut self,
        check: impl FnOnce(&Router, &mut Vec<String>) + 'static,
    ) -> Self {
        self.http = self.http.with_startup_check(check);
        self
    }

    /// Builds the router and background components, aggregating startup errors.
    pub fn build(self) -> Result<App, StartupErrors> {
        let Self {
            mut http,
            config,
            configured_signed_urls: _,
            jobs,
            services,
            queues,
            mut errors,
            cron,
            cron_config,
            drain_timeout,
            readiness_grace,
            hsts_policy,
        } = self;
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
        let profile = http.profile();
        let clock = http.clock().0;
        let handle = SupervisorHandle::new();
        let mut pools = BTreeMap::new();
        let mut scheduler = None;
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
                for (queue, config) in queues {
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
                        schedules,
                        cron_config,
                    ) {
                        Ok(cron) => scheduler = Some(cron),
                        Err(err) => errors.push(format!("cron configuration: {err}")),
                    }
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
            profile,
            clock,
            handle,
            pools,
            scheduler,
            drain_timeout,
            readiness_grace,
            hsts_policy,
            jobs: registry.expect("successful startup requires a job registry"),
        })
    }

    /// Builds the application or panics with the startup diagnostics.
    #[track_caller]
    pub fn build_or_panic(self) -> App {
        self.build().unwrap_or_else(|err| panic!("{err}"))
    }
}

/// A built Cadre application with a shared HTTP router, job registry, and shutdown handle.
///
/// Each serving mode consumes the application because supervisor shutdown is one-shot.
pub struct App {
    router: Router,
    config: Option<Config>,
    db: Db,
    profile: Profile,
    clock: Arc<dyn Clock>,
    jobs: JobRegistry,
    handle: SupervisorHandle,
    pools: BTreeMap<&'static str, WorkerPool>,
    scheduler: Option<CronScheduler>,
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
        AppBuilder {
            http: CadreApp::new(db, profile).with_clock(SharedClock(Arc::new(SystemClock))),
            config: None,
            configured_signed_urls: None,
            jobs: JobRegistry::builder(),
            services: HashMap::new(),
            queues: BTreeMap::new(),
            errors: Vec::new(),
            cron: CronScheduleBuilder::new(),
            cron_config: CronConfig::default(),
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
            readiness_grace: Duration::ZERO,
            hsts_policy: HstsPolicy::Disabled,
        }
    }

    /// Starts an application from typed settings and an already connected database.
    pub fn from_config_with_db(config: Config, db: Db) -> AppBuilder {
        let mut builder = Self::builder(db, config.profile)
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
        let supervisor = self
            .configure_supervisor(Supervisor::with_handle(
                self.router.clone(),
                self.handle.clone(),
            ))
            .worker_pools(self.pools.into_values());
        let supervisor = match self.scheduler {
            Some(cron) => supervisor.cron(cron),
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
            .into_iter()
            .filter(|(name, _)| queues_filter.is_none_or(|names| names.contains(name)))
            .map(|(_, pool)| pool);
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
        let supervisor =
            self.configure_supervisor(Supervisor::background_only(self.handle.clone()));
        let cron = self.scheduler.ok_or_else(|| {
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
