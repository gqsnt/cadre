use std::{
    num::{NonZeroU32, NonZeroU64},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use cadre_core::{LeafSecurityClass, Profile, PublicOrigin, RateLimitSubject, TestClock, jiff};
use cadre_http::{
    BucketCheck, HeadersLayer, HstsPolicy, LimitDecision, LimitFuture, LimitKey, LimitLayer,
    LocalRateLimiter, PreAuthLimitLayer, PreAuthRateLimit, RateLimit, RateLimiter,
    RateLimiterError, RouteLimitExt, RouteRateLimit, RuntimeUpgradeOriginLayer, check_rate_limit,
    finalize_response, finalize_response_with_hsts,
};
use cadre_route::{RouterBuilderExt, Scope};
use http::{HeaderValue, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use topcoat::{
    Result,
    context::{Cx, context},
    router::{
        Body, LayerFn, OriginPolicy, Path, RemoteAddr, Router,
        error::forbidden,
        request::IDENTITY_HEADER,
        response::{Response, response_headers},
    },
    view::{BoxView, ViewExt},
};

const APP_ORIGIN: &str = "https://app.test";
const NO_STORE: &str = "private, no-store";
const DEFAULT_REFERRER: &str = "strict-origin-when-cross-origin";

fn request(path: &str) -> http::request::Builder {
    Request::builder().uri(format!("{APP_ORIGIN}{path}"))
}

async fn get(router: &Router, path: &str, peer: &str) -> Response {
    router.handle(peer_request(path, peer)).await
}

fn peer_request(path: &str, peer: &str) -> Request<Body> {
    request(path)
        .extension(RemoteAddr(peer.parse().unwrap()))
        .body(Body::empty())
        .unwrap()
}

async fn ok(_: &Cx) -> Result<&'static str> {
    Ok("ok")
}

async fn html(_: &Cx) -> Result<Response> {
    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "TeXt/HtMl; charset=utf-8")
        .body(Body::from("<p>ok</p>"))
        .unwrap())
}

async fn signed(cx: &Cx) -> Result<Response> {
    let late = response_headers(cx);
    late.append(
        header::REFERRER_POLICY,
        HeaderValue::from_static("unsafe-url"),
    );
    late.append(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600"),
    );
    late.append(header::SET_COOKIE, HeaderValue::from_static("late=1"));
    Ok(Response::builder()
        .header(header::REFERRER_POLICY, "origin")
        .header(header::REFERRER_POLICY, "unsafe-url")
        .header(header::CACHE_CONTROL, "public")
        .header(header::CACHE_CONTROL, "max-age=3600")
        .header(header::SET_COOKIE, "handler=1")
        .body(Body::empty())
        .unwrap())
}

async fn custom(cx: &Cx) -> Result<Response> {
    response_headers(cx).append(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600"),
    );
    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "text/html")
        .header(header::CONTENT_SECURITY_POLICY, "default-src 'self'")
        .header(header::X_FRAME_OPTIONS, "SAMEORIGIN")
        .header(header::REFERRER_POLICY, "same-origin")
        .header(header::X_CONTENT_TYPE_OPTIONS, "custom")
        .header(header::CACHE_CONTROL, "max-age=120")
        .body(Body::empty())
        .unwrap())
}

fn assert_baseline(response: &Response, referrer: &str) {
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    assert_eq!(response.headers()[header::REFERRER_POLICY], referrer);
}

