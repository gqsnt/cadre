use cadre_auth::{
    Access, Action, Auth, AuthBackend, BearerHash, BearerRecord, BindingPolicyExt, CredentialGrant,
    Decision, Guard, NewSession, PolicyError, PolicyGroup, Profile, Read, Resource, RotateOutcome,
    SessionRecord, SignedHref, SignedUrlConfig, SignedUrlError, SignedUrlKeyRing, TestClock,
    VerifiedSignedQuery, sign_head_route_url_from_cx, sign_route_url_from_cx, sign_url,
    token_hash_hex, verify_signed_request,
};
use cadre_core::{LeafSecurityClass, RateLimitSubject, Secret};
use cadre_route::{Get, Head, RouteUrl, RouterBuilderExt, Scope};
use http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use topcoat::{
    Result,
    context::{Cx, try_context},
    router::{Body, Router, response::Response},
    session::{Token, TokenHash},
    view::{AttributeValueViewParts, BoxView, ViewExt, view},
};

const LEAF: &str = "download";
const AUDIENCE: &str = "test-app";
const TTL: SignedDuration = SignedDuration::from_secs(60);
const BEARER: &str = "example-test-token";

fn start() -> Timestamp {
    "2026-01-01T00:00:00Z".parse().unwrap()
}

fn key_ring(kid: &str, byte: u8) -> SignedUrlKeyRing {
    SignedUrlKeyRing::new(kid, Secret::new([byte; 32])).unwrap()
}

