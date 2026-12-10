use std::{fmt, str::FromStr};

use cadre_route::{
    Delete, Endpoint, Get, Head, MethodMarker, Mountable, Options, Patch, Post, Put,
    RouterBuilderExt, Scope, UrlError,
};
use http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use topcoat::{
    Result,
    context::{Cx, try_context},
    router::{
        Body, Layer, LayerFuture, Layout, Next, Path, Router, RouterBuilder, TrailingSlash,
        error::SeeOther, response::Response,
    },
    view::{BoxView, Child, ViewExt, view},
};

#[test]
fn route_url_keeps_endpoint_id_and_path_equality() {
    let root = Scope::root();
    let index = root.get();
    assert_eq!(index.url(()).unwrap().route_id(), Some(index.id()));
    assert_eq!(index.url_static().route_id(), Some(index.id()));

    let item = root.lit("items").param::<u64>("id").get();
    let url = item.url(42).unwrap();
    let other = Scope::root().lit("items").lit("42").get().url_static();
    assert_ne!(url.route_id(), other.route_id());
    assert_eq!(url, other);
    assert_eq!(url.to_string(), "/items/42");
    assert_eq!(url.clone().route_id(), Some(item.id()));
    assert_eq!(
        url.with_query(&[("filter", "open")]).unwrap().route_id(),
        Some(item.id())
    );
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
fn method_safe_classification_matches_rfc_9110() {
    const {
        assert!(Get::IS_SAFE);
        assert!(Head::IS_SAFE);
        assert!(Options::IS_SAFE);
        assert!(!Post::IS_SAFE);
        assert!(!Put::IS_SAFE);
        assert!(!Patch::IS_SAFE);
        assert!(!Delete::IS_SAFE);
    }

    let root = Scope::root();
    assert!(root.get().is_safe());
    assert!(!root.post().is_safe());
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
    let root = Scope::root();
    let ep0 = root.get();
    let ep1 = root.lit("s1").param::<String>("a").get();
    let ep2 = root
        .lit("s2")
        .param::<OrgId>("org_id")
        .param::<OrderId>("order_id")
        .get();
    let ep3 = root
        .lit("s3")
        .param::<u32>("a")
        .param::<u32>("b")
        .param::<u32>("c")
        .get();
    let ep4 = root
        .lit("s4")
        .param::<u32>("a")
        .param::<u32>("b")
        .param::<u32>("c")
        .param::<u32>("d")
        .get();
    let ep5 = root
        .lit("s5")
        .param::<u32>("a")
        .param::<u32>("b")
        .param::<u32>("c")
        .param::<u32>("d")
        .param::<u32>("e")
        .get();
    let ep6 = root
        .lit("s6")
        .param::<u32>("a")
        .param::<u32>("b")
        .param::<u32>("c")
        .param::<u32>("d")
        .param::<u32>("e")
        .param::<u32>("f")
        .get();

    // Safe GET handlers omit `Body` and return `Result<impl AsyncIntoResponse>` directly!
    async fn h0(_cx: &Cx) -> Result<&'static str> {
        Ok("root")
    }
    async fn h1(_cx: &Cx, slug: String) -> Result<String> {
        Ok(slug)
    }
    async fn h2(_cx: &Cx, (org, order): (OrgId, OrderId)) -> Result<String> {
        Ok(format!("{org}:{order}"))
    }
    async fn h3(_cx: &Cx, (a, b, c): (u32, u32, u32)) -> Result<String> {
        Ok(format!("{a},{b},{c}"))
    }
    async fn h4(_cx: &Cx, (a, b, c, d): (u32, u32, u32, u32)) -> Result<String> {
        Ok(format!("{a},{b},{c},{d}"))
    }
    async fn h5(_cx: &Cx, (a, b, c, d, e): (u32, u32, u32, u32, u32)) -> Result<String> {
        Ok(format!("{a},{b},{c},{d},{e}"))
    }
    async fn h6(_cx: &Cx, (a, b, c, d, e, f): (u32, u32, u32, u32, u32, u32)) -> Result<String> {
        Ok(format!("{a},{b},{c},{d},{e},{f}"))
    }

    let router = Router::builder()
        .mount(ep0.route(h0))
        .mount(ep1.route(h1))
        .mount(ep2.route(h2))
        .mount(ep3.route(h3))
        .mount(ep4.route(h4))
        .mount(ep5.route(h5))
        .mount(ep6.route(h6))
        .build();
    root.assert_all_mounted(&router);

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
    let root = Scope::root();
    let ep_str = root.lit("s").param::<String>("slug").get();
    let ep_id = root.lit("o").param::<OrgId>("org_id").get();

    async fn echo_str(_cx: &Cx, slug: String) -> Result<String> {
        Ok(slug)
    }
    async fn echo_id(_cx: &Cx, org_id: OrgId) -> Result<String> {
        Ok(org_id.to_string())
    }

    let router = Router::builder()
        .trailing_slash(TrailingSlash::Serve)
        .mount(ep_str.route(echo_str))
        .mount(ep_id.route(echo_id))
        .build();
    root.assert_all_mounted(&router);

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
}