#[tokio::test]
async fn headers_cover_public_html_authenticated_and_signed_leaves() {
    let routes = Scope::root();
    let router = Router::builder()
        .layer(HeadersLayer::new())
        .mount(
            routes
                .lit("public")
                .get()
                .route(ok)
                .with(LeafSecurityClass::Public),
        )
        .mount(routes.lit("html").get().route(html))
        .mount(
            routes
                .lit("auth")
                .get()
                .route(ok)
                .with(LeafSecurityClass::Authenticated),
        )
        .mount(
            routes
                .lit("signed")
                .get()
                .route(signed)
                .with(LeafSecurityClass::Signed),
        )
        .mount(
            routes
                .lit("custom")
                .get()
                .route(custom)
                .with(LeafSecurityClass::Authenticated),
        )
        .build();

    for path in ["/public", "/html", "/auth", "/signed", "/custom"] {
        let mut response = router
            .handle(request(path).body(Body::empty()).unwrap())
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        if path == "/signed" {
            let headers = response.headers();
            for (name, value) in [
                (header::REFERRER_POLICY, "no-referrer"),
                (header::CACHE_CONTROL, NO_STORE),
            ] {
                let values: Vec<_> = headers.get_all(name).iter().collect();
                assert_eq!(values.len(), 2);
                assert_eq!(values[0], value);
            }
        }

        finalize_response(&mut response, Profile::Production);
        let headers = response.headers();
        assert!(!headers.contains_key(header::STRICT_TRANSPORT_SECURITY));
        match path {
            "/custom" => {
                assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "custom");
                assert_eq!(headers[header::REFERRER_POLICY], "same-origin");
                let cache_control: Vec<_> = headers.get_all(header::CACHE_CONTROL).iter().collect();
                assert_eq!(cache_control, [NO_STORE]);
                assert_eq!(
                    headers[header::CONTENT_SECURITY_POLICY],
                    "default-src 'self'"
                );
                assert_eq!(headers[header::X_FRAME_OPTIONS], "SAMEORIGIN");
            }
            "/signed" => {
                assert_baseline(&response, "no-referrer");
                assert_eq!(headers.get_all(header::REFERRER_POLICY).iter().count(), 1);
                assert_eq!(headers[header::CACHE_CONTROL], NO_STORE);
                assert_eq!(headers.get_all(header::CACHE_CONTROL).iter().count(), 1);
                let cookies: Vec<_> = headers.get_all(header::SET_COOKIE).iter().collect();
                assert_eq!(cookies, ["handler=1", "late=1"]);
            }
            _ => {
                assert_baseline(&response, DEFAULT_REFERRER);
                if path == "/html" {
                    assert_eq!(
                        headers[header::CONTENT_SECURITY_POLICY],
                        "frame-ancestors 'none'"
                    );
                    assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
                } else {
                    assert!(!headers.contains_key(header::CONTENT_SECURITY_POLICY));
                    assert!(!headers.contains_key(header::X_FRAME_OPTIONS));
                }
                if path == "/auth" {
                    assert_eq!(headers[header::CACHE_CONTROL], NO_STORE);
                } else {
                    assert!(!headers.contains_key(header::CACHE_CONTROL));
                }
            }
        }
    }
}

#[tokio::test]
async fn headers_wrap_rendered_errors_and_finalizer_covers_early_responses() {
    let routes = Scope::root();
    async fn panic_handler(_: &Cx) -> Result<()> {
        panic!("test router panic response")
    }
    async fn rejected(_: &Cx) -> Result<()> {
        Err(forbidden().into())
    }
    let router = Router::builder()
        .layer(LayerFn::new(None::<&str>, |cx, body, next| {
            Box::pin(async move {
                match next.run(cx, body).await {
                    Err(error) if error.is::<topcoat::router::error::ForbiddenError>() => {
                        let mut response = html(cx).await?;
                        *response.status_mut() = StatusCode::FORBIDDEN;
                        Ok(response)
                    }
                    result => result,
                }
            })
        }))
        .layer(HeadersLayer)
        .mount(
            routes
                .lit("rejected")
                .get()
                .route(rejected)
                .with(LeafSecurityClass::Authenticated),
        )
        .mount(routes.lit("panic").get().route(panic_handler))
        .mount(routes.lit("post").post().route(ok))
        .build();

    let response = router
        .handle(request("/rejected").body(Body::empty()).unwrap())
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_baseline(&response, DEFAULT_REFERRER);
    assert_eq!(response.headers()[header::CACHE_CONTROL], NO_STORE);
    assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");

    for (builder, status) in [
        (
            request("/post")
                .method(Method::POST)
                .header(header::ORIGIN, "https://foreign.test"),
            StatusCode::FORBIDDEN,
        ),
        (
            request("/rejected").header(IDENTITY_HEADER, "invalid!"),
            StatusCode::BAD_REQUEST,
        ),
        (request("/panic"), StatusCode::INTERNAL_SERVER_ERROR),
    ] {
        let mut response = router.handle(builder.body(Body::empty()).unwrap()).await;
        assert_eq!(response.status(), status);
        assert!(
            !response
                .headers()
                .contains_key(header::X_CONTENT_TYPE_OPTIONS)
        );
        finalize_response(&mut response, Profile::Test);
        assert_baseline(&response, DEFAULT_REFERRER);
    }
}

