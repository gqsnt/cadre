//! Route-local cross-origin HTTP access for bearer APIs.

use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
    time::Duration,
};

use cadre_core::PublicOrigin;
use cadre_route::{MethodMarker, Params, RouteBinding};
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use topcoat::{
    context::Cx,
    router::{
        Body, Layer, LayerFuture, Methods, Next, OriginPolicy, Path, RegisteredRoute, RouteId,
        Router, request::headers, request::method, response::Response, try_endpoint, try_route,
    },
};

/// Allowed origins and preflight settings for a bearer route.
#[derive(Clone, Debug)]
pub struct CorsPolicy {
    origins: Vec<String>,
    allowed_headers: Vec<HeaderName>,
    max_age: Option<Duration>,
}

impl CorsPolicy {
    /// Allows the given HTTP or HTTPS origins and defaults to Authorization and Content-Type.
    ///
    /// # Panics
    ///
    /// Panics if an origin is invalid.
    #[must_use]
    #[track_caller]
    pub fn origins(origins: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        Self {
            origins: origins
                .into_iter()
                .map(|origin| {
                    PublicOrigin::parse(origin.as_ref())
                        .expect("invalid CORS origin")
                        .to_string()
                })
                .collect(),
            allowed_headers: vec![header::AUTHORIZATION, header::CONTENT_TYPE],
            max_age: None,
        }
    }

    /// Returns the canonical origins allowed by this policy.
    pub fn allowed_origins(&self) -> &[String] {
        &self.origins
    }

    /// Replaces the list of allowed request headers.
    ///
    /// # Panics
    ///
    /// Panics if a header name is invalid.
    #[must_use]
    #[track_caller]
    pub fn allow_headers(mut self, names: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        self.allowed_headers = names
            .into_iter()
            .map(|name| {
                HeaderName::from_bytes(name.as_ref().as_bytes()).expect("invalid CORS header")
            })
            .collect();
        self
    }

    /// Sets how long browsers may cache a successful preflight.
    #[must_use]
    pub fn max_age(mut self, duration: Duration) -> Self {
        self.max_age = Some(duration);
        self
    }

    fn allowed_origin<'a>(&self, headers: &'a HeaderMap) -> Option<&'a HeaderValue> {
        let value = single_header(headers, header::ORIGIN)?;
        let origin = value.to_str().ok()?;
        self.origins
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(origin))
            .then_some(value)
    }

    fn allows_request_headers(&self, headers: &HeaderMap) -> bool {
        headers
            .get_all(header::ACCESS_CONTROL_REQUEST_HEADERS)
            .iter()
            .all(|value| {
                value.to_str().is_ok_and(|list| {
                    list.split(',').all(|name| {
                        HeaderName::from_bytes(name.trim().as_bytes())
                            .is_ok_and(|name| self.allowed_headers.contains(&name))
                    })
                })
            })
    }
}

/// Enables cross-origin HTTP access on a bearer route.
pub trait RouteCorsExt: Sized {
    /// Attaches route-local origin trust and the CORS policy.
    #[must_use]
    fn cors(self, policy: CorsPolicy) -> Self;
}

impl<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static, N: cadre_core::List> RouteCorsExt
    for RouteBinding<M, P, S, N>
{
    fn cors(self, policy: CorsPolicy) -> Self {
        let origin_policy =
            OriginPolicy::trust_origins(policy.allowed_origins().iter().map(String::as_str));
        self.with(origin_policy).with(policy)
    }
}

#[derive(Default)]
struct CorsRoutes {
    policies: HashMap<RouteId, CorsPolicy>,
    preflights: HashMap<String, HashMap<Method, RouteId>>,
}

/// Serves registered preflights and adds CORS response headers to declared bearer routes.
///
/// Install outside authentication and error rendering, then initialize with
/// [`verify_and_register_cors`] before serving requests.
#[derive(Clone, Default)]
pub struct CorsLayer(Arc<OnceLock<CorsRoutes>>);