impl Mountable for &OrdersRoutes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder
            .mount(self.index.page_with(self.clone(), orders_index_page))
            .mount(self.show.page_with(self.clone(), order_show_page))
            .mount(self.refund.route_with(self.clone(), order_refund_post))
    }
}

fn orders_index_page(cx: &Cx, org_id: OrgId, routes: OrdersRoutes) -> BoxView<'_> {
    let show_url = routes.show.url((org_id, OrderId(9))).unwrap();
    let search_form = routes.index.url(org_id).unwrap().form_attrs();
    let current = routes.index.is_current(cx);
    view! {
        <main data-current=(current.to_string())>
            <a href=(show_url)>"Order 9"</a>
            <form (search_form)><button type="submit">"Filter"</button></form>
        </main>
    }
    .boxed()
}

fn order_show_page(
    cx: &Cx,
    (org_id, order_id): (OrgId, OrderId),
    routes: OrdersRoutes,
) -> BoxView<'_> {
    let refund_url = routes.refund.url((org_id, order_id)).unwrap();
    let refund_form = refund_url.form_attrs();
    let refund_action = refund_url.action();
    let current = routes.show.is_current(cx);
    view! {
        <section data-current=(current.to_string())>
            <form (refund_form)>
                <button type="submit">"Refund"</button>
            </form>
            <form method="post" action=(refund_action)>
                <button type="submit">"Refund Explicit"</button>
            </form>
        </section>
    }
    .boxed()
}

