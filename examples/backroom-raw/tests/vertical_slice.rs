use std::sync::{Arc, Mutex};

use backroom_raw::{
    build_router, connect_file, connect_memory,
    handlers::{RefundDto, SESSION_COOKIE, hash_secret},
    models::{BearerTokenRow, Membership, Order, OrderStatus, Org, OutboxJob, Refund, Role, User},
};
use http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::Timestamp;
use toasty_core::driver::operation::TransactionMode;
use topcoat::{
    context::Cx,
    cookie::{Cookie, CookieLayer, Cookies, cookies},
    router::{Body, Layer, LayerFuture, Method, Next, Path, RouteFn, Router, error::unauthorized},
};

async fn body_string(res: topcoat::router::response::Response) -> String {
    let bytes = res
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    String::from_utf8(bytes.to_vec()).expect("utf8 body")
}

fn extract_cookie_pair(res: &topcoat::router::response::Response, name: &str) -> Option<String> {
    for val in res.headers().get_all(header::SET_COOKIE) {
        let s = val.to_str().ok()?;
        let pair = s.split(';').next()?.trim();
        if pair.starts_with(&format!("{name}=")) {
            return Some(pair.to_string());
        }
    }
    None
}

fn extract_hidden_csrf(html: &str) -> String {
    let marker = "name=\"_csrf\" value=\"";
    let start = html.find(marker).expect("csrf input in html") + marker.len();
    let end = html[start..].find('"').expect("closing quote") + start;
    html[start..end].to_string()
}

struct Seeded {
    org: Org,
    other_org: Org,
    admin: User,
    staff: User,
    order: Order,
    foreign_order: Order,
    bearer_raw: String,
}

async fn seed(db: &mut toasty::Db) -> Seeded {
    let org = Org::create().name("Acme").exec(db).await.unwrap();
    let other_org = Org::create().name("Beta").exec(db).await.unwrap();

    let admin = User::create()
        .email("admin@acme.test")
        .name("Ada Admin")
        .password_hash(hash_secret("correct-horse"))
        .exec(db)
        .await
        .unwrap();
    let staff = User::create()
        .email("staff@acme.test")
        .name("Sam Staff")
        .password_hash(hash_secret("correct-horse"))
        .exec(db)
        .await
        .unwrap();

    Membership::create()
        .org_id(org.id)
        .user_id(admin.id)
        .role(Role::Admin)
        .exec(db)
        .await
        .unwrap();
    Membership::create()
        .org_id(org.id)
        .user_id(staff.id)
        .role(Role::Staff)
        .exec(db)
        .await
        .unwrap();

    let now = Timestamp::now();
    let order = Order::create()
        .org_id(org.id)
        .reference("INV-1001")
        .status(OrderStatus::Paid)
        .total_cents(1_000)
        .version(1)
        .created_at(now)
        .exec(db)
        .await
        .unwrap();
    let foreign_order = Order::create()
        .org_id(other_org.id)
        .reference("INV-9999")
        .status(OrderStatus::Paid)
        .total_cents(2_000)
        .version(1)
        .created_at(now)
        .exec(db)
        .await
        .unwrap();

    let bearer_raw = "br_live_secret_token_for_m0".to_string();
    BearerTokenRow::create()
        .token_hash(hash_secret(&bearer_raw))
        .user_id(admin.id)
        .can_refund(true)
        .exec(db)
        .await
        .unwrap();

    Seeded {
        org,
        other_org,
        admin,
        staff,
        order,
        foreign_order,
        bearer_raw,
    }
}

async fn login_cookie(router: &Router, email: &str, password: &str) -> String {
    let req = Request::builder()
        .method(Method::POST)
        .uri("https://backroom.test/login")
        .header(header::HOST, "backroom.test")
        .header(header::ORIGIN, "https://backroom.test")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!("email={email}&password={password}")))
        .unwrap();
    let res = router.handle(req).await;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    extract_cookie_pair(&res, SESSION_COOKIE).expect("session cookie")
}

