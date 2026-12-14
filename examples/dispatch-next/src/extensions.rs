//! Dispatch-specific HTTP policies and observability hooks.

use std::{
    error::Error as StdError,
    fmt::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use cadre::{
    AppClock, Clock, Cx, CxExt, Error, ErrorMapper, ErrorObserver, HtmlErrorRenderer,
    HttpExtension, HttpPolicies, IdempotencyScope, IntoProblem, Problem, Result, Service,
    forms::{FlashErrorObserver, escape_html},
    http::{BucketCheck, LimitDecision, LimitFuture, LocalRateLimiter, RateLimiter},
    now_utc,
};
use http::StatusCode;
use serde_json::{Value, json};

use crate::{AppRoutes, AuditEvent, AuditSink};

pub struct DispatchHttp;

impl HttpExtension for DispatchHttp {
    type Inputs = (AppClock, Service<AuditSink>);

    fn install(
        (clock, audit): (Arc<dyn Clock>, Service<AuditSink>),
        policies: &mut HttpPolicies,
    ) -> Result<()> {
        let audit = audit.into_inner();
        policies
            .rate_limiter(Arc::new(ObservingRateLimiter::new(
                clock.clone(),
                audit.clone(),
            )))
            .error_mapper(CarrierErrorMapper)
            .html_error_renderer(BrandedHtmlErrorRenderer)
            .error_observer(AuditErrorObserver::new(clock.clone(), audit.clone()))
            .flash_error_observer(AuditFlashObserver::new(clock, audit))
            .html_unauthorized_redirect(AppRoutes::login_url());
        Ok(())
    }
}

/// Preserves the local limiter's atomic admission decision and audits each check.
pub struct ObservingRateLimiter {
    local: LocalRateLimiter,
    clock: Arc<dyn Clock>,
    audit: AuditSink,
    checks: AtomicU64,
    denials: AtomicU64,
}

impl ObservingRateLimiter {
    pub fn new(clock: Arc<dyn Clock>, audit: AuditSink) -> Self {
        Self {
            local: LocalRateLimiter::new(clock.clone()),
            clock,
            audit,
            checks: AtomicU64::new(0),
            denials: AtomicU64::new(0),
        }
    }

    pub fn total_checks(&self) -> u64 {
        self.checks.load(Ordering::Relaxed)
    }

    pub fn total_denials(&self) -> u64 {
        self.denials.load(Ordering::Relaxed)
    }
}

impl RateLimiter for ObservingRateLimiter {
    fn check_many(&self, checks: &[BucketCheck]) -> LimitFuture<'_> {
        let decision = self.local.check_many(checks);
        let quotas = checks.len();
        Box::pin(async move {
            self.checks.fetch_add(1, Ordering::Relaxed);
            let decision = decision.await;
            let denied = matches!(decision, Ok(LimitDecision::Denied { .. }));
            if denied {
                self.denials.fetch_add(1, Ordering::Relaxed);
            }
            let outcome = match decision {
                Ok(LimitDecision::Allowed) => "allowed",
                Ok(LimitDecision::Denied { .. }) => "denied",
                Err(_) => "unavailable",
            };
            // Bucket keys can contain request identity. Audit only the outcome and quota count.
            self.audit.record(AuditEvent {
                tenant_id: None,
                action: "rate_limit_check".into(),
                detail: json!({ "outcome": outcome, "denied": denied, "quotas": quotas }),
                occurred_at: self.clock.now_utc(),
                is_error: decision.is_err(),
            });
            decision
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchError {
    InvalidCredentials,
    FraudBlocked,
    ShipmentConflict,
    Conflict(&'static str),
    InvoiceNotRefundable,
}

impl fmt::Display for DispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidCredentials => "Email or password is incorrect",
            Self::FraudBlocked => {
                "Parcel exceeds the size policy. Keep the sum of dimensions within 280 cm."
            }
            Self::ShipmentConflict => "A shipment with this reference already exists",
            Self::Conflict(message) => message,
            Self::InvoiceNotRefundable => "Invoice is not refundable",
        })
    }
}

impl StdError for DispatchError {}

impl IntoProblem for DispatchError {
    fn into_problem(&self) -> Problem {
        let detail = self.to_string();
        match self {
            Self::InvalidCredentials => Problem::unprocessable("invalid_credentials", detail),
            Self::FraudBlocked => Problem::forbidden("fraud_blocked", detail),
            Self::ShipmentConflict => Problem::conflict("shipment_conflict", detail),
            Self::Conflict(_) => Problem::conflict("dispatch_conflict", detail),
            Self::InvoiceNotRefundable => Problem::conflict("invoice_not_refundable", detail),
        }
    }
}

#[derive(Debug)]
pub struct CarrierGatewayError;

impl fmt::Display for CarrierGatewayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Carrier gateway unavailable")
    }
}

