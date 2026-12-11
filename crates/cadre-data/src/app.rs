//! Unified, fail-closed application assembly ([`CadreApp`]) wiring `Data`, `ErrorLayer`,
//! `CookieLayer`, `Auth`, `Flash`, and `cadre-route` routes in guaranteed canonical Topcoat
//! LIFO order and running **all** startup verifications in one unskippable [`CadreApp::build`] call.
//!
//! Eliminates:
//! - Passing `db`, `profile`, and `clock` 3–4 separate times (preventing silent drift).
//! - Memorizing Topcoat's LIFO layer ordering across request and response policies.
//! - Forgetting any of the startup checks (`models`, `Production` keys, `mounted endpoints`,
//!   `route conflicts`, `policies`, `formats`, `flash`).
//! - Mounting `Flash` without `Auth` (missing `CookieLayer`).
//!
//! Individual crates remain usable standalone, and [`CadreApp::mount_raw`] preserves a direct
//! escape hatch to raw Topcoat `RouterBuilder` layers, layouts, and routes.

use std::{
    any::{TypeId, type_name},
    collections::HashSet,
    fmt,
    sync::Arc,
    time::Duration,
};

use cadre_auth::{Auth, AuthBackend, Guard, PasswordHasher, RoutePolicy, SignedUrlConfig};
use cadre_core::{Clock, Profile, PublicOrigin, SystemClock};
use cadre_forms::{
    ErrorLayer, ErrorMapper, ErrorObserver, Flash, FlashErrorObserver, HtmlErrorRenderer,
    IntoProblem,
};
use cadre_http::{
    CorsLayer, HeadersLayer, HstsPolicy, LimitLayer, LocalRateLimiter, PreAuthLimitLayer,
    RateLimiter, RuntimeUpgradeOriginLayer, TraceLayer, finalize_response_with_hsts,
    verify_and_register_cors,
};
use cadre_route::{
    Get, Mountable, RouteTree, RouteUrl, RouterBuilderExt, Scope, verify_route_conflicts,
};
use jiff::{SignedDuration, Timestamp};
use topcoat::{
    context::{ContextMap, Cx, try_context},
    cookie::CookieLayer,
    router::{Body, Layer, Next, Path, RouteFuture, Router, RouterBuilder, TrustedProxies},
};

use crate::{Data, DataErrorMapper, Database, ToastyFlashStore};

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

type ServiceInserter = Box<dyn Fn(&mut ContextMap) + Send + Sync>;

struct AppServicesLayer {
    profile: Profile,
    inserters: Vec<ServiceInserter>,
    limiter: Arc<dyn RateLimiter>,
}

impl Layer for AppServicesLayer {
    fn path(&self) -> Option<&Path> {
        None
    }

    fn context(&self) -> ContextMap {
        let mut map = ContextMap::new();
        for insert in &self.inserters {
            insert(&mut map);
        }
        map.insert(self.profile);
        map.insert(self.limiter.clone());
        map
    }

    fn handle<'cx>(&'cx self, cx: &'cx Cx, body: Body, next: Next<'cx>) -> RouteFuture<'cx> {
        next.run(cx, body)
    }
}

struct HstsLayer(HstsPolicy);

impl Layer for HstsLayer {
    fn path(&self) -> Option<&Path> {
        None
    }

    fn handle<'cx>(&'cx self, cx: &'cx Cx, body: Body, next: Next<'cx>) -> RouteFuture<'cx> {
        Box::pin(async move {
            let mut response = next.run(cx, body).await?;
            finalize_response_with_hsts(&mut response, Profile::Production, self.0);
            Ok(response)
        })
    }
}

/// Borrows the configured public origin, if present in the request context.
#[must_use]
pub fn public_origin(cx: &Cx) -> Option<&PublicOrigin> {
    try_context(cx)
}

/// Borrows the configured password hasher, if present in the request context.
#[must_use]
pub fn password_hasher(cx: &Cx) -> Option<&PasswordHasher> {
    try_context(cx)
}

