//! Deny-by-default route protection policies (`Guard`, `Access`, `TenantScope`, `RoutePolicy`),
//! fluent `.protected(...)` binding extension, and startup policy verification.

use std::{
    any::{Any, TypeId, type_name},
    fmt,
    sync::Arc,
};

use cadre_core::{Format, LeafSecurityClass, WwwAuthenticate};
use cadre_route::{
    Endpoint, MethodMarker, Mountable, PageBinding, ParamSegment, Params, RouteBinding, Scope,
};
use topcoat::{
    Error, Result,
    context::{Cx, try_context},
    router::{Methods, Path, PathBuf, RouteId, Router, RouterBuilder},
};

use crate::signed::supports_method;

/// Private context marker inserted ONLY by `AuthLayer` after all admission checks pass for a
/// specific matched `RouteId`. Verified by `.protected(...)`'s per-route pre-check so deleting
/// `.mount(&auth)` fails closed with `500` before any handler or layout executes.
#[derive(Clone, Copy)]
pub(crate) struct AuthAdmitted(pub(crate) RouteId);

/// Private layer-context marker attached by `AuthLayer::context()` so `Auth::verify_policies`
/// fails at startup if `.mount(&auth)` (or `.layer(auth.layer())`) was omitted.
#[derive(Clone, Copy)]
pub(crate) struct AuthLayerMounted {
    pub(crate) signed_urls_configured: bool,
}

/// Explicit credential transport for a route.
///
/// Format never chooses a guard, and `cadre-auth` never falls back from one
/// transport to another (e.g. a session cookie sent to `Guard::Bearer` is ignored).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Guard {
    /// No session or bearer credential is read. Supports public and signed URL access.
    None,
    /// Session cookie transport (`__Host-*` in `Production`/`Test`, `cadre_dev_*` in `Development`).
    /// Unsafe HTTP methods (`POST`/`PUT`/`PATCH`/`DELETE`) require CSRF evidence.
    Session,
    /// `Authorization: Bearer <token>` transport. No ambient-authority CSRF check.
    Bearer,
}

type TenantExtractFn = Arc<dyn Fn(&Cx) -> Result<Box<dyn Any + Send + Sync>> + Send + Sync>;

/// Erased handle to a tenant-parameterized [`Scope<(T,)>`], capturing strict
/// wire decoding (`Scope::extract_prefix`), the prefix [`PathBuf`], and the
/// tenant key's [`TypeId`] for startup verification.
#[derive(Clone)]
pub struct TenantScope {
    type_id: TypeId,
    type_label: &'static str,
    prefix: PathBuf,
    extract: TenantExtractFn,
}

impl fmt::Debug for TenantScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TenantScope")
            .field("prefix", &self.display_prefix())
            .field("tenant_type", &self.type_label)
            .finish()
    }
}

impl TenantScope {
    /// Builds a `TenantScope` from any 1-capture `cadre-route` prefix scope (e.g. `/orgs/{org_id}`).
    #[must_use]
    pub fn new<T: ParamSegment>(scope: &Scope<(T,)>) -> Self {
        let owned = scope.clone();
        let prefix = owned.path().to_owned();
        Self {
            type_id: TypeId::of::<T>(),
            type_label: type_name::<T>(),
            prefix,
            extract: Arc::new(move |cx| {
                let id: T = owned.extract_prefix(cx)?;
                Ok(Box::new(id))
            }),
        }
    }

    pub(crate) fn type_id(&self) -> TypeId {
        self.type_id
    }

    pub(crate) fn type_label(&self) -> &'static str {
        self.type_label
    }

    pub(crate) fn prefix(&self) -> &Path {
        &self.prefix
    }

    pub(crate) fn display_prefix(&self) -> &str {
        let s = self.prefix.as_str();
        if s.is_empty() { "/" } else { s }
    }

    pub(crate) fn extract_typed<T: 'static>(&self, cx: &Cx) -> Result<T> {
        let boxed = (self.extract)(cx)?;
        boxed.downcast::<T>().map(|b| *b).map_err(|_| {
            topcoat::Error::msg(format!(
                "tenant type mismatch on prefix `{}`: policy registered `{}`, backend expects `{}`",
                self.display_prefix(),
                self.type_label,
                type_name::<T>(),
            ))
        })
    }
}

