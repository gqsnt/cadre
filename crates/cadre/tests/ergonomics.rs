use std::fmt;

use cadre::{
    Access, CxUntypedExt, FlashPayload, Guard, Profile, PublicOrigin, Runtime, Secret, SignedHref,
    SignedUrlConfig,
    auth::SignedUrlKeyRing,
    data::TenantKey,
    jiff::SignedDuration,
    prelude::{
        BindingFormatExt, BindingPolicyExt, Cx, CxExt, Flash, FlashView, Format, Get,
        IdentityLoader, IntoProblem, PrimaryDb, Problem, Result, RouteUrl, Scope,
    },
    toasty::Db as RawDb,
    toasty::{self, Executor, Model},
    topcoat::router::{
        Body, Method, RouteFn, StatusCode,
        error::SeeOther,
        header,
        request::{Request, uri},
        response::Response,
    },
    with_framework_models,
};
use http_body_util::BodyExt;

cadre::id_types!(TestOrgId, TestOrderId);

#[derive(Clone, Model)]
struct Order {
    #[key]
    id: TestOrderId,
}

async fn database() -> RawDb {
    let db = RawDb::builder()
        .models(with_framework_models(toasty::models!(Order)).unwrap())
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db.push_schema().await.unwrap();
    db
}

async fn request(app: &Runtime, method: Method, path: &str, headers: &[(&str, &str)]) -> Response {
    let mut request = Request::builder().method(method).uri(path);
    for &(name, value) in headers {
        request = request.header(name, value);
    }
    app.router()
        .handle(request.body(Body::empty()).unwrap())
        .await
}

async fn body(response: Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[test]
fn id_types_are_route_segments_and_checked_sql_keys() {
    let id: TestOrgId = "42".parse().unwrap();
    let json = serde_json::to_string(&id).unwrap();
    assert_eq!(serde_json::from_str::<TestOrgId>(&json).unwrap(), id);
    assert_eq!(id.get(), 42);
    assert_eq!(TestOrgId::try_from(42), Ok(id));
    assert_eq!(i64::from(TestOrgId::new(i64::MAX).unwrap()), i64::MAX);
    for value in [i64::MIN, -1, 0] {
        assert_eq!(TestOrgId::new(value), Err(cadre::InvalidId));
    }
    assert_eq!(
        id.to_sql_value().unwrap(),
        cadre::toasty_core::stmt::Value::I64(42)
    );
    for invalid in ["0", "-1", "01", "+1", "9223372036854775808"] {
        assert!(invalid.parse::<TestOrderId>().is_err());
    }
    for invalid in ["0", "-1", "9223372036854775808"] {
        assert!(serde_json::from_str::<TestOrderId>(invalid).is_err());
    }
    assert!("-1".parse::<TestOrderId>().is_err());
    let route = Scope::root().lit("orgs").param::<TestOrgId>("id").get();
    assert_eq!(route.url(id).unwrap().as_str(), "/orgs/42");
}

#[derive(Debug)]
struct MyError;

impl fmt::Display for MyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Order already exists")
    }
}

impl std::error::Error for MyError {}

impl IntoProblem for MyError {
    fn into_problem(&self) -> Problem {
        Problem::conflict("order_exists", self.to_string())
    }
}

async fn show_form(cx: &Cx) -> Result<String> {
    if uri(cx).query() == Some("conflict") {
        return Err(MyError.into());
    }
    let flash: FlashView<'_> = cx.flash();
    assert!(cx.request_id().is_some());
    Ok(flash.message().unwrap_or(*cx.service::<&str>()?).to_owned())
}

async fn submit(cx: &Cx, target: RouteUrl<Get>) -> Result<SeeOther> {
    Flash::put_redirect(cx, target, FlashPayload::message("Saved")).await
}

#[tokio::test]
async fn app_maps_domain_errors_and_delivers_flash() {
    let form = Scope::root().lit("form");
    let app = Runtime::builder(database().await, Profile::Test)
        .error_type::<MyError>()
        .service("no flash")
        .mount(form.get().route(show_form).format(Format::Json))
        .mount(
            form.post()
                .route_with(form.get().url_static(), submit)
                .format(Format::Html),
        )
        .build_or_panic();

    let response = request(&app, Method::GET, "/form?conflict", &[]).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let problem: serde_json::Value = serde_json::from_str(&body(response).await).unwrap();
    assert_eq!(problem["code"], "order_exists");

    let response = request(&app, Method::POST, "/form", &[]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookies = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|cookie| cookie.to_str().unwrap().split(';').next().unwrap())
        .collect::<Vec<_>>()
        .join("; ");
    for expected in ["Saved", "no flash"] {
        let response = request(&app, Method::GET, "/form", &[("cookie", &cookies)]).await;
        assert_eq!(body(response).await, expected);
    }
}

impl cadre::AuthUser for Order {
    type Id = TestOrderId;
    fn id(&self) -> Self::Id {
        self.id
    }
}

