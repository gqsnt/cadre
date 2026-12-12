use std::{
    any::{TypeId, type_name},
    borrow::Cow,
    fmt,
    sync::Arc,
};

use cadre_core::{Cons, Secret, SvcKey};
use cadre_route::{MethodMarker, Params, RouteBinding};
use hmac::{Hmac, Mac};
use http::{HeaderMap, HeaderName};
use jiff::{SignedDuration, Timestamp};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use topcoat::{
    Result,
    context::{Cx, try_context},
    router::{
        Body, OriginPolicy,
        error::unauthorized,
        request::{Bytes, FromRequest, try_headers},
    },
};

/// Verifies HMAC-SHA256 signatures over the Unix timestamp, a dot, and the raw body.
#[derive(Clone, Debug)]
pub struct WebhookVerifier {
    secret: Secret<Vec<u8>>,
    max_age: SignedDuration,
    signature_header: HeaderName,
    timestamp_header: HeaderName,
}

impl WebhookVerifier {
    /// Creates a verifier with a five-minute tolerance in either direction.
    pub fn new(secret: impl Into<Secret<Vec<u8>>>) -> Result<Self> {
        let secret = secret.into();
        if secret.expose().len() < 32 {
            return Err(topcoat::Error::msg(
                "webhook secret requires at least 32 bytes",
            ));
        }
        Ok(Self {
            secret,
            max_age: SignedDuration::from_mins(5),
            signature_header: HeaderName::from_static("x-webhook-signature"),
            timestamp_header: HeaderName::from_static("x-webhook-timestamp"),
        })
    }

    /// Sets the maximum absolute difference between the timestamp and the current time.
    /// The tolerance must be positive and at most one hour.
    pub fn max_age(mut self, max_age: SignedDuration) -> Result<Self> {
        if max_age <= SignedDuration::ZERO || max_age > SignedDuration::from_hours(1) {
            return Err(topcoat::Error::msg(
                "webhook max_age must be positive and at most one hour",
            ));
        }
        self.max_age = max_age;
        Ok(self)
    }

    /// Sets the header containing the hex-encoded signature.
    #[must_use]
    pub fn signature_header(mut self, header: HeaderName) -> Self {
        self.signature_header = header;
        self
    }

    /// Sets the header containing the timestamp in Unix seconds.
    #[must_use]
    pub fn timestamp_header(mut self, header: HeaderName) -> Self {
        self.timestamp_header = header;
        self
    }

    /// Returns the hex-encoded signature for a timestamp in Unix seconds and a raw body.
    #[must_use]
    pub fn sign(&self, timestamp_unix: i64, body: &[u8]) -> String {
        hex::encode(self.tag(timestamp_unix, body))
    }

    /// Checks the timestamp and signature. The signature may start with `sha256=`.
    pub fn verify(
        &self,
        timestamp_raw: &str,
        signature_raw: &str,
        body: &[u8],
        now: Timestamp,
    ) -> std::result::Result<(), WebhookError> {
        let (timestamp, signature) = self.parse_signature(timestamp_raw, signature_raw, now)?;
        self.verify_tag(timestamp, &signature, body)
    }

    fn parse_signature(
        &self,
        timestamp_raw: &str,
        signature_raw: &str,
        now: Timestamp,
    ) -> std::result::Result<(i64, [u8; 32]), WebhookError> {
        let timestamp = timestamp_raw
            .parse::<i64>()
            .ok()
            .and_then(|seconds| Timestamp::from_second(seconds).ok())
            .ok_or(WebhookError::InvalidTimestamp)?;
        if now.duration_since(timestamp).abs() > self.max_age {
            return Err(WebhookError::StaleTimestamp);
        }
        let mut signature = [0; 32];
        let hex = signature_raw
            .strip_prefix("sha256=")
            .unwrap_or(signature_raw);
        hex::decode_to_slice(hex, &mut signature).map_err(|_| WebhookError::InvalidSignature)?;
        Ok((timestamp.as_second(), signature))
    }

    fn verify_tag(
        &self,
        timestamp: i64,
        signature: &[u8; 32],
        body: &[u8],
    ) -> std::result::Result<(), WebhookError> {
        if bool::from(self.tag(timestamp, body).ct_eq(signature)) {
            Ok(())
        } else {
            Err(WebhookError::InvalidSignature)
        }
    }

    fn tag(&self, timestamp: i64, body: &[u8]) -> [u8; 32] {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.secret.expose())
            .expect("HMAC accepts keys of any length");
        mac.update(timestamp.to_string().as_bytes());
        mac.update(b".");
        mac.update(body);
        mac.finalize().into_bytes().into()
    }
}

