//! Pathless [`ErrorLayer`] (wrapping matched routes as well as unmatched `404`/`405`),
//! custom [`ErrorMapper`] seam, optional [`HtmlErrorRenderer`], RFC 9457 JSON rendering,
//! strict protocol header preservation, `RewriteError` passthrough, and `Profile`-governed
//! `500` redaction with correlation IDs.

use std::sync::Arc;

use cadre_core::{Format, Profile};
use cadre_route::Mountable;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use topcoat::{
    Error, Result,
    context::Cx,
    router::{
        Body, Layer, LayerFuture, Next, Path, RouterBuilder,
        error::{
            BadRequestError, ContentTooLargeError, ForbiddenError, MethodNotAllowedError,
            NotFoundError, RedirectError, RewriteError, SeeOther, ServiceUnavailableError,
            TooManyRequestsError, UnauthorizedError,
        },
        response::{IntoResponse, Response},
    },
};

use crate::{
    format::resolve_format,
    problem::{Problem, render_default_html},
    validated::ValidationError,
};

const X_CORRELATION_ID: HeaderName = HeaderName::from_static("x-correlation-id");

/// Synchronous application domain error mapper consulted by [`ErrorLayer`] only for
/// errors not already claimed by security, redirect, rewrite, validation, or Topcoat
/// protocol errors.
///
/// An `ErrorMapper` can therefore map custom domain errors (e.g. `BillingError::OverRefund` -> `409`)
/// without ever being able to downgrade `401`/`403`/`404`/`405`/`413`/`429`/`503`, redirects,
/// rewrites, or un-redact a production `500`.
pub trait ErrorMapper: Send + Sync + 'static {
    /// Returns `Some(Problem)` to claim `error`, or `None` to fall through to redacted `500`.
    fn map(&self, cx: &Cx, error: &Error) -> Option<Problem>;
}

/// Optional custom HTML error renderer for [`ErrorLayer`] when rendering [`Format::Html`] errors.
pub trait HtmlErrorRenderer: Send + Sync + 'static {
    /// Renders `problem` into a complete HTML string (`text/html; charset=utf-8`).
    fn render(&self, cx: &Cx, problem: &Problem) -> String;
}

struct ErrorLayerInner {
    profile: Profile,
    mapper: Option<Box<dyn ErrorMapper>>,
    html_renderer: Option<Box<dyn HtmlErrorRenderer>>,
}

/// Pathless Topcoat [`Layer`] (`path() == None`) rendering errors in the route's authoritative
/// [`Format`] (`text/html; charset=utf-8` or RFC 9457 `application/problem+json`).
///
/// Because `path()` is `None`, Topcoat executes `ErrorLayer` outermost over both matched routes
/// (outside `CookieLayer` and `AuthLayer`) and unmatched `404`/`405` dispatches.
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
    /// - `Profile::Production` and `Profile::Test`: redact unhandled `500` responses to a safe
    ///   message + correlation ID (`X-Correlation-Id`).
    /// - `Profile::Development`: include the full error chain in `500` detail alongside the
    ///   correlation ID.
    #[must_use]
    pub fn new(profile: Profile) -> Self {
        Self {
            inner: Arc::new(ErrorLayerInner {
                profile,
                mapper: None,
                html_renderer: None,
            }),
        }
    }

    /// Installs a custom domain [`ErrorMapper`] for otherwise-unclassified errors.
    #[must_use]
    pub fn with_mapper<M: ErrorMapper>(mut self, mapper: M) -> Self {
        let inner = Arc::get_mut(&mut self.inner)
            .expect("with_mapper must be called before cloning or mounting ErrorLayer");
        inner.mapper = Some(Box::new(mapper));
        self
    }

    /// Installs a custom [`HtmlErrorRenderer`] for [`Format::Html`] error responses.
    #[must_use]
    pub fn with_html_renderer<R: HtmlErrorRenderer>(mut self, renderer: R) -> Self {
        let inner = Arc::get_mut(&mut self.inner)
            .expect("with_html_renderer must be called before cloning or mounting ErrorLayer");
        inner.html_renderer = Some(Box::new(renderer));
        self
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

        for (name, val) in extra_headers {
            if let Some(name) = name {
                response.headers_mut().append(name, val);
            }
        }

        response
    }

    fn internal_problem(&self, error: &Error) -> Problem {
        let cid = generate_correlation_id();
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
        if let Some(problem) = error.downcast_ref::<Problem>() {
            return Ok(self.build_response(cx, problem, HeaderMap::new()));
        }

        // Step 5: Concrete Topcoat protocol errors (preserving `Allow` / `Retry-After`).
        let mut extra_headers = HeaderMap::new();
        if let Some(bad) = error.downcast_ref::<BadRequestError>() {
            let mut problem = Problem::bad_request("bad_request", bad.description());
            if let Some(path) = bad.path() {
                problem = problem.with_field_error(path, bad.description());
            }
            return Ok(self.build_response(cx, &problem, extra_headers));
        }
        if error.is::<UnauthorizedError>() {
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
            return Ok(self.build_response(cx, &problem, extra_headers));
        }

        // Step 6: Custom `ErrorMapper` for unclassified application/domain errors.
        // Cannot downgrade steps 1-5 and cannot un-redact a 500 in non-Development profiles.
        if let Some(mapper) = &self.inner.mapper
            && let Some(mapped) = mapper.map(cx, &error)
        {
            if mapped.status() == StatusCode::INTERNAL_SERVER_ERROR
                && !self.inner.profile.show_error_details()
            {
                let redacted = self.internal_problem(&error);
                return Ok(self.build_response(cx, &redacted, HeaderMap::new()));
            }
            return Ok(self.build_response(cx, &mapped, HeaderMap::new()));
        }

        // Step 7: Fallback 500 (redacted with correlation ID in Production/Test; detailed in Development).
        let problem = self.internal_problem(&error);
        Ok(self.build_response(cx, &problem, HeaderMap::new()))
    }
}

impl Layer for ErrorLayer {
    fn path(&self) -> Option<&Path> {
        None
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
