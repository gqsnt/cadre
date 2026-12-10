use cadre_core::{LeafSecurityClass, Profile};
use http::{HeaderMap, HeaderValue, header};
use topcoat::{
    context::{Cx, try_context},
    router::{Body, Layer, LayerFuture, Next, Path, response::Response},
};

/// Optional HSTS policy for the hosting boundary. By default the TLS edge owns HSTS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HstsPolicy {
    #[default]
    Disabled,
    Enabled {
        max_age_secs: u64,
        include_subdomains: bool,
    },
}

#[derive(Clone)]
struct SignedLeafHeaders;

#[derive(Clone)]
struct AuthenticatedLeafHeaders;

/// Applies response headers to matched leaves and responses rendered by the error layer.
/// Register it after the error layer so it runs outside that layer.
#[derive(Clone, Copy, Debug, Default)]
pub struct HeadersLayer;

impl HeadersLayer {
    pub const fn new() -> Self {
        Self
    }
}

impl Layer for HeadersLayer {
    fn path(&self) -> Option<&Path> {
        None
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        Box::pin(async move {
            let mut response = next.run(cx, body).await?;
            let headers = response.headers_mut();
            ensure_baseline(headers);

            if headers.get(header::CONTENT_TYPE).is_some_and(|value| {
                value
                    .as_bytes()
                    .get(..b"text/html".len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"text/html"))
            }) {
                headers
                    .entry(header::CONTENT_SECURITY_POLICY)
                    .or_insert(HeaderValue::from_static("frame-ancestors 'none'"));
                headers
                    .entry(header::X_FRAME_OPTIONS)
                    .or_insert(HeaderValue::from_static("DENY"));
            }

            match try_context::<LeafSecurityClass>(cx) {
                Some(LeafSecurityClass::Authenticated) => {
                    enforce_no_store(headers);
                    response.extensions_mut().insert(AuthenticatedLeafHeaders);
                }
                Some(LeafSecurityClass::Signed) => {
                    enforce_signed(headers);
                    response.extensions_mut().insert(SignedLeafHeaders);
                }
                _ => {}
            }
            Ok(response)
        })
    }
}

/// Completes header policy after `Router::handle`, with HSTS left to the TLS edge.
pub fn finalize_response(response: &mut Response, profile: Profile) {
    finalize_response_with_hsts(response, profile, HstsPolicy::default());
}

/// Completes header policy after Topcoat has appended its response headers.
pub fn finalize_response_with_hsts(response: &mut Response, profile: Profile, hsts: HstsPolicy) {
    let signed = response
        .extensions_mut()
        .remove::<SignedLeafHeaders>()
        .is_some();
    let authenticated = response
        .extensions_mut()
        .remove::<AuthenticatedLeafHeaders>()
        .is_some();
    let headers = response.headers_mut();
    ensure_baseline(headers);

    if signed {
        enforce_signed(headers);
    } else if authenticated {
        enforce_no_store(headers);
    }

    if profile == Profile::Production
        && let HstsPolicy::Enabled {
            max_age_secs,
            include_subdomains,
        } = hsts
    {
        let subdomains = if include_subdomains {
            "; includeSubDomains"
        } else {
            ""
        };
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_str(&format!("max-age={max_age_secs}{subdomains}"))
                .expect("HSTS directives form a valid header value"),
        );
    }
}

fn ensure_baseline(headers: &mut HeaderMap) {
    headers
        .entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("strict-origin-when-cross-origin"));
}

fn enforce_signed(headers: &mut HeaderMap) {
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    enforce_no_store(headers);
}

fn enforce_no_store(headers: &mut HeaderMap) {
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
}
