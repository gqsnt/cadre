//! Composable typed path prefixes (`Scope<P>`), per-mount handles (`Endpoint<M, P>`),
//! and native Topcoat 0.12.1 `Route` / `Page` registration adapters.

use std::{any::Any, future::Future, marker::PhantomData, sync::Arc};

use topcoat::{
    Error, Result,
    context::{ContextMap, Cx, try_context},
    router::{
        Body, Layer, LayerFuture, Method, Methods, Next, Page, Path, PathBuf, Route, RouteFuture,
        RouteId, RouterBuilder, request::uri, response::Response, try_route,
    },
    view::BoxView,
};

use crate::{
    codec::{UrlError, validate_literal_segment, validate_param_name},
    method::{Delete, Get, Head, MethodMarker, Options, Patch, Post, Put},
    params::{ParamSegment, Params, PushParam},
    url::RouteUrl,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Literal(&'static str),
    Param(&'static str),
}

#[derive(Debug)]
struct ScopeInner {
    path: PathBuf,
    segments: Box<[Segment]>,
    param_names: Box<[&'static str]>,
    param_indices: Box<[usize]>,
}

impl ScopeInner {
    fn from_segments(segments: Vec<Segment>) -> Self {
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
/// finalize endpoints with [`Scope::get`], [`Scope::post`], etc., or attach
/// prefix-scoped Topcoat [`Layer`]s / [`Layout`](topcoat::router::Layout)s via
/// [`Scope::path`] and [`Scope::extract_prefix`].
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
    /// Creates the root prefix (`/`).
    #[must_use]
    pub fn root() -> Self {
        Self {
            inner: Arc::new(ScopeInner::from_segments(Vec::new())),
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
    /// Panics if `segment` is empty, `.`, `..`, or contains any byte outside
    /// RFC 3986 ASCII unreserved characters (`A-Za-z0-9-._~`).
    #[must_use]
    pub fn lit(&self, segment: &'static str) -> Self {
        validate_literal_segment(segment);
        let mut segments = self.inner.segments.to_vec();
        segments.push(Segment::Literal(segment));
        Self {
            inner: Arc::new(ScopeInner::from_segments(segments)),
            _params: PhantomData,
        }
    }

    /// Appends one typed single-segment capture `{name}`.
    ///
    /// # Panics
    ///
    /// Panics if `name` is not a valid ASCII identifier or duplicates an
    /// earlier parameter name in this scope.
    #[must_use]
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
            inner: Arc::new(ScopeInner::from_segments(segments)),
            _params: PhantomData,
        }
    }

    /// Finalizes a `GET` endpoint with a fresh Topcoat [`RouteId`].
    #[must_use]
    pub fn get(&self) -> Endpoint<Get, P> {
        self.endpoint()
    }

    /// Finalizes a `POST` endpoint with a fresh Topcoat [`RouteId`].
    #[must_use]
    pub fn post(&self) -> Endpoint<Post, P> {
        self.endpoint()
    }

    /// Finalizes a `PUT` endpoint with a fresh Topcoat [`RouteId`].
    #[must_use]
    pub fn put(&self) -> Endpoint<Put, P> {
        self.endpoint()
    }

    /// Finalizes a `PATCH` endpoint with a fresh Topcoat [`RouteId`].
    #[must_use]
    pub fn patch(&self) -> Endpoint<Patch, P> {
        self.endpoint()
    }

    /// Finalizes a `DELETE` endpoint with a fresh Topcoat [`RouteId`].
    #[must_use]
    pub fn delete(&self) -> Endpoint<Delete, P> {
        self.endpoint()
    }

    /// Finalizes a `HEAD` endpoint with a fresh Topcoat [`RouteId`].
    #[must_use]
    pub fn head(&self) -> Endpoint<Head, P> {
        self.endpoint()
    }

    /// Finalizes an `OPTIONS` endpoint with a fresh Topcoat [`RouteId`].
    #[must_use]
    pub fn options(&self) -> Endpoint<Options, P> {
        self.endpoint()
    }

    fn endpoint<M: MethodMarker>(&self) -> Endpoint<M, P> {
        debug_assert_eq!(self.inner.param_names.len(), P::ARITY);
        debug_assert_eq!(self.inner.param_indices.len(), P::ARITY);

        Endpoint {
            inner: Arc::new(EndpointInner {
                id: RouteId::new(),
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
        RouteUrl::new(self.inner.display_path().to_owned())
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
            return Ok(RouteUrl::new("/".to_owned()));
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
        Ok(RouteUrl::new(out))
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

    /// Creates a route binding for an ordinary async handler borrowing `cx: &Cx`.
    ///
    /// - 0 captures: `async fn(&Cx, Body) -> Result<Response>`
    /// - 1 capture:  `async fn(&Cx, A, Body) -> Result<Response>`
    /// - 2+ captures: `async fn(&Cx, (A, B, ...), Body) -> Result<Response>`
    pub fn route<H>(&self, handler: H) -> RouteBinding<M, P, ()>
    where
        H: RouteHandler<P>,
    {
        let endpoint = self.clone();
        RouteBinding {
            endpoint,
            state: (),
            context: ContextMap::new(),
            handler: Arc::new(move |cx, params, (), body| handler.call(cx, params, body)),
        }
    }

    /// Creates a route binding that also passes per-mount state `S` (e.g. `OrdersRoutes`)
    /// into the handler, guaranteeing at compile time that the mount's handles are supplied.
    ///
    /// - 0 captures: `async fn(&Cx, S, Body) -> Result<Response>`
    /// - 1 capture:  `async fn(&Cx, A, S, Body) -> Result<Response>`
    /// - 2+ captures: `async fn(&Cx, (A, B, ...), S, Body) -> Result<Response>`
    pub fn route_with<S, H>(&self, state: S, handler: H) -> RouteBinding<M, P, S>
    where
        S: Clone + Send + Sync + 'static,
        H: RouteHandlerWith<P, S>,
    {
        let endpoint = self.clone();
        RouteBinding {
            endpoint,
            state,
            context: ContextMap::new(),
            handler: Arc::new(move |cx, params, st, body| handler.call(cx, params, st, body)),
        }
    }

    /// Registers a route handler directly onto a Topcoat [`RouterBuilder`].
    #[must_use]
    pub fn register_route<H>(&self, builder: RouterBuilder, handler: H) -> RouterBuilder
    where
        H: RouteHandler<P>,
    {
        self.route(handler).register(builder)
    }

    /// Registers a route handler with per-mount state `S` onto a Topcoat [`RouterBuilder`].
    #[must_use]
    pub fn register_route_with<S, H>(
        &self,
        builder: RouterBuilder,
        state: S,
        handler: H,
    ) -> RouterBuilder
    where
        S: Clone + Send + Sync + 'static,
        H: RouteHandlerWith<P, S>,
    {
        self.route_with(state, handler).register(builder)
    }
}

impl<P: Params> Endpoint<Get, P> {
    /// Creates a page binding for a Topcoat view handler.
    ///
    /// - 0 captures: `fn(&Cx, Body) -> BoxView<'_>`
    /// - 1 capture:  `fn(&Cx, A, Body) -> BoxView<'_>`
    /// - 2+ captures: `fn(&Cx, (A, B, ...), Body) -> BoxView<'_>`
    pub fn page<H>(&self, render: H) -> PageBinding<P, ()>
    where
        H: PageHandler<P>,
    {
        PageBinding {
            endpoint: self.clone(),
            state: (),
            context: ContextMap::new(),
            render: Arc::new(move |cx, params, (), body| render.render(cx, params, body)),
        }
    }

    /// Creates a page binding that also passes per-mount state `S` into the page renderer.
    ///
    /// - 0 captures: `fn(&Cx, S, Body) -> BoxView<'_>`
    /// - 1 capture:  `fn(&Cx, A, S, Body) -> BoxView<'_>`
    /// - 2+ captures: `fn(&Cx, (A, B, ...), S, Body) -> BoxView<'_>`
    pub fn page_with<S, H>(&self, state: S, render: H) -> PageBinding<P, S>
    where
        S: Clone + Send + Sync + 'static,
        H: PageHandlerWith<P, S>,
    {
        PageBinding {
            endpoint: self.clone(),
            state,
            context: ContextMap::new(),
            render: Arc::new(move |cx, params, st, body| render.render(cx, params, st, body)),
        }
    }

    /// Registers a page renderer directly onto a Topcoat [`RouterBuilder`].
    #[must_use]
    pub fn register_page<H>(&self, builder: RouterBuilder, render: H) -> RouterBuilder
    where
        H: PageHandler<P>,
    {
        self.page(render).register(builder)
    }

    /// Registers a page renderer with per-mount state `S` onto a Topcoat [`RouterBuilder`].
    #[must_use]
    pub fn register_page_with<S, H>(
        &self,
        builder: RouterBuilder,
        state: S,
        render: H,
    ) -> RouterBuilder
    where
        S: Clone + Send + Sync + 'static,
        H: PageHandlerWith<P, S>,
    {
        self.page_with(state, render).register(builder)
    }
}

// --- Zero-ceremony HRTB handler traits (stable Rust, no 'static future bound) ---

/// An async route handler accepting typed parameters `P::Value` (omitted when `P = ()`).
pub trait RouteHandler<P: Params>: Send + Sync + 'static {
    fn call<'cx>(&self, cx: &'cx Cx, params: P::Value, body: Body) -> RouteFuture<'cx>;
}

/// An async route handler accepting typed parameters `P::Value` (omitted when `P = ()`)
/// plus per-mount state `S`.
pub trait RouteHandlerWith<P: Params, S>: Send + Sync + 'static {
    fn call<'cx>(&self, cx: &'cx Cx, params: P::Value, state: S, body: Body) -> RouteFuture<'cx>;
}

/// A Topcoat page renderer accepting typed parameters `P::Value` (omitted when `P = ()`).
pub trait PageHandler<P: Params>: Send + Sync + 'static {
    fn render<'a>(&self, cx: &'a Cx, params: P::Value, body: Body) -> BoxView<'a>;
}

/// A Topcoat page renderer accepting typed parameters `P::Value` (omitted when `P = ()`)
/// plus per-mount state `S`.
pub trait PageHandlerWith<P: Params, S>: Send + Sync + 'static {
    fn render<'a>(&self, cx: &'a Cx, params: P::Value, state: S, body: Body) -> BoxView<'a>;
}

