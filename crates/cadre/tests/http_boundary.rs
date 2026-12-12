use std::time::Duration;

use cadre::{
    Access, BodyLimit, Clock, CorsPolicy, Guard, Profile, PublicOrigin, Runtime, Secret,
    SignedUrlConfig, SystemClock, WebhookVerifier,
    auth::{SignedUrlKeyRing, sign_url},
    data::garde::{Path, Report, Validate},
    jiff::{SignedDuration, Timestamp},
    prelude::{
        BindingFormatExt, BindingPolicyExt, Cx, Format, IdentityLoader, ManagedAuth, Result,
        RouteBodyLimitExt, RouteCorsExt, RouteWebhookExt, Scope, Validated,
    },
    toasty::Db as RawDb,
    toasty::{self, Executor},
    topcoat::router::{
        Body, Method, StatusCode, content::Json, header, request::Request, response::Response,
    },
    verify_webhook_body, with_framework_models,
};
use http_body_util::BodyExt;
use serde::Deserialize;

const APP_ORIGIN: &str = "https://app.test";
const READER: &str = "https://reader.test";
const WRITER: &str = "https://writer.test";

#[derive(Clone, Debug, toasty::Model)]
struct User {
    #[key]
    id: u64,
}

impl cadre::AuthUser for User {
    type Id = u64;

    fn id(&self) -> u64 {
        self.id
    }

    fn session_auth_hash(&self) -> &[u8] {
        b"test auth hash"
    }
}

#[derive(Default)]
struct Users;

impl IdentityLoader for Users {
    type User = User;
    type TenantId = u64;
    type Membership = ();
    type BearerGrant = ();
    type SessionMeta = ();

    async fn load_user(&self, exec: &mut dyn Executor, id: u64) -> Result<Option<User>> {
        Ok(User::filter(User::fields().id().eq(id))
            .first()
            .exec(exec)
            .await?)
    }

    async fn load_membership(&self, _: &mut dyn Executor, _: &u64, _: &User) -> Result<Option<()>> {
        Ok(None)
    }
}

async fn database() -> RawDb {
    let db = RawDb::builder()
        .models(with_framework_models(toasty::models!(User)).unwrap())
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db.push_schema().await.unwrap();
    db
}

async fn ok(_: &Cx) -> Result<&'static str> {
    Ok("ok")
}

#[derive(Deserialize)]
struct Message {
    text: String,
}

async fn echo(_: &Cx, Json(message): Json<Message>) -> Result<String> {
    Ok(message.text)
}

#[tokio::test]
async fn webhook_authenticates_the_raw_body_from_a_foreign_origin() {
    const NOW: i64 = 1_700_000_000;
    const PAYLOAD: &str = r#"{ "kind": "event" }"#;
    let verifier =
        WebhookVerifier::new(Secret::new(b"test-webhook-key-at-least-32-bytes".to_vec())).unwrap();
    assert_eq!(
        verifier.sign(NOW, PAYLOAD.as_bytes()),
        "160825ba428719cff69b21d07e4ae1605a7880718691056074d3fec932be8492"
    );
    let app = Runtime::builder(database().await, Profile::Test)
        .public_origin(PublicOrigin::parse(APP_ORIGIN).unwrap())
        .mount(
            Scope::root()
                .lit("webhook")
                .post()
                .route(async |cx: &Cx, body: Body| -> Result<&'static str> {
                    let bytes =
                        verify_webhook_body(cx, body, Timestamp::from_second(NOW).unwrap()).await?;
                    assert_eq!(bytes.body.as_ref(), PAYLOAD.as_bytes());
                    Ok("ok")
                })
                .body_limit(PAYLOAD.len())
                .format(Format::Json)
                .webhook(verifier.clone()),
        )
        .build_or_panic();

    for (timestamp, signed_body, body, status) in [
        (NOW, Some(PAYLOAD), PAYLOAD, StatusCode::OK),
        (NOW - 300, Some(PAYLOAD), PAYLOAD, StatusCode::OK),
        (NOW, None, PAYLOAD, StatusCode::UNAUTHORIZED),
        (NOW, Some("forged"), PAYLOAD, StatusCode::UNAUTHORIZED),
        (NOW - 301, Some(PAYLOAD), PAYLOAD, StatusCode::UNAUTHORIZED),
        (NOW + 301, Some(PAYLOAD), PAYLOAD, StatusCode::UNAUTHORIZED),
        (
            NOW,
            Some("an oversized webhook"),
            "an oversized webhook",
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        let mut request = Request::post(format!("{APP_ORIGIN}/webhook"))
            .header(header::ORIGIN, WRITER)
            .header("x-webhook-timestamp", timestamp.to_string());
        if let Some(signed_body) = signed_body {
            request = request.header(
                "x-webhook-signature",
                format!(
                    "sha256={}",
                    verifier.sign(timestamp, signed_body.as_bytes())
                ),
            );
        }
        let request = request.body(Body::from(body)).unwrap();
        assert_eq!(app.router().handle(request).await.status(), status);
    }
}