/// Access requirement enforced by `AuthLayer` on every matched route.
#[derive(Debug, Clone)]
pub enum Access {
    /// Explicitly public (guest allowed; credential still resolved if `guard != Guard::None`).
    Public,
    /// Requires a valid authenticated principal under the route's `Guard` (`401` if absent).
    Authenticated,
    /// Requires an authenticated principal **and** active membership in the decoded tenant
    /// (`401` if unauthenticated, `404` if not a member so tenant existence is never leaked).
    Tenant(TenantScope),
    /// Requires a valid signature for the stable leaf name on a GET or HEAD request.
    SignedUrl { leaf_name: &'static str },
}

impl Access {
    /// Convenience constructor for [`Access::Tenant`] cloning a [`TenantScope`].
    #[must_use]
    pub fn tenant(scope: &TenantScope) -> Self {
        Self::Tenant(scope.clone())
    }

    #[must_use]
    pub const fn signed_url(leaf_name: &'static str) -> Self {
        Self::SignedUrl { leaf_name }
    }
}

type CapturePrecheckFn = Arc<dyn Fn(&Cx) -> Result<()> + Send + Sync>;

/// Non-generic route protection metadata stored in Topcoat's per-route `ContextMap`.
///
/// Built via [`BindingPolicyExt::protected`] so `route_id`, `is_safe`, and the
/// strict capture precheck always match the mounted [`Endpoint`] by construction.
#[derive(Clone)]
pub struct RoutePolicy {
    route_id: RouteId,
    guard: Guard,
    access: Access,
    is_safe: bool,
    precheck_captures: CapturePrecheckFn,
}

impl fmt::Debug for RoutePolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoutePolicy")
            .field("route_id", &self.route_id)
            .field("guard", &self.guard)
            .field("access", &self.access)
            .field("is_safe", &self.is_safe)
            .finish()
    }
}

impl RoutePolicy {
    pub(crate) fn for_endpoint<M: MethodMarker, P: Params>(
        endpoint: &Endpoint<M, P>,
        guard: Guard,
        access: Access,
    ) -> Self {
        let ep = endpoint.clone();
        Self {
            route_id: endpoint.id(),
            guard,
            access,
            is_safe: M::IS_SAFE,
            precheck_captures: Arc::new(move |cx| ep.extract(cx).map(|_| ())),
        }
    }

    #[must_use]
    pub fn route_id(&self) -> RouteId {
        self.route_id
    }

    #[must_use]
    pub fn guard(&self) -> Guard {
        self.guard
    }

    #[must_use]
    pub fn access(&self) -> &Access {
        &self.access
    }

    #[must_use]
    pub const fn is_safe(&self) -> bool {
        self.is_safe
    }

    pub(crate) fn precheck_captures(&self, cx: &Cx) -> Result<()> {
        (self.precheck_captures)(cx)
    }

    fn security_class(&self) -> LeafSecurityClass {
        match (self.guard, &self.access) {
            (_, Access::SignedUrl { .. }) => LeafSecurityClass::Signed,
            (Guard::None, Access::Public) => LeafSecurityClass::Public,
            _ => LeafSecurityClass::Authenticated,
        }
    }
}

/// Extension trait attaching a [`RoutePolicy`] directly to a `cadre-route`
/// [`RouteBinding`] or [`PageBinding`] without repeating the endpoint handle.
pub trait BindingPolicyExt: Sized {
    /// Attaches an explicit [`Guard`] and [`Access`] policy to this route or page.
    ///
    /// # Panics
    ///
    /// Panics at the caller's line if a [`RoutePolicy`] is already attached to this
    /// binding (preventing silent policy overwrites).
    #[must_use]
    #[track_caller]
    fn protected(self, guard: Guard, access: Access) -> Self;