/// Helper trait bridging higher-ranked `async fn(&Cx, ...) -> Result<Response>` into `RouteFuture`.
pub trait AsyncFn2<'cx, B>: Send + Sync + 'static {
    type Future: Future<Output = Result<Response>> + Send + 'cx;
    fn invoke(&self, cx: &'cx Cx, b: B) -> Self::Future;
}

impl<'cx, F, Fut, B> AsyncFn2<'cx, B> for F
where
    F: Fn(&'cx Cx, B) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Response>> + Send + 'cx,
{
    type Future = Fut;
    fn invoke(&self, cx: &'cx Cx, b: B) -> Self::Future {
        (self)(cx, b)
    }
}

pub trait AsyncFn3<'cx, B, C>: Send + Sync + 'static {
    type Future: Future<Output = Result<Response>> + Send + 'cx;
    fn invoke(&self, cx: &'cx Cx, b: B, c: C) -> Self::Future;
}

impl<'cx, F, Fut, B, C> AsyncFn3<'cx, B, C> for F
where
    F: Fn(&'cx Cx, B, C) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Response>> + Send + 'cx,
{
    type Future = Fut;
    fn invoke(&self, cx: &'cx Cx, b: B, c: C) -> Self::Future {
        (self)(cx, b, c)
    }
}

pub trait AsyncFn4<'cx, B, C, D>: Send + Sync + 'static {
    type Future: Future<Output = Result<Response>> + Send + 'cx;
    fn invoke(&self, cx: &'cx Cx, b: B, c: C, d: D) -> Self::Future;
}

impl<'cx, F, Fut, B, C, D> AsyncFn4<'cx, B, C, D> for F
where
    F: Fn(&'cx Cx, B, C, D) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Response>> + Send + 'cx,
{
    type Future = Fut;
    fn invoke(&self, cx: &'cx Cx, b: B, c: C, d: D) -> Self::Future {
        (self)(cx, b, c, d)
    }
}

// 0-capture handlers omit `()` from their signature.
impl<F> RouteHandler<()> for F
where
    F: for<'cx> AsyncFn2<'cx, Body>,
{
    fn call<'cx>(&self, cx: &'cx Cx, (): (), body: Body) -> RouteFuture<'cx> {
        Box::pin(self.invoke(cx, body))
    }
}

impl<S, F> RouteHandlerWith<(), S> for F
where
    S: Send + 'static,
    F: for<'cx> AsyncFn3<'cx, S, Body>,
{
    fn call<'cx>(&self, cx: &'cx Cx, (): (), state: S, body: Body) -> RouteFuture<'cx> {
        Box::pin(self.invoke(cx, state, body))
    }
}

impl<F> PageHandler<()> for F
where
    F: for<'a> Fn(&'a Cx, Body) -> BoxView<'a> + Send + Sync + 'static,
{
    fn render<'a>(&self, cx: &'a Cx, (): (), body: Body) -> BoxView<'a> {
        (self)(cx, body)
    }
}