/// Borrows the shared limiter. CadreApp supplies a local limiter by default.
#[must_use]
pub fn rate_limiter(cx: &Cx) -> Option<&Arc<dyn RateLimiter>> {
    try_context(cx)
}

/// Aggregated startup verification errors returned by [`CadreApp::build`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupErrors {
    errors: Vec<String>,
}

impl StartupErrors {
    /// Every startup violation detected across models, keys, routes, policies, formats, and flash.
    #[must_use]
    pub fn errors(&self) -> &[String] {
        &self.errors
    }
}

impl fmt::Display for StartupErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "CadreApp startup verification failed with {} error(s):",
            self.errors.len()
        )?;
        for err in &self.errors {
            writeln!(f, "  - {err}")?;
        }
        Ok(())
    }
}

impl std::error::Error for StartupErrors {}

impl From<Vec<String>> for StartupErrors {
    fn from(errors: Vec<String>) -> Self {
        Self { errors }
    }
}

type MountStep = Box<dyn FnOnce(RouterBuilder) -> RouterBuilder>;
type VerifyStep = Box<dyn FnOnce(&Router, &mut Vec<String>)>;
type DatabaseStep = Box<dyn FnOnce(Data) -> Data>;

/// Type-erased auth factory evaluated at [`CadreApp::build`] time so builder call order
/// (e.g. `.with_clock(...)` before vs. after `.with_auth(...)`) never matters.
type AuthFactory = Box<
    dyn FnOnce(
        toasty::Db,
        Profile,
        SharedClock,
        Option<SignedUrlConfig>,
    ) -> (MountStep, VerifyStep),
>;

/// Fail-closed application builder sharing one `db`, one `profile`, and one `clock` across
/// `Data`, `ErrorLayer`, `Flash`, and `Auth`, mounting all layers in canonical order, and
/// running every startup check inside [`build`](Self::build) / [`build_or_panic`](Self::build_or_panic).
pub struct CadreApp<C: Clock + Clone = SystemClock> {
    db: toasty::Db,
    database_steps: Vec<DatabaseStep>,
    profile: Profile,
    clock: C,
    cursor_key: Option<[u8; 32]>,
    flash_enabled: bool,
    flash_key: Option<[u8; 32]>,
    flash_ttl: Option<SignedDuration>,
    flash_max_payload_bytes: Option<usize>,
    flash_observer: Option<Box<dyn FnOnce(Flash) -> Flash>>,
    error_layer: ErrorLayer,
    default_data_error_mapper: bool,
    auth: Option<AuthFactory>,
    public_origin: Option<PublicOrigin>,
    signed_urls: Option<SignedUrlConfig>,
    password_hasher: Option<PasswordHasher>,
    rate_limiter: Option<Arc<dyn RateLimiter>>,
    hsts_policy: HstsPolicy,
    trusted_proxies: Option<TrustedProxies>,
    service_types: HashSet<TypeId>,
    duplicate_services: Vec<&'static str>,
    service_inserters: Vec<ServiceInserter>,
    mount_steps: Vec<MountStep>,
    verify_steps: Vec<VerifyStep>,
}

impl CadreApp<SystemClock> {
    /// Starts a new [`CadreApp`] with one `toasty::Db`, one explicit [`Profile`] (no `Default`),
    /// [`SystemClock`], `Flash` enabled by default over [`ToastyFlashStore`], and built-in
    /// [`DataErrorMapper`] appended after any custom application error mappers.
    #[must_use]
    pub fn new(db: toasty::Db, profile: Profile) -> Self {
        Self {
            db,
            database_steps: Vec::new(),
            profile,
            clock: SystemClock,
            cursor_key: None,
            flash_enabled: true,
            flash_key: None,
            flash_ttl: None,
            flash_max_payload_bytes: None,
            flash_observer: None,
            error_layer: ErrorLayer::new(profile),
            default_data_error_mapper: true,
            auth: None,
            public_origin: None,
            signed_urls: None,
            password_hasher: None,
            rate_limiter: None,
            hsts_policy: HstsPolicy::Disabled,
            trusted_proxies: None,
            service_types: HashSet::new(),
            duplicate_services: Vec::new(),
            service_inserters: Vec::new(),
            mount_steps: Vec::new(),
            verify_steps: Vec::new(),
        }
    }
}