    /// Attaches an explicit [`Format`] to this binding, panicking if one is already set.
    #[doc(hidden)]
    #[must_use]
    #[track_caller]
    fn attach_format_strict(self, format: Format) -> Self;
}

impl<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static, N: cadre_core::List>
    BindingPolicyExt for RouteBinding<M, P, S, N>
{
    #[track_caller]
    fn protected(self, guard: Guard, access: Access) -> Self {
        assert!(
            !self.contains_context::<RoutePolicy>(),
            "RoutePolicy already attached to route `{}` (cannot silently overwrite an existing policy)",
            display_path(self.endpoint().path()),
        );
        let expected_id = self.endpoint().id();
        let path_label = display_path(self.endpoint().path()).to_owned();
        let policy = RoutePolicy::for_endpoint(self.endpoint(), guard, access);
        let mut binding = self.with(policy.security_class()).with(policy).with_precheck(move |cx| {
            if try_context::<AuthAdmitted>(cx).is_some_and(|a| a.0 == expected_id) {
                Ok(())
            } else {
                Err(Error::msg(format!(
                    "protected route `{path_label}` ran without AuthLayer mounted — mount `&auth` on RouterBuilder"
                )))
            }
        });
        if guard == Guard::Bearer {
            binding = binding.with(WwwAuthenticate::BEARER);
        }
        binding
    }

    #[track_caller]
    fn attach_format_strict(self, format: Format) -> Self {
        assert!(
            !self.contains_context::<Format>(),
            "Format already attached to route `{}` (cannot silently overwrite an explicit format)",
            display_path(self.endpoint().path()),
        );
        self.with(format)
    }
}

impl<P: Params, S: Clone + Send + Sync + 'static, N: cadre_core::List> BindingPolicyExt
    for PageBinding<P, S, N>
{
    #[track_caller]
    fn protected(self, guard: Guard, access: Access) -> Self {
        assert!(
            !self.contains_context::<RoutePolicy>(),
            "RoutePolicy already attached to page `{}` (cannot silently overwrite an existing policy)",
            display_path(self.endpoint().path()),
        );
        let expected_id = self.endpoint().id();
        let path_label = display_path(self.endpoint().path()).to_owned();
        let policy = RoutePolicy::for_endpoint(self.endpoint(), guard, access);
        let mut binding = self.with(policy.security_class()).with(policy).with_precheck(move |cx| {
            if try_context::<AuthAdmitted>(cx).is_some_and(|a| a.0 == expected_id) {
                Ok(())
            } else {
                Err(Error::msg(format!(
                    "protected page `{path_label}` ran without AuthLayer mounted — mount `&auth` on RouterBuilder"
                )))
            }
        });
        if guard == Guard::Bearer {
            binding = binding.with(WwwAuthenticate::BEARER);
        }
        binding
    }

    #[track_caller]
    fn attach_format_strict(self, format: Format) -> Self {
        assert!(
            !self.contains_context::<Format>(),
            "Format already attached to page `{}` (cannot silently overwrite an explicit format)",
            display_path(self.endpoint().path()),
        );
        self.with(format)
    }
}

fn display_path(path: &Path) -> &str {
    let s = path.as_str();
    if s.is_empty() { "/" } else { s }
}

type BoxedMountFn = Box<dyn FnOnce(RouterBuilder) -> RouterBuilder>;

