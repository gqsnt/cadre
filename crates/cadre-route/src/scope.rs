//! Composable typed path prefixes (`Scope<P>`), per-mount handles (`Endpoint<M, P>`),
//! fluent Topcoat `RouterBuilderExt::mount`, startup mount verification, and native
//! Topcoat `0.12.1` `Route` / `Page` adapters.

use std::{
    any::Any,
    collections::HashSet,
    fmt,
    future::Future,
    marker::PhantomData,
    panic::Location,
    sync::{Arc, Mutex},
};

use topcoat::{
    Error, Result,
    context::{ContextMap, Cx, try_context},
    router::{
        Body, Layer, LayerFuture, Method, Methods, Next, Page, Path, PathBuf, Route, RouteFuture,
        RouteId, Router, RouterBuilder,
        request::{FromRequest, uri},
        response::AsyncIntoResponse,
        try_route,
    },
    view::BoxView,
};

use crate::{
    codec::{UrlError, validate_literal_segment, validate_param_name},
    method::{
        BodyMode, Delete, Get, Head, MethodMarker, NoBody, Options, Patch, Post, Put, WithBody,
    },
    params::{ParamSegment, Params, PushParam},
    url::RouteUrl,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Literal(&'static str),
    Param(&'static str),
}

/// Record of one endpoint defined under a [`Scope::root`] tree, used by
/// [`Scope::verify_mounted`] to catch endpoints that were defined (and possibly
/// linked to) but forgotten when building the [`Router`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmountedEndpoint {
    pub id: RouteId,
    pub method: Method,
    pub pattern: String,
    pub defined_at: &'static Location<'static>,
}

impl fmt::Display for UnmountedEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} (defined at {}:{}:{})",
            self.method,
            self.pattern,
            self.defined_at.file(),
            self.defined_at.line(),
            self.defined_at.column()
        )
    }
}

/// Error returned by [`Scope::verify_mounted`] when one or more endpoints defined
/// under the scope tree were never mounted on the built [`Router`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmountedEndpoints {
    endpoints: Vec<UnmountedEndpoint>,
}

impl UnmountedEndpoints {
    /// All endpoints defined under the scope tree that are missing from the router.
    #[must_use]
    pub fn endpoints(&self) -> &[UnmountedEndpoint] {
        &self.endpoints
    }
}

impl fmt::Display for UnmountedEndpoints {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "{} defined endpoint(s) were never mounted on the router:",
            self.endpoints.len()
        )?;
        for ep in &self.endpoints {
            writeln!(f, "  - {ep}")?;
        }
        Ok(())
    }
}

impl std::error::Error for UnmountedEndpoints {}

type EndpointRegistry = Arc<Mutex<Vec<UnmountedEndpoint>>>;

#[derive(Debug)]
struct ScopeInner {
    path: PathBuf,
    segments: Box<[Segment]>,
    param_names: Box<[&'static str]>,
    param_indices: Box<[usize]>,
    registry: EndpointRegistry,
}

impl ScopeInner {
    fn from_segments(segments: Vec<Segment>, registry: EndpointRegistry) -> Self {
        let pattern = render_pattern(&segments);
        let path = Path::from_str(&pattern)
            .expect("validated Scope segments always form a valid Topcoat Path")
            .to_owned();
        let param_names: Box<[&'static str]> = segments
            .iter()
            .filter_map(|seg| match seg {
                Segment::Param(name) => Some(*name),
                Segment::Literal(_) => None,
            })
            .collect();
        let param_indices: Box<[usize]> = segments
            .iter()
            .enumerate()
            .filter_map(|(idx, seg)| match seg {
                Segment::Param(_) => Some(idx),
                Segment::Literal(_) => None,
            })
            .collect();
        Self {
            path,
            segments: segments.into_boxed_slice(),
            param_names,
            param_indices,
            registry,
        }
    }

    fn display_path(&self) -> &str {
        let s = self.path.as_str();
        if s.is_empty() { "/" } else { s }
    }
}

/// An immutable, cloneable typed path prefix under construction.
///
/// Build prefixes with [`Scope::root`], [`Scope::lit`], and [`Scope::param`],
/// finalize endpoints with [`Scope::get`], [`Scope::post`], etc., attach
/// prefix-scoped Topcoat [`Layer`]s / [`Layout`](topcoat::router::Layout)s via
/// [`Scope::path`] and [`Scope::extract_prefix`], and verify every defined
/// endpoint was actually mounted via [`Scope::verify_mounted`] or
/// [`Scope::assert_all_mounted`].
#[derive(Debug)]
pub struct Scope<P: Params = ()> {
    inner: Arc<ScopeInner>,
    _params: PhantomData<fn() -> P>,
}

impl<P: Params> Clone for Scope<P> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            _params: PhantomData,
        }
    }
}

impl Scope<()> {
    /// Creates a fresh root prefix (`/`) with its own startup mount-verification registry.
    #[must_use]
    pub fn root() -> Self {
        Self {
            inner: Arc::new(ScopeInner::from_segments(
                Vec::new(),
                Arc::new(Mutex::new(Vec::new())),
            )),
            _params: PhantomData,
        }
    }
}

