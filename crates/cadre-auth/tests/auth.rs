use std::{collections::HashMap, fmt, str::FromStr, sync::Arc};
use tokio::sync::Mutex;

use cadre_auth::{
    Access, Action, Auth, AuthBackend, AuthRecheck, BearerHash, BearerRecord, BindingPolicyExt,
    CredentialGrant, Decision, Guard, NewSession, PolicyError, Profile, Resource, RotateOutcome,
    SessionRecord, TenantAction, TenantScope, TestClock, token_hash_hex,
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
    bearers: HashMap<String, BearerRecord<TestUser, BearerScopes>>,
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
    ) -> Result<Option<BearerRecord<TestUser, BearerScopes>>> {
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
    ) -> Result<Option<BearerRecord<TestUser, BearerScopes>>> {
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

impl Action<MemBackend, Order> for RefundOrder {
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
struct ListOrders;

impl TenantAction<MemBackend> for ListOrders {
    fn decide(
        self,
        _user: &TestUser,
        _membership: &Role,
        _grant: CredentialGrant<'_, BearerScopes>,
    ) -> Decision {
        Decision::Allow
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
    let user = TestUser {
        id: 1,
        name: "Ada".into(),
    };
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

#[tokio::test]
async fn deny_by_default_catches_missing_and_invalid_policies_at_startup_and_runtime() {
    let backend = MemBackend::default();
    let auth = TestAuth::new(backend, Profile::Test, "app");

    let root = Scope::root();
    let unprotected = root.lit("forgot").get();
    let bad_guard = root.lit("bad-guard").get();
    let wrong_tenant_scope = root.lit("str").param::<String>("slug");
    let wrong_tenant_ep = wrong_tenant_scope.lit("items").get();
    let wrong_tenant = TenantScope::new(&wrong_tenant_scope);

    async fn ok_0(_cx: &Cx) -> Result<&'static str> {
        Ok("ok")
    }
    async fn ok_1(_cx: &Cx, _s: String) -> Result<&'static str> {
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
            wrong_tenant_ep
                .route(ok_1)
                .protected(Guard::Session, Access::tenant(&wrong_tenant)),
        )
        .build();

    let errs = auth
        .verify_policies(&router)
        .expect_err("all 3 policy violations must be reported");
    assert_eq!(errs.errors().len(), 3, "got: {errs}");
    assert!(
        errs.errors()
            .iter()
            .any(|e| matches!(e, PolicyError::MissingPolicy { path } if path == "/forgot"))
    );
    assert!(errs.errors().iter().any(
        |e| matches!(e, PolicyError::GuardNoneRequiresPublic { path } if path == "/bad-guard")
    ));
    assert!(errs.errors().iter().any(
        |e| matches!(e, PolicyError::TenantTypeMismatch { path, .. } if path == "/str/{slug}/items")
    ));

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
            user: TestUser {
                id: 1,
                name: "Ada".into(),
            },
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
        let user = TestUser {
            id,
            name: format!("User{id}"),
        };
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
        let can_refund = TestAuth::can(cx, RefundOrder, &order).unwrap();
        let csrf = TestAuth::csrf_field(cx).unwrap();
        view! {
            <form data-can=(can_refund.to_string())>
                (csrf)
            </form>
        }
        .boxed()
    }

    async fn refund_post(
        cx: &Cx,
        (org_id, _order_id): (OrgId, OrderId),
        body: Body,
    ) -> Result<String> {
        // `_csrf` was already verified and stripped so `deny_unknown_fields` succeeds!
        let Form(input) = Form::<StrictRefundForm>::from_request(cx, body).await?;
        let order = Order { org_id, paid: true };
        let _proof = TestAuth::authorize(cx, RefundOrder, &order)?;
        Ok(format!("refunded {}", input.amount))
    }

    async fn json_csrf_post(cx: &Cx, body: Body) -> Result<String> {
        let Json(p) = Json::<JsonPayload>::from_request(cx, body).await?;
        Ok(p.note)
    }

    async fn bearer_post(cx: &Cx, _org_id: OrgId, _body: Body) -> Result<String> {
        let proof = TestAuth::authorize_tenant(cx, ListOrders)?;
        Ok(format!("bearer:{}", proof.user().name))
    }

    async fn bad_get_write(cx: &Cx, org_id: OrgId) -> Result<&'static str> {
        let order = Order { org_id, paid: true };
        // Minting WRITES=true proof on GET must fail closed with 500!
        let _proof = TestAuth::authorize(cx, RefundOrder, &order)?;
        Ok("never")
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
            ep_rotate
                .route(rotate_post)
                .protected(Guard::Session, Access::Authenticated),
        )
        .mount(
            ep_logout
                .route(logout_post)
                .protected(Guard::Session, Access::Authenticated),
        )
        .mount(
            ep_show
                .page(show_page)
                .protected(Guard::Session, Access::tenant(&tenant)),
        )
        .mount(
            ep_refund
                .route(refund_post)
                .protected(Guard::Session, Access::tenant(&tenant)),
        )
        .mount(
            ep_json_csrf
                .route(json_csrf_post)
                .protected(Guard::Session, Access::Authenticated),
        )
        .mount(
            ep_bearer
                .route(bearer_post)
                .protected(Guard::Bearer, Access::tenant(&tenant)),
        )
        .mount(
            ep_bad_get_write
                .route(bad_get_write)
                .protected(Guard::Session, Access::tenant(&tenant)),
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
    let csrf = extract_hidden_csrf(&html);

    // 6. Write proof on GET fails closed with 500!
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
    assert_eq!(body_string(ok_refund).await, "refunded 500");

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

    let bearer_ok = router
        .handle(
            ep_bearer
                .url(OrgId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::AUTHORIZATION, "Bearer tok_live")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(bearer_ok.status(), StatusCode::OK);
    assert_eq!(body_string(bearer_ok).await, "bearer:Ada");

    // 9. Rotation revokes old cookie and issues a fresh one; reusing old cookie gets 401 with NO Set-Cookie.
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

    let old_rejected = router
        .handle(
            ep_home
                .url_static()
                .request("https://app.test")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(old_rejected.status(), StatusCode::UNAUTHORIZED);
    assert!(set_cookie_headers(&old_rejected).is_empty());

    // 10. TestClock expiry boundary: `now == expires_at` expires session!
    clock.advance(SignedDuration::from_hours(1));
    let expired_res = router
        .handle(
            ep_home
                .url_static()
                .request("https://app.test")
                .header(header::COOKIE, &new_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(expired_res.status(), StatusCode::UNAUTHORIZED);
    assert!(set_cookie_headers(&expired_res).is_empty());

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
            user: TestUser {
                id: 1,
                name: "Ada".into(),
            },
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

    async fn cross_handler(cx: &Cx, _org_id: OrgId, _body: Body) -> Result<&'static str> {
        // Handler tries to authorize an order belonging to OrgId(99) under /orgs/1 -> must fail 404!
        let foreign = Order {
            org_id: OrgId(99),
            paid: true,
        };
        let _proof = TestAuth::authorize(cx, RefundOrder, &foreign)?;
        Ok("never")
    }

    async fn recheck_handler(
        cx: &Cx,
        (org_id, mode): (OrgId, String),
        backend: MemBackend,
        _body: Body,
    ) -> Result<&'static str> {
        let order = Order { org_id, paid: true };
        let proof = TestAuth::authorize(cx, RefundOrder, &order)?;

        // Mutate state AFTER proof minted and BEFORE recheck(&mut tx)!
        let mut guard = backend.state.lock().await;
        match mode.as_str() {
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
            _ => {}
        }
        let mut tx = FakeTx(&mut guard);
        proof.recheck(&mut tx).await?;
        Ok("committed")
    }

    let router = Router::builder()
        .mount(&auth)
        .mount(
            ep_cross
                .route(cross_handler)
                .protected(Guard::Bearer, Access::tenant(&tenant)),
        )
        .mount(
            ep_recheck
                .route_with(backend.clone(), recheck_handler)
                .protected(Guard::Bearer, Access::tenant(&tenant)),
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

    // Recheck catches demotion (403), membership removal (404), bearer narrowing (403), and revocation (401)!
    for (mode, expected) in [
        ("ok", StatusCode::OK),
        ("demote", StatusCode::FORBIDDEN),
        ("remove-member", StatusCode::NOT_FOUND),
        ("narrow-bearer", StatusCode::FORBIDDEN),
        ("revoke-bearer", StatusCode::UNAUTHORIZED),
    ] {
        // Reset state before each case
        {
            let mut g = backend.state.lock().await;
            g.memberships.insert((OrgId(1), 1), Role::Admin);
            let b = g
                .bearers
                .get_mut(&BearerHash::from_raw("tok_race").to_hex())
                .unwrap();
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
