//! HTTP boundary policy and deterministic request admission for Topcoat routers.

mod body_limit;
mod cors;
mod headers;
mod limit;
mod runtime_origin;
mod trace;
mod webhook;

pub use body_limit::{BodyLimit, BodyLimitBytes, RouteBodyLimitExt};
pub use cors::{CorsLayer, CorsPolicy, RouteCorsExt, verify_and_register_cors};
pub use headers::{HeadersLayer, HstsPolicy, finalize_response, finalize_response_with_hsts};
pub use limit::{
    BucketCheck, LimitDecision, LimitFuture, LimitKey, LimitLayer, LocalRateLimiter,
    PreAuthLimitLayer, PreAuthRateLimit, RateLimit, RateLimiter, RateLimiterError, RouteLimitExt,
    RouteRateLimit, check_rate_limit,
};
pub use runtime_origin::RuntimeUpgradeOriginLayer;
pub use trace::{TraceLayer, request_id};
pub use webhook::{
    RouteWebhookExt, VerifiedWebhook, WebhookError, WebhookResolver, WebhookVerifier,
    verify_webhook_body,
};
