//! Pathless [`ErrorLayer`] (wrapping matched routes as well as unmatched `404`/`405`),
//! custom [`ErrorMapper`] seam, [`ErrorObserver`] for 5xx correlation-ID logging/telemetry,
//! optional [`HtmlErrorRenderer`], RFC 9457 JSON rendering, strict protocol header preservation,
//! `RewriteError` passthrough, and `Profile`-governed `5xx` redaction.

use std::sync::Arc;

use cadre_core::{Format, Profile, RequestId, SignedQueryDecodeError, WwwAuthenticate};
use cadre_route::{Get, Mountable, RouteUrl};
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use topcoat::{
    Error, Result,
    context::{ContextMap, Cx, try_context},
    router::{
        Body, Layer, LayerFuture, Next, Path, RouterBuilder,
        error::{
            BadRequestError, ContentTooLargeError, ForbiddenError, MethodNotAllowedError,
            NotFoundError, RedirectError, RewriteError, SeeOther, ServiceUnavailableError,
            TooManyRequestsError, UnauthorizedError,
        },
        request::method,
        response::{IntoResponse, Response},
    },
};

#[derive(Clone, Copy)]
struct ErrorLayerMounted;

use crate::{
    format::{FormatErrors, resolve_format, verify_router_formats},
    problem::{Problem, render_default_html},
    validated::ValidationError,
};

const X_CORRELATION_ID: HeaderName = HeaderName::from_static("x-correlation-id");

/// Synchronous application domain error mapper consulted by [`ErrorLayer`] only for
/// errors not already claimed by security, redirect, rewrite, validation, or Topcoat
/// protocol errors.
///
/// Multiple mappers may be registered via [`ErrorLayer::with_mapper`] and are tried in
/// registration order (first `Some(Problem)` wins).
///
/// An `ErrorMapper` can therefore map custom domain and database errors (e.g.
/// `BillingError::OverRefund` -> `409` or `DataErrorMapper`) without ever being able to
/// hijack or downgrade `401`/`403`/`404`/`405`/`413`/`429`/`503`, redirects, rewrites,
/// or un-redact a `5xx` response in `Production`/`Test`.
pub trait ErrorMapper: Send + Sync + 'static {
    /// Returns `Some(Problem)` to claim `error`, or `None` to fall through to subsequent mappers
    /// or redacted `500`.
    fn map(&self, cx: &Cx, error: &Error) -> Option<Problem>;
}

/// An application error with a structured HTTP representation.
pub trait IntoProblem: std::error::Error + Send + Sync + 'static {
    /// Builds the problem to render for this error.
    #[expect(
        clippy::wrong_self_convention,
        reason = "Error mappers borrow the error"
    )]
    fn into_problem(&self) -> Problem;
}

struct ProblemTypeMapper<E>(std::marker::PhantomData<E>);

impl<E: IntoProblem> ErrorMapper for ProblemTypeMapper<E> {
    fn map(&self, _cx: &Cx, error: &Error) -> Option<Problem> {
        error.downcast_ref::<E>().map(E::into_problem)
    }
}

/// Optional custom HTML error renderer for [`ErrorLayer`] when rendering [`Format::Html`] errors.
///
/// **Security note:** `problem.detail()`, `problem.errors()`, and `problem.title()` may contain
/// attacker-influenced text (such as decode descriptions or field names) or internal error chains
/// in `Profile::Development`. Always escape interpolated strings with [`escape_html`](crate::escape_html).
pub trait HtmlErrorRenderer: Send + Sync + 'static {
    /// Renders `problem` into a complete HTML string (`text/html; charset=utf-8`).
    fn render(&self, cx: &Cx, problem: &Problem) -> String;
}

/// Server-side sink invoked whenever [`ErrorLayer`] emits a `5xx` response carrying a
/// `correlation_id`, so operators can always correlate a client's `X-Correlation-Id` back to
/// the underlying internal error chain.
///
/// Implemented automatically for closures `Fn(&Cx, &str, &Error) + Send + Sync + 'static`.
/// When no custom observer is configured, [`ErrorLayer`] logs the correlation ID and error
/// chain to `stderr` so production `5xx` causes are never silently dropped.
pub trait ErrorObserver: Send + Sync + 'static {
    /// Records the server-side error associated with `correlation_id`.
    fn on_server_error(&self, cx: &Cx, correlation_id: &str, error: &Error);
}