#[tokio::test]
async fn refund_happy_path_redirects_and_enqueues_atomically() {
    let mut db = connect_memory().await.unwrap();
    let s = seed(&mut db).await;
    let router = build_router(db.clone());

    let cookie = login_cookie(&router, &s.admin.email, "correct-horse").await;

    // Show page renders refund form with session CSRF token.
    let show_req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "https://backroom.test/orgs/{}/orders/{}",
            s.org.id, s.order.id
        ))
        .header(header::HOST, "backroom.test")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let show_res = router.handle(show_req).await;
    assert_eq!(show_res.status(), StatusCode::OK);
    let html = body_string(show_res).await;
    assert!(html.contains("INV-1001"));
    let csrf = extract_hidden_csrf(&html);

    // Submit full refund via HTML form.
    let refund_req = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "https://backroom.test/orgs/{}/orders/{}/refund",
            s.org.id, s.order.id
        ))
        .header(header::HOST, "backroom.test")
        .header(header::ORIGIN, "https://backroom.test")
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!(
            "_csrf={csrf}&amount_cents=1000&reason=damaged+item"
        )))
        .unwrap();
    let refund_res = router.handle(refund_req).await;
    assert_eq!(refund_res.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        refund_res.headers()[header::LOCATION],
        format!("/orgs/{}/orders/{}", s.org.id, s.order.id)
    );

    // Verify order transitioned, refund persisted, and outbox job committed atomically.
    let updated = Order::filter(Order::fields().id().eq(s.order.id))
        .exec(&mut db)
        .await
        .unwrap();
    assert_eq!(updated[0].status, OrderStatus::Refunded);
    assert_eq!(updated[0].version, 2);

    let refunds = Refund::filter(Refund::fields().order_id().eq(s.order.id))
        .exec(&mut db)
        .await
        .unwrap();
    assert_eq!(refunds.len(), 1);
    assert_eq!(refunds[0].amount_cents, 1_000);

    let jobs = OutboxJob::filter(OutboxJob::fields().job_name().eq("backroom.notify_refund"))
        .exec(&mut db)
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
}

#[tokio::test]
async fn staff_gets_403_and_cross_tenant_gets_404() {
    let mut db = connect_memory().await.unwrap();
    let s = seed(&mut db).await;
    let router = build_router(db.clone());

    let staff_cookie = login_cookie(&router, &s.staff.email, "correct-horse").await;
    let admin_cookie = login_cookie(&router, &s.admin.email, "correct-horse").await;

    // Fetch staff's CSRF directly from DB to prove role denial (not CSRF denial).
    let staff_session = backroom_raw::models::SessionRow::filter(
        backroom_raw::models::SessionRow::fields()
            .user_id()
            .eq(s.staff.id),
    )
    .exec(&mut db)
    .await
    .unwrap()
    .into_iter()
    .next()
    .unwrap();

    let staff_refund = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "https://backroom.test/orgs/{}/orders/{}/refund",
            s.org.id, s.order.id
        ))
        .header(header::HOST, "backroom.test")
        .header(header::ORIGIN, "https://backroom.test")
        .header(header::COOKIE, &staff_cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!(
            "_csrf={}&amount_cents=100&reason=nope",
            staff_session.csrf_token
        )))
        .unwrap();
    assert_eq!(
        router.handle(staff_refund).await.status(),
        StatusCode::FORBIDDEN
    );

    // Cross-tenant order access is hidden as 404 (both foreign org and foreign order under own org).
    let cross_org_req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "https://backroom.test/orgs/{}/orders/{}",
            s.other_org.id, s.foreign_order.id
        ))
        .header(header::HOST, "backroom.test")
        .header(header::COOKIE, &admin_cookie)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.handle(cross_org_req).await.status(),
        StatusCode::NOT_FOUND
    );

    let swapped_order_req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "https://backroom.test/orgs/{}/orders/{}",
            s.org.id, s.foreign_order.id
        ))
        .header(header::HOST, "backroom.test")
        .header(header::COOKIE, &admin_cookie)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.handle(swapped_order_req).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn missing_csrf_gets_403_and_invalid_form_gets_422() {
    let mut db = connect_memory().await.unwrap();
    let s = seed(&mut db).await;
    let router = build_router(db.clone());

    let cookie = login_cookie(&router, &s.admin.email, "correct-horse").await;
    let show_req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "https://backroom.test/orgs/{}/orders/{}",
            s.org.id, s.order.id
        ))
        .header(header::HOST, "backroom.test")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let csrf = extract_hidden_csrf(&body_string(router.handle(show_req).await).await);

    // Missing CSRF -> 403
    let no_csrf = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "https://backroom.test/orgs/{}/orders/{}/refund",
            s.org.id, s.order.id
        ))
        .header(header::HOST, "backroom.test")
        .header(header::ORIGIN, "https://backroom.test")
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("amount_cents=100&reason=valid+reason"))
        .unwrap();
    assert_eq!(router.handle(no_csrf).await.status(), StatusCode::FORBIDDEN);

    // Valid CSRF, invalid garde input (reason < 3 chars) -> 422
    let bad_input = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "https://backroom.test/orgs/{}/orders/{}/refund",
            s.org.id, s.order.id
        ))
        .header(header::HOST, "backroom.test")
        .header(header::ORIGIN, "https://backroom.test")
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!(
            "_csrf={csrf}&amount_cents=100&reason=x"
        )))
        .unwrap();
    assert_eq!(
        router.handle(bad_input).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test]
