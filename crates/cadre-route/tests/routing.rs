use std::{fmt, str::FromStr};

use cadre_route::{Endpoint, Get, Post, Scope, UrlError};
use http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use topcoat::{
    Result,
    context::{Cx, try_context},
    router::{
        Body, Layer, LayerFuture, Layout, Next, Path, Router, RouterBuilder, TrailingSlash,
        response::Response,
    },
    view::{BoxView, Child, ViewExt, view},
};

fn text(body: impl Into<String>) -> Response {
    Response::new(Body::from(body.into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OrgId(u64);

impl fmt::Display for OrgId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for OrgId {
    type Err = &'static str;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let n: u64 = s.parse().map_err(|_| "not a u64")?;
        if n == 0 {
            return Err("org id must be non-zero");
        }
        Ok(Self(n))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OrderId(u64);

impl fmt::Display for OrderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for OrderId {
    type Err = &'static str;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let n: u64 = s.parse().map_err(|_| "not a u64")?;
        if n == 0 {
            return Err("order id must be non-zero");
        }
        Ok(Self(n))
    }
}

async fn body_string(res: Response) -> String {
    let bytes = res
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    String::from_utf8(bytes.to_vec()).expect("utf-8 body")
}

#[test]
fn root_url_static_is_slash_and_special_chars_encode_safely() {
    let root = Scope::root().get();
    assert_eq!(root.url_static().as_str(), "/");
    assert_eq!(root.url(()).unwrap().as_str(), "/");

    let item = Scope::root().lit("files").param::<String>("slug").get();
    let encoded = item.url("café/日本?a=1#frag%20 ".to_owned()).unwrap();
    assert_eq!(
        encoded.as_str(),
        "/files/caf%C3%A9%2F%E6%97%A5%E6%9C%AC%3Fa%3D1%23frag%2520%20"
    );

    // Forbidden segments rejected at URL build time.
    assert!(matches!(
        item.url(String::new()),
        Err(UrlError::ForbiddenSegment { name: "slug", .. })
    ));
    assert!(matches!(
        item.url(".".to_owned()),
        Err(UrlError::ForbiddenSegment { name: "slug", .. })
    ));
    assert!(matches!(
        item.url("..".to_owned()),
        Err(UrlError::ForbiddenSegment { name: "slug", .. })
    ));

    // Round-trip validation rejects domain-invalid IDs before minting a broken URL.
    let org = Scope::root().lit("orgs").param::<OrgId>("org_id").get();
    assert!(matches!(
        org.url(OrgId(0)),
        Err(UrlError::InvalidValue { name: "org_id", .. })
    ));
}

#[test]
#[should_panic(expected = "duplicate path parameter name `id`")]
fn duplicate_param_name_panics_early() {
    let _ = Scope::root()
        .lit("a")
        .param::<u64>("id")
        .lit("b")
        .param::<u64>("id");
}

#[test]
#[should_panic(expected = "Scope::lit requires ASCII RFC 3986 unreserved bytes")]
fn literal_segment_with_slash_panics_early() {
    let _ = Scope::root().lit("orgs/orders");
}

#[test]
#[should_panic(expected = "Scope::lit requires ASCII RFC 3986 unreserved bytes")]
fn literal_segment_with_topcoat_group_parens_panics_early() {
    let _ = Scope::root().lit("(v1)");
}

#[test]
#[should_panic(expected = "Scope::lit requires ASCII RFC 3986 unreserved bytes")]
fn literal_segment_with_non_ascii_panics_early() {
    let _ = Scope::root().lit("café");
}

#[tokio::test]
async fn arities_zero_through_six_and_special_chars_round_trip() {
    let ep0 = Scope::root().get();
    let ep1 = Scope::root().lit("s1").param::<String>("a").get();
    let ep2 = Scope::root()
        .lit("s2")
        .param::<OrgId>("org_id")
        .param::<OrderId>("order_id")
        .get();
    let ep3 = Scope::root()
        .lit("s3")
        .param::<u32>("a")
        .param::<u32>("b")
        .param::<u32>("c")
        .get();
    let ep4 = Scope::root()
        .lit("s4")
        .param::<u32>("a")
        .param::<u32>("b")
        .param::<u32>("c")
        .param::<u32>("d")
        .get();
    let ep5 = Scope::root()
        .lit("s5")
        .param::<u32>("a")
        .param::<u32>("b")
        .param::<u32>("c")
        .param::<u32>("d")
        .param::<u32>("e")
        .get();
    let ep6 = Scope::root()
        .lit("s6")
        .param::<u32>("a")
        .param::<u32>("b")
        .param::<u32>("c")
        .param::<u32>("d")
        .param::<u32>("e")
        .param::<u32>("f")
        .get();

    async fn h0(_cx: &Cx, _body: Body) -> Result<Response> {
        Ok(text("root"))
    }
    async fn h1(_cx: &Cx, slug: String, _body: Body) -> Result<Response> {
        Ok(text(slug))
    }
    async fn h2(_cx: &Cx, (org, order): (OrgId, OrderId), _body: Body) -> Result<Response> {
        Ok(text(format!("{org}:{order}")))
    }
    async fn h3(_cx: &Cx, (a, b, c): (u32, u32, u32), _body: Body) -> Result<Response> {
        Ok(text(format!("{a},{b},{c}")))
    }
    async fn h4(_cx: &Cx, (a, b, c, d): (u32, u32, u32, u32), _body: Body) -> Result<Response> {
        Ok(text(format!("{a},{b},{c},{d}")))
    }
    async fn h5(
        _cx: &Cx,
        (a, b, c, d, e): (u32, u32, u32, u32, u32),
        _body: Body,
    ) -> Result<Response> {
        Ok(text(format!("{a},{b},{c},{d},{e}")))
    }
    async fn h6(
        _cx: &Cx,
        (a, b, c, d, e, f): (u32, u32, u32, u32, u32, u32),
        _body: Body,
    ) -> Result<Response> {
        Ok(text(format!("{a},{b},{c},{d},{e},{f}")))
    }

    let mut b = Router::builder();
    b = ep0.register_route(b, h0);
    b = ep1.register_route(b, h1);
    b = ep2.register_route(b, h2);
    b = ep3.register_route(b, h3);
    b = ep4.register_route(b, h4);
    b = ep5.register_route(b, h5);
    b = ep6.register_route(b, h6);
    let router = b.build();

    let r0 = router
        .handle(
            ep0.url_static()
                .request("http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r0.status(), StatusCode::OK);
    assert_eq!(body_string(r0).await, "root");

    let weird = "café/日本?x=1#frag%20 ";
    let u1 = ep1.url(weird.to_owned()).unwrap();
    let r1 = router
        .handle(u1.request("http://localhost").body(Body::empty()).unwrap())
        .await;
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(body_string(r1).await, weird);

    let r2 = router
        .handle(
            ep2.url((OrgId(7), OrderId(99)))
                .unwrap()
                .request("http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(body_string(r2).await, "7:99");

    let r3 = router
        .handle(
            ep3.url((1, 2, 3))
                .unwrap()
                .request("http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(body_string(r3).await, "1,2,3");

    let r4 = router
        .handle(
            ep4.url((1, 2, 3, 4))
                .unwrap()
                .request("http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(body_string(r4).await, "1,2,3,4");

    let r5 = router
        .handle(
            ep5.url((1, 2, 3, 4, 5))
                .unwrap()
                .request("http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(body_string(r5).await, "1,2,3,4,5");

    let r6 = router
        .handle(
            ep6.url((1, 2, 3, 4, 5, 6))
                .unwrap()
                .request("http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(body_string(r6).await, "1,2,3,4,5,6");
}

#[tokio::test]
async fn strict_wire_decoding_rejects_malformed_percent_invalid_utf8_dot_and_overflow() {
    let ep_str = Scope::root().lit("s").param::<String>("slug").get();
    let ep_id = Scope::root().lit("o").param::<OrgId>("org_id").get();

    async fn echo_str(_cx: &Cx, slug: String, _body: Body) -> Result<Response> {
        Ok(text(slug))
    }
    async fn echo_id(_cx: &Cx, org_id: OrgId, _body: Body) -> Result<Response> {
        Ok(text(org_id.to_string()))
    }

    let mut b = Router::builder().trailing_slash(TrailingSlash::Serve);
    b = ep_str.register_route(b, echo_str);
    b = ep_id.register_route(b, echo_id);
    let router = b.build();

    // TrailingSlash::Serve still extracts cleanly.
    let ok_trailing = router
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("http://localhost/o/42/")
                .header(header::HOST, "localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(ok_trailing.status(), StatusCode::OK);
    assert_eq!(body_string(ok_trailing).await, "42");

    // All malformed / forbidden inputs must fail closed with 400 Bad Request.
    for bad_uri in [
        "http://localhost/s/%ZZ",
        "http://localhost/s/%2",
        "http://localhost/s/%FF",
        "http://localhost/s/%2e",
        "http://localhost/s/%2E%2E",
        "http://localhost/o/not-a-number",
        "http://localhost/o/0",
        "http://localhost/o/999999999999999999999999999999",
    ] {
        let res = router
            .handle(
                Request::builder()
                    .method(Method::GET)
                    .uri(bad_uri)
                    .header(header::HOST, "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(
            res.status(),
            StatusCode::BAD_REQUEST,
            "expected 400 for {bad_uri}"
        );
    }
}

#[derive(Clone)]
struct OrdersRoutes {
    index: Endpoint<Get, (OrgId,)>,
    show: Endpoint<Get, (OrgId, OrderId)>,
    refund: Endpoint<Post, (OrgId, OrderId)>,
}

impl OrdersRoutes {
    fn under(orgs: &Scope<(OrgId,)>) -> Self {
        let orders = orgs.lit("orders");
        let one = orders.param::<OrderId>("order_id");
        Self {
            index: orders.get(),
            show: one.get(),
            refund: one.lit("refund").post(),
        }
    }

    fn mount(&self, mut builder: RouterBuilder) -> RouterBuilder {
        builder = self
            .index
            .register_page_with(builder, self.clone(), orders_index_page);
        builder = self
            .show
            .register_page_with(builder, self.clone(), order_show_page);
        builder = self
            .refund
            .register_route_with(builder, self.clone(), order_refund_post);
        builder
    }
}

fn orders_index_page(cx: &Cx, org_id: OrgId, routes: OrdersRoutes, _body: Body) -> BoxView<'_> {
    let show_url = routes.show.url((org_id, OrderId(9))).unwrap();
    let current = routes.index.is_current(cx);
    view! {
        <main data-current=(current.to_string())>
            <a href=(show_url)>"Order 9"</a>
        </main>
    }
    .boxed()
}

fn order_show_page(
    cx: &Cx,
    (org_id, order_id): (OrgId, OrderId),
    routes: OrdersRoutes,
    _body: Body,
) -> BoxView<'_> {
    let refund_url = routes.refund.url((org_id, order_id)).unwrap();
    let current = routes.show.is_current(cx);
    view! {
        <form method="post" action=(refund_url) data-current=(current.to_string())>
            <button type="submit">"Refund"</button>
        </form>
    }
    .boxed()
}

async fn order_refund_post(
    cx: &Cx,
    (org_id, order_id): (OrgId, OrderId),
    routes: OrdersRoutes,
    _body: Body,
) -> Result<Response> {
    assert!(routes.refund.is_current(cx));
    assert!(!routes.show.is_current(cx));
    Err(routes
        .show
        .url((org_id, order_id))
        .unwrap()
        .see_other()
        .into())
}

struct CheckIsCurrentOnUnmatchedLayer {
    watched: Endpoint<Get, (OrgId,)>,
}

impl Layer for CheckIsCurrentOnUnmatchedLayer {
    fn path(&self) -> Option<&Path> {
        None
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        Box::pin(async move {
            // Must never panic on 404/405 dispatches.
            let is_cur = self.watched.is_current(cx);
            let mut res = next.run(cx, body).await?;
            res.headers_mut().insert(
                header::HeaderName::from_static("x-watched-current"),
                header::HeaderValue::from_static(if is_cur { "true" } else { "false" }),
            );
            Ok(res)
        })
    }
}

#[tokio::test]
async fn double_mounted_subrouter_isolates_route_ids_links_and_redirects() {
    let primary_scope = Scope::root().lit("orgs").param::<OrgId>("org_id");
    let legacy_scope = Scope::root()
        .lit("legacy")
        .lit("orgs")
        .param::<OrgId>("org_id");

    let primary = OrdersRoutes::under(&primary_scope);
    let legacy = OrdersRoutes::under(&legacy_scope);

    // Every mounted occurrence owns a distinct RouteId.
    assert_ne!(primary.index.id(), legacy.index.id());
    assert_ne!(primary.show.id(), legacy.show.id());
    assert_ne!(primary.refund.id(), legacy.refund.id());

    let mut b = Router::builder().layer(CheckIsCurrentOnUnmatchedLayer {
        watched: primary.index.clone(),
    });
    b = primary.mount(b);
    b = legacy.mount(b);
    let router = b.build();

    // Primary index renders primary show link and sets x-watched-current=true.
    let res = router
        .handle(
            primary
                .index
                .url(OrgId(7))
                .unwrap()
                .request("http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["x-watched-current"], "true");
    let html = body_string(res).await;
    assert!(html.contains("href=\"/orgs/7/orders/9\""), "got: {html}");
    assert!(html.contains("data-current=\"true\""), "got: {html}");

    // Legacy index renders legacy show link and sets x-watched-current=false.
    let res = router
        .handle(
            legacy
                .index
                .url(OrgId(7))
                .unwrap()
                .request("http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["x-watched-current"], "false");
    let html = body_string(res).await;
    assert!(
        html.contains("href=\"/legacy/orgs/7/orders/9\""),
        "got: {html}"
    );
    assert!(html.contains("data-current=\"true\""), "got: {html}");

    // Legacy refund redirects to legacy show (NOT primary show!).
    let res = router
        .handle(
            legacy
                .refund
                .url((OrgId(7), OrderId(9)))
                .unwrap()
                .request("http://localhost")
                .header(header::ORIGIN, "http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert_eq!(res.headers()[header::LOCATION], "/legacy/orgs/7/orders/9");

    // 404 and 405 dispatches do not panic in is_current(cx).
    let res_404 = router
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("http://localhost/does-not-exist")
                .header(header::HOST, "localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res_404.status(), StatusCode::NOT_FOUND);

    let res_405 = router
        .handle(
            Request::builder()
                .method(Method::DELETE)
                .uri("http://localhost/orgs/7/orders")
                .header(header::HOST, "localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res_405.status(), StatusCode::METHOD_NOT_ALLOWED);
}

struct SlotOmittingLayout;

impl Layout for SlotOmittingLayout {
    fn path(&self) -> &Path {
        Path::new("/orgs/{org_id}")
    }

    fn render<'a>(&'a self, cx: &'a Cx, _slot: Child<'a>) -> BoxView<'a> {
        // Deliberately omit `slot` to prove invalid page captures still fail 400 BEFORE layouts!
        view! { <div class="layout-only">"omitted slot"</div> }.boxed()
    }
}

#[tokio::test]
async fn invalid_page_capture_returns_400_before_slot_omitting_layout_and_does_not_affect_sibling_post()
 {
    let one = Scope::root()
        .lit("orgs")
        .param::<OrgId>("org_id")
        .lit("orders")
        .param::<OrderId>("order_id");
    let show = one.get();
    let update = one.post();

    fn show_page(cx: &Cx, (org, order): (OrgId, OrderId), _body: Body) -> BoxView<'_> {
        view! { <p>(format!("{org}:{order}"))</p> }.boxed()
    }
    async fn update_post(
        _cx: &Cx,
        (org, order): (OrgId, OrderId),
        _body: Body,
    ) -> Result<Response> {
        Ok(text(format!("updated {org}:{order}")))
    }

    let mut b = Router::builder().layout(SlotOmittingLayout);
    b = show.register_page(b, show_page);
    b = update.register_route(b, update_post);
    let router = b.build();

    // Valid GET renders the slot-omitting layout (200).
    let ok = router
        .handle(
            show.url((OrgId(1), OrderId(2)))
                .unwrap()
                .request("http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert!(body_string(ok).await.contains("omitted slot"));

    // Invalid GET capture MUST return 400 BEFORE SlotOmittingLayout runs!
    let bad = router
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("http://localhost/orgs/1/orders/not-a-number")
                .header(header::HOST, "localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // Sibling POST on the exact same path is unaffected by PageExtractLayer.
    let post_ok = router
        .handle(
            update
                .url((OrgId(1), OrderId(2)))
                .unwrap()
                .request("http://localhost")
                .header(header::ORIGIN, "http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(post_ok.status(), StatusCode::OK);
    assert_eq!(body_string(post_ok).await, "updated 1:2");
}

#[tokio::test]
async fn cross_route_extract_fails_closed_with_500() {
    let ep_a = Scope::root().lit("a").param::<u64>("id").get();
    let ep_b = Scope::root().lit("b").param::<u64>("id").get();

    async fn misusing_handler(
        cx: &Cx,
        _id: u64,
        other: Endpoint<Get, (u64,)>,
        _body: Body,
    ) -> Result<Response> {
        let err = other
            .extract(cx)
            .expect_err("extracting another endpoint must fail closed");
        let msg = err.to_string();
        assert!(msg.contains("/b/{id}"), "got: {msg}");
        assert!(msg.contains("/a/{id}"), "got: {msg}");
        Err(err)
    }

    async fn b_handler(_cx: &Cx, id: u64, _body: Body) -> Result<Response> {
        Ok(text(id.to_string()))
    }

    let mut b = Router::builder();
    b = ep_a.register_route_with(b, ep_b.clone(), misusing_handler);
    b = ep_b.register_route(b, b_handler);
    let router = b.build();

    let res = router
        .handle(
            ep_a.url(1)
                .unwrap()
                .request("http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PolicyMeta(&'static str);

struct ReadPolicyLayer;

impl Layer for ReadPolicyLayer {
    fn path(&self) -> Option<&Path> {
        None
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        Box::pin(async move {
            let tag = try_context::<PolicyMeta>(cx).map_or("none", |m| m.0);
            let mut res = next.run(cx, body).await?;
            res.headers_mut().insert(
                header::HeaderName::from_static("x-policy"),
                header::HeaderValue::from_static(tag),
            );
            Ok(res)
        })
    }
}

#[tokio::test]
async fn metadata_with_is_readable_in_layers_and_enumerable_without_dispatch() {
    let public_page = Scope::root().lit("public").get();
    let member_post = Scope::root().lit("member").post();

    fn pub_view(cx: &Cx, _body: Body) -> BoxView<'_> {
        view! { <p>"ok"</p> }.boxed()
    }
    async fn mem_post(_cx: &Cx, _body: Body) -> Result<Response> {
        Ok(text("ok"))
    }

    let mut b = Router::builder().layer(ReadPolicyLayer);
    b = public_page
        .page(pub_view)
        .with(PolicyMeta("public"))
        .register(b);
    b = member_post
        .route(mem_post)
        .with(PolicyMeta("member"))
        .register(b);
    let router = b.build();

    // Forward seam for Module #2: enumerate metadata without dispatching a request.
    let mut seen: Vec<(String, Option<PolicyMeta>)> = router
        .routes()
        .map(|r| {
            (
                r.path().as_str().to_owned(),
                r.context().get::<PolicyMeta>().cloned(),
            )
        })
        .collect();
    seen.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        seen,
        vec![
            ("/member".to_owned(), Some(PolicyMeta("member"))),
            ("/public".to_owned(), Some(PolicyMeta("public"))),
        ]
    );

    // And readable in a raw Topcoat Layer at request time.
    let res = router
        .handle(
            public_page
                .url_static()
                .request("http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["x-policy"], "public");

    let res = router
        .handle(
            member_post
                .url_static()
                .request("http://localhost")
                .header(header::ORIGIN, "http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["x-policy"], "member");
}

#[tokio::test]
async fn scope_extract_prefix_supports_tenancy_layers_and_fails_closed() {
    struct TenantLayer {
        scope: Scope<(OrgId,)>,
    }

    impl Layer for TenantLayer {
        fn path(&self) -> Option<&Path> {
            Some(self.scope.path())
        }

        fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
            Box::pin(async move {
                let org_id = self.scope.extract_prefix(cx)?;
                let mut res = next.run(cx, body).await?;
                res.headers_mut().insert(
                    header::HeaderName::from_static("x-tenant-org"),
                    header::HeaderValue::from_str(&org_id.to_string()).unwrap(),
                );
                Ok(res)
            })
        }
    }

    let orgs = Scope::root().lit("orgs").param::<OrgId>("org_id");
    let show = orgs.lit("orders").param::<OrderId>("order_id").get();
    let outside = Scope::root().lit("health").get();

    async fn show_handler(
        _cx: &Cx,
        (org, order): (OrgId, OrderId),
        _body: Body,
    ) -> Result<Response> {
        Ok(text(format!("{org}:{order}")))
    }

    async fn misuse_prefix_outside(
        cx: &Cx,
        orgs: Scope<(OrgId,)>,
        _body: Body,
    ) -> Result<Response> {
        let err = orgs
            .extract_prefix(cx)
            .expect_err("extract_prefix outside scope must fail closed");
        assert!(err.to_string().contains("scope prefix mismatch"));
        Err(err)
    }

    // Generic user helper bounded only on public `RouteHandler<P>` (no internal AsyncFn traits needed).
    fn register_generic<M, P, H>(
        builder: RouterBuilder,
        ep: &Endpoint<M, P>,
        handler: H,
    ) -> RouterBuilder
    where
        M: cadre_route::MethodMarker,
        P: cadre_route::Params,
        H: cadre_route::RouteHandler<P>,
    {
        ep.route(handler).register(builder)
    }

    let mut b = Router::builder().layer(TenantLayer {
        scope: orgs.clone(),
    });
    b = register_generic(b, &show, show_handler);
    b = outside.register_route_with(b, orgs.clone(), misuse_prefix_outside);
    let router = b.build();

    // Valid descendant route receives strictly extracted OrgId in prefix layer.
    let ok = router
        .handle(
            show.url((OrgId(42), OrderId(9)))
                .unwrap()
                .request("http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(ok.headers()["x-tenant-org"], "42");
    assert_eq!(body_string(ok).await, "42:9");

    // Malformed prefix capture fails closed with 400 in TenantLayer before handler runs.
    for bad in [
        "http://localhost/orgs/%FF/orders/9",
        "http://localhost/orgs/0/orders/9",
    ] {
        let res = router
            .handle(
                Request::builder()
                    .method(Method::GET)
                    .uri(bad)
                    .header(header::HOST, "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "bad={bad}");
    }

    // Calling extract_prefix on a route outside the scope fails closed with 500.
    let outside_res = router
        .handle(
            outside
                .url_static()
                .request("http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(outside_res.status(), StatusCode::INTERNAL_SERVER_ERROR);
}