impl<S, F> PageHandlerWith<(), S> for F
where
    F: for<'a> Fn(&'a Cx, S, Body) -> BoxView<'a> + Send + Sync + 'static,
{
    fn render<'a>(&self, cx: &'a Cx, (): (), state: S, body: Body) -> BoxView<'a> {
        (self)(cx, state, body)
    }
}

// 1..=6 capture handlers receive `P::Value` (bare `A` for 1 capture, flat tuple for 2..=6).
macro_rules! impl_nonempty_handlers {
    ($($T:ident),+) => {
        impl<$($T: ParamSegment),+, F> RouteHandler<($($T,)+)> for F
        where
            F: for<'cx> AsyncFn3<'cx, <($($T,)+) as Params>::Value, Body>,
        {
            fn call<'cx>(
                &self,
                cx: &'cx Cx,
                params: <($($T,)+) as Params>::Value,
                body: Body,
            ) -> RouteFuture<'cx> {
                Box::pin(self.invoke(cx, params, body))
            }
        }

        impl<$($T: ParamSegment),+, S, F> RouteHandlerWith<($($T,)+), S> for F
        where
            S: Send + 'static,
            F: for<'cx> AsyncFn4<'cx, <($($T,)+) as Params>::Value, S, Body>,
        {
            fn call<'cx>(
                &self,
                cx: &'cx Cx,
                params: <($($T,)+) as Params>::Value,
                state: S,
                body: Body,
            ) -> RouteFuture<'cx> {
                Box::pin(self.invoke(cx, params, state, body))
            }
        }

        impl<$($T: ParamSegment),+, F> PageHandler<($($T,)+)> for F
        where
            F: for<'a> Fn(&'a Cx, <($($T,)+) as Params>::Value, Body) -> BoxView<'a>
                + Send
                + Sync
                + 'static,
        {
            fn render<'a>(
                &self,
                cx: &'a Cx,
                params: <($($T,)+) as Params>::Value,
                body: Body,
            ) -> BoxView<'a> {
                (self)(cx, params, body)
            }
        }

        impl<$($T: ParamSegment),+, S, F> PageHandlerWith<($($T,)+), S> for F
        where
            F: for<'a> Fn(&'a Cx, <($($T,)+) as Params>::Value, S, Body) -> BoxView<'a>
                + Send
                + Sync
                + 'static,
        {
            fn render<'a>(
                &self,
                cx: &'a Cx,
                params: <($($T,)+) as Params>::Value,
                state: S,
                body: Body,
            ) -> BoxView<'a> {
                (self)(cx, params, state, body)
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

