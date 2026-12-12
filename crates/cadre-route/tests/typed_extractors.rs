use cadre_core::{Cons, DbKey, Nil, SvcKey};
use cadre_route::{CheckedRouter, FromCx, FromQuery, RouteTree, Scope, TypedRouteTree};
use http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use topcoat::{
    Error, Result,
    context::{Cx, try_context},
    router::{Body, Router, request::uri},
    view::{BoxView, ViewExt, view},
};

struct Name(&'static str);
struct Count(u32);
struct Filter(String);
type Names = Cons<SvcKey<Name>, Nil>;
type Provided = Cons<DbKey<Count>, Names>;

impl FromCx for Name {
    type Needs = Names;
    fn from_cx(cx: &Cx) -> Result<Self> {
        try_context::<&'static str>(cx)
            .copied()
            .map(Self)
            .ok_or_else(|| Error::msg("no name"))
    }
}

impl FromCx for Count {
    type Needs = Cons<DbKey<Count>, Nil>;
    fn from_cx(_: &Cx) -> Result<Self> {
        Ok(Self(42))
    }
}

impl FromQuery for Filter {
    fn from_query_cx(cx: &Cx) -> Result<Self> {
        Ok(Self(uri(cx).query().unwrap_or_default().into()))
    }
}

async fn request(router: &Router, method: Method, path: &str, body: &'static str) -> String {
    let response = router
        .handle(
            Request::builder()
                .method(method)
                .uri(path)
                .body(Body::from(body))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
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

async fn name(_: &Cx, name: Name) -> Result<&'static str> {
    Ok(name.0)
}

#[tokio::test]
async fn checked_routes_infer_dependencies_and_final_extractors() {
    async fn search(_: &Cx, (name, count): (Name, Count), filter: Filter) -> Result<String> {
        Ok(format!("{}:{}:{}", name.0, count.0, filter.0))
    }
    async fn submit(_: &Cx, count: Count, text: String) -> Result<String> {
        Ok(format!("{}:{text}", count.0))
    }
    async fn update(_: &Cx, id: u64, state: u32, (name,): (Name,), text: String) -> Result<String> {
        Ok(format!("{id}:{state}:{}:{text}", name.0))
    }
    async fn stateful(_: &Cx, state: u32, name: Name, filter: Filter) -> Result<String> {
        Ok(format!("{state}:{}:{}", name.0, filter.0))
    }
    async fn public(_: &Cx) -> Result<&'static str> {
        Ok("public")
    }

    let root = Scope::root();
    let mut checked = CheckedRouter::<Provided>::new(Router::builder());
    checked = checked.mount(root.get().route_deps(name).with("root"));
    checked = checked.mount(root.lit("find").get().route_deps(search).with("find"));
    checked = checked.mount(root.post().route_deps(submit));
    checked = checked.mount(
        root.param::<u64>("id")
            .post()
            .route_with_deps(9, update)
            .with("update"),
    );
    checked = checked.mount(
        root.lit("state")
            .get()
            .route_with_deps(7, stateful)
            .with("get"),
    );
    checked = checked.mount_public(root.lit("public").get().route(public));
    let router = checked.into_inner().build();
    root.assert_all_mounted(&router);
    assert_eq!(request(&router, Method::GET, "/", "").await, "root");
    assert_eq!(
        request(&router, Method::GET, "/find?q=x", "").await,
        "find:42:q=x"
    );
    assert_eq!(request(&router, Method::POST, "/", "data").await, "42:data");
    assert_eq!(
        request(&router, Method::POST, "/5", "text").await,
        "5:9:update:text"
    );
    assert_eq!(
        request(&router, Method::GET, "/state?q=y", "").await,
        "7:get:q=y"
    );
    assert_eq!(request(&router, Method::GET, "/public", "").await, "public");
}

#[tokio::test]
async fn pages_receive_dependencies_and_propagate_extraction_errors() {
    fn plain(cx: &Cx, name: Name) -> BoxView<'_> {
        view! { <p>(name.0)</p> }.boxed()
    }
    fn detail(
        cx: &Cx,
        id: u64,
        state: u32,
        (name, count): (Name, Count),
        filter: Filter,
    ) -> BoxView<'_> {
        view! { <p>(format!("{id}:{state}:{}:{}:{}", name.0, count.0, filter.0))</p> }.boxed()
    }
    let root = Scope::root();
    let router = CheckedRouter::<Provided>::new(Router::builder())
        .mount(root.get().page_deps(plain).with("home"))
        .mount(
            root.lit("item")
                .param::<u64>("id")
                .get()
                .page_with_deps(8, detail)
                .with("item"),
        )
        .mount(root.lit("missing").get().page_deps(plain))
        .mount(root.lit("error").post().route_deps(name))
        .into_inner()
        .build();
    assert!(
        request(&router, Method::GET, "/", "")
            .await
            .contains("<p>home</p>")
    );
    assert!(
        request(&router, Method::GET, "/item/4?page=2", "")
            .await
            .contains("4:8:item:42:page=2")
    );
    for (method, path) in [(Method::GET, "/missing"), (Method::POST, "/error")] {
        let response = router
            .handle(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
}

struct Sub(Scope);
impl TypedRouteTree for Sub {
    type Needs = Names;
    fn root_scope(&self) -> &Scope {
        &self.0
    }
    fn mount_typed(self, router: CheckedRouter<Names>) -> CheckedRouter<Names> {
        router.mount(self.0.lit("sub").get().route_deps(name).with("sub"))
    }
}

#[tokio::test]
async fn subtrees_are_checked_and_bridge_to_legacy_trees() {
    fn legacy(tree: impl RouteTree) -> Router {
        let root = tree.root_scope().clone();
        let router = tree.mount_into(Router::builder()).build();
        root.assert_all_mounted(&router);
        router
    }
    let checked = CheckedRouter::<Provided>::new(Router::builder());
    let checked: CheckedRouter<Provided> = checked.mount_sub(Sub(Scope::root()));
    for router in [checked.into_inner().build(), legacy(Sub(Scope::root()))] {
        assert_eq!(request(&router, Method::GET, "/sub", "").await, "sub");
    }
}

#[test]
fn tuple_requirements_preserve_order_and_repeated_keys() {
    fn needs<T: FromCx<Needs = Cons<SvcKey<Name>, Provided>>>() {}
    needs::<(Name, Count, Name)>();
    needs::<(Name, Count, Name, ())>();
    needs::<(Name, Count, Name, (), ())>();
    needs::<(Name, Count, Name, (), (), ())>();
}