async fn order_refund_post(
    cx: &Cx,
    (org_id, order_id): (OrgId, OrderId),
    routes: OrdersRoutes,
    _body: Body,
) -> Result<SeeOther> {
    assert!(routes.refund.is_current(cx));
    assert!(!routes.show.is_current(cx));
    Ok(routes.show.url((org_id, order_id))?.see_other())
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
async fn double_mounted_subrouter_isolates_route_ids_links_forms_and_redirects() {
    let root = Scope::root();
    let primary_scope = root.lit("orgs").param::<OrgId>("org_id");
    let legacy_scope = root.lit("legacy").lit("orgs").param::<OrgId>("org_id");

    let primary = OrdersRoutes::under(&primary_scope);
    let legacy = OrdersRoutes::under(&legacy_scope);

    assert_ne!(primary.index.id(), legacy.index.id());
    assert_ne!(primary.show.id(), legacy.show.id());
    assert_ne!(primary.refund.id(), legacy.refund.id());

    let router = Router::builder()
        .layer(CheckIsCurrentOnUnmatchedLayer {
            watched: primary.index.clone(),
        })
        .mount(&primary)
        .mount(&legacy)
        .build();
    root.assert_all_mounted(&router);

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
    assert!(html.contains("method=\"get\""), "got: {html}");
    assert!(html.contains("action=\"/orgs/7/orders\""), "got: {html}");
    assert!(html.contains("data-current=\"true\""), "got: {html}");

    let show_res = router
        .handle(
            legacy
                .show
                .url((OrgId(7), OrderId(9)))
                .unwrap()
                .request("http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(show_res.status(), StatusCode::OK);
    let show_html = body_string(show_res).await;
    assert!(show_html.contains("method=\"post\""), "got: {show_html}");
    assert!(
        show_html.contains("action=\"/legacy/orgs/7/orders/9/refund\""),
        "got: {show_html}"
    );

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

#[test]
fn verify_mounted_reports_forgotten_endpoint_with_method_pattern_and_caller_location() {
    let root = Scope::root();
    let mounted = root.lit("mounted").get();
    let _forgotten = root.lit("forgotten").param::<OrgId>("org_id").post();

    async fn ok_handler(_cx: &Cx) -> Result<&'static str> {
        Ok("ok")
    }

    let router = Router::builder().mount(mounted.route(ok_handler)).build();
    let err = root
        .verify_mounted(&router)
        .expect_err("forgotten endpoint must be caught");
    assert_eq!(err.endpoints().len(), 1);
    let rendered = err.to_string();
    assert!(
        rendered.contains("POST /forgotten/{org_id}"),
        "got: {rendered}"
    );
    assert!(
        rendered.contains("routing.rs:"),
        "expected caller file:line in diagnostic, got: {rendered}"
    );
}

struct SlotOmittingLayout;

impl Layout for SlotOmittingLayout {
    fn path(&self) -> &Path {
        Path::new("/orgs/{org_id}")
    }

    fn render<'a>(&'a self, cx: &'a Cx, _slot: Child<'a>) -> BoxView<'a> {
        view! { <div class="layout-only">"omitted slot"</div> }.boxed()
    }
}

#[tokio::test]
async fn invalid_page_capture_returns_400_before_slot_omitting_layout_and_does_not_affect_sibling_post()
 {
    let root = Scope::root();
    let one = root
        .lit("orgs")
        .param::<OrgId>("org_id")
        .lit("orders")
        .param::<OrderId>("order_id");
    let show = one.get();
    let update = one.post();

    fn show_page(cx: &Cx, (org, order): (OrgId, OrderId)) -> BoxView<'_> {
        view! { <p>(format!("{org}:{order}"))</p> }.boxed()
    }
    async fn update_post(_cx: &Cx, (org, order): (OrgId, OrderId), _body: Body) -> Result<String> {
        Ok(format!("updated {org}:{order}"))
    }

    let router = Router::builder()
        .layout(SlotOmittingLayout)
        .mount(show.page(show_page))
        .mount(update.route(update_post))
        .build();
    root.assert_all_mounted(&router);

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
    let root = Scope::root();
    let ep_a = root.lit("a").param::<u64>("id").get();
    let ep_b = root.lit("b").param::<u64>("id").get();

    async fn misusing_handler(
        cx: &Cx,
        _id: u64,
        other: Endpoint<Get, (u64,)>,
    ) -> Result<&'static str> {
        let err = other
            .extract(cx)
            .expect_err("extracting another endpoint must fail closed");
        let msg = err.to_string();
        assert!(msg.contains("/b/{id}"), "got: {msg}");
        assert!(msg.contains("/a/{id}"), "got: {msg}");
        Err(err)
    }

    async fn b_handler(_cx: &Cx, id: u64) -> Result<String> {
        Ok(id.to_string())
    }

    let router = Router::builder()
        .mount(ep_a.route_with(ep_b.clone(), misusing_handler))
        .mount(ep_b.route(b_handler))
        .build();
    root.assert_all_mounted(&router);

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
    let root = Scope::root();
    let public_page = root.lit("public").get();
    let member_post = root.lit("member").post();

    fn pub_view(cx: &Cx) -> BoxView<'_> {
        view! { <p>"ok"</p> }.boxed()
    }
    async fn mem_post(_cx: &Cx, _body: Body) -> Result<&'static str> {
        Ok("ok")
    }

    let router = Router::builder()
        .layer(ReadPolicyLayer)
        .mount(public_page.page(pub_view).with(PolicyMeta("public")))
        .mount(member_post.route(mem_post).with(PolicyMeta("member")))
        .build();
    root.assert_all_mounted(&router);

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

    let root = Scope::root();
    let orgs = root.lit("orgs").param::<OrgId>("org_id");
    let show = orgs.lit("orders").param::<OrderId>("order_id").get();
    let outside = root.lit("health").get();

    async fn show_handler(_cx: &Cx, (org, order): (OrgId, OrderId)) -> Result<String> {
        Ok(format!("{org}:{order}"))
    }

    async fn misuse_prefix_outside(cx: &Cx, orgs: Scope<(OrgId,)>) -> Result<&'static str> {
        let err = orgs
            .extract_prefix(cx)
            .expect_err("extract_prefix outside scope must fail closed");
        assert!(err.to_string().contains("scope prefix mismatch"));
        Err(err)
    }

    fn mount_generic<M, P, H>(
        builder: RouterBuilder,
        ep: &Endpoint<M, P>,
        handler: H,
    ) -> RouterBuilder
    where
        M: MethodMarker,
        P: cadre_route::Params,
        H: cadre_route::RouteHandler<M::BodyMode, P>,
    {
        builder.mount(ep.route(handler))
    }

    let b = Router::builder()
        .layer(TenantLayer {
            scope: orgs.clone(),
        })
        .mount(outside.route_with(orgs.clone(), misuse_prefix_outside));
    let router = mount_generic(b, &show, show_handler).build();
    root.assert_all_mounted(&router);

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