impl<F> ErrorObserver for F
where
    F: Fn(&Cx, &str, &Error) + Send + Sync + 'static,
{
    fn on_server_error(&self, cx: &Cx, correlation_id: &str, error: &Error) {
        (self)(cx, correlation_id, error);
    }
}

#[derive(Clone)]
struct ErrorLayerInner {
    profile: Profile,
    mappers: Vec<Arc<dyn ErrorMapper>>,
    html_renderer: Option<Arc<dyn HtmlErrorRenderer>>,
    observer: Option<Arc<dyn ErrorObserver>>,
    html_unauthorized_redirect: Option<RouteUrl<Get>>,
}

/// Pathless Topcoat [`Layer`] (`path() == None`) rendering errors in the route's authoritative
/// [`Format`] (`text/html; charset=utf-8` or RFC 9457 `application/problem+json`).
///
/// Because `path()` is `None`, Topcoat executes `ErrorLayer` outside all pathed layers
/// (`CookieLayer` and `AuthLayer` at `Some("/")`) and also wraps unmatched `404`/`405` dispatches.
/// Note that among multiple *pathless* layers, Topcoat runs the **last-registered** pathless
/// layer outermost — register `ErrorLayer` after any other pathless layer whose errors you
/// want it to format.
///
/// # What `ErrorLayer` deliberately does NOT cover (Topcoat upstream boundaries)
/// - Pre-layer `OriginPolicy` rejections (run before any layer in Topcoat `0.12.1`)
/// - Early request-identity failures
/// - Router panic catch-unwind fallback
/// - Failures emitted after a streaming response has already committed
#[derive(Clone)]
pub struct ErrorLayer {
    inner: Arc<ErrorLayerInner>,
}

impl ErrorLayer {
    /// Creates an [`ErrorLayer`] governed by the explicit deployment [`Profile`].
    ///
    /// - `Profile::Production` and `Profile::Test`: redact `5xx` responses to a safe message
    ///   plus `X-Correlation-Id`, and notify the [`ErrorObserver`] (or `stderr` by default).
    /// - `Profile::Development`: include the full error chain in `500` detail alongside the
    ///   correlation ID.
    #[must_use]
    pub fn new(profile: Profile) -> Self {
        Self {
            inner: Arc::new(ErrorLayerInner {
                profile,
                mappers: Vec::new(),
                html_renderer: None,
                observer: None,
                html_unauthorized_redirect: None,
            }),
        }
    }

    /// Appends a custom [`ErrorMapper`] to the mapper chain (tried in registration order;
    /// calling `with_mapper` multiple times composes mappers instead of overwriting earlier ones).
    #[must_use]
    pub fn with_mapper<M: ErrorMapper>(mut self, mapper: M) -> Self {
        Arc::make_mut(&mut self.inner)
            .mappers
            .push(Arc::new(mapper));
        self
    }

    /// Appends a mapper that renders errors of type `E` through [`IntoProblem`].
    #[must_use]
    pub fn with_problem_type<E: IntoProblem>(self) -> Self {
        self.with_mapper(ProblemTypeMapper::<E>(std::marker::PhantomData))
    }

    /// Redirects unauthenticated HTML `GET`/`HEAD` requests (`401 Unauthorized`) to a typed
    /// `RouteUrl<Get>` login destination (`303 See Other`).
    ///
    /// Never affects `Format::Json` APIs, unsafe methods (`POST`/`PUT`/`PATCH`/`DELETE`), or
    /// `403`/`404`/`405`/`429`/`5xx` responses.
    #[must_use]
    pub fn with_html_unauthorized_redirect(mut self, login_url: RouteUrl<Get>) -> Self {
        Arc::make_mut(&mut self.inner).html_unauthorized_redirect = Some(login_url);
        self
    }

    /// Installs a custom [`HtmlErrorRenderer`] for [`Format::Html`] error responses.
    #[must_use]
    pub fn with_html_renderer<R: HtmlErrorRenderer>(mut self, renderer: R) -> Self {
        Arc::make_mut(&mut self.inner).html_renderer = Some(Arc::new(renderer));
        self
    }