impl<P: Params> Scope<P> {
    /// The validated Topcoat [`Path`] for this prefix (usable directly in `Layer::path` and `Layout::path`).
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// Verifies that every [`Endpoint`] created from this scope's root tree was
    /// registered on `router`, returning an error listing each missing endpoint
    /// with its HTTP method, path pattern, and `file:line` definition site.
    pub fn verify_mounted(&self, router: &Router) -> std::result::Result<(), UnmountedEndpoints> {
        let mounted: HashSet<RouteId> = router.routes().map(|r| r.id()).collect();
        let defined = self
            .inner
            .registry
            .lock()
            .expect("endpoint registry mutex poisoned");
        let missing: Vec<UnmountedEndpoint> = defined
            .iter()
            .filter(|ep| !mounted.contains(&ep.id))
            .cloned()
            .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(UnmountedEndpoints { endpoints: missing })
        }
    }

    /// Panics if any [`Endpoint`] created from this scope's root tree was never
    /// registered on `router`.
    ///
    /// # Panics
    ///
    /// Panics with the list of unmounted endpoints (method, pattern, and defining `file:line`).
    #[track_caller]
    pub fn assert_all_mounted(&self, router: &Router) {
        if let Err(err) = self.verify_mounted(router) {
            panic!("{err}");
        }
    }

    /// Extracts and strictly validates this scope's prefix captures for any
    /// matched route descending from this scope (for prefix-mounted `Layer`s
    /// such as Module #2 tenancy guards).
    ///
    /// - Fails closed with `500` if the request matched no route or matched a
    ///   route outside this scope's prefix.
    /// - Strictly percent-decodes and validates raw wire segments (`400 Bad Request`
    ///   on malformed `%XX`, invalid UTF-8, dot segments, or `FromStr` failure).
    pub fn extract_prefix(&self, cx: &Cx) -> Result<P::Value> {
        let matched = try_route(cx).ok_or_else(|| {
            Error::msg(format!(
                "cannot extract prefix params for `{}`: request matched no route",
                self.inner.display_path()
            ))
        })?;
        if !matched.path().starts_with(&self.inner.path) {
            let matched_path = matched.path().as_str();
            let matched_display = if matched_path.is_empty() {
                "/"
            } else {
                matched_path
            };
            return Err(Error::msg(format!(
                "scope prefix mismatch: attempted to extract `{}` while serving `{}`",
                self.inner.display_path(),
                matched_display,
            )));
        }
        if P::ARITY == 0 {
            return P::decode(&[], &[]);
        }

        let raw_path = uri(cx).path();
        let trimmed = raw_path.strip_prefix('/').unwrap_or(raw_path);
        let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
        let wire_segments: Vec<&str> = if trimmed.is_empty() {
            Vec::new()
        } else {
            trimmed.split('/').collect()
        };
        if wire_segments.len() < self.inner.segments.len() {
            return Err(Error::msg(format!(
                "prefix segment count mismatch for `{}`: expected at least {}, got {}",
                self.inner.display_path(),
                self.inner.segments.len(),
                wire_segments.len()
            )));
        }

        let mut raw_captures = Vec::with_capacity(P::ARITY);
        for &idx in &self.inner.param_indices {
            raw_captures.push(wire_segments[idx]);
        }
        P::decode(&self.inner.param_names, &raw_captures)
    }

    /// Appends one validated static literal segment (e.g. `"orgs"`).
    ///
    /// # Panics
    ///
    /// Panics at the caller's line if `segment` is empty, `.`, `..`, or contains
    /// any byte outside RFC 3986 ASCII unreserved characters (`A-Za-z0-9-._~`).
    #[must_use]
    #[track_caller]
    pub fn lit(&self, segment: &'static str) -> Self {
        validate_literal_segment(segment);
        let mut segments = self.inner.segments.to_vec();
        segments.push(Segment::Literal(segment));
        Self {
            inner: Arc::new(ScopeInner::from_segments(
                segments,
                Arc::clone(&self.inner.registry),
            )),
            _params: PhantomData,
        }
    }

    /// Appends one typed single-segment capture `{name}`.
    ///
    /// # Panics
    ///
    /// Panics at the caller's line if `name` is not a valid ASCII identifier or
    /// duplicates an earlier parameter name in this scope.
    #[must_use]
    #[track_caller]
    pub fn param<T: ParamSegment>(&self, name: &'static str) -> Scope<P::Output>
    where
        P: PushParam<T>,
    {
        validate_param_name(name);
        assert!(
            !self
                .inner
                .segments
                .iter()
                .any(|seg| matches!(seg, Segment::Param(existing) if *existing == name)),
            "duplicate path parameter name `{name}` in scope"
        );
        let mut segments = self.inner.segments.to_vec();
        segments.push(Segment::Param(name));
        Scope {
            inner: Arc::new(ScopeInner::from_segments(
                segments,
                Arc::clone(&self.inner.registry),
            )),
            _params: PhantomData,
        }
    }

    /// Finalizes a `GET` endpoint with a fresh Topcoat [`RouteId`].
    #[must_use]
    #[track_caller]
    pub fn get(&self) -> Endpoint<Get, P> {
        self.endpoint()
    }

    /// Finalizes a `POST` endpoint with a fresh Topcoat [`RouteId`].
    #[must_use]
    #[track_caller]
    pub fn post(&self) -> Endpoint<Post, P> {
        self.endpoint()
    }

    /// Finalizes a `PUT` endpoint with a fresh Topcoat [`RouteId`].
    #[must_use]
    #[track_caller]
    pub fn put(&self) -> Endpoint<Put, P> {
        self.endpoint()
    }

    /// Finalizes a `PATCH` endpoint with a fresh Topcoat [`RouteId`].
    #[must_use]
    #[track_caller]
    pub fn patch(&self) -> Endpoint<Patch, P> {
        self.endpoint()
    }

    /// Finalizes a `DELETE` endpoint with a fresh Topcoat [`RouteId`].
    #[must_use]
    #[track_caller]
    pub fn delete(&self) -> Endpoint<Delete, P> {
        self.endpoint()
    }

    /// Finalizes a `HEAD` endpoint with a fresh Topcoat [`RouteId`].
    #[must_use]
    #[track_caller]
    pub fn head(&self) -> Endpoint<Head, P> {
        self.endpoint()
    }

    /// Finalizes an `OPTIONS` endpoint with a fresh Topcoat [`RouteId`].
    #[must_use]
    #[track_caller]
    pub fn options(&self) -> Endpoint<Options, P> {
        self.endpoint()
    }

    #[track_caller]
    fn endpoint<M: MethodMarker>(&self) -> Endpoint<M, P> {
        debug_assert_eq!(self.inner.param_names.len(), P::ARITY);
        debug_assert_eq!(self.inner.param_indices.len(), P::ARITY);

        let id = RouteId::new();
        self.inner
            .registry
            .lock()
            .expect("endpoint registry mutex poisoned")
            .push(UnmountedEndpoint {
                id,
                method: M::METHOD,
                pattern: self.inner.display_path().to_owned(),
                defined_at: Location::caller(),
            });

        Endpoint {
            inner: Arc::new(EndpointInner {
                id,
                scope: Arc::clone(&self.inner),
            }),
            _marker: PhantomData,
        }
    }
}

fn render_pattern(segments: &[Segment]) -> String {
    if segments.is_empty() {
        return "/".to_owned();
    }
    let mut out = String::new();
    for seg in segments {
        out.push('/');
        match seg {
            Segment::Literal(lit) => out.push_str(lit),
            Segment::Param(name) => {
                out.push('{');
                out.push_str(name);
                out.push('}');
            }
        }
    }
    out
}

#[derive(Debug)]
struct EndpointInner {
    id: RouteId,
    scope: Arc<ScopeInner>,
}

impl EndpointInner {
    fn display_path(&self) -> &str {
        self.scope.display_path()
    }
}

/// One mounted HTTP endpoint owning a single Topcoat [`RouteId`], its exact
/// method, its validated path pattern, and its typed capture specification.
///
/// Cloning an `Endpoint` is a cheap `Arc` clone that preserves its `RouteId`.
#[derive(Debug)]
pub struct Endpoint<M: MethodMarker, P: Params = ()> {
    inner: Arc<EndpointInner>,
    _marker: PhantomData<fn() -> (M, P)>,
}

impl<M: MethodMarker, P: Params> Clone for Endpoint<M, P> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            _marker: PhantomData,
        }
    }
}

impl<M: MethodMarker> Endpoint<M, ()> {
    /// Builds the URL for a parameterless endpoint (infallible because there are no captures).
    #[must_use]
    pub fn url_static(&self) -> RouteUrl<M> {
        self.url_from_path(self.inner.display_path().to_owned())
    }
}