#[test]
fn hsts_is_opt_in_for_production_and_protocol_headers_survive() {
    let protocol_headers = [
        (header::ALLOW, "GET, HEAD"),
        (header::RETRY_AFTER, "12"),
        (header::LOCATION, "/account"),
        (header::SET_COOKIE, "session=abc"),
        (header::WWW_AUTHENTICATE, "Bearer"),
    ];
    for profile in [Profile::Production, Profile::Test, Profile::Development] {
        for hsts in [
            HstsPolicy::default(),
            HstsPolicy::Enabled {
                max_age_secs: 300,
                include_subdomains: true,
            },
            HstsPolicy::Enabled {
                max_age_secs: 0,
                include_subdomains: false,
            },
        ] {
            let mut response = Response::new(Body::empty());
            for (name, value) in &protocol_headers {
                response
                    .headers_mut()
                    .insert(name.clone(), HeaderValue::from_static(value));
            }
            finalize_response_with_hsts(&mut response, profile, hsts);
            assert_baseline(&response, DEFAULT_REFERRER);
            let expected = match (profile, hsts) {
                (
                    Profile::Production,
                    HstsPolicy::Enabled {
                        include_subdomains: true,
                        ..
                    },
                ) => Some("max-age=300; includeSubDomains"),
                (Profile::Production, HstsPolicy::Enabled { .. }) => Some("max-age=0"),
                _ => None,
            };
            assert_eq!(
                response
                    .headers()
                    .get(header::STRICT_TRANSPORT_SECURITY)
                    .map(|v| v.to_str().unwrap()),
                expected
            );
            for (name, value) in &protocol_headers {
                assert_eq!(response.headers()[name], *value);
            }
        }
    }
}

#[derive(Default)]
struct Calls {
    layer: AtomicUsize,
    handler: AtomicUsize,
}

async fn counted(cx: &Cx) -> Result<&'static str> {
    context::<Arc<Calls>>(cx)
        .handler
        .fetch_add(1, Ordering::SeqCst);
    Ok("ok")
}

#[tokio::test]
async fn runtime_origin_gate_matches_topcoat_detection_and_runs_before_runtime() {
    let calls = Arc::new(Calls::default());
    let endpoint = Scope::root().lit("runtime");
    let router = Router::builder()
        .with(Arc::clone(&calls))
        .layer(LayerFn::new(None::<&str>, |cx, body, next| {
            Box::pin(async move {
                context::<Arc<Calls>>(cx)
                    .layer
                    .fetch_add(1, Ordering::SeqCst);
                next.run(cx, body).await
            })
        }))
        .layer(RuntimeUpgradeOriginLayer::new(
            PublicOrigin::parse(APP_ORIGIN).unwrap(),
        ))
        .mount(
            endpoint
                .get()
                .route(counted)
                .with(OriginPolicy::trust_origins(["https://foreign.test"])),
        )
        .mount(endpoint.post().route(counted))
        .build();

    for origins in [
        vec![],
        vec!["https://foreign.test"],
        vec![APP_ORIGIN, APP_ORIGIN],
        vec!["https://app.test/path"],
        vec!["https://app.test, https://foreign.test"],
    ] {
        let mut builder = request("/runtime")
            .header(header::SEC_WEBSOCKET_PROTOCOL, "other")
            .header(
                header::SEC_WEBSOCKET_PROTOCOL,
                "one,  topcoat-runtime , two",
            );
        if origins == ["https://foreign.test"] {
            builder = builder.header(header::UPGRADE, "websocket");
        }
        for origin in origins {
            builder = builder.header(header::ORIGIN, origin);
        }
        let response = router.handle(builder.body(Body::empty()).unwrap()).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/problem+json"
        );
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
        assert_eq!(response.headers()[header::CACHE_CONTROL], NO_STORE);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let problem: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(problem["code"], "runtime_upgrade_origin_denied");
        assert_eq!(problem["status"], 403);
    }
    assert_eq!(calls.layer.load(Ordering::SeqCst), 0);
    assert_eq!(calls.handler.load(Ordering::SeqCst), 0);

    for builder in [
        request("/runtime")
            .header(header::SEC_WEBSOCKET_PROTOCOL, "topcoat-runtime")
            .header(header::ORIGIN, APP_ORIGIN),
        request("/runtime")
            .header(header::SEC_WEBSOCKET_PROTOCOL, "topcoat-runtime")
            .header(header::ORIGIN, "HTTPS://APP.TEST:443"),
        request("/runtime").header(
            header::SEC_WEBSOCKET_PROTOCOL,
            "topcoat-runtime-v2, TOPCOAT-RUNTIME",
        ),
        request("/runtime")
            .method(Method::POST)
            .header(header::SEC_WEBSOCKET_PROTOCOL, "topcoat-runtime"),
        request("/runtime"),
    ] {
        let response = router.handle(builder.body(Body::empty()).unwrap()).await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    assert_eq!(calls.layer.load(Ordering::SeqCst), 5);
    assert_eq!(calls.handler.load(Ordering::SeqCst), 5);
}