// --- Native Topcoat Route / Page bindings & adapters ---

type BoxedRouteHandler<V, S> =
    Arc<dyn for<'cx> Fn(&'cx Cx, V, S, Body) -> RouteFuture<'cx> + Send + Sync>;

/// A pending route registration returned by [`Endpoint::route`] / [`Endpoint::route_with`].
///
/// Attach route-level metadata with [`.with(value)`](Self::with) (readable from
/// layers via `topcoat::context::try_context` and from `Router::routes()`), then
/// call [`.register(builder)`](Self::register).
pub struct RouteBinding<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static> {
    endpoint: Endpoint<M, P>,
    state: S,
    context: ContextMap,
    handler: BoxedRouteHandler<P::Value, S>,
}

impl<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static> RouteBinding<M, P, S> {
    /// Attaches a value to this route's Topcoat route context (for metadata / Module #2 layers).
    #[must_use]
    pub fn with<T: Any + Send + Sync>(mut self, value: T) -> Self {
        self.context.insert(value);
        self
    }

    /// Registers this route on `builder`.
    #[must_use]
    pub fn register(self, builder: RouterBuilder) -> RouterBuilder {
        builder.route(RouteAdapter {
            endpoint: self.endpoint,
            state: self.state,
            context: self.context,
            handler: self.handler,
        })
    }
}