async fn cors_app() -> (Runtime, String) {
    let mut db = database().await;
    let user = User::create().id(1).exec(&mut db).await.unwrap();
    let token = ManagedAuth::new(db.clone(), Users)
        .create_bearer_token(&mut db, &user, &(), None, Clock::now_utc(&SystemClock))
        .await
        .unwrap();
    let endpoint = Scope::root().lit("messages");
    let app = Runtime::builder(db, Profile::Test)
        .public_origin(PublicOrigin::parse(APP_ORIGIN).unwrap())
        .auth_managed::<Users>()
        .mount(
            endpoint
                .get()
                .route(ok)
                .protected(Guard::Bearer, Access::Authenticated)
                .format(Format::Json)
                .cors(CorsPolicy::origins([READER]).allow_headers([header::AUTHORIZATION])),
        )
        .mount(
            endpoint
                .post()
                .route(echo)
                .cors(CorsPolicy::origins([WRITER]).max_age(Duration::from_secs(90)))
                .protected(Guard::Bearer, Access::Authenticated)
                .format(Format::Json),
        )
        .build_or_panic();
    (app, format!("Bearer {token}"))
}

#[tokio::test]
async fn route_body_limit_caps_json_bytes() {
    let app = Runtime::builder(database().await, Profile::Test)
        .mount(
            Scope::root()
                .lit("bounded")
                .post()
                .route(echo)
                .body_limit(64)
                .format(Format::Json),
        )
        .build_or_panic();
    assert!(
        app.router()
            .routes()
            .any(|route| route.context().get::<BodyLimit>() == Some(&BodyLimit::max(64)))
    );
    for (bytes, status) in [(64, StatusCode::OK), (65, StatusCode::PAYLOAD_TOO_LARGE)] {
        let json =
            serde_json::json!({ "text": "a".repeat(bytes - r#"{"text":""}"#.len()) }).to_string();
        assert_eq!(json.len(), bytes);
        let request = Request::post("/bounded")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json))
            .unwrap();
        assert_eq!(app.router().handle(request).await.status(), status);
    }
}

async fn preflight(app: &Runtime, method: &str, origin: &str, headers: &str) -> Response {
    app.router()
        .handle(
            Request::builder()
                .method(Method::OPTIONS)
                .uri("/messages")
                .header(header::ORIGIN, origin)
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, method)
                .header(header::ACCESS_CONTROL_REQUEST_HEADERS, headers)
                .body(Body::empty())
                .unwrap(),
        )
        .await
}