impl<M: MethodMarker, P: Params> Endpoint<M, P> {
    /// The Topcoat [`RouteId`] shared between this handle and its registered adapter.
    #[must_use]
    pub fn id(&self) -> RouteId {
        self.inner.id
    }

    /// The HTTP method handled by this endpoint.
    #[must_use]
    pub fn method(&self) -> Method {
        M::METHOD
    }

    /// Whether this endpoint's HTTP method is safe per RFC 9110 (`GET`/`HEAD`/`OPTIONS`).
    #[must_use]
    pub const fn is_safe(&self) -> bool {
        M::IS_SAFE
    }

    /// The validated Topcoat [`Path`] pattern registered on the router.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.inner.scope.path
    }

    /// Returns `true` iff this exact mounted occurrence matched the current request.
    ///
    /// Safe on unmatched `404`/`405` dispatches (returns `false`, never panics).
    #[must_use]
    pub fn is_current(&self, cx: &Cx) -> bool {
        try_route(cx).is_some_and(|matched| matched.id() == self.inner.id)
    }

    /// Binds typed parameters into a percent-encoded, round-trip-checked [`RouteUrl<M>`].
    pub fn url(&self, params: P::Value) -> std::result::Result<RouteUrl<M>, UrlError> {
        if self.inner.scope.segments.is_empty() {
            return Ok(self.url_from_path("/".to_owned()));
        }
        let mut encoded = Vec::with_capacity(P::ARITY);
        P::encode(&params, &self.inner.scope.param_names, &mut encoded)?;

        let mut out = String::new();
        let mut param_iter = encoded.into_iter();
        for seg in &self.inner.scope.segments {
            out.push('/');
            match seg {
                Segment::Literal(lit) => out.push_str(lit),
                Segment::Param(_) => {
                    let value = param_iter
                        .next()
                        .expect("Params::encode emitted exactly ARITY values");
                    out.push_str(&value);
                }
            }
        }
        Ok(self.url_from_path(out))
    }

    fn url_from_path(&self, path: String) -> RouteUrl<M> {
        RouteUrl::new(path).with_route_id(self.id())
    }

    /// Extracts and strictly validates this endpoint's typed captures from `cx`.
    ///
    /// - Fails closed with `500` if `cx` matched a different route (prevents silent
    ///   cross-route parameter misreads).
    /// - Inspects raw URI segments directly so malformed `%XX` escapes and invalid
    ///   UTF-8 return `400 Bad Request` rather than Topcoat's lossy UTF-8 decode.
    pub fn extract(&self, cx: &Cx) -> Result<P::Value> {
        let matched = try_route(cx).ok_or_else(|| {
            Error::msg(format!(
                "cannot extract params for `{}`: request matched no route",
                self.inner.display_path()
            ))
        })?;
        if matched.id() != self.inner.id {
            let matched_path = matched.path().as_str();
            let matched_display = if matched_path.is_empty() {
                "/"
            } else {
                matched_path
            };
            return Err(Error::msg(format!(
                "route param mismatch: attempted to extract `{}` ({:?}) while serving `{}` ({:?})",
                self.inner.display_path(),
                self.inner.id,
                matched_display,
                matched.id(),
            )));
        }
        if P::ARITY == 0 {
            return P::decode(&[], &[]);
        }

        let raw_path = uri(cx).path();
        // Strip the leading `/` and at most one optional trailing `/` so Topcoat's
        // `TrailingSlash::Serve` policy stays compatible with strict segment extraction.
        let trimmed = raw_path.strip_prefix('/').unwrap_or(raw_path);
        let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
        let wire_segments: Vec<&str> = trimmed.split('/').collect();
        if wire_segments.len() != self.inner.scope.segments.len() {
            return Err(Error::msg(format!(
                "segment count mismatch for `{}`: expected {}, got {}",
                self.inner.display_path(),
                self.inner.scope.segments.len(),
                wire_segments.len()
            )));
        }

        let mut raw_captures = Vec::with_capacity(P::ARITY);
        for &idx in &self.inner.scope.param_indices {
            raw_captures.push(wire_segments[idx]);
        }
        P::decode(&self.inner.scope.param_names, &raw_captures)
    }

    /// Creates a route binding for an ordinary async handler returning `Result<impl AsyncIntoResponse>`.
    ///
    /// Safe methods (`GET`/`HEAD`/`OPTIONS`) forbid body extractors and accept either no extractor
    /// or one [`FromQuery`] extractor (such as `ValidatedQuery<Q>`):
    /// - 0 captures: `async fn(&Cx) -> Result<R>` or `async fn(&Cx, Q) -> Result<R>`
    /// - 1 capture:  `async fn(&Cx, A) -> Result<R>` or `async fn(&Cx, A, Q) -> Result<R>`
    /// - 2+ captures: `async fn(&Cx, (A, B, ...)) -> Result<R>` or `async fn(&Cx, (A, B, ...), Q) -> Result<R>`
    ///
    /// Unsafe methods (`POST`/`PUT`/`PATCH`/`DELETE`) accept either no body argument or any single
    /// Topcoat [`FromRequest`] extractor (such as `Body`, `ValidatedForm<T>`, `ValidatedJson<T>`,
    /// `Form<T>`, `Json<T>`, or `Bytes`):
    /// - 0 captures: `async fn(&Cx) -> Result<R>` or `async fn(&Cx, E) -> Result<R>`
    /// - 1 capture:  `async fn(&Cx, A) -> Result<R>` or `async fn(&Cx, A, E) -> Result<R>`
    /// - 2+ captures: `async fn(&Cx, (A, B, ...)) -> Result<R>` or `async fn(&Cx, (A, B, ...), E) -> Result<R>`
    pub fn route<Ex, H>(&self, handler: H) -> RouteBinding<M, P, ()>
    where
        H: RouteHandler<M::BodyMode, P, Ex>,
    {
        let endpoint = self.clone();
        let handler = Arc::new(handler);
        RouteBinding {
            endpoint,
            state: (),
            context: ContextMap::new(),
            pre_checks: Vec::new(),
            handler: Arc::new(move |cx, params, (), body| {
                Arc::clone(&handler).call(cx, params, body)
            }),
        }
    }

    /// Creates a route binding that also passes per-mount state `S` (e.g. `OrdersRoutes`)
    /// into the handler, guaranteeing at compile time that the mount's handles are supplied.
    ///
    /// Safe methods accept no body (or one [`FromQuery`] extractor); unsafe methods accept no body
    /// or one [`FromRequest`] extractor as the final parameter.
    pub fn route_with<S, Ex, H>(&self, state: S, handler: H) -> RouteBinding<M, P, S>
    where
        S: Clone + Send + Sync + 'static,
        H: RouteHandlerWith<M::BodyMode, P, S, Ex>,
    {
        let endpoint = self.clone();
        let handler = Arc::new(handler);
        RouteBinding {
            endpoint,
            state,
            context: ContextMap::new(),
            pre_checks: Vec::new(),
            handler: Arc::new(move |cx, params, st, body| {
                Arc::clone(&handler).call(cx, params, st, body)
            }),
        }
    }
}