/// Mount-time policy group applying one [`Guard`] + [`Access`] rule to every route or page
/// mounted inside it, eliminating repetitive per-route `.protected(...)` calls in subrouters.
///
/// Declare it directly inside a subrouter's [`Mountable::mount_into`] implementation so the
/// protection policy stays locally visible next to its children:
///
/// ```ignore
/// builder.mount(
///     PolicyGroup::new(Guard::Session, Access::tenant(&self.tenant))
///         .mount(self.index.page_with(self.clone(), handlers::orders_index))
///         .mount(self.show.page_with(self.clone(), handlers::order_show))
///         .mount(self.refund_form.route_with(self.clone(), handlers::order_refund_form)),
/// )
/// ```
///
/// Passing a binding that already has a [`RoutePolicy`] attached panics loudly at startup
/// rather than silently overwriting the policy.
pub struct PolicyGroup {
    guard: Guard,
    access: Access,
    format: Option<Format>,
    mounts: Vec<BoxedMountFn>,
}

impl fmt::Debug for PolicyGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PolicyGroup")
            .field("guard", &self.guard)
            .field("access", &self.access)
            .field("format", &self.format)
            .field("route_count", &self.mounts.len())
            .finish()
    }
}

impl PolicyGroup {
    /// Starts a new mount group sharing one [`Guard`] and [`Access`] policy.
    #[must_use]
    pub fn new(guard: Guard, access: Access) -> Self {
        Self {
            guard,
            access,
            format: None,
            mounts: Vec::new(),
        }
    }

    /// Declares an explicit wire [`Format`] (`Format::Html` or `Format::Json`) for every route
    /// mounted inside this group.
    ///
    /// # Panics
    ///
    /// Panics if `.format(...)` was already called on this `PolicyGroup` or if called after
    /// mounting routes into the group.
    #[must_use]
    #[track_caller]
    pub fn format(mut self, format: Format) -> Self {
        assert!(
            self.format.is_none(),
            "PolicyGroup::format was already set (cannot silently overwrite group format)"
        );
        assert!(
            self.mounts.is_empty(),
            "call PolicyGroup::format(...) before calling .mount(...) so it applies to every route in the group"
        );
        self.format = Some(format);
        self
    }

    /// Registers a `cadre-route` [`RouteBinding`] or [`PageBinding`] under this group's policy
    /// (and optional group [`Format`]).
    ///
    /// # Panics
    ///
    /// Panics at the caller's line if `binding` already has a [`RoutePolicy`] (or [`Format`] when
    /// the group declares one) attached.
    #[must_use]
    #[track_caller]
    pub fn mount<B: BindingPolicyExt + Mountable + 'static>(mut self, binding: B) -> Self {
        let mut protected = binding.protected(self.guard, self.access.clone());
        if let Some(format) = self.format {
            protected = protected.attach_format_strict(format);
        }
        self.mounts.push(Box::new(move |b| protected.mount_into(b)));
        self
    }
}

impl Mountable for PolicyGroup {
    fn mount_into(self, mut builder: RouterBuilder) -> RouterBuilder {
        for mount in self.mounts {
            builder = mount(builder);
        }
        builder
    }
}