#[tokio::test]
async fn bearer_cors_selects_method_policy_and_decorates_actual_responses() {
    let (app, token) = cors_app().await;
    for (method, origin, allowed, age) in [
        ("GET", READER, "authorization", None),
        ("POST", WRITER, "authorization, content-type", Some("90")),
    ] {
        let response = preflight(&app, method, origin, allowed).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let headers = response.headers();
        assert_eq!(headers[header::VARY], "Origin");
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], origin);
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_METHODS], method);
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_HEADERS], allowed);
        assert_eq!(
            headers
                .get(header::ACCESS_CONTROL_MAX_AGE)
                .map(|value| value.to_str().unwrap()),
            age
        );
        assert!(!headers.contains_key(header::ACCESS_CONTROL_ALLOW_CREDENTIALS));
    }
    for (method, origin, headers) in [
        ("GET", WRITER, "authorization"),
        ("POST", READER, "authorization"),
        ("GET", READER, "content-type"),
        ("POST", WRITER, "Authorization, X-Untrusted"),
        ("DELETE", WRITER, "authorization"),
    ] {
        let response = preflight(&app, method, origin, headers).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response.headers()[header::VARY], "Origin");
        assert!(
            !response
                .headers()
                .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        );
    }
    let unauthorized = app
        .router()
        .handle(
            Request::get("/messages")
                .header(header::ORIGIN, READER)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        unauthorized.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
        READER
    );
    assert_eq!(unauthorized.headers()[header::VARY], "Origin");

    for (method, origin, status, allowed) in [
        (Method::GET, READER, StatusCode::OK, Some(READER)),
        (Method::GET, WRITER, StatusCode::OK, None),
        (Method::POST, WRITER, StatusCode::OK, Some(WRITER)),
        (Method::POST, READER, StatusCode::FORBIDDEN, None),
    ] {
        let request = Request::builder()
            .method(method)
            .uri("/messages")
            .header(header::ORIGIN, origin)
            .header(header::AUTHORIZATION, &token)
            .header(header::CONTENT_TYPE, "application/json")
            .header("sec-fetch-site", "cross-site")
            .body(Body::from(r#"{"text":"hello"}"#))
            .unwrap();
        let response = app.router().handle(request).await;
        assert_eq!(response.status(), status);
        let headers = response.headers();
        assert_eq!(
            headers
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .map(|value| value.to_str().unwrap()),
            allowed
        );
        if status == StatusCode::OK {
            assert_eq!(headers[header::VARY], "Origin");
        }
        assert!(!headers.contains_key(header::ACCESS_CONTROL_ALLOW_CREDENTIALS));
    }
}

#[tokio::test]
async fn session_cors_fails_at_startup() {
    let result = Runtime::builder(database().await, Profile::Test)
        .public_origin(PublicOrigin::parse(APP_ORIGIN).unwrap())
        .auth_managed::<Users>()
        .mount(
            Scope::root()
                .lit("session")
                .get()
                .route(ok)
                .protected(Guard::Session, Access::Authenticated)
                .format(Format::Json)
                .cors(CorsPolicy::origins([READER])),
        )
        .build();
    let Err(error) = result else {
        panic!("session CORS must fail startup");
    };
    assert!(
        error
            .errors()
            .iter()
            .any(|error| error.contains("CORS on `/session` requires Guard::Bearer"))
    );
}

#[tokio::test]
async fn cors_trusted_origin_cannot_upgrade_runtime_websocket() {
    let (app, _) = cors_app().await;
    let request = Request::get("/messages")
        .header(header::HOST, "app.test")
        .header(header::ORIGIN, READER)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(header::SEC_WEBSOCKET_KEY, "dGhlIHNhbXBsZSBub25jZQ==")
        .header(header::SEC_WEBSOCKET_PROTOCOL, "topcoat-runtime")
        .body(Body::empty())
        .unwrap();
    let response = app.router().handle(request).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/problem+json"
    );
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let problem: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(problem["code"], "runtime_upgrade_origin_denied");
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedQuery {
    download: String,
}

impl Validate for SignedQuery {
    type Context = ();

    fn validate_into(&self, _: &(), _: &mut dyn FnMut() -> Path, _: &mut Report) {}
}

async fn signed(cx: &Cx) -> Result<String> {
    Ok(Validated::<SignedQuery>::from_query(cx)?
        .into_inner()
        .download)
}

#[tokio::test]
async fn signed_query_exposes_only_application_fields_to_validated() {
    let ttl = SignedDuration::from_secs(60);
    let keys = SignedUrlKeyRing::new("active", Secret::new([42; 32])).unwrap();
    let config = SignedUrlConfig::new("http-boundary", keys, ttl).unwrap();
    let app = Runtime::builder(database().await, Profile::Test)
        .public_origin(PublicOrigin::parse(APP_ORIGIN).unwrap())
        .auth_managed::<Users>()
        .signed_urls(config.clone())
        .mount(
            Scope::root()
                .lit("signed")
                .get()
                .route(signed)
                .protected(Guard::None, Access::signed_url("signed"))
                .format(Format::Json),
        )
        .build_or_panic();

    for (query, status) in [
        ("download=report", StatusCode::OK),
        ("download=report&extra=unexpected", StatusCode::BAD_REQUEST),
    ] {
        let target = format!("/signed?{query}");
        let url = sign_url(&config, &SystemClock, Method::GET, "signed", &target, ttl).unwrap();
        let response = app
            .router()
            .handle(Request::get(url.to_string()).body(Body::empty()).unwrap())
            .await;
        assert_eq!(response.status(), status);
        if status == StatusCode::OK {
            assert_eq!(
                response.into_body().collect().await.unwrap().to_bytes(),
                "report"
            );
        }
    }
}
