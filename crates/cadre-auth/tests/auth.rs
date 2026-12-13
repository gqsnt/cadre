use std::{collections::HashMap, fmt, str::FromStr, sync::Arc};
use tokio::sync::Mutex;

use cadre_auth::{
    Access, Action, Auth, AuthBackend, AuthRecheck, AuthSessionTx, BearerHash, BearerRecord,
    BindingPolicyExt, CredentialGrant, Decision, Guard, LoginOptions, NewSession, PolicyError,
    PolicyGroup, Profile, Read, Resource, RotateOutcome, SessionRecord, TenantAction, TenantScope,
    TestClock, Write, token_hash_hex,
};
use cadre_route::{RouterBuilderExt, Scope};
use http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use topcoat::{
    Error, Result,
    context::Cx,
    router::{
        Body, BodyLimit, Router,
        content::{Form, Json},
        request::FromRequest,
        response::Response,
    },
    session::TokenHash,
    view::{BoxView, ViewExt, view},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct OrgId(u64);

impl fmt::Display for OrgId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for OrgId {
    type Err = &'static str;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let n: u64 = s.parse().map_err(|_| "not u64")?;
        if n == 0 {
            return Err("zero");
        }
        Ok(Self(n))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct OrderId(u64);

impl fmt::Display for OrderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for OrderId {
    type Err = &'static str;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let n: u64 = s.parse().map_err(|_| "not u64")?;
        if n == 0 {
            return Err("zero");
        }
        Ok(Self(n))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TestUser {
    id: u64,
    name: String,
    is_superadmin: bool,
}

impl TestUser {
    fn normal(id: u64, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            is_superadmin: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Admin,
    Staff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BearerScopes {
    can_refund: bool,
}

#[derive(Debug, Clone)]
struct Order {
    org_id: OrgId,
    paid: bool,
}

impl Resource for Order {
    type TenantId = OrgId;
    fn tenant_id(&self) -> Option<&OrgId> {
        Some(&self.org_id)
    }
}

#[derive(Default)]
struct StoreState {
    sessions: HashMap<String, SessionRecord<TestUser>>,
    bearers: HashMap<String, BearerRecord<TestUser, BearerScopes, OrgId>>,
    memberships: HashMap<(OrgId, u64), Role>,
    fail_next_create: bool,
}

#[derive(Clone, Default)]
struct MemBackend {
    state: Arc<Mutex<StoreState>>,
}

struct FakeTx<'t>(&'t mut StoreState);

impl AuthBackend for MemBackend {
    type User = TestUser;
    type TenantId = OrgId;
    type Membership = Role;
    type BearerGrant = BearerScopes;
    type SessionMeta = ();

    async fn load_session(
        &self,
        token_hash: &TokenHash,
    ) -> Result<Option<SessionRecord<TestUser>>> {
        let s = self.state.lock().await;
        Ok(s.sessions.get(&token_hash_hex(token_hash)).cloned())
    }

    async fn load_bearer(
        &self,
        token_hash: &BearerHash,
    ) -> Result<Option<BearerRecord<TestUser, BearerScopes, OrgId>>> {
        let s = self.state.lock().await;
        Ok(s.bearers.get(&token_hash.to_hex()).cloned())
    }

    async fn load_membership(&self, tenant_id: &OrgId, user: &TestUser) -> Result<Option<Role>> {
        let s = self.state.lock().await;
        Ok(s.memberships.get(&(*tenant_id, user.id)).copied())
    }

    async fn create_session(&self, new_session: NewSession<'_, TestUser>) -> Result<()> {
        let mut s = self.state.lock().await;
        if s.fail_next_create {
            s.fail_next_create = false;
            return Err(Error::msg("simulated db insert failure"));
        }
        s.sessions.insert(
            token_hash_hex(new_session.token_hash),
            SessionRecord {
                user: new_session.user.clone(),
                csrf_token: new_session.csrf_token.to_owned(),
                expires_at: new_session.expires_at,
                revoked_at: None,
            },
        );
        Ok(())
    }

    async fn rotate_session(
        &self,
        old_hash: &TokenHash,
        replacement: NewSession<'_, TestUser>,
        now: Timestamp,
    ) -> Result<RotateOutcome> {
        let mut s = self.state.lock().await;
        let old_key = token_hash_hex(old_hash);
        let Some(old) = s.sessions.get_mut(&old_key) else {
            return Ok(RotateOutcome::StaleOrRevoked);
        };
        if old.revoked_at.is_some() || now >= old.expires_at {
            return Ok(RotateOutcome::StaleOrRevoked);
        }
        old.revoked_at = Some(now);
        s.sessions.insert(
            token_hash_hex(replacement.token_hash),
            SessionRecord {
                user: replacement.user.clone(),
                csrf_token: replacement.csrf_token.to_owned(),
                expires_at: replacement.expires_at,
                revoked_at: None,
            },
        );
        Ok(RotateOutcome::Rotated)
    }

    async fn revoke_session(&self, token_hash: &TokenHash, now: Timestamp) -> Result<bool> {
        let mut s = self.state.lock().await;
        let Some(rec) = s.sessions.get_mut(&token_hash_hex(token_hash)) else {
            return Ok(false);
        };
        if rec.revoked_at.is_some() {
            return Ok(false);
        }
        rec.revoked_at = Some(now);
        Ok(true)
    }
}

impl AuthRecheck<FakeTx<'_>> for MemBackend {
    async fn recheck_session_in_tx(
        &self,
        tx: &mut FakeTx<'_>,
        token_hash: &TokenHash,
    ) -> Result<Option<SessionRecord<TestUser>>> {
        Ok(tx.0.sessions.get(&token_hash_hex(token_hash)).cloned())
    }

    async fn recheck_bearer_in_tx(
        &self,
        tx: &mut FakeTx<'_>,
        token_hash: &BearerHash,
    ) -> Result<Option<BearerRecord<TestUser, BearerScopes, OrgId>>> {
        Ok(tx.0.bearers.get(&token_hash.to_hex()).cloned())
    }

    async fn load_membership_in_tx(
        &self,
        tx: &mut FakeTx<'_>,
        tenant_id: &OrgId,
        user: &TestUser,
    ) -> Result<Option<Role>> {
        Ok(tx.0.memberships.get(&(*tenant_id, user.id)).copied())
    }
}

type TestAuth = Auth<MemBackend>;

#[derive(Clone, Copy)]
struct RefundOrder;

impl Action for RefundOrder {
    type Backend = MemBackend;
    type Resource = Order;
    type Kind = Write;

    fn decide(
        self,
        _user: &TestUser,
        membership: Option<&Role>,
        grant: CredentialGrant<'_, BearerScopes>,
        order: &Order,
    ) -> Decision {
        if !order.paid {
            return Decision::Deny;
        }
        if let CredentialGrant::Bearer(scopes) = grant
            && !scopes.can_refund
        {
            return Decision::Deny;
        }
        match membership {
            Some(Role::Admin) => Decision::Allow,
            Some(Role::Staff) => Decision::Deny,
            None => Decision::Hide,
        }
    }
}

#[derive(Clone, Copy)]
struct ViewOrder;

impl Action for ViewOrder {
    type Backend = MemBackend;
    type Resource = Order;
    type Kind = Read;

    fn decide(
        self,
        _user: &TestUser,
        membership: Option<&Role>,
        _grant: CredentialGrant<'_, BearerScopes>,
        _order: &Order,
    ) -> Decision {
        match membership {
            Some(_) => Decision::Allow,
            None => Decision::Hide,
        }
    }
}

#[derive(Clone, Copy)]
struct ListOrders;

impl TenantAction for ListOrders {
    type Backend = MemBackend;
    type Kind = Read;

    fn decide(
        self,
        _user: &TestUser,
        _membership: &Role,
        _grant: CredentialGrant<'_, BearerScopes>,
    ) -> Decision {
        Decision::Allow
    }
}

#[derive(Clone, Copy)]
struct CreateOrder;

impl TenantAction for CreateOrder {
    type Backend = MemBackend;
    type Kind = Write;

    fn decide(
        self,
        _user: &TestUser,
        membership: &Role,
        _grant: CredentialGrant<'_, BearerScopes>,
    ) -> Decision {
        match membership {
            Role::Admin => Decision::Allow,
            Role::Staff => Decision::Deny,
        }
    }
}

#[derive(Clone, Copy)]
struct SuperadminForceRefund;

impl Action for SuperadminForceRefund {
    type Backend = MemBackend;
    type Resource = Order;
    type Kind = Write;

    fn decide(
        self,
        user: &TestUser,
        membership: Option<&Role>,
        _grant: CredentialGrant<'_, BearerScopes>,
        order: &Order,
    ) -> Decision {
        if !order.paid {
            return Decision::Deny;
        }
        if user.is_superadmin && membership.is_none() {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

async fn body_string(res: Response) -> String {
    let bytes = res
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    String::from_utf8(bytes.to_vec()).expect("utf8")
}

fn set_cookie_headers(res: &Response) -> Vec<String> {
    res.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .collect()
}

fn extract_cookie_pair(res: &Response, name: &str) -> Option<String> {
    set_cookie_headers(res).into_iter().find_map(|s| {
        let pair = s.split(';').next()?.trim();
        pair.starts_with(&format!("{name}="))
            .then(|| pair.to_owned())
    })
}

fn extract_hidden_csrf(html: &str) -> String {
    let marker = "name=\"_csrf\" value=\"";
    let start = html.find(marker).expect("csrf field in html") + marker.len();
    let end = html[start..].find('"').expect("closing quote") + start;
    html[start..end].to_owned()
}

#[test]
fn pure_action_unit_test_needs_no_router_or_tokio() {
    let user = TestUser::normal(1, "Ada");
    let paid = Order {
        org_id: OrgId(1),
        paid: true,
    };
    let refunded = Order {
        org_id: OrgId(1),
        paid: false,
    };

    assert_eq!(
        RefundOrder.decide(&user, Some(&Role::Admin), CredentialGrant::Session, &paid),
        Decision::Allow
    );
    assert_eq!(
        RefundOrder.decide(&user, Some(&Role::Staff), CredentialGrant::Session, &paid),
        Decision::Deny
    );
    assert_eq!(
        RefundOrder.decide(
            &user,
            Some(&Role::Admin),
            CredentialGrant::Session,
            &refunded
        ),
        Decision::Deny
    );
    assert_eq!(
        RefundOrder.decide(
            &user,
            Some(&Role::Admin),
            CredentialGrant::Bearer(&BearerScopes { can_refund: false }),
            &paid,
        ),
        Decision::Deny
    );
    assert_eq!(
        RefundOrder.decide(&user, None, CredentialGrant::Session, &paid),
        Decision::Hide
    );
}

#[test]
#[should_panic(expected = "RoutePolicy already attached")]
fn double_protected_leaf_panics() {
    let root = Scope::root();
    let ep = root.lit("dup").get();
    async fn ok(_cx: &Cx) -> Result<&'static str> {
        Ok("ok")
    }
    let _ = ep
        .route(ok)
        .protected(Guard::None, Access::Public)
        .protected(Guard::Session, Access::Authenticated);
}

#[test]
#[should_panic(expected = "RoutePolicy already attached")]
fn policy_group_rejects_already_protected_binding() {
    let root = Scope::root();
    let ep = root.lit("dup-group").get();
    async fn ok(_cx: &Cx) -> Result<&'static str> {
        Ok("ok")
    }
    let _ = PolicyGroup::new(Guard::Session, Access::Authenticated)
        .mount(ep.route(ok).protected(Guard::None, Access::Public));
}

#[test]
#[should_panic(expected = "ASCII letters, digits, `_`, or `-`")]
fn cookie_name_rejects_spaces() {
    let _ = Profile::Production.cookie_name("backroom session");
}

#[test]
#[should_panic(expected = "ASCII letters, digits, `_`, or `-`")]
fn cookie_name_rejects_semicolons() {
    let _ = Profile::Test.cookie_name("bad;name");
}

#[tokio::test]
async fn deny_by_default_catches_missing_and_invalid_policies_at_startup_and_runtime() {
    let backend = MemBackend::default();
    let auth = TestAuth::new(backend, Profile::Test, "app");

    let root = Scope::root();
    let unprotected = root.lit("forgot").get();
    let bad_guard = root.lit("bad-guard").get();
    let unsafe_public_session = root.lit("signup").post();
    let wrong_tenant_scope = root.lit("str").param::<String>("slug");
    let wrong_tenant_ep = wrong_tenant_scope.lit("items").get();
    let wrong_tenant = TenantScope::new(&wrong_tenant_scope);
    let orgs = root.lit("orgs").param::<OrgId>("org_id");
    let org_tenant = TenantScope::new(&orgs);
    let misaligned_ep = root
        .lit("legacy")
        .lit("orgs")
        .param::<OrgId>("org_id")
        .lit("orders")
        .get();

    async fn ok_0(_cx: &Cx) -> Result<&'static str> {
        Ok("ok")
    }
    async fn ok_0_post(_cx: &Cx, _body: Body) -> Result<&'static str> {
        Ok("ok")
    }
    async fn ok_1(_cx: &Cx, _s: String) -> Result<&'static str> {
        Ok("ok")
    }
    async fn ok_org(_cx: &Cx, _o: OrgId) -> Result<&'static str> {
        Ok("ok")
    }

    let router = Router::builder()
        .mount(&auth)
        .mount(unprotected.route(ok_0))
        .mount(
            bad_guard
                .route(ok_0)
                .protected(Guard::None, Access::Authenticated),
        )
        .mount(
            unsafe_public_session
                .route(ok_0_post)
                .protected(Guard::Session, Access::Public),
        )
        .mount(
            wrong_tenant_ep
                .route(ok_1)
                .protected(Guard::Session, Access::tenant(&wrong_tenant)),
        )
        .mount(
            misaligned_ep
                .route(ok_org)
                .protected(Guard::Session, Access::tenant(&org_tenant)),
        )
        .build();

    let errs = auth
        .verify_policies(&router)
        .expect_err("all 5 policy violations must be reported");
    assert_eq!(errs.errors().len(), 5, "got: {errs}");
    assert!(
        errs.errors()
            .iter()
            .any(|e| matches!(e, PolicyError::MissingPolicy { path } if path == "/forgot"))
    );
    assert!(errs.errors().iter().any(
        |e| matches!(e, PolicyError::GuardNoneRequiresPublic { path } if path == "/bad-guard")
    ));
    assert!(
        errs.errors().iter().any(
            |e| matches!(e, PolicyError::UnsafePublicSessionRoute { path } if path == "/signup")
        )
    );
    assert!(errs.errors().iter().any(
        |e| matches!(e, PolicyError::TenantTypeMismatch { path, .. } if path == "/str/{slug}/items")
    ));
    assert!(errs.errors().iter().any(|e| matches!(
        e,
        PolicyError::TenantPrefixMismatch { path, scope_prefix }
            if path == "/legacy/orgs/{org_id}/orders" && scope_prefix == "/orgs/{org_id}"
    )));

    // Even if startup verification is skipped, AuthLayer fails closed with 500 at runtime!
    let res = router
        .handle(
            unprotected
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn cookies_csrf_strip_deny_unknown_fields_session_lifecycle_and_clock() {
    let backend = MemBackend::default();
    backend
        .state
        .lock()
        .await
        .memberships
        .insert((OrgId(1), 1), Role::Admin);
    backend
        .state
        .lock()
        .await
        .memberships
        .insert((OrgId(1), 2), Role::Staff);
    backend.state.lock().await.bearers.insert(
        BearerHash::from_raw("tok_live").to_hex(),
        BearerRecord {
            binding: Default::default(),
            user: TestUser::normal(1, "Ada"),
            grant: BearerScopes { can_refund: true },
            expires_at: None,
            revoked_at: None,
        },
    );

    let t0 = "2026-01-01T00:00:00Z".parse::<Timestamp>().unwrap();
    let clock = TestClock::new(t0);
    let auth = TestAuth::new(backend.clone(), Profile::Test, "app")
        .with_clock(clock.clone())
        .with_session_ttl(SignedDuration::from_hours(1));

    assert_eq!(auth.cookie_name(), "__Host-app");
    assert_eq!(Profile::Development.cookie_name("app"), "cadre_dev_app");

    let root = Scope::root();
    let orgs = root.lit("orgs").param::<OrgId>("org_id");
    let tenant = TenantScope::new(&orgs);

    let ep_home = root.get();
    let ep_login = root.lit("login").post();
    let ep_rotate = root.lit("rotate").post();
    let ep_logout = root.lit("logout").post();
    let ep_show = orgs.lit("orders").param::<OrderId>("order_id").get();
    let ep_refund = orgs
        .lit("orders")
        .param::<OrderId>("order_id")
        .lit("refund")
        .post();
    let ep_json_csrf = root.lit("json-action").post();
    let ep_bearer = orgs.lit("api").post();
    let ep_bad_get_write = orgs.lit("bad-write").get();
    let ep_bad_get_tenant_write = orgs.lit("bad-tenant-write").get();
    let ep_get_tenant_read = orgs.lit("list-orders").get();
    let ep_create_order = orgs.lit("orders").post();

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StrictRefundForm {
        amount: i64,
    }

    #[derive(Deserialize)]
    struct JsonPayload {
        note: String,
    }

    fn home_page(cx: &Cx) -> BoxView<'_> {
        let who = TestAuth::try_user(cx)
            .map(|u| u.name.clone())
            .unwrap_or_else(|| "Guest".into());
        view! { <p>(who)</p> }.boxed()
    }

    async fn login_post(cx: &Cx, body: Body) -> Result<&'static str> {
        let bytes = body.collect().await.unwrap().to_bytes();
        let id: u64 = String::from_utf8(bytes.to_vec()).unwrap().parse().unwrap();
        let user = TestUser::normal(id, format!("User{id}"));
        TestAuth::login(cx, &user).await?;
        Ok("logged-in")
    }

    async fn rotate_post(cx: &Cx, _body: Body) -> Result<&'static str> {
        TestAuth::rotate(cx).await?;
        Ok("rotated")
    }

    async fn logout_post(cx: &Cx, _body: Body) -> Result<&'static str> {
        TestAuth::logout(cx).await?;
        Ok("logged-out")
    }

    fn show_page(cx: &Cx, (org_id, _order_id): (OrgId, OrderId)) -> BoxView<'_> {
        let order = Order { org_id, paid: true };
        let proof: cadre_auth::Proof<'_, ViewOrder> =
            TestAuth::authorize_read(cx, ViewOrder, &order).unwrap();
        assert!(std::ptr::eq(proof.resource(), &order));
        assert_eq!(proof.tenant_id(), Some(&org_id));
        let can_refund = TestAuth::can(cx, RefundOrder, &order).unwrap();
        let can_create = TestAuth::can_tenant(cx, CreateOrder).unwrap();
        let csrf = TestAuth::csrf_field(cx).unwrap();
        view! {
            <form data-can=(can_refund.to_string()) data-create=(can_create.to_string())>
                (csrf)
            </form>
        }
        .boxed()
    }

    async fn refund_post(
        cx: &Cx,
        (org_id, _order_id): (OrgId, OrderId),
        backend: MemBackend,
        body: Body,
    ) -> Result<String> {
        // `_csrf` was already verified and stripped so `deny_unknown_fields` succeeds!
        let Form(input) = Form::<StrictRefundForm>::from_request(cx, body).await?;
        let order = Order { org_id, paid: true };
        let mut guard = backend.state.lock().await;
        let mut tx = FakeTx(&mut guard);
        let proof = TestAuth::authorize_in_tx(cx, &mut tx, RefundOrder, &order).await?;
        Ok(format!(
            "refunded {} by {}",
            input.amount,
            proof.user().name
        ))
    }

    async fn json_csrf_post(cx: &Cx, body: Body) -> Result<String> {
        let Json(p) = Json::<JsonPayload>::from_request(cx, body).await?;
        Ok(p.note)
    }

    async fn bearer_post(
        cx: &Cx,
        _org_id: OrgId,
        backend: MemBackend,
        _body: Body,
    ) -> Result<String> {
        let mut guard = backend.state.lock().await;
        let mut tx = FakeTx(&mut guard);
        let proof = TestAuth::authorize_tenant_in_tx(cx, &mut tx, CreateOrder).await?;
        Ok(format!(
            "bearer:{}:{:?}",
            proof.user().name,
            proof.membership()
        ))
    }

    async fn bad_get_write(cx: &Cx, org_id: OrgId, backend: MemBackend) -> Result<&'static str> {
        let order = Order { org_id, paid: true };
        let mut guard = backend.state.lock().await;
        let mut tx = FakeTx(&mut guard);
        // A GET cannot authorize a record write.
        let _proof = TestAuth::authorize_in_tx(cx, &mut tx, RefundOrder, &order).await?;
        Ok("never")
    }

    async fn bad_get_tenant_write(
        cx: &Cx,
        _org_id: OrgId,
        backend: MemBackend,
    ) -> Result<&'static str> {
        let mut guard = backend.state.lock().await;
        let mut tx = FakeTx(&mut guard);
        // CreateOrder requires a write transaction on an unsafe HTTP method.
        let _proof = TestAuth::authorize_tenant_in_tx(cx, &mut tx, CreateOrder).await?;
        Ok("never")
    }

    async fn get_tenant_read(cx: &Cx, _org_id: OrgId) -> Result<String> {
        // ListOrders authorizes a read of the collection.
        let proof = TestAuth::authorize_tenant_read(cx, ListOrders)?;
        Ok(format!("list:{}", proof.tenant_id()))
    }

    async fn create_order_post(
        cx: &Cx,
        _org_id: OrgId,
        backend: MemBackend,
        _body: Body,
    ) -> Result<String> {
        let mut guard = backend.state.lock().await;
        let mut tx = FakeTx(&mut guard);
        let proof = TestAuth::authorize_tenant_in_tx(cx, &mut tx, CreateOrder).await?;
        Ok(format!(
            "created:{}:{:?}",
            proof.tenant_id(),
            proof.membership()
        ))
    }

    let router = Router::builder()
        .with(BodyLimit::max(512))
        .mount(&auth)
        .mount(
            ep_home
                .page(home_page)
                .protected(Guard::Session, Access::Public),
        )
        .mount(
            ep_login
                .route(login_post)
                .protected(Guard::None, Access::Public),
        )
        .mount(
            PolicyGroup::new(Guard::Session, Access::Authenticated)
                .mount(ep_rotate.route(rotate_post))
                .mount(ep_logout.route(logout_post))
                .mount(ep_json_csrf.route(json_csrf_post)),
        )
        .mount(
            PolicyGroup::new(Guard::Session, Access::tenant(&tenant))
                .mount(ep_show.page(show_page))
                .mount(ep_refund.route_with(backend.clone(), refund_post))
                .mount(ep_bad_get_write.route_with(backend.clone(), bad_get_write))
                .mount(ep_bad_get_tenant_write.route_with(backend.clone(), bad_get_tenant_write))
                .mount(ep_get_tenant_read.route(get_tenant_read))
                .mount(ep_create_order.route_with(backend.clone(), create_order_post)),
        )
        .mount(
            ep_bearer
                .route_with(backend.clone(), bearer_post)
                .protected(Guard::Bearer, Access::tenant(&tenant)),
        )
        .build();

    root.assert_all_mounted(&router);
    auth.assert_policies_valid(&router);

    // 1. Anonymous malformed captures return 400 (NOT 401!).
    for bad_uri in [
        "https://app.test/orgs/bad/orders/1",
        "https://app.test/orgs/1/orders/not-a-num",
    ] {
        let res = router
            .handle(
                Request::builder()
                    .method(Method::GET)
                    .uri(bad_uri)
                    .header(header::HOST, "app.test")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "uri={bad_uri}");
    }

    // 2. Failed backend session insert emits NO Set-Cookie (commit-first-then-stage).
    backend.state.lock().await.fail_next_create = true;
    let fail_login = router
        .handle(
            ep_login
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::from("1"))
                .unwrap(),
        )
        .await;
    assert_eq!(fail_login.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(set_cookie_headers(&fail_login).is_empty());

    // 3. Successful login emits __Host-app with Secure + HttpOnly + SameSite=Lax.
    let ok_login = router
        .handle(
            ep_login
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::from("1"))
                .unwrap(),
        )
        .await;
    assert_eq!(ok_login.status(), StatusCode::OK);
    let raw_set_cookie = set_cookie_headers(&ok_login);
    assert_eq!(raw_set_cookie.len(), 1);
    assert!(raw_set_cookie[0].contains("__Host-app="));
    assert!(raw_set_cookie[0].contains("HttpOnly"));
    assert!(raw_set_cookie[0].contains("Secure"));
    let cookie = extract_cookie_pair(&ok_login, "__Host-app").unwrap();

    // 4. Malformed / duplicate / unknown cookies fail 401 with NO Set-Cookie removal.
    for bad_cookie in [
        "__Host-app=not-valid-base64",
        "__Host-app",
        &format!("{cookie}; {cookie}"),
    ] {
        let res = router
            .handle(
                ep_home
                    .url_static()
                    .request("https://app.test")
                    .header(header::COOKIE, bad_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(
            res.status(),
            StatusCode::UNAUTHORIZED,
            "cookie={bad_cookie}"
        );
        assert!(
            set_cookie_headers(&res).is_empty(),
            "401 must never emit Set-Cookie removal"
        );
    }

    // 5. Show page renders can_refund=true and csrf_field!
    let show_res = router
        .handle(
            ep_show
                .url((OrgId(1), OrderId(5)))
                .unwrap()
                .request("https://app.test")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(show_res.status(), StatusCode::OK);
    let html = body_string(show_res).await;
    assert!(html.contains("data-can=\"true\""), "got: {html}");
    assert!(html.contains("data-create=\"true\""), "got: {html}");
    let csrf = extract_hidden_csrf(&html);

    // 6. Both kinds of write proof fail closed on GET.
    let bad_write = router
        .handle(
            ep_bad_get_write
                .url(OrgId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(bad_write.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let bad_tenant_write = router
        .handle(
            ep_bad_get_tenant_write
                .url(OrgId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(bad_tenant_write.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let ok_tenant_read = router
        .handle(
            ep_get_tenant_read
                .url(OrgId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(ok_tenant_read.status(), StatusCode::OK);
    assert_eq!(body_string(ok_tenant_read).await, "list:1");

    // authorize_tenant_in_tx succeeds on POST and returns live membership!
    let ok_create = router
        .handle(
            ep_create_order
                .url(OrgId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(ok_create.status(), StatusCode::OK);
    assert_eq!(body_string(ok_create).await, "created:1:Admin");

    // 7. CSRF checks: missing / wrong / duplicate -> 403; valid form strips `_csrf` for deny_unknown_fields!
    for bad_form in [
        "amount=10",
        "_csrf=wrong&amount=10",
        &format!("_csrf={csrf}&_csrf={csrf}&amount=10"),
    ] {
        let res = router
            .handle(
                ep_refund
                    .url((OrgId(1), OrderId(5)))
                    .unwrap()
                    .request("https://app.test")
                    .header(header::ORIGIN, "https://app.test")
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(bad_form.to_owned()))
                    .unwrap(),
            )
            .await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "body={bad_form}");
    }

    let ok_refund = router
        .handle(
            ep_refund
                .url((OrgId(1), OrderId(5)))
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={csrf}&amount=500")))
                .unwrap(),
        )
        .await;
    assert_eq!(ok_refund.status(), StatusCode::OK);
    assert_eq!(body_string(ok_refund).await, "refunded 500 by User1");

    // htmx/fetch client sending BOTH X-CSRF-Token header AND hidden _csrf form field
    // still gets `_csrf` stripped so `#[serde(deny_unknown_fields)]` succeeds!
    let htmx_both_refund = router
        .handle(
            ep_refund
                .url((OrgId(1), OrderId(5)))
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={csrf}&amount=750")))
                .unwrap(),
        )
        .await;
    assert_eq!(htmx_both_refund.status(), StatusCode::OK);
    assert_eq!(body_string(htmx_both_refund).await, "refunded 750 by User1");

    // Oversized urlencoded body triggers 413 Payload Too Large!
    let huge = format!("_csrf={csrf}&amount={}", "9".repeat(1024));
    let too_big = router
        .handle(
            ep_refund
                .url((OrgId(1), OrderId(5)))
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(huge))
                .unwrap(),
        )
        .await;
    assert_eq!(too_big.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // X-CSRF-Token header allows JSON body without form buffering!
    let json_ok = router
        .handle(
            ep_json_csrf
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"note":"via-header"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(json_ok.status(), StatusCode::OK);
    assert_eq!(body_string(json_ok).await, "via-header");

    // 8. Session cookie does NOT satisfy Guard::Bearer; Bearer token works!
    let cookie_on_bearer = router
        .handle(
            ep_bearer
                .url(OrgId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(cookie_on_bearer.status(), StatusCode::UNAUTHORIZED);

    // RFC 9110 case-insensitive Bearer scheme + flexible spaces work; extra trailing tokens fail 401!
    for valid_auth in [
        "Bearer tok_live",
        "bearer tok_live",
        "BEARER   tok_live",
        "Bearer\ttok_live",
    ] {
        let bearer_ok = router
            .handle(
                ep_bearer
                    .url(OrgId(1))
                    .unwrap()
                    .request("https://app.test")
                    .header(header::ORIGIN, "https://app.test")
                    .header(header::AUTHORIZATION, valid_auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(bearer_ok.status(), StatusCode::OK, "auth={valid_auth}");
        assert_eq!(body_string(bearer_ok).await, "bearer:Ada:Admin");
    }

    for invalid_auth in [
        "Bearer ",
        "Bearer tok_live extra",
        "Basic tok_live",
        "Bearer",
    ] {
        let bearer_bad = router
            .handle(
                ep_bearer
                    .url(OrgId(1))
                    .unwrap()
                    .request("https://app.test")
                    .header(header::ORIGIN, "https://app.test")
                    .header(header::AUTHORIZATION, invalid_auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(
            bearer_bad.status(),
            StatusCode::UNAUTHORIZED,
            "auth={invalid_auth}"
        );
    }

    // 9. Rotation revokes old cookie and issues a fresh one:
    //    - On a protected route, reusing old cookie gets 401 with NO Set-Cookie.
    //    - On a safe Access::Public route (`GET /`), old cookie degrades to Guest with NO Set-Cookie.
    let rot_res = router
        .handle(
            ep_rotate
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(rot_res.status(), StatusCode::OK);
    let new_cookie = extract_cookie_pair(&rot_res, "__Host-app").unwrap();
    assert_ne!(new_cookie, cookie);

    let old_on_protected = router
        .handle(
            ep_show
                .url((OrgId(1), OrderId(5)))
                .unwrap()
                .request("https://app.test")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(old_on_protected.status(), StatusCode::UNAUTHORIZED);
    assert!(set_cookie_headers(&old_on_protected).is_empty());

    let old_on_public = router
        .handle(
            ep_home
                .url_static()
                .request("https://app.test")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(old_on_public.status(), StatusCode::OK);
    assert!(set_cookie_headers(&old_on_public).is_empty());
    assert!(body_string(old_on_public).await.contains("Guest"));

    // 10. TestClock expiry boundary: `now == expires_at` expires session!
    //     Protected route -> 401 (no Set-Cookie); safe public route -> Guest (no Set-Cookie).
    clock.advance(SignedDuration::from_hours(1));
    let expired_protected = router
        .handle(
            ep_show
                .url((OrgId(1), OrderId(5)))
                .unwrap()
                .request("https://app.test")
                .header(header::COOKIE, &new_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(expired_protected.status(), StatusCode::UNAUTHORIZED);
    assert!(set_cookie_headers(&expired_protected).is_empty());

    let expired_public = router
        .handle(
            ep_home
                .url_static()
                .request("https://app.test")
                .header(header::COOKIE, &new_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(expired_public.status(), StatusCode::OK);
    assert!(set_cookie_headers(&expired_public).is_empty());
    assert!(body_string(expired_public).await.contains("Guest"));

    // Rewind clock slightly so new_cookie is live again, then test logout revokes & expires cookie!
    clock.advance(SignedDuration::from_mins(-5));
    let new_show = router
        .handle(
            ep_show
                .url((OrgId(1), OrderId(5)))
                .unwrap()
                .request("https://app.test")
                .header(header::COOKIE, &new_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let new_csrf = extract_hidden_csrf(&body_string(new_show).await);

    let out_res = router
        .handle(
            ep_logout
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &new_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={new_csrf}")))
                .unwrap(),
        )
        .await;
    assert_eq!(out_res.status(), StatusCode::OK);
    let out_cookies = set_cookie_headers(&out_res);
    assert_eq!(out_cookies.len(), 1);
    assert!(out_cookies[0].contains("Max-Age=0"), "got: {out_cookies:?}");
}

#[tokio::test]
async fn one_target_cross_tenant_and_recheck_catch_revocation_demotion_and_scope_narrowing() {
    let backend = MemBackend::default();
    backend
        .state
        .lock()
        .await
        .memberships
        .insert((OrgId(1), 1), Role::Admin);
    backend.state.lock().await.bearers.insert(
        BearerHash::from_raw("tok_race").to_hex(),
        BearerRecord {
            binding: Default::default(),
            user: TestUser::normal(1, "Ada"),
            grant: BearerScopes { can_refund: true },
            expires_at: None,
            revoked_at: None,
        },
    );

    let t0 = "2026-01-01T00:00:00Z".parse::<Timestamp>().unwrap();
    let auth = TestAuth::new(backend.clone(), Profile::Test, "app").with_clock(TestClock::new(t0));

    let root = Scope::root();
    let orgs = root.lit("orgs").param::<OrgId>("org_id");
    let tenant = TenantScope::new(&orgs);
    let ep_cross = orgs.lit("cross").post();
    let ep_recheck = orgs.lit("recheck").param::<String>("mode").post();

    async fn cross_handler(
        cx: &Cx,
        _org_id: OrgId,
        backend: MemBackend,
        _body: Body,
    ) -> Result<&'static str> {
        // Handler tries to authorize an order belonging to OrgId(99) under /orgs/1 -> must fail 404!
        let foreign = Order {
            org_id: OrgId(99),
            paid: true,
        };
        let mut guard = backend.state.lock().await;
        let mut tx = FakeTx(&mut guard);
        let _proof = TestAuth::authorize_in_tx(cx, &mut tx, RefundOrder, &foreign).await?;
        Ok("never")
    }

    async fn recheck_handler(
        cx: &Cx,
        (org_id, mode): (OrgId, String),
        backend: MemBackend,
        _body: Body,
    ) -> Result<&'static str> {
        // Mutate state AFTER AuthLayer admission and BEFORE single-step authorize_in_tx!
        let mut guard = backend.state.lock().await;
        let mut live_order = Order { org_id, paid: true };
        match mode.as_str() {
            "rebind" => {
                guard
                    .bearers
                    .get_mut(&BearerHash::from_raw("tok_race").to_hex())
                    .unwrap()
                    .binding
                    .tenant = Some(OrgId(2));
            }
            "demote" => {
                guard.memberships.insert((org_id, 1), Role::Staff);
            }
            "remove-member" => {
                guard.memberships.remove(&(org_id, 1));
            }
            "narrow-bearer" => {
                guard
                    .bearers
                    .get_mut(&BearerHash::from_raw("tok_race").to_hex())
                    .unwrap()
                    .grant
                    .can_refund = false;
            }
            "revoke-bearer" => {
                guard
                    .bearers
                    .get_mut(&BearerHash::from_raw("tok_race").to_hex())
                    .unwrap()
                    .revoked_at = Some(Timestamp::now());
            }
            "already-refunded" => {
                live_order.paid = false;
            }
            _ => {}
        }
        let mut tx = FakeTx(&mut guard);
        let proof = TestAuth::authorize_in_tx(cx, &mut tx, RefundOrder, &live_order).await?;
        assert_eq!(proof.membership(), Some(&Role::Admin));
        Ok("committed")
    }

    let router = Router::builder()
        .mount(&auth)
        .mount(
            PolicyGroup::new(Guard::Bearer, Access::tenant(&tenant))
                .mount(ep_cross.route_with(backend.clone(), cross_handler))
                .mount(ep_recheck.route_with(backend.clone(), recheck_handler)),
        )
        .build();
    root.assert_all_mounted(&router);
    auth.assert_policies_valid(&router);

    // Cross-tenant record substitution fails closed with 404!
    let cross_res = router
        .handle(
            ep_cross
                .url(OrgId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::AUTHORIZATION, "Bearer tok_race")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(cross_res.status(), StatusCode::NOT_FOUND);

    // authorize_in_tx catches demotion (403), membership removal (404), bearer narrowing (403),
    // revocation (401), AND live resource state change (403)!
    for (mode, expected) in [
        ("ok", StatusCode::OK),
        ("rebind", StatusCode::FORBIDDEN),
        ("wrong-tenant", StatusCode::FORBIDDEN),
        ("demote", StatusCode::FORBIDDEN),
        ("remove-member", StatusCode::NOT_FOUND),
        ("narrow-bearer", StatusCode::FORBIDDEN),
        ("revoke-bearer", StatusCode::UNAUTHORIZED),
        ("already-refunded", StatusCode::FORBIDDEN),
    ] {
        // Reset state before each case
        {
            let mut g = backend.state.lock().await;
            g.memberships.insert((OrgId(1), 1), Role::Admin);
            let b = g
                .bearers
                .get_mut(&BearerHash::from_raw("tok_race").to_hex())
                .unwrap();
            b.binding.tenant = Some(if mode == "wrong-tenant" {
                OrgId(2)
            } else {
                OrgId(1)
            });
            b.grant.can_refund = true;
            b.revoked_at = None;
        }
        let res = router
            .handle(
                ep_recheck
                    .url((OrgId(1), mode.to_owned()))
                    .unwrap()
                    .request("https://app.test")
                    .header(header::ORIGIN, "https://app.test")
                    .header(header::AUTHORIZATION, "Bearer tok_race")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(res.status(), expected, "mode={mode}");
    }
}

#[tokio::test]
async fn proof_recheck_matches_authorize_on_non_tenant_superadmin_route() {
    let backend = MemBackend::default();
    // Superadmin has NO membership in OrgId(1), while Order::tenant_id() is Some(OrgId(1)).
    let superadmin = TestUser {
        id: 99,
        name: "Root".into(),
        is_superadmin: true,
    };
    backend.state.lock().await.bearers.insert(
        BearerHash::from_raw("tok_root").to_hex(),
        BearerRecord {
            binding: Default::default(),
            user: superadmin,
            grant: BearerScopes { can_refund: true },
            expires_at: None,
            revoked_at: None,
        },
    );

    let auth = TestAuth::new(backend.clone(), Profile::Test, "app");
    let root = Scope::root();
    let ep_admin_refund = root
        .lit("admin")
        .lit("orders")
        .param::<String>("mode")
        .post();

    async fn admin_refund(
        cx: &Cx,
        mode: String,
        backend: MemBackend,
        _body: Body,
    ) -> Result<&'static str> {
        let order = Order {
            org_id: OrgId(1),
            paid: true,
        };
        assert!(TestAuth::can(cx, SuperadminForceRefund, &order)?);

        let mut guard = backend.state.lock().await;
        if mode == "demote-superadmin" {
            guard
                .bearers
                .get_mut(&BearerHash::from_raw("tok_root").to_hex())
                .unwrap()
                .user
                .is_superadmin = false;
        }
        let mut tx = FakeTx(&mut guard);
        // Must pass `None` membership (matching `can` on non-tenant routes) instead of 404!
        let proof = TestAuth::authorize_in_tx(cx, &mut tx, SuperadminForceRefund, &order).await?;
        assert!(proof.membership().is_none());
        Ok("superadmin-refunded")
    }

    let router = Router::builder()
        .mount(&auth)
        .mount(
            ep_admin_refund
                .route_with(backend.clone(), admin_refund)
                .protected(Guard::Bearer, Access::Authenticated),
        )
        .build();
    root.assert_all_mounted(&router);
    auth.assert_policies_valid(&router);

    let ok = router
        .handle(
            ep_admin_refund
                .url("ok".to_owned())
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::AUTHORIZATION, "Bearer tok_root")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(body_string(ok).await, "superadmin-refunded");

    // Mid-flight superadmin revocation still fails closed with 403 inside recheck!
    let demoted = router
        .handle(
            ep_admin_refund
                .url("demote-superadmin".to_owned())
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::AUTHORIZATION, "Bearer tok_root")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(demoted.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn same_request_session_transitions_update_frame_and_reject_double_transition() {
    let backend = MemBackend::default();
    backend
        .state
        .lock()
        .await
        .memberships
        .insert((OrgId(1), 1), Role::Admin);
    let auth = TestAuth::new(backend.clone(), Profile::Test, "app");

    let root = Scope::root();
    let orgs = root.lit("orgs").param::<OrgId>("org_id");
    let tenant = TenantScope::new(&orgs);

    let ep_login_render = root.lit("login-render").post();
    let ep_rotate_recheck = orgs.lit("rotate-and-recheck").post();
    let ep_logout_check = orgs.lit("logout-and-check").post();
    let ep_double_rotate = root.lit("double-rotate").post();
    let ep_echo = root.lit("echo").post();

    async fn login_render(cx: &Cx, _body: Body) -> Result<String> {
        let user = TestUser::normal(1, "Ada");
        TestAuth::login(cx, &user).await?;
        let active = TestAuth::user(cx)?;
        let csrf = TestAuth::csrf_token(cx)?;
        Ok(format!("{}:{csrf}", active.name))
    }

    async fn rotate_recheck(
        cx: &Cx,
        org_id: OrgId,
        backend: MemBackend,
        _body: Body,
    ) -> Result<String> {
        let old_csrf = TestAuth::csrf_token(cx)?.to_owned();
        let order = Order { org_id, paid: true };

        TestAuth::rotate(cx).await?;

        // Same-request CSRF token MUST reflect the new rotated session!
        let new_csrf = TestAuth::csrf_token(cx)?.to_owned();
        assert_ne!(old_csrf, new_csrf);

        // Same-request authorize_in_tx MUST check the new rotated session hash and succeed!
        let mut guard = backend.state.lock().await;
        let mut tx = FakeTx(&mut guard);
        let _proof = TestAuth::authorize_in_tx(cx, &mut tx, RefundOrder, &order).await?;
        Ok(new_csrf)
    }

    async fn logout_check(
        cx: &Cx,
        org_id: OrgId,
        backend: MemBackend,
        _body: Body,
    ) -> Result<&'static str> {
        let order = Order { org_id, paid: true };
        TestAuth::logout(cx).await?;

        assert!(TestAuth::try_user(cx).is_none());
        assert!(TestAuth::user(cx).is_err());
        assert!(TestAuth::csrf_token(cx).is_err());
        assert!(TestAuth::membership(cx).is_err());

        let mut guard = backend.state.lock().await;
        let mut tx = FakeTx(&mut guard);
        // authorize_in_tx after logout in the same request must fail closed 401!
        let _proof = TestAuth::authorize_in_tx(cx, &mut tx, RefundOrder, &order).await?;
        Ok("never")
    }

    async fn double_rotate(cx: &Cx, _body: Body) -> Result<&'static str> {
        TestAuth::rotate(cx).await?;
        TestAuth::rotate(cx).await?;
        Ok("never")
    }

    async fn echo_ok(_cx: &Cx, _body: Body) -> Result<&'static str> {
        Ok("echo-ok")
    }

    let router = Router::builder()
        .mount(&auth)
        .mount(
            ep_login_render
                .route(login_render)
                .protected(Guard::None, Access::Public),
        )
        .mount(
            ep_rotate_recheck
                .route_with(backend.clone(), rotate_recheck)
                .protected(Guard::Session, Access::tenant(&tenant)),
        )
        .mount(
            ep_logout_check
                .route_with(backend.clone(), logout_check)
                .protected(Guard::Session, Access::tenant(&tenant)),
        )
        .mount(
            ep_double_rotate
                .route(double_rotate)
                .protected(Guard::Session, Access::Authenticated),
        )
        .mount(
            ep_echo
                .route(echo_ok)
                .protected(Guard::Session, Access::Authenticated),
        )
        .build();
    root.assert_all_mounted(&router);
    auth.assert_policies_valid(&router);

    // 1. Login updates frame immediately -> same-request user & CSRF work on next POST!
    let login_res = router
        .handle(
            ep_login_render
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(login_res.status(), StatusCode::OK);
    let cookie1 = extract_cookie_pair(&login_res, "__Host-app").unwrap();
    let login_body = body_string(login_res).await;
    let (who, csrf1) = login_body.split_once(':').unwrap();
    assert_eq!(who, "Ada");

    // 2. Rotate updates frame immediately -> same-request recheck succeeds AND returned new CSRF works!
    let rot_res = router
        .handle(
            ep_rotate_recheck
                .url(OrgId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie1)
                .header("x-csrf-token", csrf1)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(rot_res.status(), StatusCode::OK);
    let cookie2 = extract_cookie_pair(&rot_res, "__Host-app").unwrap();
    let csrf2 = body_string(rot_res).await;

    let echo_res = router
        .handle(
            ep_echo
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie2)
                .header("x-csrf-token", &csrf2)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(echo_res.status(), StatusCode::OK);

    // 3. Logout clears frame immediately -> same-request recheck fails closed 401!
    let logout_res = router
        .handle(
            ep_logout_check
                .url(OrgId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie2)
                .header("x-csrf-token", &csrf2)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(logout_res.status(), StatusCode::UNAUTHORIZED);

    // 4. Double session transition in a single request fails closed 500!
    let login2 = router
        .handle(
            ep_login_render
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let cookie3 = extract_cookie_pair(&login2, "__Host-app").unwrap();
    let (_, csrf3) = body_string(login2)
        .await
        .split_once(':')
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .unwrap();

    let dbl_res = router
        .handle(
            ep_double_rotate
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie3)
                .header("x-csrf-token", &csrf3)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(dbl_res.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

impl AuthSessionTx<FakeTx<'_>> for MemBackend {
    async fn create_session_in_tx(
        &self,
        tx: &mut FakeTx<'_>,
        new_session: NewSession<'_, TestUser, ()>,
    ) -> Result<()> {
        tx.0.sessions.insert(
            token_hash_hex(new_session.token_hash),
            SessionRecord {
                user: new_session.user.clone(),
                csrf_token: new_session.csrf_token.to_owned(),
                expires_at: new_session.expires_at,
                revoked_at: None,
            },
        );
        Ok(())
    }

    async fn rotate_session_in_tx(
        &self,
        tx: &mut FakeTx<'_>,
        old_hash: &TokenHash,
        replacement: NewSession<'_, TestUser, ()>,
        now: Timestamp,
    ) -> Result<RotateOutcome> {
        let Some(old) = tx.0.sessions.get_mut(&token_hash_hex(old_hash)) else {
            return Ok(RotateOutcome::StaleOrRevoked);
        };
        if old.revoked_at.is_some() || now >= old.expires_at {
            return Ok(RotateOutcome::StaleOrRevoked);
        }
        old.revoked_at = Some(now);
        tx.0.sessions.insert(
            token_hash_hex(replacement.token_hash),
            SessionRecord {
                user: replacement.user.clone(),
                csrf_token: replacement.csrf_token.to_owned(),
                expires_at: replacement.expires_at,
                revoked_at: None,
            },
        );
        Ok(RotateOutcome::Rotated)
    }

    async fn revoke_session_in_tx(
        &self,
        tx: &mut FakeTx<'_>,
        token_hash: &TokenHash,
        now: Timestamp,
    ) -> Result<bool> {
        let Some(row) = tx.0.sessions.get_mut(&token_hash_hex(token_hash)) else {
            return Ok(false);
        };
        if row.revoked_at.is_some() {
            return Ok(false);
        }
        row.revoked_at = Some(now);
        Ok(true)
    }
}

#[tokio::test]
async fn transactional_session_helpers_support_custom_ttl_abort_without_cookie_and_grant_inspection()
 {
    let clock = TestClock::new("2026-12-09T10:00:00Z".parse::<Timestamp>().unwrap());
    let backend = MemBackend::default();
    let auth = Auth::new(backend.clone(), Profile::Test, "app").with_clock(clock.clone());

    let root = Scope::root();
    let ep_abort_login = root.lit("abort-login").post();
    let ep_custom_login = root.lit("custom-login").post();
    let ep_custom_rotate = root.lit("custom-rotate").post();
    let ep_custom_logout = root.lit("custom-logout").post();
    let ep_check_grant = root.lit("check-grant").get();

    async fn abort_login(cx: &Cx, backend: MemBackend) -> Result<&'static str> {
        let user = TestUser {
            id: 1,
            name: "Ada".into(),
            is_superadmin: false,
        };
        let mut st = backend.state.lock().await;
        let mut tx = FakeTx(&mut st);
        let _cookie = TestAuth::login_in_tx(cx, &mut tx, &user).await?;
        // Simulate tx rollback: drop `_cookie` without calling `.stage()` -> ZERO cookie staged!
        Err(topcoat::Error::msg("db failed"))
    }

    async fn custom_login(cx: &Cx, backend: MemBackend) -> Result<String> {
        let user = TestUser {
            id: 1,
            name: "Ada".into(),
            is_superadmin: false,
        };
        let cookie = {
            let mut st = backend.state.lock().await;
            let mut tx = FakeTx(&mut st);
            TestAuth::login_in_tx_with(
                cx,
                &mut tx,
                &user,
                LoginOptions::new().with_ttl(SignedDuration::from_hours(24 * 30)),
            )
            .await?
        };
        cookie.stage_after_external_commit(cadre_auth::CommitWitness::for_external_commit())?;
        Ok(TestAuth::csrf_token(cx)?.to_owned())
    }

    async fn custom_rotate(cx: &Cx, backend: MemBackend) -> Result<String> {
        let cookie = {
            let mut st = backend.state.lock().await;
            let mut tx = FakeTx(&mut st);
            TestAuth::rotate_in_tx(cx, &mut tx).await?
        };
        cookie.stage_after_external_commit(cadre_auth::CommitWitness::for_external_commit())?;
        Ok(TestAuth::csrf_token(cx)?.to_owned())
    }

    async fn custom_logout(cx: &Cx, backend: MemBackend) -> Result<&'static str> {
        let cookie = {
            let mut st = backend.state.lock().await;
            let mut tx = FakeTx(&mut st);
            TestAuth::logout_in_tx(cx, &mut tx).await?
        };
        cookie.stage_after_external_commit(cadre_auth::CommitWitness::for_external_commit())?;
        Ok("bye")
    }

    async fn check_grant(cx: &Cx) -> Result<&'static str> {
        match TestAuth::grant(cx)? {
            CredentialGrant::Session => Ok("session"),
            CredentialGrant::Bearer(_) => Ok("bearer"),
        }
    }

    let router = Router::builder()
        .mount(&auth)
        .mount(
            ep_abort_login
                .route_with(backend.clone(), abort_login)
                .protected(Guard::None, Access::Public),
        )
        .mount(
            ep_custom_login
                .route_with(backend.clone(), custom_login)
                .protected(Guard::None, Access::Public),
        )
        .mount(
            ep_custom_rotate
                .route_with(backend.clone(), custom_rotate)
                .protected(Guard::Session, Access::Authenticated),
        )
        .mount(
            ep_custom_logout
                .route_with(backend.clone(), custom_logout)
                .protected(Guard::Session, Access::Authenticated),
        )
        .mount(
            ep_check_grant
                .route(check_grant)
                .protected(Guard::Session, Access::Authenticated),
        )
        .build();

    // 1. Dropped SessionCookie stages ZERO cookies!
    let aborted = router
        .handle(
            ep_abort_login
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(aborted.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(set_cookie_headers(&aborted).is_empty());

    // 2. login_in_tx_with 30-day TTL survives 29 days on TestClock!
    let logged_in = router
        .handle(
            ep_custom_login
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(logged_in.status(), StatusCode::OK);
    let cookie1 = extract_cookie_pair(&logged_in, "__Host-app").unwrap();
    let csrf1 = body_string(logged_in).await;

    clock.advance(SignedDuration::from_hours(24 * 29));
    let grant_res = router
        .handle(
            ep_check_grant
                .url_static()
                .request("https://app.test")
                .header(header::COOKIE, &cookie1)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(grant_res.status(), StatusCode::OK);
    assert_eq!(body_string(grant_res).await, "session");

    // 3. rotate_in_tx issues replacement cookie & CSRF and revokes old session!
    let rotated = router
        .handle(
            ep_custom_rotate
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie1)
                .header("x-csrf-token", &csrf1)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(rotated.status(), StatusCode::OK);
    let cookie2 = extract_cookie_pair(&rotated, "__Host-app").unwrap();
    let csrf2 = body_string(rotated).await;
    assert_ne!(cookie1, cookie2);

    // 4. logout_in_tx revokes session and stages Max-Age=0 expired cookie!
    let logged_out = router
        .handle(
            ep_custom_logout
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie2)
                .header("x-csrf-token", &csrf2)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(logged_out.status(), StatusCode::OK);
    assert!(
        set_cookie_headers(&logged_out)
            .iter()
            .any(|h| h.contains("Max-Age=0"))
    );
}

#[tokio::test]
async fn deleting_auth_mount_fails_closed_at_startup_and_runtime_on_routes_and_pages() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use topcoat::router::{Layout, Path};
    use topcoat::view::Child;

    let clock = TestClock::new(Timestamp::new(1_740_000_000, 0).unwrap());
    let backend = MemBackend::default();
    let auth = TestAuth::new(backend, Profile::Test, "app").with_clock(clock);

    let layout_ran = Arc::new(AtomicBool::new(false));
    struct GuardedLayout(Arc<AtomicBool>);
    impl Layout for GuardedLayout {
        fn path(&self) -> &Path {
            Path::new("/dashboard")
        }
        fn render<'a>(&'a self, cx: &'a Cx, slot: Child<'a>) -> BoxView<'a> {
            self.0.store(true, Ordering::SeqCst);
            view! { <div class="dash">(slot)</div> }.boxed()
        }
    }

    let root = Scope::root();
    let ep_home = root.get();
    let ep_dash = root.lit("dashboard").get();
    let ep_secret = root.lit("secret").get();

    fn home_view(cx: &Cx) -> BoxView<'_> {
        view! { <p>"home"</p> }.boxed()
    }
    fn dash_view(cx: &Cx) -> BoxView<'_> {
        view! { <p>"secret-dashboard"</p> }.boxed()
    }
    async fn secret_route(_cx: &Cx) -> Result<&'static str> {
        Ok("secret-data")
    }

    // Deliberately OMIT `.mount(&auth)`!
    let router = Router::builder()
        .layout(GuardedLayout(Arc::clone(&layout_ran)))
        .mount(
            ep_home
                .page(home_view)
                .protected(Guard::Session, Access::Public),
        )
        .mount(
            ep_dash
                .page(dash_view)
                .protected(Guard::Session, Access::Authenticated),
        )
        .mount(
            ep_secret
                .route(secret_route)
                .protected(Guard::Session, Access::Authenticated),
        )
        .build();

    // 1. Startup verifier catches missing AuthLayer!
    let errs = auth
        .verify_policies(&router)
        .expect_err("omitting .mount(&auth) must fail verify_policies");
    assert!(
        errs.errors()
            .iter()
            .any(|e| matches!(e, PolicyError::AuthLayerNotMounted)),
        "got: {errs}"
    );

    // 2. Even if verify_policies is skipped, EVERY protected route & page fails closed 500
    //    and the layout NEVER executes!
    for ep_url in [
        ep_home.url_static(),
        ep_dash.url_static(),
        ep_secret.url_static(),
    ] {
        let res = router
            .handle(
                ep_url
                    .request("https://app.test")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(
            res.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "missing AuthLayer must fail closed on {}",
            ep_url.as_str()
        );
    }
    assert!(
        !layout_ran.load(Ordering::SeqCst),
        "GuardedLayout must never run when AuthLayer is missing"
    );
}

#[tokio::test]
async fn deep_audit_membership_invalidation_relogin_revocation_get_block_max_age_and_early_reservation()
 {
    let clock = TestClock::new(Timestamp::new(1_740_000_000, 0).unwrap());
    let backend = MemBackend::default();
    backend
        .state
        .lock()
        .await
        .memberships
        .insert((OrgId(1), 1), Role::Admin);
    // User 2 is NOT a member of Org 1!

    let auth = TestAuth::new(backend.clone(), Profile::Test, "app").with_clock(clock.clone());
    let root = Scope::root();
    let orgs = root.lit("orgs").param::<OrgId>("org_id");
    let tenant = TenantScope::new(&orgs);

    let ep_login = root.lit("login").post();
    let ep_get_login = root.lit("bad-get-login").get();
    let ep_switch_user = orgs.lit("switch").post();
    let ep_double_in_tx = root.lit("double-in-tx").post();

    async fn do_login(cx: &Cx) -> Result<String> {
        let user = TestUser {
            id: 1,
            name: "Ada".into(),
            is_superadmin: false,
        };
        TestAuth::login_with(
            cx,
            &user,
            LoginOptions::new().with_ttl(SignedDuration::from_hours(24 * 30)),
        )
        .await?;
        Ok(TestAuth::csrf_token(cx)?.to_owned())
    }

    async fn bad_get_login(cx: &Cx) -> Result<&'static str> {
        let user = TestUser {
            id: 1,
            name: "Ada".into(),
            is_superadmin: false,
        };
        TestAuth::login(cx, &user).await?;
        Ok("unreachable")
    }

    async fn switch_user(cx: &Cx, org_id: OrgId) -> Result<String> {
        // Before switching, user 1 is Admin of Org 1.
        assert_eq!(*TestAuth::membership(cx)?, Role::Admin);
        let user2 = TestUser {
            id: 2,
            name: "Outsider".into(),
            is_superadmin: false,
        };
        TestAuth::login(cx, &user2).await?;
        // After mid-request login as user 2, admission membership MUST be invalidated!
        let still_member = TestAuth::membership(cx).is_ok();
        let can_refund = TestAuth::can(cx, RefundOrder, &Order { org_id, paid: true })?;
        Ok(format!("member={still_member},can={can_refund}"))
    }

    async fn double_in_tx(cx: &Cx, backend: MemBackend) -> Result<&'static str> {
        let user = TestUser {
            id: 1,
            name: "Ada".into(),
            is_superadmin: false,
        };
        let mut st = backend.state.lock().await;
        let mut tx = FakeTx(&mut st);
        let _c1 = TestAuth::login_in_tx(cx, &mut tx, &user).await?;
        // Second login_in_tx MUST fail BEFORE inserting a second session row!
        let _c2 = TestAuth::login_in_tx(cx, &mut tx, &user).await?;
        Ok("unreachable")
    }

    let router = Router::builder()
        .mount(&auth)
        .mount(
            ep_login
                .route(do_login)
                .protected(Guard::None, Access::Public),
        )
        .mount(
            ep_get_login
                .route(bad_get_login)
                .protected(Guard::None, Access::Public),
        )
        .mount(
            ep_switch_user
                .route(switch_user)
                .protected(Guard::Session, Access::tenant(&tenant)),
        )
        .mount(
            ep_double_in_tx
                .route_with(backend.clone(), double_in_tx)
                .protected(Guard::None, Access::Public),
        )
        .build();
    auth.assert_policies_valid(&router);

    // 1. Login sets persistent Max-Age matching the 30-day TTL!
    let r1 = router
        .handle(
            ep_login
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r1.status(), StatusCode::OK);
    let max_age_30d = format!("Max-Age={}", 24 * 30 * 3600);
    assert!(
        set_cookie_headers(&r1)
            .iter()
            .any(|h| h.contains(&max_age_30d)),
        "expected {max_age_30d}, got: {:?}",
        set_cookie_headers(&r1)
    );
    let cookie1 = extract_cookie_pair(&r1, "__Host-app").unwrap();

    // 2. Re-login while presenting cookie1 automatically revokes cookie1!
    let r2 = router
        .handle(
            ep_login
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie1)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r2.status(), StatusCode::OK);
    let cookie2 = extract_cookie_pair(&r2, "__Host-app").unwrap();
    let csrf2 = body_string(r2).await;
    assert_ne!(cookie1, cookie2);
    {
        let st = backend.state.lock().await;
        assert_eq!(st.sessions.len(), 2);
        let active_count = st
            .sessions
            .values()
            .filter(|s| s.revoked_at.is_none())
            .count();
        assert_eq!(active_count, 1, "re-login must revoke prior session row");
    }

    // 3. Auth::login on GET fails closed with 500!
    let bad_get = router
        .handle(
            ep_get_login
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(bad_get.status(), StatusCode::INTERNAL_SERVER_ERROR);

    // 4. Mid-request login as user 2 invalidates user 1's Org 1 Admin membership!
    let switched = router
        .handle(
            ep_switch_user
                .url(OrgId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &cookie2)
                .header("x-csrf-token", &csrf2)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(switched.status(), StatusCode::OK);
    assert_eq!(body_string(switched).await, "member=false,can=false");

    // 5. Duplicate login_in_tx fails BEFORE touching DB a second time!
    let before = backend.state.lock().await.sessions.len();
    let dup = router
        .handle(
            ep_double_in_tx
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(dup.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let after = backend.state.lock().await.sessions.len();
    assert_eq!(
        after - before,
        1,
        "second login_in_tx must fail before writing a second session row"
    );
}

#[test]
fn ordinary_handlers_accept_any_request_lifetime() {
    use cadre_auth::{Proof, TenantProof};

    async fn show(proof: Proof<'_, ViewOrder>) -> bool {
        proof.resource().paid
    }
    async fn create(proof: TenantProof<'_, CreateOrder>) -> bool {
        proof.tx_id().is_some()
    }
    fn check_read(_: impl for<'r> AsyncFn(Proof<'r, ViewOrder>) -> bool) {}
    fn check_create(_: impl for<'r> AsyncFn(TenantProof<'r, CreateOrder>) -> bool) {}
    check_read(show);
    check_create(create);
}