#[test]
fn with_query_serializes_typed_query_and_canonical_round_trip_rejects_non_canonical_params() {
    #[derive(serde::Serialize)]
    struct ListQuery {
        per_page: u32,
        cursor: Option<String>,
    }

    let list = Scope::root()
        .lit("orgs")
        .param::<OrgId>("org_id")
        .lit("orders")
        .get();
    let base = list.url(OrgId(7)).unwrap();
    let with_q = base
        .with_query(&ListQuery {
            per_page: 25,
            cursor: Some("abc+1/2".to_owned()),
        })
        .unwrap();
    assert_eq!(
        with_q.as_str(),
        "/orgs/7/orders?per_page=25&cursor=abc%2B1%2F2"
    );

    // Empty optional query leaves URL unchanged.
    #[derive(serde::Serialize)]
    struct EmptyQ {
        cursor: Option<String>,
    }
    assert_eq!(
        base.with_query(&EmptyQ { cursor: None }).unwrap().as_str(),
        "/orgs/7/orders"
    );

    // Non-canonical ParamSegment (Display "01" -> FromStr -> Display "1") is rejected!
    #[derive(Clone)]
    struct LeadingZeroId(String);
    impl fmt::Display for LeadingZeroId {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }
    impl FromStr for LeadingZeroId {
        type Err = std::num::ParseIntError;
        fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
            let n: u64 = s.parse()?;
            Ok(Self(n.to_string()))
        }
    }
    let ep = Scope::root()
        .lit("items")
        .param::<LeadingZeroId>("id")
        .get();
    assert!(ep.url(LeadingZeroId("42".into())).is_ok());
    assert!(
        ep.url(LeadingZeroId("042".into())).is_err(),
        "non-canonical round-trip must be rejected"
    );
}

#[test]
fn verify_route_conflicts_detects_static_over_capture_cross_method_shadowing() {
    async fn ok_0(_cx: &Cx) -> Result<&'static str> {
        Ok("ok")
    }
    async fn ok_1(_cx: &Cx, _id: String) -> Result<&'static str> {
        Ok("ok")
    }

    let root = Scope::root();
    let static_get = root.lit("orders").lit("new").get();
    let capture_post = root.lit("orders").param::<String>("id").post();
    let bad_router = Router::builder()
        .mount(static_get.route(ok_0))
        .mount(capture_post.route(ok_1))
        .build();

    let err = cadre_route::verify_route_conflicts(&bad_router)
        .expect_err("GET /orders/new shadows POST /orders/{id}");
    assert_eq!(err.conflicts().len(), 1);
    assert!(err.to_string().contains("/orders/new"));
    assert!(err.to_string().contains("POST /orders/{id}"));

    // Same-method static + capture (GET /orders/new + GET /orders/{id}) is NOT a conflict!
    let root2 = Scope::root();
    let s_get = root2.lit("orders").lit("new").get();
    let c_get = root2.lit("orders").param::<String>("id").get();
    let ok_router = Router::builder()
        .mount(s_get.route(ok_0))
        .mount(c_get.route(ok_1))
        .build();
    cadre_route::verify_route_conflicts(&ok_router).expect("same-method static sibling is valid");
}