impl StdError for CarrierGatewayError {}

pub struct CarrierErrorMapper;

impl ErrorMapper for CarrierErrorMapper {
    fn map(&self, cx: &Cx, error: &Error) -> Option<Problem> {
        let error = error.downcast_ref::<CarrierGatewayError>()?;
        let detail = match cx.request_id() {
            Some(id) => format!("{error} (request_id: {id})"),
            None => error.to_string(),
        };
        Some(
            Problem::new(
                StatusCode::BAD_GATEWAY,
                "carrier_gateway_error",
                error.to_string(),
            )
            .with_detail(detail),
        )
    }
}

pub struct BrandedHtmlErrorRenderer;

impl HtmlErrorRenderer for BrandedHtmlErrorRenderer {
    fn render(&self, _: &Cx, problem: &Problem) -> String {
        let title = escape_html(problem.title());
        let routes = AppRoutes::default();
        let css = routes.css.url_static();
        let home = routes.home.url_static();
        let mut html = format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><link rel=\"stylesheet\" href=\"{css}\"><title>{title} | Dispatch</title></head><body>\
             <main><h1>{title}</h1>"
        );
        if let Some(detail) = problem.detail() {
            let _ = write!(html, "<p>{}</p>", escape_html(detail));
        }
        if !problem.errors().is_empty() {
            html.push_str("<ul>");
            for error in problem.errors() {
                let _ = write!(
                    html,
                    "<li>{}: {}</li>",
                    escape_html(&error.field),
                    escape_html(&error.message),
                );
            }
            html.push_str("</ul>");
        }
        if let Some(id) = problem.correlation_id() {
            let _ = write!(html, "<p>Reference: {}</p>", escape_html(id));
        }
        if problem.status() == StatusCode::FORBIDDEN {
            html.push_str("<p>Check your merchant and role with an admin before trying again.</p>");
        }
        let _ = write!(
            html,
            "<p>Return to the previous page to make changes, or <a href=\"{home}\">sign in again</a>.</p></main></body></html>"
        );
        html
    }
}

pub struct AuditErrorObserver {
    clock: Arc<dyn Clock>,
    audit: AuditSink,
}

impl AuditErrorObserver {
    pub fn new(clock: Arc<dyn Clock>, audit: AuditSink) -> Self {
        Self { clock, audit }
    }
}

impl ErrorObserver for AuditErrorObserver {
    fn on_server_error(&self, cx: &Cx, correlation_id: &str, error: &Error) {
        record_error(
            &self.audit,
            self.clock.as_ref(),
            cx,
            "http_server_error",
            json!({ "correlation_id": correlation_id, "error": diagnostic(error) }),
        );
    }
}

pub struct AuditFlashObserver {
    clock: Arc<dyn Clock>,
    audit: AuditSink,
}

impl AuditFlashObserver {
    pub fn new(clock: Arc<dyn Clock>, audit: AuditSink) -> Self {
        Self { clock, audit }
    }
}

impl FlashErrorObserver for AuditFlashObserver {
    fn on_consume_error(&self, cx: &Cx, error: &Error) {
        record_error(
            &self.audit,
            self.clock.as_ref(),
            cx,
            "flash_consume_error",
            json!({ "request_id": cx.request_id().map(|id| id.as_str()), "error": diagnostic(error) }),
        );
    }
}

fn diagnostic(error: &Error) -> String {
    cadre::core::redact_diagnostic(&error.to_string(), 1024)
}

fn record_error(audit: &AuditSink, clock: &dyn Clock, cx: &Cx, action: &str, detail: Value) {
    audit.record(AuditEvent {
        tenant_id: None,
        action: action.to_owned(),
        detail,
        occurred_at: now_utc(cx).unwrap_or_else(|_| clock.now_utc()),
        is_error: true,
    });
}

pub struct BillingRefundScope;

impl IdempotencyScope for BillingRefundScope {
    const NAME: &'static str = "dispatch.billing.refund";
}