impl<P: Params> Endpoint<Get, P> {
    /// Creates a page binding for a Topcoat view handler (no `Body` parameter).
    ///
    /// - 0 captures: `fn(&Cx) -> BoxView<'_>`
    /// - 1 capture:  `fn(&Cx, A) -> BoxView<'_>`
    /// - 2+ captures: `fn(&Cx, (A, B, ...)) -> BoxView<'_>`
    pub fn page<H>(&self, render: H) -> PageBinding<P, ()>
    where
        H: PageHandler<P>,
    {
        PageBinding {
            endpoint: self.clone(),
            state: (),
            context: ContextMap::new(),
            pre_checks: Vec::new(),
            render: Arc::new(move |cx, params, ()| render.render(cx, params)),
        }
    }

    /// Creates a page binding that also passes per-mount state `S` into the page renderer.
    ///
    /// - 0 captures: `fn(&Cx, S) -> BoxView<'_>`
    /// - 1 capture:  `fn(&Cx, A, S) -> BoxView<'_>`
    /// - 2+ captures: `fn(&Cx, (A, B, ...), S) -> BoxView<'_>`
    pub fn page_with<S, H>(&self, state: S, render: H) -> PageBinding<P, S>
    where
        S: Clone + Send + Sync + 'static,
        H: PageHandlerWith<P, S>,
    {
        PageBinding {
            endpoint: self.clone(),
            state,
            context: ContextMap::new(),
            pre_checks: Vec::new(),
            render: Arc::new(move |cx, params, st| render.render(cx, params, st)),
        }
    }
}

// --- Zero-ceremony HRTB handler traits (stable Rust, Result<impl AsyncIntoResponse>) ---

/// Synchronous query-string extractor allowed as the final parameter of safe (`GET`/`HEAD`/`OPTIONS`)
/// route handlers (e.g. `ValidatedQuery<Q>` from `cadre-forms`).
///
/// Deliberately distinct from Topcoat's [`FromRequest`] so body extractors (`Body`, `Form`, `Json`)
/// remain compile-time forbidden on safe routes.
pub trait FromQuery: Sized + Send + 'static {
    /// Extracts `Self` from the request context's URI query string.
    fn from_query_cx(cx: &Cx) -> Result<Self>;
}

/// Marker for handlers taking no body/query extractor parameter.
#[doc(hidden)]
pub enum NoExtract {}

/// Marker for unsafe-method handlers taking one Topcoat [`FromRequest`] body extractor.
#[doc(hidden)]
pub struct BodyExtract<E>(PhantomData<fn() -> E>);

/// Marker for safe-method handlers taking one [`FromQuery`] query extractor.
#[doc(hidden)]
pub struct QueryExtract<Q>(PhantomData<fn() -> Q>);

/// An async route handler accepting typed parameters `P::Value` (omitted when `P = ()`),
/// plus an optional [`FromQuery`] extractor on safe methods (`NoBody`) or an optional
/// Topcoat [`FromRequest`] body extractor on unsafe methods (`WithBody`).
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not match the expected `cadre-route` handler signature for `{P}` ({B})",
    label = "check parameter tuple `{P}`, optional final extractor (`FromRequest` on `POST`/`PUT`/`PATCH`/`DELETE`; `FromQuery` or none on `GET`/`HEAD`/`OPTIONS`), and return type `topcoat::Result<impl AsyncIntoResponse>`"
)]
pub trait RouteHandler<B: BodyMode, P: Params, Ex = NoExtract>: Send + Sync + 'static {
    fn call<'cx>(self: Arc<Self>, cx: &'cx Cx, params: P::Value, body: Body) -> RouteFuture<'cx>;
}

/// An async route handler accepting typed parameters `P::Value` (omitted when `P = ()`),
/// per-mount state `S`, and an optional final extractor (`FromQuery` on safe methods;
/// `FromRequest` on unsafe methods).
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not match the expected stateful `cadre-route` handler signature for `{P}`, state `{S}` ({B})",
    label = "expected `async fn(&Cx, [params], state, [extractor]) -> topcoat::Result<impl AsyncIntoResponse>` (`FromRequest` on unsafe methods; `FromQuery` or none on safe methods)"
)]
pub trait RouteHandlerWith<B: BodyMode, P: Params, S, Ex = NoExtract>:
    Send + Sync + 'static
{
    fn call<'cx>(
        self: Arc<Self>,
        cx: &'cx Cx,
        params: P::Value,
        state: S,
        body: Body,
    ) -> RouteFuture<'cx>;
}

/// A Topcoat page renderer accepting typed parameters `P::Value` (omitted when `P = ()`, no `Body`).
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not match the expected `cadre-route` page signature for `{P}`",
    label = "expected `fn(&Cx) -> BoxView<'_>` (0 params), `fn(&Cx, A) -> BoxView<'_>` (1 param), or `fn(&Cx, (A, B, ...)) -> BoxView<'_>` (pages take no `Body`)"
)]
pub trait PageHandler<P: Params>: Send + Sync + 'static {
    fn render<'a>(&self, cx: &'a Cx, params: P::Value) -> BoxView<'a>;
}

/// A Topcoat page renderer accepting typed parameters `P::Value` (omitted when `P = ()`, no `Body`)
/// plus per-mount state `S`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not match the expected stateful `cadre-route` page signature for `{P}`, state `{S}`",
    label = "expected `fn(&Cx, [params], state) -> BoxView<'_>` (pages take no `Body`)"
)]
pub trait PageHandlerWith<P: Params, S>: Send + Sync + 'static {
    fn render<'a>(&self, cx: &'a Cx, params: P::Value, state: S) -> BoxView<'a>;
}