/// One startup policy error discovered by [`Auth::verify_policies`](crate::Auth::verify_policies).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyError {
    /// `AuthLayer` was never mounted onto this `Router` (`.mount(&auth)` missing).
    AuthLayerNotMounted,
    MissingGuestCsrf {
        path: String,
    },
    /// A registered route has no `RoutePolicy` attached (deny-by-default).
    MissingPolicy {
        path: String,
    },
    /// A route carries a `RoutePolicy` constructed for a different `RouteId`.
    RouteIdMismatch {
        path: String,
        expected: RouteId,
        found: RouteId,
    },
    /// `Guard::None` was paired with `Access::Authenticated` or `Access::Tenant`.
    GuardNoneRequiresPublic {
        path: String,
    },
    /// Signed URL access must not be combined with a session or bearer guard.
    SignedUrlRequiresGuardNone {
        path: String,
    },
    /// Signed URL access can only be mounted on GET or HEAD.
    SignedUrlRequiresGetOrHead {
        path: String,
    },
    /// Signed URL access was mounted without a signed URL configuration.
    SignedUrlConfigMissing {
        path: String,
    },
    /// `Guard::Session` + `Access::Public` was mounted on an unsafe HTTP method
    /// (`POST`/`PUT`/`PATCH`/`DELETE`), where guests cannot hold a session CSRF token.
    UnsafePublicSessionRoute {
        path: String,
    },
    /// A `TenantScope` was built with a capture type other than `B::TenantId`.
    TenantTypeMismatch {
        path: String,
        found: &'static str,
        expected: &'static str,
    },
    /// A route with `Access::Tenant(scope)` is not mounted under `scope`'s path prefix.
    TenantPrefixMismatch {
        path: String,
        scope_prefix: String,
    },
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AuthLayerNotMounted => f.write_str(
                "AuthLayer is not mounted on this Router (call `.mount(&auth)` on RouterBuilder)",
            ),
            Self::MissingGuestCsrf { path } => write!(
                f,
                "unsafe guest HTML route `{path}` requires GuestCsrf or csrf_exempt()"
            ),
            Self::MissingPolicy { path } => {
                write!(
                    f,
                    "route `{path}` has no RoutePolicy (attach `.protected(guard, access)`)"
                )
            }
            Self::RouteIdMismatch {
                path,
                expected,
                found,
            } => write!(
                f,
                "route `{path}` carries RoutePolicy for {found:?}, expected {expected:?}"
            ),
            Self::GuardNoneRequiresPublic { path } => write!(
                f,
                "route `{path}` uses `Guard::None` with non-public access (use `Guard::Session` or `Guard::Bearer`)"
            ),
            Self::SignedUrlRequiresGuardNone { path } => write!(
                f,
                "route `{path}` uses signed URL access, which requires `Guard::None`"
            ),
            Self::SignedUrlRequiresGetOrHead { path } => write!(
                f,
                "route `{path}` uses signed URL access, which requires GET or HEAD"
            ),
            Self::SignedUrlConfigMissing { path } => write!(
                f,
                "route `{path}` uses signed URL access without `Auth::with_signed_urls`"
            ),
            Self::UnsafePublicSessionRoute { path } => write!(
                f,
                "route `{path}` uses `Guard::Session` + `Access::Public` on an unsafe HTTP method (guests have no session CSRF token; use `Guard::None` for public forms or `Access::Authenticated`)"
            ),
            Self::TenantTypeMismatch {
                path,
                found,
                expected,
            } => write!(
                f,
                "route `{path}` binds tenant type `{found}`, but AuthBackend expects `{expected}`"
            ),
            Self::TenantPrefixMismatch { path, scope_prefix } => write!(
                f,
                "route `{path}` binds `TenantScope` `{scope_prefix}`, which is not a prefix of `{path}`"
            ),
        }
    }
}

/// Collection of startup policy violations returned by [`Auth::verify_policies`](crate::Auth::verify_policies).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyErrors {
    errors: Vec<PolicyError>,
}

impl PolicyErrors {
    /// All policy violations detected on the router.
    #[must_use]
    pub fn errors(&self) -> &[PolicyError] {
        &self.errors
    }
}

impl fmt::Display for PolicyErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{} route policy error(s):", self.errors.len())?;
        for err in &self.errors {
            writeln!(f, "  - {err}")?;
        }
        Ok(())
    }
}

impl std::error::Error for PolicyErrors {}

/// Requires guest double-submit CSRF validation before running the handler.
#[derive(Clone, Copy, Debug)]
pub struct GuestCsrf;

#[derive(Clone, Copy)]
struct CsrfExempt;

