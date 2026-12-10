use crate::CorsPolicy;
use cadre_core::PublicOrigin;
use http::{Method, StatusCode, header};
use topcoat::{
    context::{Cx, try_context},
    router::{
        Body, Layer, LayerFuture, Next, Path,
        request::{headers, method},
        response::Response,
    },
};

/// Requires the configured public origin on Topcoat runtime WebSocket requests.
/// Register it after the runtime layer so it runs first.
#[derive(Clone, Debug, Default)]
pub struct RuntimeUpgradeOriginLayer {
    public_origin: Option<PublicOrigin>,
}

impl RuntimeUpgradeOriginLayer {
    pub fn new(public_origin: PublicOrigin) -> Self {
        Self {
            public_origin: Some(public_origin),
        }
    }
}

impl Layer for RuntimeUpgradeOriginLayer {
    fn path(&self) -> Option<&Path> {
        None
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        Box::pin(async move {
            let headers = headers(cx);

            // Match Topcoat 0.12.1's runtime protocol detection, including repeated headers.
            let runtime_requested = *method(cx) == Method::GET
                && headers
                    .get_all(header::SEC_WEBSOCKET_PROTOCOL)
                    .iter()
                    .filter_map(|value| value.to_str().ok())
                    .flat_map(|value| value.split(','))
                    .any(|token| token.trim() == "topcoat-runtime");

            if runtime_requested
                && (self.public_origin.is_some() || try_context::<CorsPolicy>(cx).is_some())
            {
                let mut origins = headers.get_all(header::ORIGIN).iter();
                let origin = origins
                    .next()
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| PublicOrigin::parse(value).ok());
                if origins.next().is_some() || origin.is_none() || origin != self.public_origin {
                    let problem = serde_json::json!({
                        "type": "about:blank",
                        "title": "Forbidden",
                        "status": 403,
                        "code": "runtime_upgrade_origin_denied",
                    });
                    return Ok(Response::builder()
                        .status(StatusCode::FORBIDDEN)
                        .header(header::CONTENT_TYPE, "application/problem+json")
                        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                        .header(header::CACHE_CONTROL, "private, no-store")
                        .body(Body::from(problem.to_string()))
                        .expect("runtime denial response uses valid headers"));
                }
            }

            next.run(cx, body).await
        })
    }
}