// Helper traits bridging higher-ranked `async fn(&Cx, ...) -> Result<R>` into `RouteFuture`.
pub trait AsyncFn1<'cx>: Send + Sync + 'static {
    type Output: AsyncIntoResponse + Send;
    type Future: Future<Output = Result<Self::Output>> + Send + 'cx;
    fn invoke(&self, cx: &'cx Cx) -> Self::Future;
}

impl<'cx, F, Fut, R> AsyncFn1<'cx> for F
where
    F: Fn(&'cx Cx) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<R>> + Send + 'cx,
    R: AsyncIntoResponse + Send,
{
    type Output = R;
    type Future = Fut;
    fn invoke(&self, cx: &'cx Cx) -> Self::Future {
        (self)(cx)
    }
}

pub trait AsyncFn2<'cx, B>: Send + Sync + 'static {
    type Output: AsyncIntoResponse + Send;
    type Future: Future<Output = Result<Self::Output>> + Send + 'cx;
    fn invoke(&self, cx: &'cx Cx, b: B) -> Self::Future;
}

impl<'cx, F, Fut, B, R> AsyncFn2<'cx, B> for F
where
    F: Fn(&'cx Cx, B) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<R>> + Send + 'cx,
    R: AsyncIntoResponse + Send,
{
    type Output = R;
    type Future = Fut;
    fn invoke(&self, cx: &'cx Cx, b: B) -> Self::Future {
        (self)(cx, b)
    }
}

pub trait AsyncFn3<'cx, B, C>: Send + Sync + 'static {
    type Output: AsyncIntoResponse + Send;
    type Future: Future<Output = Result<Self::Output>> + Send + 'cx;
    fn invoke(&self, cx: &'cx Cx, b: B, c: C) -> Self::Future;
}

impl<'cx, F, Fut, B, C, R> AsyncFn3<'cx, B, C> for F
where
    F: Fn(&'cx Cx, B, C) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<R>> + Send + 'cx,
    R: AsyncIntoResponse + Send,
{
    type Output = R;
    type Future = Fut;
    fn invoke(&self, cx: &'cx Cx, b: B, c: C) -> Self::Future {
        (self)(cx, b, c)
    }
}

pub trait AsyncFn4<'cx, B, C, D>: Send + Sync + 'static {
    type Output: AsyncIntoResponse + Send;
    type Future: Future<Output = Result<Self::Output>> + Send + 'cx;
    fn invoke(&self, cx: &'cx Cx, b: B, c: C, d: D) -> Self::Future;
}

impl<'cx, F, Fut, B, C, D, R> AsyncFn4<'cx, B, C, D> for F
where
    F: Fn(&'cx Cx, B, C, D) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<R>> + Send + 'cx,
    R: AsyncIntoResponse + Send,
{
    type Output = R;
    type Future = Fut;
    fn invoke(&self, cx: &'cx Cx, b: B, c: C, d: D) -> Self::Future {
        (self)(cx, b, c, d)
    }
}

// --- 0-capture handlers (omit `()`) ---

impl<F> RouteHandler<NoBody, (), NoExtract> for F
where
    F: for<'cx> AsyncFn1<'cx>,
{
    fn call<'cx>(self: Arc<Self>, cx: &'cx Cx, (): (), _body: Body) -> RouteFuture<'cx> {
        Box::pin(async move { self.invoke(cx).await?.async_into_response(cx).await })
    }
}

impl<Q, F> RouteHandler<NoBody, (), QueryExtract<Q>> for F
where
    Q: FromQuery,
    F: for<'cx> AsyncFn2<'cx, Q>,
{
    fn call<'cx>(self: Arc<Self>, cx: &'cx Cx, (): (), _body: Body) -> RouteFuture<'cx> {
        Box::pin(async move {
            let query = Q::from_query_cx(cx)?;
            self.invoke(cx, query).await?.async_into_response(cx).await
        })
    }
}

impl<F> RouteHandler<WithBody, (), NoExtract> for F
where
    F: for<'cx> AsyncFn1<'cx>,
{
    fn call<'cx>(self: Arc<Self>, cx: &'cx Cx, (): (), _body: Body) -> RouteFuture<'cx> {
        Box::pin(async move { self.invoke(cx).await?.async_into_response(cx).await })
    }
}

impl<E, F> RouteHandler<WithBody, (), BodyExtract<E>> for F
where
    E: FromRequest + Send + 'static,
    F: for<'cx> AsyncFn2<'cx, E>,
{
    fn call<'cx>(self: Arc<Self>, cx: &'cx Cx, (): (), body: Body) -> RouteFuture<'cx> {
        Box::pin(async move {
            let extracted = E::from_request(cx, body).await?;
            self.invoke(cx, extracted)
                .await?
                .async_into_response(cx)
                .await
        })
    }
}

impl<S, F> RouteHandlerWith<NoBody, (), S, NoExtract> for F
where
    S: Send + 'static,
    F: for<'cx> AsyncFn2<'cx, S>,
{
    fn call<'cx>(self: Arc<Self>, cx: &'cx Cx, (): (), state: S, _body: Body) -> RouteFuture<'cx> {
        Box::pin(async move { self.invoke(cx, state).await?.async_into_response(cx).await })
    }
}

impl<S, Q, F> RouteHandlerWith<NoBody, (), S, QueryExtract<Q>> for F
where
    S: Send + 'static,
    Q: FromQuery,
    F: for<'cx> AsyncFn3<'cx, S, Q>,
{
    fn call<'cx>(self: Arc<Self>, cx: &'cx Cx, (): (), state: S, _body: Body) -> RouteFuture<'cx> {
        Box::pin(async move {
            let query = Q::from_query_cx(cx)?;
            self.invoke(cx, state, query)
                .await?
                .async_into_response(cx)
                .await
        })
    }
}

impl<S, F> RouteHandlerWith<WithBody, (), S, NoExtract> for F
where
    S: Send + 'static,
    F: for<'cx> AsyncFn2<'cx, S>,
{
    fn call<'cx>(self: Arc<Self>, cx: &'cx Cx, (): (), state: S, _body: Body) -> RouteFuture<'cx> {
        Box::pin(async move { self.invoke(cx, state).await?.async_into_response(cx).await })
    }
}

impl<S, E, F> RouteHandlerWith<WithBody, (), S, BodyExtract<E>> for F
where
    S: Send + 'static,
    E: FromRequest + Send + 'static,
    F: for<'cx> AsyncFn3<'cx, S, E>,
{
    fn call<'cx>(self: Arc<Self>, cx: &'cx Cx, (): (), state: S, body: Body) -> RouteFuture<'cx> {
        Box::pin(async move {
            let extracted = E::from_request(cx, body).await?;
            self.invoke(cx, state, extracted)
                .await?
                .async_into_response(cx)
                .await
        })
    }
}

impl<F> PageHandler<()> for F
where
    F: for<'a> Fn(&'a Cx) -> BoxView<'a> + Send + Sync + 'static,
{
    fn render<'a>(&self, cx: &'a Cx, (): ()) -> BoxView<'a> {
        (self)(cx)
    }
}

impl<S, F> PageHandlerWith<(), S> for F
where
    F: for<'a> Fn(&'a Cx, S) -> BoxView<'a> + Send + Sync + 'static,
{
    fn render<'a>(&self, cx: &'a Cx, (): (), state: S) -> BoxView<'a> {
        (self)(cx, state)
    }
}

// --- 1..=6 capture handlers receive `P::Value` (bare `A` for 1 capture, flat tuple for 2..=6) ---