/// Declares how an unsafe guest form route handles CSRF protection.
pub trait GuestCsrfExt: Sized {
    /// Check the guest cookie against the submitted token before handler extraction.
    #[must_use]
    fn guest_csrf(self) -> Self;
    /// Explicitly allow a guest request without a CSRF token on this route.
    #[must_use]
    fn csrf_exempt(self) -> Self;
}
impl<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static, N: cadre_core::List> GuestCsrfExt
    for RouteBinding<M, P, S, N>
{
    fn guest_csrf(self) -> Self {
        self.with(GuestCsrf)
    }
    fn csrf_exempt(self) -> Self {
        self.with(CsrfExempt)
    }
}

/// Verifies the guest HTML form declarations during auth-enabled CadreApp startup.
pub fn verify_guest_csrf_routes(router: &Router) -> std::result::Result<(), PolicyErrors> {
    let mut errors = Vec::new();
    for route in router.routes() {
        let context = route.context();
        if context
            .get::<RoutePolicy>()
            .is_some_and(|p| !p.is_safe() && p.guard() == Guard::None)
            && matches!(context.get::<Format>(), Some(Format::Html))
            && context.get::<GuestCsrf>().is_none()
            && context.get::<CsrfExempt>().is_none()
        {
            errors.push(PolicyError::MissingGuestCsrf {
                path: route.path().to_string(),
            });
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(PolicyErrors { errors })
    }
}

pub(crate) fn verify_router_policies<TenantId: 'static>(
    router: &Router,
    signed_urls_configured: bool,
) -> std::result::Result<(), PolicyErrors> {
    let mut errors = Vec::new();
    let expected_tid = TypeId::of::<TenantId>();
    let expected_label = type_name::<TenantId>();

    let mut any_route = false;
    let mut auth_mounted = false;

    for registered in router.routes() {
        any_route = true;
        let mounted = registered.context().get::<AuthLayerMounted>();
        auth_mounted |= mounted.is_some();
        let raw_path = registered.path().as_str();
        let path = if raw_path.is_empty() {
            "/".to_owned()
        } else {
            raw_path.to_owned()
        };

        let Some(policy) = registered.context().get::<RoutePolicy>() else {
            errors.push(PolicyError::MissingPolicy { path });
            continue;
        };

        if policy.route_id() != registered.id() {
            errors.push(PolicyError::RouteIdMismatch {
                path: path.clone(),
                expected: registered.id(),
                found: policy.route_id(),
            });
        }

        if matches!(policy.access(), Access::SignedUrl { .. }) {
            if policy.guard() != Guard::None {
                errors.push(PolicyError::SignedUrlRequiresGuardNone { path: path.clone() });
            }
            if !matches!(registered.methods(), Methods::Only(methods) if !methods.is_empty() && methods.iter().all(supports_method))
            {
                errors.push(PolicyError::SignedUrlRequiresGetOrHead { path: path.clone() });
            }
            if !signed_urls_configured || mounted.is_some_and(|layer| !layer.signed_urls_configured)
            {
                errors.push(PolicyError::SignedUrlConfigMissing { path });
            }
            continue;
        }

        if policy.guard() == Guard::None && !matches!(policy.access(), Access::Public) {
            errors.push(PolicyError::GuardNoneRequiresPublic { path: path.clone() });
        }

        if !policy.is_safe()
            && policy.guard() == Guard::Session
            && matches!(policy.access(), Access::Public)
        {
            errors.push(PolicyError::UnsafePublicSessionRoute { path: path.clone() });
        }

        if let Access::Tenant(scope) = policy.access() {
            if scope.type_id() != expected_tid {
                errors.push(PolicyError::TenantTypeMismatch {
                    path: path.clone(),
                    found: scope.type_label(),
                    expected: expected_label,
                });
            }
            if !registered.path().starts_with(scope.prefix()) {
                errors.push(PolicyError::TenantPrefixMismatch {
                    path,
                    scope_prefix: scope.display_prefix().to_owned(),
                });
            }
        }
    }

    if any_route && !auth_mounted && router.context().get::<AuthLayerMounted>().is_none() {
        errors.push(PolicyError::AuthLayerNotMounted);
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(PolicyErrors { errors })
    }
}