/// Why a webhook signature was rejected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WebhookError {
    /// The timestamp is missing a valid Unix-seconds value.
    InvalidTimestamp,
    /// The timestamp is outside the configured tolerance.
    StaleTimestamp,
    /// The signature is malformed or fails authentication.
    InvalidSignature,
}

impl fmt::Display for WebhookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidTimestamp => "invalid webhook timestamp",
            Self::StaleTimestamp => "webhook timestamp outside the allowed window",
            Self::InvalidSignature => "invalid webhook signature",
        })
    }
}

impl std::error::Error for WebhookError {}

type ResolveVerifier = dyn Fn(&Cx) -> Option<WebhookVerifier> + Send + Sync;

/// Resolves a webhook verifier from request context when the handler verifies a body.
#[derive(Clone)]
pub struct WebhookResolver {
    resolve: Arc<ResolveVerifier>,
    required_service: (TypeId, &'static str),
}

impl WebhookResolver {
    /// Service registration required to authenticate this route.
    pub fn required_service(&self) -> (TypeId, &'static str) {
        self.required_service
    }
}

/// Configures a route to receive HMAC-authenticated webhooks from other origins.
pub trait RouteWebhookExt: Sized {
    /// Disables origin checking for this route and attaches its verifier.
    ///
    /// The handler must call [`verify_webhook_body`] before processing the payload.
    #[must_use]
    fn webhook(self, verifier: WebhookVerifier) -> Self;

    /// The binding with the verifier service added to its existing requirements.
    type WithService<T: Send + Sync + 'static>;

    /// Disables origin checking and builds a verifier from the request's service of type `S`.
    ///
    /// The handler must call [`verify_webhook_body`] before processing the payload.
    #[must_use]
    fn webhook_from<S: Send + Sync + 'static>(
        self,
        make: impl Fn(&S) -> WebhookVerifier + Send + Sync + 'static,
    ) -> Self::WithService<S>;
}

impl<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static, N: cadre_core::List>
    RouteWebhookExt for RouteBinding<M, P, S, N>
{
    type WithService<T: Send + Sync + 'static> = RouteBinding<M, P, S, Cons<SvcKey<T>, N>>;

    fn webhook(self, verifier: WebhookVerifier) -> Self {
        self.with(OriginPolicy::dangerous_disable()).with(verifier)
    }

    fn webhook_from<T: Send + Sync + 'static>(
        self,
        make: impl Fn(&T) -> WebhookVerifier + Send + Sync + 'static,
    ) -> Self::WithService<T> {
        self.require_service::<T>()
            .with(OriginPolicy::dangerous_disable())
            .with(WebhookResolver {
                required_service: (TypeId::of::<T>(), type_name::<T>()),
                resolve: Arc::new(move |cx| try_context::<T>(cx).map(&make)),
            })
    }
}

/// Authenticated payload and canonical route-scoped replay identifier.
#[derive(Clone, Debug)]
pub struct VerifiedWebhook {
    pub body: Bytes,
    pub replay_key: String,
}

/// Buffers the webhook body up to the configured body limit and authenticates its raw bytes.
///
/// Returns 401 for missing verifier configuration or missing, invalid, or stale credentials.
pub async fn verify_webhook_body(cx: &Cx, body: Body, now: Timestamp) -> Result<VerifiedWebhook> {
    let verifier = try_context::<WebhookVerifier>(cx)
        .map(Cow::Borrowed)
        .or_else(|| {
            let resolver = try_context::<WebhookResolver>(cx)?;
            (resolver.resolve)(cx).map(Cow::Owned)
        })
        .ok_or_else(unauthorized)?;
    let headers = try_headers(cx).ok_or_else(unauthorized)?;
    let timestamp = single_header(headers, &verifier.timestamp_header).ok_or_else(unauthorized)?;
    let signature = single_header(headers, &verifier.signature_header).ok_or_else(unauthorized)?;
    let (timestamp, signature) = verifier
        .parse_signature(timestamp, signature, now)
        .map_err(|_| unauthorized())?;
    let bytes = Bytes::from_request(cx, body).await?;
    verifier
        .verify_tag(timestamp, &signature, &bytes)
        .map_err(|_| unauthorized())?;
    use sha2::Digest;
    let route = topcoat::router::try_route(cx).ok_or_else(unauthorized)?;
    let replay_key = Sha256::new()
        .chain_update(route.path().as_str())
        .chain_update(timestamp.to_be_bytes())
        .chain_update(signature)
        .finalize();
    Ok(VerifiedWebhook {
        body: bytes,
        replay_key: hex::encode(replay_key),
    })
}

fn single_header<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}