impl<C: Clock + Clone> CadreApp<C> {
    /// Returns a clone of the shared `toasty::Db` handle configured on this app.
    #[must_use]
    pub fn db(&self) -> toasty::Db {
        self.db.clone()
    }

    /// Registers a database handle for typed access through the request context.
    #[must_use]
    pub fn with_database<D: Database>(mut self, db: toasty::Db) -> Self {
        self.database_steps
            .push(Box::new(move |data| data.with_database::<D>(db)));
        self
    }

    /// Returns the explicit [`Profile`] configured on this app.
    #[must_use]
    pub fn profile(&self) -> Profile {
        self.profile
    }

    /// Returns a clone of the shared [`Clock`] configured on this app.
    #[must_use]
    pub fn clock(&self) -> C {
        self.clock.clone()
    }

    /// Registers a typed application service value into Topcoat's router context, readable in
    /// handlers and layers via `topcoat::context::context::<T>(cx)` / `try_context::<T>(cx)`.
    ///
    /// Registering the same concrete type `T` twice is reported as a startup error in
    /// [`build`](Self::build) instead of silently overwriting the first value.
    #[must_use]
    pub fn with<T: Clone + Send + Sync + 'static>(mut self, service: T) -> Self {
        let tid = TypeId::of::<T>();
        if !self.service_types.insert(tid) {
            self.duplicate_services.push(type_name::<T>());
        } else {
            self.service_inserters.push(Box::new(move |map| {
                map.insert(service.clone());
            }));
        }
        self
    }

    /// Registers an additional startup verification step executed during [`build`](Self::build).
    #[must_use]
    pub fn with_startup_check(
        mut self,
        check: impl FnOnce(&Router, &mut Vec<String>) + 'static,
    ) -> Self {
        self.verify_steps.push(Box::new(check));
        self
    }

    /// Replaces the shared [`Clock`] used by Data, Flash, Auth, and the default rate limiter
    /// (may be called in any order relative to [`with_auth`](Self::with_auth)).
    #[must_use]
    pub fn with_clock<C2: Clock + Clone>(self, clock: C2) -> CadreApp<C2> {
        CadreApp {
            db: self.db,
            database_steps: self.database_steps,
            profile: self.profile,
            clock,
            cursor_key: self.cursor_key,
            flash_enabled: self.flash_enabled,
            flash_key: self.flash_key,
            flash_ttl: self.flash_ttl,
            flash_max_payload_bytes: self.flash_max_payload_bytes,
            flash_observer: self.flash_observer,
            error_layer: self.error_layer,
            default_data_error_mapper: self.default_data_error_mapper,
            auth: self.auth,
            public_origin: self.public_origin,
            signed_urls: self.signed_urls,
            password_hasher: self.password_hasher,
            rate_limiter: self.rate_limiter,
            hsts_policy: self.hsts_policy,
            trusted_proxies: self.trusted_proxies,
            service_types: self.service_types,
            duplicate_services: self.duplicate_services,
            service_inserters: self.service_inserters,
            mount_steps: self.mount_steps,
            verify_steps: self.verify_steps,
        }
    }

    /// Configures the public origin used for runtime upgrade checks. Production requires HTTPS.
    #[must_use]
    pub fn with_public_origin(mut self, origin: PublicOrigin) -> Self {
        self.public_origin = Some(origin);
        self
    }

    /// Configures signing and verification for signed routes when auth is enabled.
    #[must_use]
    pub fn with_signed_urls(mut self, config: SignedUrlConfig) -> Self {
        self.signed_urls = Some(config);
        self
    }

    /// Makes a password hasher available to request handlers.
    #[must_use]
    pub fn with_password_hasher(mut self, hasher: PasswordHasher) -> Self {
        self.password_hasher = Some(hasher);
        self
    }

    /// Replaces the default clock-backed local limiter for both request admission layers.
    #[must_use]
    pub fn with_rate_limiter(mut self, limiter: Arc<dyn RateLimiter>) -> Self {
        self.rate_limiter = Some(limiter);
        self
    }

    /// Configures optional HSTS for responses passing through CadreApp's production stack.
    #[must_use]
    pub fn with_hsts_policy(mut self, policy: HstsPolicy) -> Self {
        self.hsts_policy = policy;
        self
    }

    /// Configures the proxies Topcoat trusts to report a client's IP address.
    #[must_use]
    pub fn with_trusted_proxies(mut self, proxies: TrustedProxies) -> Self {
        self.trusted_proxies = Some(proxies);
        self
    }

    /// Configures an explicit persistent 32-byte cursor HMAC key (required in `Profile::Production`).
    #[must_use]
    pub fn with_cursor_key(mut self, key: [u8; 32]) -> Self {
        self.cursor_key = Some(key);
        self
    }

    /// Configures an explicit persistent 32-byte flash/guest HMAC key (required in `Profile::Production`
    /// unless [`without_flash`](Self::without_flash) is called).
    #[must_use]
    pub fn with_flash_key(mut self, key: [u8; 32]) -> Self {
        self.flash_key = Some(key);
        self
    }

    /// Overrides the flash entry TTL (default 5 minutes).
    #[must_use]
    pub fn with_flash_ttl(mut self, ttl: SignedDuration) -> Self {
        self.flash_ttl = Some(ttl);
        self
    }

    /// Overrides the maximum serialized flash payload size in bytes (default 32 KiB).
    #[must_use]
    pub fn with_flash_max_payload_bytes(mut self, max_bytes: usize) -> Self {
        self.flash_max_payload_bytes = Some(max_bytes);
        self
    }

    /// Installs a custom [`FlashErrorObserver`] for fail-open `GET` flash store errors.
    #[must_use]
    pub fn with_flash_error_observer<O: FlashErrorObserver>(mut self, observer: O) -> Self {
        self.flash_observer = Some(Box::new(move |f| f.with_error_observer(observer)));
        self
    }

    /// Disables the built-in `Flash` layer (for pure JSON APIs that never use PRG flash).
    #[must_use]
    pub fn without_flash(mut self) -> Self {
        self.flash_enabled = false;
        self
    }

    /// Appends a custom application [`ErrorMapper`] (tried in registration order before
    /// built-in [`DataErrorMapper`] and default `400`/`401`/`403`/`404` responses).
    #[must_use]
    pub fn with_error_mapper<M: ErrorMapper>(mut self, mapper: M) -> Self {
        self.error_layer = self.error_layer.with_mapper(mapper);
        self
    }

    /// Appends a mapper for the application error type `E`.
    #[must_use]
    pub fn with_error_type<E: IntoProblem>(mut self) -> Self {
        self.error_layer = self.error_layer.with_problem_type::<E>();
        self
    }

    /// Disables automatically appending [`DataErrorMapper`] to `ErrorLayer`.
    #[must_use]
    pub fn without_default_data_error_mapper(mut self) -> Self {
        self.default_data_error_mapper = false;
        self
    }

    /// Installs a custom [`HtmlErrorRenderer`] on `ErrorLayer`.
    #[must_use]
    pub fn with_html_error_renderer<R: HtmlErrorRenderer>(mut self, renderer: R) -> Self {
        self.error_layer = self.error_layer.with_html_renderer(renderer);
        self
    }

    /// Installs a custom [`ErrorObserver`] for `5xx` correlation-ID telemetry on `ErrorLayer`.
    #[must_use]
    pub fn with_error_observer<O: ErrorObserver>(mut self, observer: O) -> Self {
        self.error_layer = self.error_layer.with_observer(observer);
        self
    }

    /// Redirects unauthenticated HTML `GET`/`HEAD` requests (`401`) to a typed login [`RouteUrl<Get>`].
    #[must_use]
    pub fn with_html_unauthorized_redirect(mut self, login_url: RouteUrl<Get>) -> Self {
        self.error_layer = self.error_layer.with_html_unauthorized_redirect(login_url);
        self
    }

    /// Configures `cadre-auth` using the app's shared `db`, `profile`, and `clock` (with default
    /// 24-hour session TTL), mounting `AuthLayer` in guaranteed canonical order and verifying
    /// every route policy inside [`build`](Self::build).
    #[must_use]
    #[track_caller]
    pub fn with_auth<B, F>(self, make_backend: F, cookie_base_name: &str) -> Self
    where
        B: AuthBackend,
        F: FnOnce(toasty::Db) -> B + 'static,
    {
        self.with_auth_ttl(make_backend, cookie_base_name, None)
    }

    /// Configures `cadre-auth` with an explicit default session TTL override.
    #[must_use]
    #[track_caller]
    pub fn with_auth_ttl<B, F>(
        mut self,
        make_backend: F,
        cookie_base_name: &str,
        session_ttl: Option<SignedDuration>,
    ) -> Self
    where
        B: AuthBackend,
        F: FnOnce(toasty::Db) -> B + 'static,
    {
        // Validate cookie base name eagerly at the caller's line.
        let _ = self.profile.cookie_name(cookie_base_name);
        if let Some(ttl) = session_ttl {
            assert!(
                ttl > SignedDuration::ZERO,
                "session TTL must be positive (got {ttl})"
            );
        }
        let cookie_base = cookie_base_name.to_owned();
        self.auth = Some(Box::new(move |db, profile, shared_clock, signed_urls| {
            let backend = make_backend(db);
            let mut auth = Auth::new(backend, profile, &cookie_base).with_clock(shared_clock);
            if let Some(ttl) = session_ttl {
                auth = auth.with_session_ttl(ttl);
            }
            if let Some(config) = signed_urls {
                auth = auth.with_signed_urls(config);
            }
            let auth_for_mount = auth.clone();
            let mount: MountStep = Box::new(move |builder| builder.layer(auth_for_mount.layer()));
            let verify: VerifyStep = Box::new(move |router, errors| {
                for err in [
                    auth.verify_policies(router),
                    cadre_auth::verify_guest_csrf_routes(router),
                ]
                .into_iter()
                .filter_map(std::result::Result::err)
                {
                    for e in err.errors() {
                        errors.push(e.to_string());
                    }
                }
            });
            (mount, verify)
        }));
        self
    }

    /// Mounts a [`RouteTree`] and automatically registers its root [`Scope`] for unmounted
    /// endpoint verification inside [`build`](Self::build).
    #[must_use]
    pub fn routes<R: RouteTree + 'static>(mut self, routes: R) -> Self {
        let root = routes.root_scope().clone();
        self.mount_steps.push(Box::new(move |b| b.mount(routes)));
        self.verify_steps.push(Box::new(move |router, errors| {
            if let Err(err) = root.verify_mounted(router) {
                for ep in err.endpoints() {
                    errors.push(format!("unmounted endpoint: {ep}"));
                }
            }
        }));
        self
    }

    /// Mounts any [`Mountable`] routes or subrouters without a [`RouteTree`] impl (pair with
    /// [`verify_scope`](Self::verify_scope) if built from a `cadre-route` [`Scope`]).
    #[must_use]
    pub fn mount<M: Mountable + 'static>(mut self, mountable: M) -> Self {
        self.mount_steps.push(Box::new(move |b| b.mount(mountable)));
        self
    }

    /// Registers an additional `cadre-route` [`Scope`] for unmounted-endpoint verification.
    #[must_use]
    pub fn verify_scope<P: cadre_route::Params>(mut self, scope: &Scope<P>) -> Self {
        let scope = scope.clone();
        self.verify_steps.push(Box::new(move |router, errors| {
            if let Err(err) = scope.verify_mounted(router) {
                for ep in err.endpoints() {
                    errors.push(format!("unmounted endpoint: {ep}"));
                }
            }
        }));
        self
    }

    /// Explicit escape hatch to apply custom raw Topcoat `RouterBuilder` calls (custom layers,
    /// layouts, health/asset routes, etc.) while keeping Cadre's canonical core stack and checks.
    #[must_use]
    pub fn mount_raw(mut self, f: impl FnOnce(RouterBuilder) -> RouterBuilder + 'static) -> Self {
        self.mount_steps.push(Box::new(f));
        self
    }

    /// Builds the Topcoat [`Router`] in guaranteed canonical layer order and runs **all** startup
    /// verifications (framework models, Production keys, unmounted endpoints, route conflicts,
    /// route policies, route formats, and flash configuration), returning aggregated errors.
    pub fn build(mut self) -> std::result::Result<Router, StartupErrors> {
        let mut errors = Vec::new();
        if let Some(origin) = &self.public_origin
            && let Err(err) = origin.validate_for_profile(self.profile)
        {
            errors.push(format!("invalid public origin: {err}"));
        }
        if self.profile == Profile::Production && self.public_origin.is_none() {
            errors.push(
                "Production requires an HTTPS public origin via CadreApp::with_public_origin"
                    .into(),
            );
        }
        if self.signed_urls.is_some() && self.auth.is_none() {
            errors.push("CadreApp::with_signed_urls requires CadreApp::with_auth".into());
        }

        let limiter = self.rate_limiter.take();
        let origin = self.public_origin.take();
        if let Some(ref origin) = origin {
            self = self.with(origin.clone());
        }
        if let Some(hasher) = self.password_hasher.take() {
            self = self.with(hasher);
        }
        let profile = self.profile;
        let hsts = self.hsts_policy;
        let mut builder = Router::builder();
        if let Some(proxies) = self.trusted_proxies.take() {
            builder = builder.trusted_proxies(proxies);
        }

        let shared_clock = SharedClock(Arc::new(self.clock));
        let limiter =
            limiter.unwrap_or_else(|| Arc::new(LocalRateLimiter::new(shared_clock.0.clone())));
        for dup in self.duplicate_services {
            errors.push(format!(
                "duplicate application service registered via `CadreApp::with`: `{dup}`"
            ));
        }

        // 1. Configure Data with shared db + clock + optional explicit cursor key.
        let mut data = Data::new(self.db.clone()).with_clock(shared_clock.clone());
        for register in self.database_steps {
            data = register(data);
        }
        if let Some(key) = self.cursor_key {
            data = data.with_cursor_key(key);
        }
        if let Err(err) = data.verify_for_profile(self.profile) {
            errors.push(err.to_string());
        }

        // 2. Configure Flash (if enabled) with shared db + profile + clock + optional explicit key.
        let flash = if self.flash_enabled {
            let mut f = Flash::new(ToastyFlashStore::new(self.db.clone()), self.profile)
                .with_clock(shared_clock.clone());
            if let Some(key) = self.flash_key {
                f = f.with_key(key);
            }
            if let Some(ttl) = self.flash_ttl {
                f = f.with_ttl(ttl);
            }
            if let Some(max_bytes) = self.flash_max_payload_bytes {
                f = f.with_max_payload_bytes(max_bytes);
            }
            if let Some(apply_obs) = self.flash_observer.take() {
                f = apply_obs(f);
            }
            Some(f)
        } else {
            None
        };

        // 3. Finalize ErrorLayer (appending built-in DataErrorMapper last if enabled).
        let error_layer = if self.default_data_error_mapper {
            self.error_layer.with_mapper(DataErrorMapper)
        } else {
            self.error_layer
        };

        // 4. Mount layers in guaranteed canonical Topcoat LIFO order:
        builder = builder
            .layer(AppServicesLayer {
                profile,
                inserters: self.service_inserters,
                limiter: limiter.clone(),
            })
            .mount(&data)
            .mount(&error_layer);
        if profile == Profile::Production && hsts != HstsPolicy::Disabled {
            // Apply HSTS before HeadersLayer attaches the marker needed by the host.
            builder = builder.layer(HstsLayer(hsts));
        }
        builder = builder.layer(HeadersLayer::new());

        let needs_cookies = flash.is_some() || self.auth.is_some();
        if let Some(ref flash) = flash {
            builder = builder.mount(flash);
        }
        builder = builder.layer(LimitLayer::new(limiter.clone()));
        let auth_enabled = self.auth.is_some();
        let auth_verifier = if let Some(make_auth) = self.auth.take() {
            let (mount_auth, verify_auth) =
                make_auth(self.db.clone(), profile, shared_clock, self.signed_urls);
            builder = mount_auth(builder);
            Some(verify_auth)
        } else {
            None
        };
        builder = builder.layer(PreAuthLimitLayer::new(limiter));
        if needs_cookies {
            builder = builder.layer(CookieLayer::new());
        }

        let cors = CorsLayer::default();
        builder = builder.layer(cors.clone());
        for step in self.mount_steps {
            builder = step(builder);
        }
        // The last pathless layer runs first and gates upgrades before the runtime.
        let router = builder
            .layer(TraceLayer::new())
            .layer(
                origin
                    .map(RuntimeUpgradeOriginLayer::new)
                    .unwrap_or_default(),
            )
            .build();

        // 5. Run ALL startup verifications and aggregate every violation.
        verify_and_register_cors(
            &router,
            &cors,
            |route| {
                route.context().get::<RoutePolicy>().is_some_and(|policy| {
                    policy.route_id() == route.id() && policy.guard() == Guard::Bearer
                })
            },
            &mut errors,
        );
        for verify in self.verify_steps {
            verify(&router, &mut errors);
        }
        if let Err(conflicts) = verify_route_conflicts(&router) {
            for c in conflicts.conflicts() {
                errors.push(c.to_string());
            }
        }
        if let Some(verify_auth) = auth_verifier {
            verify_auth(&router, &mut errors);
        }
        let mut route_errors = Vec::new();
        for route in router.routes() {
            let path = route.path().as_str();
            let context = route.context();
            if !auth_enabled && context.get::<RoutePolicy>().is_some() {
                route_errors.push(format!(
                    "protected route `{path}` requires authentication; configure App auth"
                ));
            }
            if context.get::<cadre_http::WebhookResolver>().is_some()
                && context.get::<cadre_http::WebhookVerifier>().is_some()
            {
                route_errors.push(format!("route `{path}` has both webhook and webhook_from"));
            }
        }
        route_errors.sort();
        errors.extend(route_errors);
        if let Err(fmt_errs) = error_layer.verify_formats(&router) {
            for e in fmt_errs.errors() {
                errors.push(e.to_string());
            }
        }
        if let Some(ref flash) = flash
            && let Err(err) = flash.verify(&router)
        {
            errors.push(err.to_string());
        }

        if errors.is_empty() {
            Ok(router)
        } else {
            Err(StartupErrors { errors })
        }
    }

    /// Calls [`build`](Self::build) and panics with the complete formatted list of startup errors
    /// if any invariant fails.
    ///
    /// # Panics
    ///
    /// Panics if any startup verification fails.
    #[track_caller]
    pub fn build_or_panic(self) -> Router {
        match self.build() {
            Ok(router) => router,
            Err(err) => panic!("{err}"),
        }
    }
}