    /// Installs a custom [`ErrorObserver`] (e.g. `tracing::error!` or telemetry hook) called
    /// on every `5xx` response with the exact `correlation_id` sent to the client.
    #[must_use]
    pub fn with_observer<O: ErrorObserver>(mut self, observer: O) -> Self {
        Arc::make_mut(&mut self.inner).observer = Some(Arc::new(observer));
        self
    }

    /// Verifies that every route registered on `router` has an explicit [`Format`] attached
    /// (via `.format(Format::Html | Format::Json)` or `PolicyGroup::format(...)`).
    pub fn verify_formats(
        &self,
        router: &topcoat::router::Router,
    ) -> std::result::Result<(), FormatErrors> {
        verify_router_formats(router)
    }

    /// Panics at startup if any registered route on `router` is missing an explicit [`Format`].
    ///
    /// # Panics
    ///
    /// Panics listing every offending route path.
    #[track_caller]
    pub fn assert_formats_valid(&self, router: &topcoat::router::Router) {
        if let Err(err) = self.verify_formats(router) {
            panic!("{err}");
        }
    }

    fn record_server_error(&self, cx: &Cx, correlation_id: &str, error: &Error) {
        match &self.inner.observer {
            Some(observer) => observer.on_server_error(cx, correlation_id, error),
            None => {
                eprintln!(
                    "cadre-forms server_error correlation_id={correlation_id} error={}",
                    format_server_diagnostic(error)
                );
            }
        }
    }

    fn build_response(&self, cx: &Cx, problem: &Problem, extra_headers: HeaderMap) -> Response {
        let format = resolve_format(cx);
        let (content_type, body_bytes) = match format {
            Format::Json => {
                let bytes = serde_json::to_vec(&problem.to_body()).unwrap_or_else(|_| {
                    br#"{"status":500,"code":"internal_error","title":"Internal Server Error"}"#
                        .to_vec()
                });
                ("application/problem+json", bytes)
            }
            Format::Html => {
                let html = match &self.inner.html_renderer {
                    Some(renderer) => renderer.render(cx, problem),
                    None => render_default_html(problem),
                };
                ("text/html; charset=utf-8", html.into_bytes())
            }
        };

        let mut builder = http::Response::builder()
            .status(problem.status())
            .header(header::CONTENT_TYPE, content_type);

        if let Some(cid) = problem.correlation_id()
            && let Ok(val) = HeaderValue::from_str(cid)
        {
            builder = builder.header(X_CORRELATION_ID, val);
        }

        let mut response = builder
            .body(Body::from(body_bytes))
            .unwrap_or_else(|_| http::Response::new(Body::from("internal server error")));

        let mut last_name: Option<HeaderName> = None;
        for (name, val) in extra_headers {
            if let Some(n) = name {
                last_name = Some(n);
            }
            if let Some(n) = &last_name {
                response.headers_mut().append(n, val);
            }
        }

        response
    }