struct RouteAdapter<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static> {
    endpoint: Endpoint<M, P>,
    state: S,
    context: ContextMap,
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
            let params = self.endpoint.extract(cx)?;
            (self.handler)(cx, params, self.state.clone(), body).await
        })
    }
}

type BoxedPageRenderer<V, S> = Arc<dyn for<'a> Fn(&'a Cx, V, S, Body) -> BoxView<'a> + Send + Sync>;

/// Private request-context carrier populated by `PageExtractLayer` before layouts run.
struct ExtractedParams<P: Params> {
    route_id: RouteId,
    params: P::Value,
}

/// A pending page registration returned by [`Endpoint::page`] / [`Endpoint::page_with`].
///
/// When `P::ARITY > 0`, [`register`](Self::register) also installs a `RouteId`-gated
/// extraction layer at the page's path so invalid captures return `400 Bad Request`
/// **before** any Topcoat layout or page begins rendering.
pub struct PageBinding<P: Params, S: Clone + Send + Sync + 'static> {
    endpoint: Endpoint<Get, P>,
    state: S,
    context: ContextMap,
    render: BoxedPageRenderer<P::Value, S>,
}

impl<P: Params, S: Clone + Send + Sync + 'static> PageBinding<P, S> {
    /// Attaches a value to this page's Topcoat route context (for metadata / Module #2 layers).
    #[must_use]
    pub fn with<T: Any + Send + Sync>(mut self, value: T) -> Self {
        self.context.insert(value);
        self
    }

    /// Registers this page (and its pre-layout extraction layer when `P::ARITY > 0`) on `builder`.
    #[must_use]
    pub fn register(self, mut builder: RouterBuilder) -> RouterBuilder {
        if P::ARITY > 0 {
            builder = builder.layer(PageExtractLayer {
                endpoint: self.endpoint.clone(),
            });
        }
        builder.page(PageAdapter {
            endpoint: self.endpoint,
            state: self.state,
            context: self.context,
            render: self.render,
        })
    }
}

struct PageExtractLayer<P: Params> {
    endpoint: Endpoint<Get, P>,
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

    fn render<'a>(&'a self, cx: &'a Cx, body: Body) -> BoxView<'a> {
        let params = if P::ARITY == 0 {
            P::decode(&[], &[]).expect("0-arity decode is infallible")
        } else {
            let extracted = try_context::<ExtractedParams<P>>(cx)
                .filter(|e| e.route_id == self.endpoint.id())
                .expect("PageExtractLayer always runs before PageAdapter::render");
            extracted.params.clone()
        };
        (self.render)(cx, params, self.state.clone(), body)
    }
}
