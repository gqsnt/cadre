use backroom::{
    build_app, connect_file, connect_memory,
    handlers::{RefundDto, SESSION_COOKIE, hash_secret},
    models::{BearerTokenRow, Membership, Order, OrderStatus, Org, OutboxJob, Refund, Role, User},
    routes::AppRoutes,
};
use http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::Timestamp;
use toasty_core::driver::operation::TransactionMode;
use topcoat::router::{Body, Router};

const ORIGIN: &str = "https://backroom.test";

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

    let bearer_raw = "br_live_secret_token_for_m1".to_string();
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

async fn login_cookie(router: &Router, routes: &AppRoutes, email: &str, password: &str) -> String {
    let req = routes
        .login
        .url_static()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!("email={email}&password={password}")))
        .unwrap();
    let res = router.handle(req).await;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert_eq!(res.headers()[header::LOCATION], "/");
    extract_cookie_pair(&res, SESSION_COOKIE).expect("session cookie")
}

#[tokio::test]
async fn refund_happy_path_redirects_and_enqueues_atomically() {
    let mut db = connect_memory().await.unwrap();
    let s = seed(&mut db).await;
    let (router, routes) = build_app(db.clone());

    let cookie = login_cookie(&router, &routes, &s.admin.email, "correct-horse").await;

    // Index page renders a typed link to the order show page under `/orgs/{org_id}`.
    let index_req = routes
        .orders
        .index
        .url(s.org.id)
        .unwrap()
        .request(ORIGIN)
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let index_res = router.handle(index_req).await;
    assert_eq!(index_res.status(), StatusCode::OK);
    let index_html = body_string(index_res).await;
    // Independent literal wire contract assertion (not derived from `routes`).
    let expected_show_path = format!("/orgs/{}/orders/{}", s.org.id, s.order.id);
    assert!(
        index_html.contains(&format!("href=\"{expected_show_path}\"")),
        "expected link to {expected_show_path}, got: {index_html}"
    );

    // Show page renders refund form with session CSRF token and exact wire action.
    let show_req = routes
        .orders
        .show
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let show_res = router.handle(show_req).await;
    assert_eq!(show_res.status(), StatusCode::OK);
    let html = body_string(show_res).await;
    assert!(html.contains("INV-1001"));
    assert!(html.contains(&format!("action=\"{expected_show_path}/refund\"")));
    let csrf = extract_hidden_csrf(&html);

    // Submit full refund via HTML form.
    let refund_req = routes
        .orders
        .refund_form
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!(
            "_csrf={csrf}&amount_cents=1000&reason=damaged+item"
        )))
        .unwrap();
    let refund_res = router.handle(refund_req).await;
    assert_eq!(refund_res.status(), StatusCode::SEE_OTHER);
    assert_eq!(refund_res.headers()[header::LOCATION], expected_show_path);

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
async fn legacy_mount_serves_renders_and_redirects_under_legacy_prefix() {
    let mut db = connect_memory().await.unwrap();
    let s = seed(&mut db).await;
    let (router, routes) = build_app(db.clone());

    assert_ne!(routes.orders.index.id(), routes.legacy_orders.index.id());
    assert_ne!(routes.orders.show.id(), routes.legacy_orders.show.id());
    assert_ne!(
        routes.orders.refund_form.id(),
        routes.legacy_orders.refund_form.id()
    );

    let cookie = login_cookie(&router, &routes, &s.admin.email, "correct-horse").await;
    let expected_legacy_show = format!("/legacy/orgs/{}/orders/{}", s.org.id, s.order.id);

    // Index under `/legacy/orgs/{org_id}/orders` links to `/legacy/...` (never leaks `/orgs/...`).
    let index_res = router
        .handle(
            routes
                .legacy_orders
                .index
                .url(s.org.id)
                .unwrap()
                .request(ORIGIN)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(index_res.status(), StatusCode::OK);
    let index_html = body_string(index_res).await;
    assert!(
        index_html.contains(&format!("href=\"{expected_legacy_show}\"")),
        "got: {index_html}"
    );

    // Show page under `/legacy/...` points its refund form action to `/legacy/.../refund`.
    let show_res = router
        .handle(
            routes
                .legacy_orders
                .show
                .url((s.org.id, s.order.id))
                .unwrap()
                .request(ORIGIN)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(show_res.status(), StatusCode::OK);
    let show_html = body_string(show_res).await;
    assert!(
        show_html.contains(&format!("action=\"{expected_legacy_show}/refund\"")),
        "got: {show_html}"
    );
    let csrf = extract_hidden_csrf(&show_html);

    // Posting to `/legacy/.../refund` commits and redirects 303 to `/legacy/...`!
    let refund_res = router
        .handle(
            routes
                .legacy_orders
                .refund_form
                .url((s.org.id, s.order.id))
                .unwrap()
                .request(ORIGIN)
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={csrf}&amount_cents=1000&reason=legacy+mount+refund"
                )))
                .unwrap(),
        )
        .await;
    assert_eq!(refund_res.status(), StatusCode::SEE_OTHER);
    assert_eq!(refund_res.headers()[header::LOCATION], expected_legacy_show);

    let updated = Order::filter(Order::fields().id().eq(s.order.id))
        .exec(&mut db)
        .await
        .unwrap();
    assert_eq!(updated[0].status, OrderStatus::Refunded);
}