const PEER: &str = "192.0.2.1:8080";
const OTHER_PEER: &str = "192.0.2.2:8080";

fn quota(per_min: u32) -> RateLimit {
    RateLimit::per_min(NonZeroU32::new(per_min).unwrap())
}

fn test_limiter() -> (Arc<TestClock>, Arc<LocalRateLimiter>) {
    let clock = Arc::new(TestClock::new(jiff::Timestamp::UNIX_EPOCH));
    let limiter = Arc::new(LocalRateLimiter::new(clock.clone()));
    (clock, limiter)
}

fn assert_limited(response: &Response, seconds: &str) {
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()[header::RETRY_AFTER], seconds);
}

#[tokio::test]
async fn gcra_uses_monotonic_time_and_trusted_peer_ip() {
    let (clock, limiter) = test_limiter();
    let router = Router::builder()
        .layer(LimitLayer::new(limiter))
        .mount(
            Scope::root()
                .lit("quota")
                .get()
                .route(ok)
                .rate_limited("quota", quota(5).burst(NonZeroU32::new(5).unwrap())),
        )
        .build();

    for _ in 0..5 {
        assert_eq!(get(&router, "/quota", PEER).await.status(), StatusCode::OK);
    }
    assert_limited(&get(&router, "/quota", PEER).await, "12");
    clock.set("2030-01-01T00:00:00Z".parse().unwrap());
    assert_limited(&get(&router, "/quota", PEER).await, "12");

    let forwarded = request("/quota")
        .header("x-forwarded-for", "192.0.2.99")
        .extension(RemoteAddr(PEER.parse().unwrap()))
        .body(Body::empty())
        .unwrap();
    assert_limited(&router.handle(forwarded).await, "12");
    assert_eq!(
        get(&router, "/quota", OTHER_PEER).await.status(),
        StatusCode::OK
    );

    clock.advance_monotonic(Duration::from_millis(11_999));
    assert_limited(&get(&router, "/quota", PEER).await, "1");
    clock.advance(jiff::SignedDuration::from_millis(1));
    assert_eq!(
        get(&router, "/quota", "192.0.2.1:8081").await.status(),
        StatusCode::OK
    );
    assert_limited(&get(&router, "/quota", PEER).await, "12");
}

fn subject(user_id: Option<&str>, api_token_hash: Option<&str>) -> RateLimitSubject {
    RateLimitSubject {
        user_id: user_id.map(str::to_owned),
        api_token_hash: api_token_hash.map(str::to_owned),
    }
}

#[tokio::test]
async fn composed_route_quotas_deny_atomically_and_report_longest_wait() {
    let (_, limiter) = test_limiter();
    let policy = RateLimit::both(quota(5).by(LimitKey::ApiToken), quota(2));
    let router = Router::builder()
        .layer(LimitLayer::new(limiter))
        .with(RouteRateLimit {
            bucket: "combined",
            policy,
        })
        .mount(Scope::root().lit("quota").get().route(ok))
        .build();

    let send = |peer, token| {
        router.handle_with(peer_request("/quota", peer), (subject(None, Some(token)),))
    };
    assert_eq!(send(PEER, "a").await.status(), StatusCode::OK);
    assert_limited(&send(PEER, "a").await, "30");
    assert_limited(&send(PEER, "b").await, "30");
    assert_eq!(send(OTHER_PEER, "b").await.status(), StatusCode::OK);
}

