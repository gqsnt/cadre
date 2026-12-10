use cadre_core::RequestId;
use http::{HeaderName, HeaderValue};
use topcoat::{
    Error,
    context::{Cx, try_context},
    router::{
        Body, Layer, LayerFuture, Next, Path,
        error::RewriteError,
        request::{method, original_headers, uri},
        response::response_headers,
    },
};
use tracing::Instrument;

const X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

#[derive(Clone)]
struct RewrittenRequestId(RequestId);

/// Correlates downstream work and responses with a request ID.
/// Register this after the error layer so it wraps rendered errors.
#[derive(Clone, Copy, Debug, Default)]
pub struct TraceLayer {
    trust_incoming_header: bool,
}

impl TraceLayer {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            trust_incoming_header: false,
        }
    }

    /// Accepts valid `X-Request-Id` values from a trusted ingress.
    #[must_use]
    pub const fn with_trust_incoming_header(mut self, trust: bool) -> Self {
        self.trust_incoming_header = trust;
        self
    }

    fn incoming_id(&self, cx: &Cx) -> Option<RequestId> {
        if !self.trust_incoming_header {
            return None;
        }
        let mut values = original_headers(cx).get_all(&X_REQUEST_ID).iter();
        let value = values.next()?;
        if values.next().is_some() {
            return None;
        }
        RequestId::parse_trusted(value.to_str().ok()?)
    }
}

impl Layer for TraceLayer {
    fn path(&self) -> Option<&Path> {
        None
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        Box::pin(async move {
            let id = match try_context::<RewrittenRequestId>(cx)
                .map(|carried| carried.0.clone())
                .or_else(|| self.incoming_id(cx))
            {
                Some(id) => id,
                None => generate_request_id()?,
            };
            let header = HeaderValue::from_str(id.as_str()).expect("validated request ID");
            let span = tracing::info_span!(
                "http_request",
                request_id = %id,
                method = %method(cx),
                path = %uri(cx).path(),
            );
            let scoped = cx.with(id.clone());
            match next.run(&scoped, body).instrument(span).await {
                Ok(mut response) => {
                    response.headers_mut().insert(X_REQUEST_ID, header);
                    Ok(response)
                }
                Err(error) => {
                    // Topcoat renders unhandled errors and discards these headers on a rewrite.
                    response_headers(cx).append(X_REQUEST_ID, header);
                    let error = if error.is::<RewriteError>() {
                        match error.downcast::<RewriteError>() {
                            Ok(rewrite) => rewrite.with(RewrittenRequestId(id)).into(),
                            Err(error) => error.into_error(),
                        }
                    } else {
                        error
                    };
                    Err(error)
                }
            }
        })
    }
}

/// Returns the request ID installed by [`TraceLayer`].
#[must_use]
pub fn request_id(cx: &Cx) -> Option<&RequestId> {
    try_context(cx)
}

fn generate_request_id() -> topcoat::Result<RequestId> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes)
        .map_err(|err| Error::msg(format!("failed to generate request ID: {err}")))?;
    let raw = format!("req_{}", hex::encode(bytes));
    Ok(RequestId::parse_trusted(&raw).expect("hex request ID is valid"))
}