#[tokio::test]
async fn staff_gets_403_and_cross_tenant_gets_404() {
    let mut db = connect_memory().await.unwrap();
    let s = seed(&mut db).await;
    let (router, routes) = build_app(db.clone());

    let staff_cookie = login_cookie(&router, &routes, &s.staff.email, "correct-horse").await;
    let admin_cookie = login_cookie(&router, &routes, &s.admin.email, "correct-horse").await;

    let staff_session = backroom::models::SessionRow::filter(
        backroom::models::SessionRow::fields()
            .user_id()
            .eq(s.staff.id),
    )
    .exec(&mut db)
    .await
    .unwrap()
    .into_iter()
    .next()
    .unwrap();

    let staff_refund = routes
        .orders
        .refund_form
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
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

    let cross_org_req = routes
        .orders
        .show
        .url((s.other_org.id, s.foreign_order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::COOKIE, &admin_cookie)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.handle(cross_org_req).await.status(),
        StatusCode::NOT_FOUND
    );

    let swapped_order_req = routes
        .orders
        .show
        .url((s.org.id, s.foreign_order.id))
        .unwrap()
        .request(ORIGIN)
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
    let (router, routes) = build_app(db.clone());

    let cookie = login_cookie(&router, &routes, &s.admin.email, "correct-horse").await;
    let show_req = routes
        .orders
        .show
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let csrf = extract_hidden_csrf(&body_string(router.handle(show_req).await).await);

    let no_csrf = routes
        .orders
        .refund_form
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("amount_cents=100&reason=valid+reason"))
        .unwrap();
    assert_eq!(router.handle(no_csrf).await.status(), StatusCode::FORBIDDEN);

    let bad_input = routes
        .orders
        .refund_form
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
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
    let (router, routes) = build_app(db.clone());

    let cookie = login_cookie(&router, &routes, &s.admin.email, "correct-horse").await;
    let cookie_to_api = routes
        .api_refund_json
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"amount_cents":400,"reason":"partial"}"#))
        .unwrap();
    assert_eq!(
        router.handle(cookie_to_api).await.status(),
        StatusCode::UNAUTHORIZED
    );

    let api_req = routes
        .api_refund_json
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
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
    let (router, routes) = build_app(db.clone());

    let api_req = routes
        .api_refund_json
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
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
async fn malformed_captures_return_400_on_pages_and_api() {
    let mut db = connect_memory().await.unwrap();
    let _s = seed(&mut db).await;
    let (router, _routes) = build_app(db);

    for (method, uri) in [
        (
            Method::GET,
            "https://backroom.test/orgs/not-a-number/orders",
        ),
        (Method::GET, "https://backroom.test/orgs/1/orders/0"),
        (Method::GET, "https://backroom.test/orgs/1/orders/%FF"),
        (
            Method::POST,
            "https://backroom.test/api/v1/orgs/1/orders/bad/refunds",
        ),
    ] {
        let mut req = Request::builder()
            .method(method.clone())
            .uri(uri)
            .header(header::HOST, "backroom.test");
        if method == Method::POST {
            req = req.header(header::ORIGIN, ORIGIN);
        }
        let res = router.handle(req.body(Body::empty()).unwrap()).await;
        assert_eq!(
            res.status(),
            StatusCode::BAD_REQUEST,
            "expected 400 for {method} {uri}"
        );
    }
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
    assert!(second.is_err());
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