fn bucket(key: &str, per_min: u32) -> BucketCheck {
    BucketCheck {
        bucket_key: key.to_owned(),
        per_min: NonZeroU32::new(per_min).unwrap(),
        burst: NonZeroU32::MIN,
    }
}

#[tokio::test]
async fn bounded_table_expires_idle_buckets_and_preserves_live_buckets() {
    let clock = Arc::new(TestClock::new(jiff::Timestamp::UNIX_EPOCH));
    let limiter = LocalRateLimiter::with_max_buckets(clock.clone(), 2);
    let expired = bucket("expired", 60);
    let earliest = bucket("earliest", 5);
    let latest = bucket("latest", 1);
    let allowed = LimitDecision::Allowed;

    assert_eq!(
        limiter
            .check_many(&[expired, latest.clone()])
            .await
            .unwrap(),
        allowed
    );
    clock.advance_monotonic(Duration::from_secs(1));
    assert_eq!(
        limiter
            .check_many(std::slice::from_ref(&earliest))
            .await
            .unwrap(),
        allowed
    );
    let denied = |retry_after_secs| LimitDecision::Denied {
        retry_after_secs: NonZeroU64::new(retry_after_secs).unwrap(),
    };
    assert_eq!(
        limiter
            .check_many(std::slice::from_ref(&earliest))
            .await
            .unwrap(),
        denied(12)
    );
    assert_eq!(
        limiter
            .check_many(std::slice::from_ref(&latest))
            .await
            .unwrap(),
        denied(59)
    );

    clock.advance_monotonic(Duration::from_millis(250));
    for key in ["new", "another-new", "expired"] {
        assert_eq!(
            limiter.check_many(&[bucket(key, 1)]).await.unwrap(),
            denied(12)
        );
    }
    assert_eq!(limiter.check_many(&[latest]).await.unwrap(), denied(59));
    assert_eq!(limiter.check_many(&[earliest]).await.unwrap(), denied(12));
    clock.advance_monotonic(Duration::from_millis(11_750));
    assert_eq!(
        limiter.check_many(&[bucket("new", 1)]).await.unwrap(),
        allowed
    );
}

#[tokio::test]
async fn capacity_check_counts_distinct_new_keys_before_any_debit() {
    let clock = Arc::new(TestClock::new(jiff::Timestamp::UNIX_EPOCH));
    let limiter = LocalRateLimiter::with_max_buckets(clock.clone(), 2);
    let mut existing = bucket("existing", 1);
    existing.burst = NonZeroU32::new(2).unwrap();
    let mut new = bucket("new", 1);
    new.burst = existing.burst;

    assert_eq!(
        limiter
            .check_many(&[existing.clone(), bucket("expired", 60)])
            .await
            .unwrap(),
        LimitDecision::Allowed
    );
    clock.advance_monotonic(Duration::from_secs(1));
    assert_eq!(
        limiter
            .check_many(&[existing.clone(), new.clone(), bucket("overflow", 1)])
            .await
            .unwrap(),
        LimitDecision::Denied {
            retry_after_secs: NonZeroU64::new(59).unwrap()
        }
    );
    assert_eq!(
        limiter
            .check_many(&[existing, new.clone(), new])
            .await
            .unwrap(),
        LimitDecision::Allowed
    );
}

#[tokio::test]
async fn cloned_limiters_admit_only_one_concurrent_batch() {
    let (_, limiter) = test_limiter();
    let checks = [bucket("shared", 60)];
    let other = limiter.as_ref().clone();
    let (first, second) = tokio::join!(limiter.check_many(&checks), other.check_many(&checks));
    let decisions = [first.unwrap(), second.unwrap()];
    assert_eq!(
        decisions
            .iter()
            .filter(|&&decision| decision == LimitDecision::Allowed)
            .count(),
        1
    );
}