#[derive(Default)]
struct Users;

impl IdentityLoader for Users {
    type User = Order;
    type TenantId = TestOrgId;
    type Membership = ();
    type BearerGrant = ();
    type SessionMeta = ();

    async fn load_user(&self, _: &mut dyn Executor, _: TestOrderId) -> Result<Option<Order>> {
        Ok(None)
    }

    async fn load_membership(
        &self,
        _: &mut dyn Executor,
        _: &TestOrgId,
        _: &Order,
    ) -> Result<Option<()>> {
        Ok(None)
    }
}

const TTL: SignedDuration = SignedDuration::from_secs(60);

async fn sign(cx: &Cx, url: RouteUrl<Get>) -> Result<String> {
    assert!(cx.try_identity::<Users>()?.is_none());
    assert!(cx.identity::<Users>().is_err());
    let signed: SignedHref = cx.sign_url(&url, TTL)?;
    Ok(signed.to_string())
}

#[tokio::test]
async fn cx_signs_for_the_target_leaf() {
    let keys = SignedUrlKeyRing::new("active", Secret::new([42; 32])).unwrap();
    let root = Scope::root();
    let target = root.lit("download").get();
    let link = root.lit("link").get().route_with(target.url_static(), sign);
    let download = target.route(async |_: &Cx| Ok("download"));
    let app = Runtime::builder(database().await, Profile::Test)
        .public_origin(PublicOrigin::parse("https://app.test").unwrap())
        .auth_managed::<Users>()
        .signed_urls(SignedUrlConfig::new("ergonomics", keys, TTL).unwrap())
        .mount(
            download
                .protected(Guard::None, Access::signed_url("get-report"))
                .format(Format::Html),
        )
        .mount(
            link.protected(Guard::None, Access::Public)
                .format(Format::Html),
        )
        .build_or_panic();
    let response = request(&app, Method::GET, "/link", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = request(&app, Method::GET, &body(response).await, &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, "download");
}

async fn paginate(cx: &Cx) -> Result<String> {
    let (scope, token) = uri(cx)
        .query()
        .and_then(|query| query.split_once('='))
        .unwrap_or(("all", ""));
    let mut query = Order::all()
        .order_by(Order::fields().id().asc())
        .paginate(1);
    if !token.is_empty() {
        query = query.after(cx.open_cursor(&scope, token)?);
    }
    let page = query.exec(&mut cx.db_for::<PrimaryDb>()?).await?;
    let next = cx.next_cursor(&page, &scope)?.unwrap_or_default();
    Ok(format!("{}:{next}", page.items[0].id))
}

#[tokio::test]
async fn cursors_follow_the_matched_method_and_pattern() {
    let mut db = database().await;
    for id in [1, 2] {
        Order::create()
            .id(TestOrderId::new(id).unwrap())
            .exec(&mut db)
            .await
            .unwrap();
    }
    let root = Scope::root();
    let orders = root.lit("orders").param::<TestOrderId>("id");
    let app = Runtime::builder(db, Profile::Test)
        .mount(
            orders
                .get()
                .route(async |cx: &Cx, _: TestOrderId| paginate(cx).await)
                .format(Format::Json),
        )
        .mount(root.lit("other").get().route(paginate).format(Format::Json))
        .build_or_panic();

    let response = request(&app, Method::GET, "/orders/1", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    for invalid in ["0", "-1", "01", "+1", "9223372036854775808"] {
        let response = request(&app, Method::GET, &format!("/orders/{invalid}"), &[]).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let first = body(response).await;
    let token = first.strip_prefix("1:").unwrap();
    for (method, path, scope, status) in [
        (Method::GET, "/orders/2", "all", StatusCode::OK),
        (Method::GET, "/orders/2", "other", StatusCode::BAD_REQUEST),
        (Method::GET, "/other", "all", StatusCode::BAD_REQUEST),
        (Method::HEAD, "/orders/2", "all", StatusCode::BAD_REQUEST),
    ] {
        let response = request(&app, method, &format!("{path}?{scope}={token}"), &[]).await;
        assert_eq!(response.status(), status);
        if status == StatusCode::OK {
            assert!(body(response).await.starts_with("2:"));
        }
    }
}

#[tokio::test]
async fn mount_raw_preserves_localized_asset_and_security_header() {
    const TEXT: &str = "Bienvenue à Paris\n";
    let asset = RouteFn::new(Method::GET, "/fr.txt", |_, _| {
        Box::pin(async {
            Ok(Response::builder()
                .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                .header(header::CONTENT_LANGUAGE, "fr")
                .body(Body::from(TEXT))?)
        })
    });
    let app = Runtime::builder(database().await, Profile::Test)
        .mount_raw(|router| router.route(asset.with(Format::Html)))
        .build_or_panic();
    let response = request(&app, Method::GET, "/fr.txt", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    assert_eq!(response.headers()[header::CONTENT_LANGUAGE], "fr");
    assert_eq!(body(response).await, TEXT);
}