macro_rules! impl_nonempty_handlers {
    ($($T:ident),+) => {
        impl<$($T: ParamSegment),+, F> RouteHandler<NoBody, ($($T,)+), NoExtract> for F
        where
            F: for<'cx> AsyncFn2<'cx, <($($T,)+) as Params>::Value>,
        {
            fn call<'cx>(
                self: Arc<Self>,
                cx: &'cx Cx,
                params: <($($T,)+) as Params>::Value,
                _body: Body,
            ) -> RouteFuture<'cx> {
                Box::pin(async move { self.invoke(cx, params).await?.async_into_response(cx).await })
            }
        }

        impl<$($T: ParamSegment),+, Q, F> RouteHandler<NoBody, ($($T,)+), QueryExtract<Q>> for F
        where
            Q: FromQuery,
            F: for<'cx> AsyncFn3<'cx, <($($T,)+) as Params>::Value, Q>,
        {
            fn call<'cx>(
                self: Arc<Self>,
                cx: &'cx Cx,
                params: <($($T,)+) as Params>::Value,
                _body: Body,
            ) -> RouteFuture<'cx> {
                Box::pin(async move {
                    let query = Q::from_query_cx(cx)?;
                    self.invoke(cx, params, query)
                        .await?
                        .async_into_response(cx)
                        .await
                })
            }
        }

        impl<$($T: ParamSegment),+, F> RouteHandler<WithBody, ($($T,)+), NoExtract> for F
        where
            F: for<'cx> AsyncFn2<'cx, <($($T,)+) as Params>::Value>,
        {
            fn call<'cx>(
                self: Arc<Self>,
                cx: &'cx Cx,
                params: <($($T,)+) as Params>::Value,
                _body: Body,
            ) -> RouteFuture<'cx> {
                Box::pin(async move { self.invoke(cx, params).await?.async_into_response(cx).await })
            }
        }

        impl<$($T: ParamSegment),+, Ex, F> RouteHandler<WithBody, ($($T,)+), BodyExtract<Ex>> for F
        where
            Ex: FromRequest + Send + 'static,
            F: for<'cx> AsyncFn3<'cx, <($($T,)+) as Params>::Value, Ex>,
        {
            fn call<'cx>(
                self: Arc<Self>,
                cx: &'cx Cx,
                params: <($($T,)+) as Params>::Value,
                body: Body,
            ) -> RouteFuture<'cx> {
                Box::pin(async move {
                    let extracted = Ex::from_request(cx, body).await?;
                    self.invoke(cx, params, extracted)
                        .await?
                        .async_into_response(cx)
                        .await
                })
            }
        }

        impl<$($T: ParamSegment),+, S, F> RouteHandlerWith<NoBody, ($($T,)+), S, NoExtract> for F
        where
            S: Send + 'static,
            F: for<'cx> AsyncFn3<'cx, <($($T,)+) as Params>::Value, S>,
        {
            fn call<'cx>(
                self: Arc<Self>,
                cx: &'cx Cx,
                params: <($($T,)+) as Params>::Value,
                state: S,
                _body: Body,
            ) -> RouteFuture<'cx> {
                Box::pin(async move {
                    self.invoke(cx, params, state)
                        .await?
                        .async_into_response(cx)
                        .await
                })
            }
        }

        impl<$($T: ParamSegment),+, S, Q, F> RouteHandlerWith<NoBody, ($($T,)+), S, QueryExtract<Q>>
            for F
        where
            S: Send + 'static,
            Q: FromQuery,
            F: for<'cx> AsyncFn4<'cx, <($($T,)+) as Params>::Value, S, Q>,
        {
            fn call<'cx>(
                self: Arc<Self>,
                cx: &'cx Cx,
                params: <($($T,)+) as Params>::Value,
                state: S,
                _body: Body,
            ) -> RouteFuture<'cx> {
                Box::pin(async move {
                    let query = Q::from_query_cx(cx)?;
                    self.invoke(cx, params, state, query)
                        .await?
                        .async_into_response(cx)
                        .await
                })
            }
        }

        impl<$($T: ParamSegment),+, S, F> RouteHandlerWith<WithBody, ($($T,)+), S, NoExtract> for F
        where
            S: Send + 'static,
            F: for<'cx> AsyncFn3<'cx, <($($T,)+) as Params>::Value, S>,
        {
            fn call<'cx>(
                self: Arc<Self>,
                cx: &'cx Cx,
                params: <($($T,)+) as Params>::Value,
                state: S,
                _body: Body,
            ) -> RouteFuture<'cx> {
                Box::pin(async move {
                    self.invoke(cx, params, state)
                        .await?
                        .async_into_response(cx)
                        .await
                })
            }
        }

        impl<$($T: ParamSegment),+, S, Ex, F>
            RouteHandlerWith<WithBody, ($($T,)+), S, BodyExtract<Ex>> for F
        where
            S: Send + 'static,
            Ex: FromRequest + Send + 'static,
            F: for<'cx> AsyncFn4<'cx, <($($T,)+) as Params>::Value, S, Ex>,
        {
            fn call<'cx>(
                self: Arc<Self>,
                cx: &'cx Cx,
                params: <($($T,)+) as Params>::Value,
                state: S,
                body: Body,
            ) -> RouteFuture<'cx> {
                Box::pin(async move {
                    let extracted = Ex::from_request(cx, body).await?;
                    self.invoke(cx, params, state, extracted)
                        .await?
                        .async_into_response(cx)
                        .await
                })
            }
        }

        impl<$($T: ParamSegment),+, F> PageHandler<($($T,)+)> for F
        where
            F: for<'a> Fn(&'a Cx, <($($T,)+) as Params>::Value) -> BoxView<'a>
                + Send
                + Sync
                + 'static,
        {
            fn render<'a>(
                &self,
                cx: &'a Cx,
                params: <($($T,)+) as Params>::Value,
            ) -> BoxView<'a> {
                (self)(cx, params)
            }
        }

        impl<$($T: ParamSegment),+, S, F> PageHandlerWith<($($T,)+), S> for F
        where
            F: for<'a> Fn(&'a Cx, <($($T,)+) as Params>::Value, S) -> BoxView<'a>
                + Send
                + Sync
                + 'static,
        {
            fn render<'a>(
                &self,
                cx: &'a Cx,
                params: <($($T,)+) as Params>::Value,
                state: S,
            ) -> BoxView<'a> {
                (self)(cx, params, state)
            }
        }
    };
}

impl_nonempty_handlers!(A);
impl_nonempty_handlers!(A, B);
impl_nonempty_handlers!(A, B, C);
impl_nonempty_handlers!(A, B, C, D);
impl_nonempty_handlers!(A, B, C, D, E);
impl_nonempty_handlers!(A, B, C, D, E, G);

// --- Fluent RouterBuilder extension trait & Mountable ---

/// Any route binding, page binding, or user subrouter group that mounts onto a Topcoat [`RouterBuilder`].
pub trait Mountable {
    /// Registers this item (and any supporting extraction layers) onto `builder`.
    #[must_use]
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder;
}

/// Extension trait adding fluent `.mount(...)` to Topcoat's native [`RouterBuilder`].
pub trait RouterBuilderExt {
    /// Mounts a [`RouteBinding`], [`PageBinding`], or user-defined [`Mountable`] subrouter.
    #[must_use]
    fn mount(self, item: impl Mountable) -> RouterBuilder;
}

impl RouterBuilderExt for RouterBuilder {
    fn mount(self, item: impl Mountable) -> RouterBuilder {
        item.mount_into(self)
    }
}

// --- Native Topcoat Route / Page bindings & adapters ---

type BoxedRouteHandler<V, S> =
    Arc<dyn for<'cx> Fn(&'cx Cx, V, S, Body) -> RouteFuture<'cx> + Send + Sync>;