#[tokio::test]
async fn route_limit_reads_authenticated_subject_and_fails_closed_without_a_key() {
    let (_, limiter) = test_limiter();
    let routes = Scope::root();
    let calls = Arc::new(Calls::default());
    let router = Router::builder()
        .with(Arc::clone(&calls))
        .layer(LimitLayer::new(limiter))
        .layer(LayerFn::new(Some(Path::ROOT), |cx, body, next| {
            Box::pin(async move {
                // Simulate AuthLayer installing a resolved subject in its child frame.
                let resolved = context::<RateLimitSubject>(cx).clone();
                next.run(&cx.with(resolved), body).await
            })
        }))
        .with(RateLimitSubject::default())
        .mount(
            routes
                .lit("user")
                .get()
                .route(counted)
                .rate_limited("user", quota(1).by(LimitKey::UserOrIp)),
        )
        .mount(
            routes
                .lit("token")
                .get()
                .route(counted)
                .rate_limited("token", quota(1).by(LimitKey::ApiToken)),
        )
        .mount(
            routes
                .lit("ip")
                .get()
                .route(counted)
                .rate_limited("ip", quota(1)),
        )
        .build();

    let user = |peer, user_id| {
        router.handle_with(peer_request("/user", peer), (subject(Some(user_id), None),))
    };
    assert_eq!(user(PEER, "alice").await.status(), StatusCode::OK);
    assert_limited(&user(OTHER_PEER, "alice").await, "60");
    assert_eq!(user(PEER, "bob").await.status(), StatusCode::OK);

    assert_eq!(get(&router, "/user", PEER).await.status(), StatusCode::OK);
    assert_limited(&get(&router, "/user", PEER).await, "60");
    assert_eq!(
        get(&router, "/user", OTHER_PEER).await.status(),
        StatusCode::OK
    );

    let token = |peer, hash| {
        router.handle_with(
            peer_request("/token", peer),
            (subject(Some("alice"), Some(hash)),),
        )
    };
    assert_eq!(token(PEER, "hash-a").await.status(), StatusCode::OK);
    assert_limited(&token(OTHER_PEER, "hash-a").await, "60");
    assert_eq!(token(PEER, "hash-b").await.status(), StatusCode::OK);
    assert_eq!(
        get(&router, "/token", PEER).await.status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    let no_peer = request("/ip")
        .header("x-forwarded-for", "192.0.2.1")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.handle(no_peer).await.status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(calls.handler.load(Ordering::SeqCst), 6);
}

#[tokio::test]
async fn ip_quotas_share_ipv6_prefixes_and_keep_loopback_exact() {
    let (_, limiter) = test_limiter();
    let routes = Scope::root();
    let router = Router::builder()
        .layer(LimitLayer::new(limiter))
        .mount(
            routes
                .lit("ip")
                .get()
                .route(ok)
                .rate_limited("ip", quota(1)),
        )
        .mount(
            routes
                .lit("fallback")
                .get()
                .route(ok)
                .rate_limited("fallback", quota(1).by(LimitKey::UserOrIp)),
        )
        .build();

    for path in ["/ip", "/fallback"] {
        for peer in [
            "[2001:db8:abcd:1234::1]:1000",
            "[2001:db8:abcd:1235::2]:1000",
            "[::2]:1000",
            "[::1]:1000",
        ] {
            assert_eq!(get(&router, path, peer).await.status(), StatusCode::OK);
        }
        assert_limited(
            &get(&router, path, "[2001:db8:abcd:1234::2]:2000").await,
            "60",
        );
        assert_limited(&get(&router, path, "[::1]:2000").await, "60");
    }
}

#[tokio::test]
async fn pre_auth_quota_blocks_inner_layers_handler_and_page_rendering() {
    let (_, limiter) = test_limiter();
    let calls = Arc::new(Calls::default());
    let routes = Scope::root();
    fn page(cx: &Cx) -> BoxView<'_> {
        context::<Arc<Calls>>(cx)
            .handler
            .fetch_add(1, Ordering::SeqCst);
        ().boxed()
    }

    let router = Router::builder()
        .with(Arc::clone(&calls))
        .with(PreAuthRateLimit {
            bucket: "default",
            policy: quota(6),
        })
        .layer(LimitLayer::new(limiter.clone()))
        .layer(LayerFn::new(Some(Path::ROOT), |cx, body, next| {
            Box::pin(async move {
                context::<Arc<Calls>>(cx)
                    .layer
                    .fetch_add(1, Ordering::SeqCst);
                next.run(&cx.with(subject(Some("user"), None)), body).await
            })
        }))
        .layer(PreAuthLimitLayer::new(limiter))
        .mount(
            routes
                .lit("login")
                .get()
                .route(counted)
                .pre_auth_rate_limited("login", quota(1).by(LimitKey::ApiToken))
                .rate_limited("login", quota(60)),
        )
        .mount(
            routes
                .lit("page")
                .get()
                .page(page)
                .pre_auth_rate_limited("page", quota(60))
                .rate_limited("page", quota(1).by(LimitKey::UserOrIp)),
        )
        .mount(routes.lit("default").get().route(counted))
        .build();

    assert_eq!(get(&router, "/login", PEER).await.status(), StatusCode::OK);
    assert_limited(&get(&router, "/login", PEER).await, "60");
    assert_eq!(calls.layer.load(Ordering::SeqCst), 1);
    assert_eq!(calls.handler.load(Ordering::SeqCst), 1);
    assert_eq!(
        get(&router, "/login", OTHER_PEER).await.status(),
        StatusCode::OK
    );

    assert_eq!(get(&router, "/page", PEER).await.status(), StatusCode::OK);
    assert_limited(&get(&router, "/page", PEER).await, "1");
    assert_eq!(calls.layer.load(Ordering::SeqCst), 3);
    assert_limited(&get(&router, "/page", OTHER_PEER).await, "60");
    assert_eq!(calls.layer.load(Ordering::SeqCst), 4);
    assert_eq!(calls.handler.load(Ordering::SeqCst), 3);

    assert_eq!(
        get(&router, "/default", PEER).await.status(),
        StatusCode::OK
    );
    assert_limited(&get(&router, "/default", PEER).await, "10");
}