    fn internal_problem(&self, cx: &Cx, error: &Error) -> Problem {
        let cid = correlation_id(cx).unwrap_or_else(generate_correlation_id);
        self.record_server_error(cx, &cid, error);
        let detail = if self.inner.profile.show_error_details() {
            format_error_chain(error)
        } else {
            "An internal error occurred.".to_owned()
        };
        Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "Internal Server Error",
        )
        .with_detail(detail)
        .with_correlation_id(cid)
    }

    /// Ensures any `5xx` [`Problem`] (whether returned directly or produced by an [`ErrorMapper`])
    /// obeys `Profile` redaction and always records a server-side correlation ID.
    fn sanitize_problem(&self, cx: &Cx, problem: &Problem, source_error: &Error) -> Problem {
        if !problem.status().is_server_error() {
            return problem.clone();
        }
        let cid = correlation_id(cx)
            .or_else(|| problem.correlation_id().map(ToOwned::to_owned))
            .unwrap_or_else(generate_correlation_id);
        self.record_server_error(cx, &cid, source_error);

        if self.inner.profile.show_error_details() {
            return problem.clone().with_correlation_id(cid);
        }

        if problem.status() == StatusCode::INTERNAL_SERVER_ERROR {
            Problem::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Internal Server Error",
            )
            .with_detail("An internal error occurred.")
            .with_correlation_id(cid)
        } else {
            Problem::new(
                problem.status(),
                problem.code().to_owned(),
                problem.title().to_owned(),
            )
            .with_detail("A server error occurred.")
            .with_correlation_id(cid)
        }
    }

    fn map_error(&self, cx: &Cx, error: Error) -> Result<Response> {
        // Step 1: Pass Topcoat internal rewrites through UNMOVED with zero clones so
        // `Router::handle_inner`'s move-only `downcast::<RewriteError>()` always succeeds.
        if error.is::<RewriteError>() {
            return Err(error);
        }

        // Step 2: Preserve Topcoat redirect errors (`303`, `307`, `308` + `Location`).
        if let Some(see_other) = error.downcast_ref::<SeeOther>() {
            return see_other.clone().into_response(cx);
        }
        if let Some(redirect) = error.downcast_ref::<RedirectError>() {
            return redirect.clone().into_response(cx);
        }

        // Step 3: Concrete `ValidationError` (422 body / 400 query with collected field errors).
        if let Some(val_err) = error.downcast_ref::<ValidationError>() {
            let problem = val_err.to_problem();
            return Ok(self.build_response(cx, &problem, HeaderMap::new()));
        }

        // Step 4: Concrete `Problem` returned directly by a handler or domain service.
        // Any 5xx Problem is redacted consistently with Profile and recorded via ErrorObserver.
        if let Some(problem) = error.downcast_ref::<Problem>() {
            let safe = self.sanitize_problem(cx, problem, &error);
            return Ok(self.build_response(cx, &safe, HeaderMap::new()));
        }

        // Step 5: Concrete Topcoat protocol errors (preserving `WWW-Authenticate` / `Allow` / `Retry-After`).
        let mut extra_headers = HeaderMap::new();
        if let Some(bad) = error.downcast_ref::<BadRequestError>() {
            let mut problem = Problem::bad_request("bad_request", bad.description());
            if let Some(path) = bad.path() {
                problem = problem.with_field_error(path, bad.description());
            }
            return Ok(self.build_response(cx, &problem, extra_headers));
        }
        if let Some(bad) = error.downcast_ref::<SignedQueryDecodeError>() {
            let problem = Problem::bad_request("bad_request", bad.to_string());
            return Ok(self.build_response(cx, &problem, extra_headers));
        }
        if error.is::<UnauthorizedError>() {
            // Optional typed HTML `401 -> login` redirect on safe GET/HEAD requests.
            if let Some(login_url) = &self.inner.html_unauthorized_redirect
                && resolve_format(cx) == Format::Html
                && matches!(*method(cx), Method::GET | Method::HEAD)
            {
                return login_url.see_other().into_response(cx);
            }
            if let Some(challenge) = try_context::<WwwAuthenticate>(cx)
                && let Ok(val) = HeaderValue::from_str(challenge.as_str())
            {
                extra_headers.insert(header::WWW_AUTHENTICATE, val);
            }
            let problem = Problem::unauthorized("unauthorized", "Authentication required.");
            return Ok(self.build_response(cx, &problem, extra_headers));
        }
        if error.is::<ForbiddenError>() {
            let problem = Problem::forbidden(
                "forbidden",
                "You do not have permission to perform this action.",
            );
            return Ok(self.build_response(cx, &problem, extra_headers));
        }
        if error.is::<NotFoundError>() {
            let problem = Problem::not_found("not_found", "The requested resource was not found.");
            return Ok(self.build_response(cx, &problem, extra_headers));
        }
        if let Some(mna) = error.downcast_ref::<MethodNotAllowedError>() {
            // Recover Topcoat's formatted `Allow` header directly from upstream IntoResponse.
            if let Ok(upstream) = mna.clone().into_response(cx) {
                for val in upstream.headers().get_all(header::ALLOW) {
                    extra_headers.append(header::ALLOW, val.clone());
                }
            }
            let problem = Problem::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "Method Not Allowed",
            )
            .with_detail("This HTTP method is not allowed for this endpoint.");
            return Ok(self.build_response(cx, &problem, extra_headers));
        }
        if error.is::<ContentTooLargeError>() {
            let problem = Problem::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "Payload Too Large",
            )
            .with_detail("The request body exceeds the maximum allowed size.");
            return Ok(self.build_response(cx, &problem, extra_headers));
        }
        if let Some(tmr) = error.downcast_ref::<TooManyRequestsError>() {
            if let Ok(val) = HeaderValue::from_str(&tmr.retry_after_secs().to_string()) {
                extra_headers.insert(header::RETRY_AFTER, val);
            }
            let problem = Problem::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_requests",
                "Too Many Requests",
            )
            .with_detail("Rate limit exceeded. Please retry later.");
            return Ok(self.build_response(cx, &problem, extra_headers));
        }
        if let Some(su) = error.downcast_ref::<ServiceUnavailableError>() {
            if let Ok(val) = HeaderValue::from_str(&su.retry_after_secs().to_string()) {
                extra_headers.insert(header::RETRY_AFTER, val);
            }
            let problem = Problem::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "service_unavailable",
                "Service Unavailable",
            )
            .with_detail("Service temporarily unavailable. Please retry later.");
            let cid = correlation_id(cx).unwrap_or_else(generate_correlation_id);
            self.record_server_error(cx, &cid, &error);
            return Ok(self.build_response(cx, &problem.with_correlation_id(cid), extra_headers));
        }

        // Step 6: Chainable `ErrorMapper`s for unclassified application/database errors.
        // Cannot hijack steps 1-5, cannot downgrade to < 400, and cannot un-redact 5xx.
        for mapper in &self.inner.mappers {
            if let Some(mapped) = mapper.map(cx, &error) {
                if !mapped.status().is_client_error() && !mapped.status().is_server_error() {
                    let invalid = Error::msg(format!(
                        "ErrorMapper attempted to downgrade error to non-error status {}",
                        mapped.status()
                    ));
                    let problem = self.internal_problem(cx, &invalid);
                    return Ok(self.build_response(cx, &problem, HeaderMap::new()));
                }
                let safe = self.sanitize_problem(cx, &mapped, &error);
                return Ok(self.build_response(cx, &safe, HeaderMap::new()));
            }
        }

        // Step 7: Fallback 500 (redacted + observed with correlation ID in Production/Test; detailed in Development).
        let problem = self.internal_problem(cx, &error);
        Ok(self.build_response(cx, &problem, HeaderMap::new()))
    }
}