type PreCheckFn = Arc<dyn Fn(&Cx) -> Result<()> + Send + Sync>;

/// A pending route registration returned by [`Endpoint::route`] / [`Endpoint::route_with`].
///
/// Attach route-level metadata with [`.with(value)`](Self::with) (readable from
/// layers via `topcoat::context::try_context` and from `Router::routes()`), then
/// mount with [`RouterBuilderExt::mount`].
pub struct RouteBinding<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static> {
    endpoint: Endpoint<M, P>,
    state: S,
    context: ContextMap,
    pre_checks: Vec<PreCheckFn>,
    handler: BoxedRouteHandler<P::Value, S>,
}

impl<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static> RouteBinding<M, P, S> {
    /// Borrows the [`Endpoint`] this binding targets (usable by policy/metadata extensions).
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint<M, P> {
        &self.endpoint
    }

    /// Returns `true` if this binding already has a context entry of type `T`.
    #[must_use]
    pub fn contains_context<T: Any + Send + Sync>(&self) -> bool {
        self.context.get::<T>().is_some()
    }

    /// Attaches a value to this route's Topcoat route context (for metadata / Module #2 layers).
    #[must_use]
    pub fn with<T: Any + Send + Sync>(mut self, value: T) -> Self {
        self.context.insert(value);
        self
    }

    /// Attaches a fail-closed pre-dispatch check executed before parameter extraction or the handler.
    #[doc(hidden)]
    #[must_use]
    pub fn with_precheck(
        mut self,
        check: impl Fn(&Cx) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.pre_checks.push(Arc::new(check));
        self
    }
}

impl<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static> Mountable
    for RouteBinding<M, P, S>
{
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder.route(RouteAdapter {
            endpoint: self.endpoint,
            state: self.state,
            context: self.context,
            pre_checks: self.pre_checks.into_boxed_slice(),
            handler: self.handler,
        })
    }
}

struct RouteAdapter<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static> {
    endpoint: Endpoint<M, P>,
    state: S,
    context: ContextMap,
    pre_checks: Box<[PreCheckFn]>,
    handler: BoxedRouteHandler<P::Value, S>,
}

impl<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static> Route for RouteAdapter<M, P, S> {
    fn id(&self) -> RouteId {
        self.endpoint.id()
    }

    fn methods(&self) -> Methods<'_> {
        Methods::Only(match M::METHOD {
            Method::GET => &[Method::GET],
            Method::POST => &[Method::POST],
            Method::PUT => &[Method::PUT],
            Method::PATCH => &[Method::PATCH],
            Method::DELETE => &[Method::DELETE],
            Method::HEAD => &[Method::HEAD],
            Method::OPTIONS => &[Method::OPTIONS],
            _ => unreachable!("MethodMarker only permits standard HTTP methods"),
        })
    }

    fn path(&self) -> &Path {
        self.endpoint.path()
    }

    fn context(&self) -> ContextMap {
        self.context.clone()
    }

    fn handle<'cx>(&'cx self, cx: &'cx Cx, body: Body) -> RouteFuture<'cx> {
        Box::pin(async move {
            for check in &self.pre_checks {
                check(cx)?;
            }
            let params = self.endpoint.extract(cx)?;
            (self.handler)(cx, params, self.state.clone(), body).await
        })
    }
}

type BoxedPageRenderer<V, S> = Arc<dyn for<'a> Fn(&'a Cx, V, S) -> BoxView<'a> + Send + Sync>;

/// Private request-context carrier populated by `PageExtractLayer` before layouts run.
struct ExtractedParams<P: Params> {
    route_id: RouteId,
    params: P::Value,
}

/// A pending page registration returned by [`Endpoint::page`] / [`Endpoint::page_with`].
///
/// Mounting installs a `RouteId`-gated layer at the page's path whenever `P::ARITY > 0`
/// or pre-dispatch checks (such as fail-closed auth admission verification) are attached,
/// so failures return **before** any Topcoat layout or page begins rendering.
pub struct PageBinding<P: Params, S: Clone + Send + Sync + 'static> {
    endpoint: Endpoint<Get, P>,
    state: S,
    context: ContextMap,
    pre_checks: Vec<PreCheckFn>,
    render: BoxedPageRenderer<P::Value, S>,
}

impl<P: Params, S: Clone + Send + Sync + 'static> PageBinding<P, S> {
    /// Borrows the [`Endpoint`] this page binding targets (usable by policy/metadata extensions).
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint<Get, P> {
        &self.endpoint
    }

    /// Returns `true` if this page binding already has a context entry of type `T`.
    #[must_use]
    pub fn contains_context<T: Any + Send + Sync>(&self) -> bool {
        self.context.get::<T>().is_some()
    }

    /// Attaches a value to this page's Topcoat route context (for metadata / Module #2 layers).
    #[must_use]
    pub fn with<T: Any + Send + Sync>(mut self, value: T) -> Self {
        self.context.insert(value);
        self
    }

    /// Attaches a fail-closed pre-dispatch check executed before any layout or page renders.
    #[doc(hidden)]
    #[must_use]
    pub fn with_precheck(
        mut self,
        check: impl Fn(&Cx) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.pre_checks.push(Arc::new(check));
        self
    }
}

impl<P: Params, S: Clone + Send + Sync + 'static> Mountable for PageBinding<P, S> {
    fn mount_into(self, mut builder: RouterBuilder) -> RouterBuilder {
        let is_root = self.endpoint.path().as_str().is_empty();
        // Non-root pages (path.len() > 0) always sort strictly inside root `Some("/")` layers
        // (CookieLayer, AuthLayer, FlashLayer) and before Layouts, so run pre_checks in the
        // pre-layout layer. Root pages (`/`) share path length 0 with `Some("/")` layers (where
        // Topcoat's LIFO would run a later layer OUTSIDE AuthLayer), so check them at render entry.
        let adapter_pre_checks = if is_root {
            self.pre_checks.into_boxed_slice()
        } else {
            if P::ARITY > 0 || !self.pre_checks.is_empty() {
                builder = builder.layer(PageExtractLayer {
                    endpoint: self.endpoint.clone(),
                    pre_checks: self.pre_checks.into_boxed_slice(),
                });
            }
            Box::new([])
        };
        builder.page(PageAdapter {
            endpoint: self.endpoint,
            state: self.state,
            context: self.context,
            pre_checks: adapter_pre_checks,
            render: self.render,
        })
    }
}

struct PageExtractLayer<P: Params> {
    endpoint: Endpoint<Get, P>,
    pre_checks: Box<[PreCheckFn]>,
}

impl<P: Params> Layer for PageExtractLayer<P> {
    fn path(&self) -> Option<&Path> {
        Some(self.endpoint.path())
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        Box::pin(async move {
            // Prefix layers also match sibling methods and descendants: only run for our exact RouteId.
            if !self.endpoint.is_current(cx) {
                return next.run(cx, body).await;
            }
            for check in &self.pre_checks {
                check(cx)?;
            }
            if P::ARITY == 0 {
                return next.run(cx, body).await;
            }
            let params = self.endpoint.extract(cx)?;
            let child = cx.with(ExtractedParams::<P> {
                route_id: self.endpoint.id(),
                params,
            });
            next.run(&child, body).await
        })
    }
}