async fn bearer_api_refund_works_and_session_cookie_is_not_bearer_fallback() {
    let mut db = connect_memory().await.unwrap();
    let s = seed(&mut db).await;
    let router = build_router(db.clone());

    // Session cookie sent to Bearer API -> 401 (no implicit transport fallback).
    let cookie = login_cookie(&router, &s.admin.email, "correct-horse").await;
    let cookie_to_api = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "https://backroom.test/api/v1/orgs/{}/orders/{}/refunds",
            s.org.id, s.order.id
        ))
        .header(header::HOST, "backroom.test")
        .header(header::ORIGIN, "https://backroom.test")
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"amount_cents":400,"reason":"partial"}"#))
        .unwrap();
    assert_eq!(
        router.handle(cookie_to_api).await.status(),
        StatusCode::UNAUTHORIZED
    );

    // Valid Bearer token -> 200 JSON + outbox job.
    let api_req = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "https://backroom.test/api/v1/orgs/{}/orders/{}/refunds",
            s.org.id, s.order.id
        ))
        .header(header::HOST, "backroom.test")
        .header(header::ORIGIN, "https://backroom.test")
        .header(header::AUTHORIZATION, format!("Bearer {}", s.bearer_raw))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"amount_cents":400,"reason":"partial"}"#))
        .unwrap();
    let res = router.handle(api_req).await;
    assert_eq!(res.status(), StatusCode::OK);
    let dto: RefundDto = serde_json::from_str(&body_string(res).await).unwrap();
    assert_eq!(dto.amount_cents, 400);
    assert_eq!(dto.status, OrderStatus::Paid);
}

#[tokio::test]
async fn over_refund_is_409_and_rolls_back_outbox_cleanly() {
    let mut db = connect_memory().await.unwrap();
    let s = seed(&mut db).await;
    let router = build_router(db.clone());

    let api_req = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "https://backroom.test/api/v1/orgs/{}/orders/{}/refunds",
            s.org.id, s.order.id
        ))
        .header(header::HOST, "backroom.test")
        .header(header::ORIGIN, "https://backroom.test")
        .header(header::AUTHORIZATION, format!("Bearer {}", s.bearer_raw))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"amount_cents":5000,"reason":"too much"}"#))
        .unwrap();
    assert_eq!(router.handle(api_req).await.status(), StatusCode::CONFLICT);

    assert!(
        Refund::filter(Refund::fields().order_id().eq(s.order.id))
            .exec(&mut db)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        OutboxJob::filter(OutboxJob::fields().job_name().eq("backroom.notify_refund"))
            .exec(&mut db)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn two_connection_sqlite_immediate_writer_exclusion() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("contention.db");
    let db = connect_file(&db_path).await.unwrap();

    let mut conn_a = db.connection().await.unwrap();
    let mut conn_b = db.connection().await.unwrap();
    toasty::sql::query("PRAGMA busy_timeout = 0")
        .exec(&mut conn_b)
        .await
        .unwrap();

    let held = conn_a
        .transaction_builder()
        .mode(TransactionMode::Immediate)
        .begin()
        .await
        .unwrap();

    let second = conn_b
        .transaction_builder()
        .mode(TransactionMode::Immediate)
        .begin()
        .await;
    assert!(
        second.is_err(),
        "second SQLite connection must not acquire IMMEDIATE write lock while first holds it"
    );
    drop(second);

    held.rollback().await.unwrap();

    let after_release = conn_b
        .transaction_builder()
        .mode(TransactionMode::Immediate)
        .begin()
        .await
        .unwrap();
    after_release.rollback().await.unwrap();
}

#[tokio::test]
async fn topcoat_layer_order_and_cookie_delta_on_error() {
    struct RecordLayer {
        name: &'static str,
        path: Option<&'static Path>,
        log: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Layer for RecordLayer {
        fn path(&self) -> Option<&Path> {
            self.path
        }

        fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
            let log = Arc::clone(&self.log);
            let name = self.name;
            Box::pin(async move {
                log.lock().unwrap().push(name);
                next.run(cx, body).await
            })
        }
    }

    let log = Arc::new(Mutex::new(Vec::new()));
    let router = Router::builder()
        .layer(RecordLayer {
            name: "root_inner",
            path: Some(Path::new("/")),
            log: Arc::clone(&log),
        })
        .layer(CookieLayer::new())
        .layer(RecordLayer {
            name: "pathless_inner",
            path: None,
            log: Arc::clone(&log),
        })
        .layer(RecordLayer {
            name: "pathless_outer",
            path: None,
            log: Arc::clone(&log),
        })
        .route(RouteFn::new(Method::GET, "/fail", |cx, _body| {
            Box::pin(async move {
                cookies(cx).add(Cookie::new("staged_before_err", "1"));
                Err(unauthorized().into())
            })
        }))
        .build();

    let res = router
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("https://backroom.test/fail")
                .header(header::HOST, "backroom.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;

    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        *log.lock().unwrap(),
        vec!["pathless_outer", "pathless_inner", "root_inner"]
    );
    assert!(
        extract_cookie_pair(&res, "staged_before_err").is_some(),
        "CookieLayer must preserve staged Set-Cookie deltas on early error responses"
    );
}