impl Layer for ErrorLayer {
    fn path(&self) -> Option<&Path> {
        None
    }

    fn context(&self) -> ContextMap {
        let mut map = ContextMap::new();
        map.insert(ErrorLayerMounted);
        map
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        Box::pin(async move {
            match next.run(cx, body).await {
                Ok(response) => Ok(response),
                Err(error) => self.map_error(cx, error),
            }
        })
    }
}

impl Mountable for ErrorLayer {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder.layer(self)
    }
}

impl Mountable for &ErrorLayer {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder.layer(self.clone())
    }
}

fn correlation_id(cx: &Cx) -> Option<String> {
    try_context::<RequestId>(cx).map(ToString::to_string)
}

fn generate_correlation_id() -> String {
    let mut bytes = [0_u8; 8];
    if getrandom::fill(&mut bytes).is_ok() {
        format!("cor_{}", hex::encode(bytes))
    } else {
        "cor_unavailable".to_owned()
    }
}

fn format_error_chain(error: &Error) -> String {
    let mut out = error.to_string();
    for cause in error.chain().skip(1) {
        out.push_str("\n  caused by: ");
        out.push_str(&cause.to_string());
    }
    out
}

fn format_server_diagnostic(error: &Error) -> String {
    cadre_core::redact_diagnostic(&format_error_chain(error), 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_diagnostic_redacts_the_error_and_its_causes() {
        let error = Error::msg("provider rejected token=inner-value")
            .context("delivery failed password=outer-value");

        assert_eq!(
            format_server_diagnostic(&error),
            "delivery failed password=[REDACTED] caused by: provider rejected token=[REDACTED]"
        );
    }
}