struct PageAdapter<P: Params, S: Clone + Send + Sync + 'static> {
    endpoint: Endpoint<Get, P>,
    state: S,
    context: ContextMap,
    pre_checks: Box<[PreCheckFn]>,
    render: BoxedPageRenderer<P::Value, S>,
}

impl<P: Params, S: Clone + Send + Sync + 'static> Page for PageAdapter<P, S> {
    fn id(&self) -> RouteId {
        self.endpoint.id()
    }

    fn methods(&self) -> Methods<'_> {
        Methods::Only(&[Method::GET])
    }

    fn path(&self) -> &Path {
        self.endpoint.path()
    }

    fn context(&self) -> ContextMap {
        self.context.clone()
    }

    fn render<'a>(&'a self, cx: &'a Cx, _body: Body) -> BoxView<'a> {
        if !self.pre_checks.is_empty() {
            for check in &self.pre_checks {
                if let Err(err) = check(cx) {
                    return topcoat::view::ViewExt::boxed(topcoat::view::view! {
                        let () = Result::<()>::Err(err)?;
                    });
                }
            }
        }
        let params = if P::ARITY == 0 {
            P::decode(&[], &[]).expect("0-arity decode is infallible")
        } else {
            let extracted = try_context::<ExtractedParams<P>>(cx)
                .filter(|e| e.route_id == self.endpoint.id())
                .expect("PageExtractLayer always runs before PageAdapter::render");
            extracted.params.clone()
        };
        (self.render)(cx, params, self.state.clone())
    }
}

/// A [`Mountable`] route tree that also exposes its root [`Scope<()>`] so unified startup
/// builders (such as `cadre_data::CadreApp`) can automatically verify that every declared
/// [`Endpoint`] in the tree was mounted onto the [`Router`].
pub trait RouteTree: Mountable {
    /// Returns the root [`Scope<()>`] whose endpoint registry tracks this route tree.
    fn root_scope(&self) -> &Scope<()>;
}

/// One router-level conflict detected by [`verify_route_conflicts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteConflict {
    /// A static path shadows a parameterized sibling for an HTTP method the static path does
    /// not handle (Topcoat matches path before method, turning that method into `405`).
    StaticShadowsCaptureMethod {
        static_path: String,
        capture_path: String,
        shadowed_method: Method,
    },
}

impl fmt::Display for RouteConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaticShadowsCaptureMethod {
                static_path,
                capture_path,
                shadowed_method,
            } => write!(
                f,
                "static route `{static_path}` shadows `{shadowed_method} {capture_path}` (Topcoat matches paths before methods, returning 405 for `{shadowed_method} {static_path}`)"
            ),
        }
    }
}

/// Collection of route conflicts detected by [`verify_route_conflicts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteConflicts {
    conflicts: Vec<RouteConflict>,
}

impl RouteConflicts {
    /// All detected route conflicts.
    #[must_use]
    pub fn conflicts(&self) -> &[RouteConflict] {
        &self.conflicts
    }
}

impl fmt::Display for RouteConflicts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{} route conflict(s):", self.conflicts.len())?;
        for c in &self.conflicts {
            writeln!(f, "  - {c}")?;
        }
        Ok(())
    }
}

impl std::error::Error for RouteConflicts {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedSeg<'a> {
    Lit(&'a str),
    Param,
}

fn parse_registered_segments(path: &str) -> Vec<ParsedSeg<'_>> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return Vec::new();
    }
    trimmed
        .split('/')
        .map(|seg| {
            if seg.starts_with('{') && seg.ends_with('}') {
                ParsedSeg::Param
            } else {
                ParsedSeg::Lit(seg)
            }
        })
        .collect()
}

fn is_strict_static_shadow(static_segs: &[ParsedSeg<'_>], capture_segs: &[ParsedSeg<'_>]) -> bool {
    if static_segs.len() != capture_segs.len() {
        return false;
    }
    let mut strictly_more_static = false;
    for (s, c) in static_segs.iter().zip(capture_segs.iter()) {
        match (s, c) {
            (ParsedSeg::Lit(a), ParsedSeg::Lit(b)) if a == b => {}
            (ParsedSeg::Param, ParsedSeg::Param) => {}
            (ParsedSeg::Lit(_), ParsedSeg::Param) => strictly_more_static = true,
            _ => return false,
        }
    }
    strictly_more_static
}

/// Inspects all routes registered on `router` for cross-method static-over-capture shadowing
/// (e.g., `GET /orders/new` alongside `POST /orders/{id}` where Topcoat matches `/orders/new`
/// before checking the method and returns `405`).
pub fn verify_route_conflicts(router: &Router) -> std::result::Result<(), RouteConflicts> {
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct PathMethods {
        all: bool,
        only: HashSet<Method>,
    }

    let mut by_path: BTreeMap<String, PathMethods> = BTreeMap::new();
    for route in router.routes() {
        let raw = route.path().as_str();
        let norm = if raw.is_empty() {
            "/".to_owned()
        } else {
            raw.to_owned()
        };
        let entry = by_path.entry(norm).or_default();
        match route.methods() {
            Methods::Any => entry.all = true,
            Methods::Only(methods) => {
                for m in methods {
                    entry.only.insert(m.clone());
                    if m == Method::GET {
                        entry.only.insert(Method::HEAD);
                    }
                }
            }
        }
    }

    let entries: Vec<(String, Vec<ParsedSeg<'_>>, &PathMethods)> = by_path
        .iter()
        .map(|(p, m)| (p.clone(), parse_registered_segments(p), m))
        .collect();

    let mut conflicts = Vec::new();
    for (static_path, static_segs, static_methods) in &entries {
        if static_methods.all {
            continue;
        }
        for (capture_path, capture_segs, capture_methods) in &entries {
            if !is_strict_static_shadow(static_segs, capture_segs) {
                continue;
            }
            if capture_methods.all {
                conflicts.push(RouteConflict::StaticShadowsCaptureMethod {
                    static_path: static_path.clone(),
                    capture_path: capture_path.clone(),
                    shadowed_method: Method::POST,
                });
            } else {
                let mut shadowed: Vec<Method> = capture_methods
                    .only
                    .iter()
                    .filter(|m| !static_methods.only.contains(*m))
                    .cloned()
                    .collect();
                shadowed.sort_by(|a, b| a.as_str().cmp(b.as_str()));
                for m in shadowed {
                    conflicts.push(RouteConflict::StaticShadowsCaptureMethod {
                        static_path: static_path.clone(),
                        capture_path: capture_path.clone(),
                        shadowed_method: m,
                    });
                }
            }
        }
    }

    if conflicts.is_empty() {
        Ok(())
    } else {
        Err(RouteConflicts { conflicts })
    }
}