/// Verifies bearer admission and registers a public OPTIONS handler for each CORS endpoint.
///
/// Topcoat's immutable routing table is the source of path matches. The layer
/// serves OPTIONS at the matched endpoint before authentication runs.
pub fn verify_and_register_cors(
    router: &Router,
    layer: &CorsLayer,
    is_bearer: impl Fn(&RegisteredRoute<'_>) -> bool,
    errors: &mut Vec<String>,
) {
    let mut routes = CorsRoutes::default();
    for route in router.routes() {
        let Some(policy) = route.context().get::<CorsPolicy>() else {
            continue;
        };
        let path = route.path();
        if !is_bearer(&route) {
            errors.push(format!("CORS on `{path}` requires Guard::Bearer"));
            continue;
        }
        let Methods::Only(methods) = route.methods() else {
            errors.push(format!("CORS on `{path}` requires explicit HTTP methods"));
            continue;
        };
        routes.policies.insert(route.id(), policy.clone());
        let preflight = routes
            .preflights
            .entry(path.as_str().to_owned())
            .or_default();
        preflight.extend(methods.iter().cloned().map(|method| (method, route.id())));
    }
    for route in router.routes() {
        if routes.preflights.contains_key(route.path().as_str())
            && match route.methods() {
                Methods::Only(methods) => methods.contains(&Method::OPTIONS),
                Methods::Any => true,
            }
        {
            errors.push(format!(
                "CORS preflight conflicts with registered OPTIONS on `{}`",
                route.path()
            ));
        }
    }
    if layer.0.set(routes).is_err() {
        errors.push("CORS routes were already registered on this layer".into());
    }
}

impl Layer for CorsLayer {
    fn path(&self) -> Option<&Path> {
        None
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        Box::pin(async move {
            let Some(routes) = self.0.get() else {
                return next.run(cx, body).await;
            };
            let request_headers = headers(cx);
            let matched = try_route(cx);
            if *method(cx) == Method::OPTIONS
                && matched.is_none()
                && let Some(endpoint) = try_endpoint(cx)
                && let Some(methods) = routes.preflights.get(endpoint.path().as_str())
            {
                return Ok(preflight(request_headers, methods, &routes.policies));
            }

            let mut response = next.run(cx, body).await?;
            if let Some(policy) = matched.and_then(|route| routes.policies.get(&route.id())) {
                let headers = response.headers_mut();
                headers.append(header::VARY, HeaderValue::from_static("Origin"));
                if let Some(origin) = policy.allowed_origin(request_headers) {
                    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
                }
            }
            Ok(response)
        })
    }
}

fn single_header(headers: &HeaderMap, name: HeaderName) -> Option<&HeaderValue> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

fn preflight(
    headers: &HeaderMap,
    methods: &HashMap<Method, RouteId>,
    policies: &HashMap<RouteId, CorsPolicy>,
) -> Response {
    let mut response = Response::new(Body::empty());
    let negotiation = || {
        let requested = single_header(headers, header::ACCESS_CONTROL_REQUEST_METHOD)?;
        let method = Method::from_bytes(requested.as_bytes()).ok()?;
        let policy = policies.get(methods.get(&method)?)?;
        let origin = policy.allowed_origin(headers)?;
        policy
            .allows_request_headers(headers)
            .then_some((requested, policy, origin))
    };
    response
        .headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Origin"));
    let Some((method, policy, origin)) = negotiation() else {
        *response.status_mut() = StatusCode::FORBIDDEN;
        return response;
    };

    *response.status_mut() = StatusCode::NO_CONTENT;
    let headers = response.headers_mut();
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
    headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, method.clone());
    if !policy.allowed_headers.is_empty() {
        let names = policy
            .allowed_headers
            .iter()
            .map(HeaderName::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            names.parse().expect("valid header name list"),
        );
    }
    if let Some(max_age) = policy.max_age {
        headers.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from(max_age.as_secs()),
        );
    }
    response
}
