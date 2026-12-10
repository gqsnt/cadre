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

use cadre_auth::{AuthBackend, PasswordHasher, SignedUrlConfig};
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

    /// Declares a queue with the default worker settings.
    pub fn queue<Q: Queue>(self) -> Self {
        self.queue_with::<Q>(WorkerConfig::default())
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
    pub fn auth<B, F>(mut self, make_backend: F, cookie_base_name: &str) -> Self
    where
        B: AuthBackend,
        F: FnOnce(Db) -> B + 'static,
    {
        self.http = self.http.with_auth(make_backend, cookie_base_name);
        self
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
        self.http = self
            .http
            .with_auth_ttl(make_backend, cookie_base_name, session_ttl);
        self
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
                if !schedules.is_empty() {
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