fn config() -> SignedUrlConfig {
    SignedUrlConfig::new(AUDIENCE, key_ring("active", 42), TTL).unwrap()
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct DownloadQuery {
    count: u32,
    name: String,
}

#[test]
fn canonical_mac_vector_and_application_dto() {
    fn assert_href_traits<T: AttributeValueViewParts + Send + Clone + Eq>() {}
    assert_href_traits::<SignedHref>();
    assert_href_traits::<&SignedHref>();

    let clock = TestClock::new(start());
    let config = config();
    let href = sign_url(
        &config,
        &clock,
        Method::GET,
        LEAF,
        "/download?name=caf%C3%A9+au+lait&count=2",
        TTL,
    )
    .unwrap();
    // Independent HMAC-SHA256 vector using u32 big-endian byte lengths.
    let sig = "6edf18c839cc538dce09a141280f01b86629935d804c88e55cea7f4f09748c62";
    assert_eq!(
        href.to_string(),
        format!("/download?count=2&name=caf%C3%A9+au+lait&kid=active&exp=1767225660&sig={sig}"),
    );
    let debug = format!("{href:?}");
    assert!(debug.contains("sig=[REDACTED]"));
    assert!(!debug.contains(sig));

    let verify =
        |method, leaf: &str, raw: &str| verify_signed_request(&config, &clock, method, leaf, raw);
    let query = verify(Method::GET, LEAF, href.as_ref()).unwrap();
    assert_eq!(
        query.pairs(),
        &[
            ("count".into(), "2".into()),
            ("name".into(), "café au lait".into())
        ]
    );
    assert_eq!(query.get("name"), Some("café au lait"));
    for reserved in ["kid", "exp", "sig"] {
        assert_eq!(query.get(reserved), None);
    }
    assert_eq!(
        query.deserialize::<DownloadQuery>().unwrap(),
        DownloadQuery {
            count: 2,
            name: "café au lait".into()
        }
    );

    assert_eq!(
        verify(Method::HEAD, LEAF, href.as_ref()),
        Err(SignedUrlError::InvalidSignature)
    );
    let head = sign_url(&config, &clock, Method::HEAD, LEAF, "/download", TTL).unwrap();
    assert!(
        verify(Method::HEAD, LEAF, head.as_ref())
            .unwrap()
            .pairs()
            .is_empty()
    );
    assert_eq!(
        verify(Method::GET, "other_leaf", href.as_ref()),
        Err(SignedUrlError::InvalidSignature)
    );
    for raw in [
        href.as_ref().replace("/download", "/elsewhere"),
        href.as_ref().replace("count=2", "count=3"),
        href.as_ref().replace("1767225660", "1767225659"),
        href.as_ref().replace(sig, &sig[..62]),
        href.as_ref().replace(sig, &sig.to_ascii_uppercase()),
    ] {
        assert_eq!(
            verify(Method::GET, LEAF, &raw),
            Err(SignedUrlError::InvalidSignature)
        );
    }
    let other_audience = SignedUrlConfig::new("other-app", key_ring("active", 42), TTL).unwrap();
    assert_eq!(
        verify_signed_request(&other_audience, &clock, Method::GET, LEAF, href.as_ref()),
        Err(SignedUrlError::InvalidSignature),
    );
}

#[test]
fn signs_and_verifies_paths_with_percent_encoded_spaces() {
    let clock = TestClock::new(start());
    let config = config();
    let path = "/docs/quarterly%20report";
    let href = sign_url(&config, &clock, Method::GET, LEAF, path, TTL).unwrap();
    assert_eq!(href.as_ref().split_once('?').unwrap().0, path);
    let query = verify_signed_request(&config, &clock, Method::GET, LEAF, href.as_ref()).unwrap();
    assert!(query.pairs().is_empty());
}

#[test]
fn rejects_unsupported_methods_and_noncanonical_targets() {
    let clock = TestClock::new(start());
    let config = config();
    let sign = |raw: &str| sign_url(&config, &clock, Method::GET, LEAF, raw, TTL);
    let verify = |raw: &str| verify_signed_request(&config, &clock, Method::GET, LEAF, raw);
    let href = sign("/download?a=1&z=2").unwrap();

    for method in [
        Method::POST,
        Method::OPTIONS,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
    ] {
        assert_eq!(
            sign_url(&config, &clock, &method, LEAF, "/download", TTL),
            Err(SignedUrlError::UnsupportedMethod)
        );
        assert_eq!(
            verify_signed_request(&config, &clock, &method, LEAF, href.as_ref()),
            Err(SignedUrlError::UnsupportedMethod)
        );
    }
    for path in [
        "download",
        "https://app.test/download",
        "//download",
        "/foo//download",
        "/./download",
        "/foo/../download",
        "/download%",
        "/download%ZZ",
        "/download%2f",
        "/%64ownload",
        "/%2E/download",
        "/bad\\path",
        "/bad%5Cpath",
        "/bad path",
        "/bad\npath",
        "/bad%00path",
        "/bad%09path",
        "/bad%7Fpath",
        "/bad%C2%85path",
        "/bad%FFpath",
        "/download#fragment",
    ] {
        assert_eq!(sign(path), Err(SignedUrlError::InvalidPath), "{path:?}");
        let raw = href.as_ref().replacen("/download", path, 1);
        assert_eq!(verify(&raw), Err(SignedUrlError::InvalidPath), "{raw:?}");
    }
    let encoded = sign("/download/caf%C3%A9%2Ffile").unwrap();
    assert!(verify(encoded.as_ref()).is_ok());

    for query in [
        "a=%",
        "a=%ZZ",
        "a=%2f",
        "a=%31",
        "a=%FF",
        "a=#",
        "a=two%20words",
        "a",
        "a=1&",
        "a=1&&z=2",
    ] {
        assert_eq!(
            sign(&format!("/download?{query}")),
            Err(SignedUrlError::InvalidQuery),
            "{query}"
        );
        let raw = href.as_ref().replace("a=1&z=2", query);
        assert_eq!(verify(&raw), Err(SignedUrlError::InvalidQuery), "{raw}");
    }
    assert_eq!(
        sign("/download?a=1&a=2"),
        Err(SignedUrlError::DuplicateQueryName)
    );
    let raw = href.as_ref().replace("z=2", "a=2");
    assert_eq!(verify(&raw), Err(SignedUrlError::DuplicateQueryName));
    let raw = href.as_ref().replace("a=1&z=2", "z=2&a=1");
    assert_eq!(verify(&raw), Err(SignedUrlError::InvalidQuery));

    let (_, query) = href.as_ref().split_once('?').unwrap();
    for reserved in ["kid", "exp", "sig"] {
        assert_eq!(
            sign(&format!("/download?{reserved}=value")),
            Err(SignedUrlError::ReservedQueryName)
        );
        let without = query
            .split('&')
            .filter(|pair| pair.split_once('=').unwrap().0 != reserved)
            .collect::<Vec<_>>()
            .join("&");
        assert_eq!(
            verify(&format!("/download?{without}")),
            Err(SignedUrlError::MissingSigningFields)
        );
        assert_eq!(
            verify(&format!("{href}&{reserved}=again")),
            Err(SignedUrlError::DuplicateQueryName)
        );
    }
    let reordered = href
        .as_ref()
        .replace("kid=active&exp=1767225660", "exp=1767225660&kid=active");
    assert_eq!(
        verify(&reordered),
        Err(SignedUrlError::MissingSigningFields)
    );
}

#[test]
fn expiry_is_positive_bounded_and_exclusive() {
    let clock = TestClock::new(start());
    let config = config();
    let href = sign_url(&config, &clock, Method::GET, LEAF, "/", TTL).unwrap();
    let verify = |config: &SignedUrlConfig, raw: &str| {
        verify_signed_request(config, &clock, Method::GET, LEAF, raw)
    };
    let shorter = SignedUrlConfig::new(
        AUDIENCE,
        key_ring("active", 42),
        SignedDuration::from_secs(59),
    )
    .unwrap();
    assert_eq!(
        verify(&shorter, href.as_ref()),
        Err(SignedUrlError::InvalidExpiry)
    );
    for exp in [
        "0",
        "-1",
        "01767225660",
        "%2B1767225660",
        "99999999999999999999",
    ] {
        assert_eq!(
            verify(&config, &href.as_ref().replace("1767225660", exp)),
            Err(SignedUrlError::InvalidExpiry)
        );
    }
    for ttl in [
        SignedDuration::ZERO,
        SignedDuration::from_secs(-1),
        SignedDuration::from_secs(61),
    ] {
        assert_eq!(
            sign_url(&config, &clock, Method::GET, LEAF, "/", ttl),
            Err(SignedUrlError::InvalidTtl)
        );
    }
    clock.advance(TTL - SignedDuration::from_nanos(1));
    assert!(verify(&config, href.as_ref()).is_ok());
    clock.advance(SignedDuration::from_nanos(1));
    assert_eq!(verify(&config, href.as_ref()), Err(SignedUrlError::Expired));
    clock.set(Timestamp::MAX);
    assert_eq!(
        sign_url(&config, &clock, Method::GET, LEAF, "/", TTL),
        Err(SignedUrlError::InvalidExpiry)
    );
}

#[test]
fn validated_configuration_and_key_rotation() {
    let key = Secret::new([42; 32]);
    for kid in ["", "has.dot", "has space", "é", &"a".repeat(65)] {
        assert_eq!(
            SignedUrlKeyRing::new(kid, key.clone()).unwrap_err(),
            SignedUrlError::InvalidKeyId
        );
        assert_eq!(
            key_ring("active", 42)
                .with_key(kid, key.clone())
                .unwrap_err(),
            SignedUrlError::InvalidKeyId
        );
    }
    assert!(SignedUrlKeyRing::new("_-".repeat(32), key.clone()).is_ok());
    assert_eq!(
        key_ring("active", 42).with_key("active", key).unwrap_err(),
        SignedUrlError::DuplicateKeyId
    );
    assert_eq!(
        SignedUrlConfig::new("", key_ring("active", 42), TTL).unwrap_err(),
        SignedUrlError::EmptyAudience
    );
    assert_eq!(
        SignedUrlConfig::new(AUDIENCE, key_ring("active", 42), SignedDuration::ZERO).unwrap_err(),
        SignedUrlError::InvalidTtl
    );
    let keys = key_ring("new", 17)
        .with_key("active", Secret::new([42; 32]))
        .unwrap();
    let debug = format!("{keys:?}");
    assert!(debug.contains("[REDACTED]"));
    assert!(!debug.contains("42"));

    let clock = TestClock::new(start());
    let old = config();
    let rotated = SignedUrlConfig::new(AUDIENCE, keys, TTL).unwrap();
    let sign = |config| sign_url(config, &clock, Method::GET, LEAF, "/download", TTL).unwrap();
    let old_href = sign(&old);
    let new_href = sign(&rotated);
    assert!(new_href.as_ref().contains("kid=new&"));
    let verify = |config, href: &SignedHref| {
        verify_signed_request(config, &clock, Method::GET, LEAF, href.as_ref())
    };
    assert!(verify(&rotated, &old_href).is_ok());
    assert!(verify(&rotated, &new_href).is_ok());
    assert_eq!(verify(&old, &new_href), Err(SignedUrlError::UnknownKeyId));
    let retired = SignedUrlConfig::new(AUDIENCE, key_ring("new", 17), TTL).unwrap();
    assert_eq!(
        verify(&retired, &old_href),
        Err(SignedUrlError::UnknownKeyId)
    );
}

struct Backend(Option<&'static str>);

fn session_token() -> Token {
    Token::new([7; 32])
}

impl AuthBackend for Backend {
    type User = u64;
    type TenantId = u64;
    type Membership = ();
    type BearerGrant = ();
    type SessionMeta = ();

    fn rate_limit_user_key(&self, user: &u64) -> Option<String> {
        self.0.map(|prefix| format!("{prefix}:{user}"))
    }

    async fn load_session(&self, hash: &TokenHash) -> Result<Option<SessionRecord<u64>>> {
        Ok((*hash == session_token().hash()).then(|| SessionRecord {
            user: 7,
            csrf_token: "unused".to_owned(),
            expires_at: start() + TTL,
            revoked_at: None,
        }))
    }

    async fn load_bearer(&self, hash: &BearerHash) -> Result<Option<BearerRecord<u64, (), u64>>> {
        Ok(
            (*hash == BearerHash::from_raw(BEARER)).then_some(BearerRecord {
                binding: Default::default(),
                user: 8,
                grant: (),
                expires_at: None,
                revoked_at: None,
            }),
        )
    }

    async fn load_membership(&self, _: &u64, _: &u64) -> Result<Option<()>> {
        Ok(None)
    }
    async fn create_session(&self, _: NewSession<'_, u64>) -> Result<()> {
        unreachable!()
    }
    async fn rotate_session(
        &self,
        _: &TokenHash,
        _: NewSession<'_, u64>,
        _: Timestamp,
    ) -> Result<RotateOutcome> {
        unreachable!()
    }
    async fn revoke_session(&self, _: &TokenHash, _: Timestamp) -> Result<bool> {
        unreachable!()
    }
}

type TestAuth = Auth<Backend>;

async fn request(
    router: &Router,
    method: Method,
    target: &str,
    credential: Option<(header::HeaderName, String)>,
) -> Response {
    let mut request = Request::builder().method(method).uri(target);
    if let Some((name, value)) = credential {
        request = request.header(name, value);
    }
    router.handle(request.body(Body::empty()).unwrap()).await
}

async fn body(response: Response) -> String {
    String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap()
}

async fn ok(_: &Cx) -> Result<&'static str> {
    Ok("ok")
}

#[tokio::test]
async fn router_rejects_signed_policies_with_bad_method_guard_or_missing_config() {
    let clock = TestClock::new(start());
    let config = config();
    let auth = TestAuth::new(Backend(None), Profile::Test, "session")
        .with_clock(clock.clone())
        .with_signed_urls(config.clone());
    let download = Scope::root().lit("download");
    let router = Router::builder()
        .mount(&auth)
        .mount(
            download
                .post()
                .route(ok)
                .protected(Guard::None, Access::signed_url(LEAF)),
        )
        .mount(
            download
                .options()
                .route(ok)
                .protected(Guard::None, Access::signed_url(LEAF)),
        )
        .mount(
            download
                .get()
                .route(ok)
                .protected(Guard::Session, Access::signed_url(LEAF)),
        )
        .build();
    let errors = auth.verify_policies(&router).unwrap_err();
    assert_eq!(
        errors
            .errors()
            .iter()
            .filter(|e| matches!(e, PolicyError::SignedUrlRequiresGetOrHead { .. }))
            .count(),
        2
    );
    assert!(
        errors
            .errors()
            .iter()
            .any(|e| matches!(e, PolicyError::SignedUrlRequiresGuardNone { .. }))
    );

    let href = sign_url(&config, &clock, Method::GET, LEAF, "/download", TTL).unwrap();
    for method in [Method::POST, Method::OPTIONS, Method::GET] {
        assert_eq!(
            request(&router, method, href.as_ref(), None).await.status(),
            StatusCode::FORBIDDEN
        );
    }

    let unconfigured = TestAuth::new(Backend(None), Profile::Test, "session");
    let router = Router::builder()
        .mount(&unconfigured)
        .mount(
            download
                .get()
                .route(ok)
                .protected(Guard::None, Access::signed_url(LEAF)),
        )
        .build();
    for verifier in [&unconfigured, &auth] {
        assert_eq!(
            verifier.verify_policies(&router).unwrap_err().errors(),
            &[PolicyError::SignedUrlConfigMissing {
                path: "/download".into()
            }]
        );
    }
    assert_eq!(
        request(&router, Method::GET, href.as_ref(), None)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}

struct Global;
impl Resource for Global {
    type TenantId = u64;
    fn tenant_id(&self) -> Option<&u64> {
        None
    }
}

#[derive(Clone, Copy)]
struct Allow;
impl Action for Allow {
    type Backend = Backend;
    type Resource = Global;
    type Kind = Read;
    fn decide(self, _: &u64, _: Option<&()>, _: CredentialGrant<'_, ()>, _: &Global) -> Decision {
        Decision::Allow
    }
}

async fn signed_download(cx: &Cx) -> Result<String> {
    assert_eq!(
        try_context::<LeafSecurityClass>(cx),
        Some(&LeafSecurityClass::Signed)
    );
    assert!(try_context::<RateLimitSubject>(cx).is_none());
    assert!(!TestAuth::can(cx, Allow, &Global)?);
    let dto: DownloadQuery = try_context::<VerifiedSignedQuery>(cx)
        .unwrap()
        .deserialize()?;
    Ok(format!("{}:{}", dto.count, dto.name))
}

async fn mint(
    cx: &Cx,
    (get, head, public): (RouteUrl<Get>, RouteUrl<Head>, RouteUrl<Get>),
) -> Result<String> {
    let get = get.with_query(&[("name", "café au lait"), ("count", "2")])?;
    let get_href = sign_route_url_from_cx(cx, &get, TTL)?;
    let head_href = sign_head_route_url_from_cx(cx, &head, TTL)?;
    assert_eq!(get_href, TestAuth::sign_url(cx, &get, LEAF, TTL)?);
    assert_eq!(head_href, TestAuth::sign_head_url(cx, &head, "head", TTL)?);
    assert_eq!(get_href, TestAuth::sign_route_auto(cx, &get, TTL)?);
    assert_eq!(head_href, TestAuth::sign_head_route_auto(cx, &head, TTL)?);
    let error = sign_route_url_from_cx(cx, &public, TTL).unwrap_err();
    assert!(error.to_string().contains("does not use signed URL access"));
    Ok(format!("{get_href}\n{head_href}"))
}

#[tokio::test]
async fn router_admits_only_verified_requests_and_exposes_stripped_query() {
    let clock = TestClock::new(start());
    let auth = TestAuth::new(Backend(None), Profile::Test, "session")
        .with_clock(clock.clone())
        .with_signed_urls(config());
    let download = Scope::root().lit("download").get();
    let head = Scope::root().lit("head").head();
    let mint_endpoint = Scope::root().lit("mint").get();
    let router = Router::builder()
        .mount(&auth)
        .mount(
            PolicyGroup::new(Guard::None, Access::signed_url(LEAF))
                .mount(download.route(signed_download)),
        )
        .mount(
            head.route(ok)
                .protected(Guard::None, Access::signed_url("head")),
        )
        .mount(
            mint_endpoint
                .route_with(
                    (
                        download.url_static(),
                        head.url_static(),
                        mint_endpoint.url_static(),
                    ),
                    mint,
                )
                .protected(Guard::None, Access::Public),
        )
        .build();
    auth.verify_policies(&router).unwrap();
    let minted = body(request(&router, Method::GET, "/mint", None).await).await;
    let (get_href, head_href) = minted.split_once('\n').unwrap();
    let response = request(&router, Method::GET, get_href, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, "2:café au lait");
    assert_eq!(
        request(&router, Method::HEAD, get_href, None)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(&router, Method::HEAD, head_href, None)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        request(&router, Method::GET, "/download", None)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    clock.advance(TTL);
    assert_eq!(
        request(&router, Method::GET, get_href, None).await.status(),
        StatusCode::FORBIDDEN
    );
}

fn public_page(cx: &Cx) -> BoxView<'_> {
    assert_eq!(
        try_context::<LeafSecurityClass>(cx),
        Some(&LeafSecurityClass::Public)
    );
    assert!(try_context::<RateLimitSubject>(cx).is_none());
    view! { "public" }.boxed()
}

async fn rate_limit_subject(cx: &Cx, expected: RateLimitSubject) -> Result<&'static str> {
    assert_eq!(
        try_context::<LeafSecurityClass>(cx),
        Some(&LeafSecurityClass::Authenticated)
    );
    assert_eq!(try_context::<RateLimitSubject>(cx), Some(&expected));
    Ok("ok")
}

#[tokio::test]
async fn route_class_and_resolved_credential_rate_limit_subject() {
    for user_key_prefix in [None, Some("account")] {
        let auth = TestAuth::new(Backend(user_key_prefix), Profile::Test, "session")
            .with_clock(TestClock::new(start()));
        let token = session_token();
        let session = RateLimitSubject {
            user_id: Some(
                user_key_prefix.map_or_else(|| token_hash_hex(&token.hash()), |p| format!("{p}:7")),
            ),
            api_token_hash: None,
        };
        let bearer = RateLimitSubject {
            user_id: user_key_prefix.map(|p| format!("{p}:8")),
            api_token_hash: Some(BearerHash::from_raw(BEARER).to_hex()),
        };
        let scope = Scope::root();
        let router = Router::builder()
            .mount(&auth)
            .mount(
                scope
                    .lit("public")
                    .get()
                    .page(public_page)
                    .protected(Guard::None, Access::Public),
            )
            .mount(
                PolicyGroup::new(Guard::Session, Access::Public).mount(
                    scope
                        .lit("session")
                        .get()
                        .route_with(session, rate_limit_subject),
                ),
            )
            .mount(
                scope
                    .lit("bearer")
                    .get()
                    .route_with(bearer, rate_limit_subject)
                    .protected(Guard::Bearer, Access::Authenticated),
            )
            .build();
        auth.verify_policies(&router).unwrap();
        for route in router.routes() {
            let expected = if route.path().as_str() == "/public" {
                LeafSecurityClass::Public
            } else {
                LeafSecurityClass::Authenticated
            };
            assert_eq!(route.context().get::<LeafSecurityClass>(), Some(&expected));
        }
        let cookie = (
            header::COOKIE,
            format!("{}={}", auth.cookie_name(), token.encode()),
        );
        let bearer = (header::AUTHORIZATION, format!("Bearer {BEARER}"));
        for (target, credential) in [
            ("/public", None),
            ("/session", Some(cookie)),
            ("/bearer", Some(bearer)),
        ] {
            assert_eq!(
                request(&router, Method::GET, target, credential)
                    .await
                    .status(),
                StatusCode::OK
            );
        }
    }
}