#[tokio::test]
async fn handler_can_check_explicit_quota_and_backend_failure_stops_dispatch() {
    struct Unavailable;

    impl RateLimiter for Unavailable {
        fn check_many(&self, _: &[BucketCheck]) -> LimitFuture<'_> {
            Box::pin(async { Err(RateLimiterError::BackendUnavailable("test".into())) })
        }
    }

    async fn explicit(cx: &Cx) -> Result<&'static str> {
        let limiter = context::<Arc<dyn RateLimiter>>(cx);
        check_rate_limit(cx, limiter.as_ref(), "explicit", quota(60)).await?;
        counted(cx).await
    }

    let (_, limiter) = test_limiter();
    let limiter: Arc<dyn RateLimiter> = limiter;
    let calls = Arc::new(Calls::default());
    let routes = Scope::root();
    let router = Router::builder()
        .with(limiter)
        .with(Arc::clone(&calls))
        .layer(LimitLayer::new(Arc::new(Unavailable)))
        .mount(routes.lit("explicit").get().route(explicit))
        .mount(
            routes
                .lit("unavailable")
                .get()
                .route(counted)
                .rate_limited("unavailable", quota(60)),
        )
        .build();

    assert_eq!(
        get(&router, "/explicit", PEER).await.status(),
        StatusCode::OK
    );
    assert_limited(&get(&router, "/explicit", PEER).await, "1");
    assert_eq!(
        get(&router, "/unavailable", PEER).await.status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(calls.handler.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn webhook_from_resolves_the_verifier_from_request_context() {
    use cadre_core::Secret;
    use cadre_http::{RouteWebhookExt, WebhookVerifier, verify_webhook_body};
    use jiff::Timestamp;

    #[derive(Clone)]
    struct Service(Secret<Vec<u8>>);

    const NOW: i64 = 1_700_000_000;
    const PAYLOAD: &str = "event body";
    let service = Service(Secret::new(b"service key at least 32 bytes long".to_vec()));
    let signer = WebhookVerifier::new(service.0.clone()).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let build = |service: Option<Service>| {
        let calls = Arc::clone(&calls);
        let binding = Scope::root()
            .lit("hook")
            .post()
            .route(async |cx: &Cx, body: Body| -> Result<&'static str> {
                let bytes =
                    verify_webhook_body(cx, body, Timestamp::from_second(NOW).unwrap()).await?;
                assert_eq!(bytes.body.as_ref(), PAYLOAD.as_bytes());
                Ok("ok")
            })
            .webhook_from::<Service>(move |service| {
                calls.fetch_add(1, Ordering::SeqCst);
                WebhookVerifier::new(service.0.clone()).unwrap()
            });
        let mut builder = Router::builder().mount(binding);
        if let Some(service) = service {
            builder = builder.with(service);
        }
        builder.build()
    };
    let router = build(Some(service));
    let missing_service = build(None);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let valid = signer.sign(NOW, PAYLOAD.as_bytes());
    let invalid = signer.sign(NOW, b"different body");
    for (router, signature, status) in [
        (&router, Some(valid.as_str()), StatusCode::OK),
        (&router, Some(invalid.as_str()), StatusCode::UNAUTHORIZED),
        (&router, None, StatusCode::UNAUTHORIZED),
        (
            &missing_service,
            Some(valid.as_str()),
            StatusCode::UNAUTHORIZED,
        ),
    ] {
        let mut request = request("/hook")
            .method(Method::POST)
            .header(header::ORIGIN, "https://sender.test")
            .header("x-webhook-timestamp", NOW.to_string());
        if let Some(signature) = signature {
            request = request.header("x-webhook-signature", signature);
        }
        let response = router
            .handle(request.body(Body::from(PAYLOAD)).unwrap())
            .await;
        assert_eq!(response.status(), status);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test]
fn webhook_rejects_short_secrets_and_invalid_tolerances() {
    use cadre_http::WebhookVerifier;
    use jiff::SignedDuration;
    for len in [0, 31] {
        assert!(WebhookVerifier::new(vec![1; len]).is_err());
    }
    let verifier = WebhookVerifier::new(vec![1; 32]).unwrap();
    for age in [-1, 0, 3601] {
        assert!(
            verifier
                .clone()
                .max_age(SignedDuration::from_secs(age))
                .is_err()
        );
    }
}

#[tokio::test]
async fn typed_webhook_preserves_binding_and_handler_dependencies() {
    use cadre_core::{Cons, Nil, SvcKey};
    use cadre_http::{RouteWebhookExt, WebhookVerifier, verify_webhook_body};
    use cadre_route::{CheckedRouter, FromCx};

    struct Gateway(WebhookVerifier);
    impl Gateway {
        fn verifier(&self) -> WebhookVerifier {
            self.0.clone()
        }
    }

    #[derive(Clone)]
    struct Account(u32);
    impl FromCx for Account {
        type Needs = Cons<SvcKey<Account>, Nil>;
        fn from_cx(cx: &Cx) -> Result<Self> {
            Ok(context::<Account>(cx).clone())
        }
    }

    const NOW: i64 = 1_700_000_000;
    async fn receive(cx: &Cx, state: u32, account: Account, body: Body) -> Result<&'static str> {
        assert_eq!(state, account.0);
        assert_eq!(*context::<&'static str>(cx), "metadata");
        let verified =
            verify_webhook_body(cx, body, jiff::Timestamp::from_second(NOW).unwrap()).await?;
        assert_eq!(verified.body.as_ref(), b"event");
        Ok("ok")
    }

    let root = Scope::root();
    let checks = Arc::new(AtomicUsize::new(0));
    let calls = checks.clone();
    let hook = root
        .lit("event")
        .post()
        .route_with_deps(42, receive)
        .with("metadata")
        .with_precheck(move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .webhook_from(Gateway::verifier);
    let verifier = WebhookVerifier::new(vec![1; 32]).unwrap();
    let signature = verifier.sign(NOW, b"event");
    type Needs = Cons<SvcKey<Account>, Cons<SvcKey<Gateway>, Nil>>;
    let router =
        CheckedRouter::<Needs>::new(Router::builder().with(Account(42)).with(Gateway(verifier)))
            .mount(hook)
            .into_inner()
            .build();
    root.assert_all_mounted(&router);
    let request = request("/event")
        .method(Method::POST)
        .header(header::ORIGIN, "https://sender.test")
        .header("x-webhook-timestamp", NOW.to_string())
        .header("x-webhook-signature", signature)
        .body(Body::from("event"))
        .unwrap();
    assert_eq!(router.handle(request).await.status(), StatusCode::OK);
    assert_eq!(checks.load(Ordering::SeqCst), 1);
}
