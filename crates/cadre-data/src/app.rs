//! Unified, fail-closed application assembly ([`CadreApp`]) wiring `Data`, `ErrorLayer`,
//! `CookieLayer`, `Auth`, `Flash`, and `cadre-route` routes in guaranteed canonical Topcoat
//! LIFO order and running **all** startup verifications in one unskippable [`CadreApp::build`] call.
//!
//! Eliminates:
//! - Passing `db`, `profile`, and `clock` 3–4 separate times (preventing silent drift).
//! - Memorizing Topcoat's LIFO layer ordering (`ErrorLayer` → `Data` → `CookieLayer` → `Auth` → `Flash`).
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

use cadre_auth::{Auth, AuthBackend};
use cadre_core::{Clock, Profile, SystemClock};
use cadre_forms::{
    ErrorLayer, ErrorMapper, ErrorObserver, Flash, FlashErrorObserver, HtmlErrorRenderer,
};
use cadre_route::{
    Get, Mountable, RouteTree, RouteUrl, RouterBuilderExt, Scope, verify_route_conflicts,
};
use jiff::{SignedDuration, Timestamp};
use topcoat::{
    context::{ContextMap, Cx},
    cookie::CookieLayer,
    router::{Body, Layer, Next, Path, RouteFuture, Router, RouterBuilder},
};

use crate::{Data, DataErrorMapper, ToastyFlashStore};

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
    inserters: Vec<ServiceInserter>,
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
        map
    }

    fn handle<'cx>(&'cx self, cx: &'cx Cx, body: Body, next: Next<'cx>) -> RouteFuture<'cx> {
        next.run(cx, body)
    }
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

type MountStep = Box<dyn FnOnce(RouterBuilder) -> RouterBuilder>;
type VerifyStep = Box<dyn FnOnce(&Router, &mut Vec<String>)>;

/// Type-erased auth factory evaluated at [`CadreApp::build`] time so builder call order
/// (e.g. `.with_clock(...)` before vs. after `.with_auth(...)`) never matters.
type AuthFactory = Box<dyn FnOnce(toasty::Db, Profile, SharedClock) -> (MountStep, VerifyStep)>;

/// Fail-closed application builder sharing one `db`, one `profile`, and one `clock` across
/// `Data`, `ErrorLayer`, `Flash`, and `Auth`, mounting all layers in canonical order, and
/// running every startup check inside [`build`](Self::build) / [`build_or_panic`](Self::build_or_panic).
pub struct CadreApp<C: Clock + Clone = SystemClock> {
    db: toasty::Db,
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

    /// Replaces the shared [`Clock`] used consistently across `Data`, `Flash`, and `Auth`
    /// (may be called in any order relative to [`with_auth`](Self::with_auth)).
    #[must_use]
    pub fn with_clock<C2: Clock + Clone>(self, clock: C2) -> CadreApp<C2> {
        CadreApp {
            db: self.db,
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
            service_types: self.service_types,
            duplicate_services: self.duplicate_services,
            service_inserters: self.service_inserters,
            mount_steps: self.mount_steps,
            verify_steps: self.verify_steps,
        }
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
        self.auth = Some(Box::new(move |db, profile, shared_clock| {
            let backend = make_backend(db);
            let mut auth = Auth::new(backend, profile, &cookie_base).with_clock(shared_clock);
            if let Some(ttl) = session_ttl {
                auth = auth.with_session_ttl(ttl);
            }
            let auth_for_mount = auth.clone();
            let mount: MountStep = Box::new(move |builder| builder.layer(auth_for_mount.layer()));
            let verify: VerifyStep = Box::new(move |router, errors| {
                if let Err(err) = auth.verify_policies(router) {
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
        for dup in self.duplicate_services {
            errors.push(format!(
                "duplicate application service registered via `CadreApp::with`: `{dup}`"
            ));
        }

        let shared_clock = SharedClock(Arc::new(self.clock));

        // 1. Configure Data with shared db + clock + optional explicit cursor key.
        let mut data = Data::new(self.db.clone()).with_clock(shared_clock.clone());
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
        //    - Pathless (last registered = outermost): AppServices -> Data -> ErrorLayer
        //    - Some("/") (last registered = outermost): Flash -> Auth -> CookieLayer
        let mut builder = Router::builder();
        if !self.service_inserters.is_empty() {
            builder = builder.layer(AppServicesLayer {
                inserters: self.service_inserters,
            });
        }
        builder = builder.mount(&data);
        builder = builder.mount(&error_layer);

        let needs_cookies = flash.is_some() || self.auth.is_some();
        if let Some(ref flash) = flash {
            builder = builder.mount(flash);
        }
        let auth_verifier = if let Some(make_auth) = self.auth.take() {
            let (mount_auth, verify_auth) = make_auth(self.db.clone(), self.profile, shared_clock);
            builder = mount_auth(builder);
            Some(verify_auth)
        } else {
            None
        };
        if needs_cookies {
            builder = builder.layer(CookieLayer::new());
        }

        for step in self.mount_steps {
            builder = step(builder);
        }

        let router = builder.build();

        // 5. Run ALL startup verifications and aggregate every violation.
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
