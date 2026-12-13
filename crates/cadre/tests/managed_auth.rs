use std::time::Duration;

use cadre::{
    Access, Action, ActorId, CancellationToken, CredentialGrant, Decision, DefaultQueue,
    DelegatedAction, FromCx, Guard, GuestCsrfExt, IdentityRecentAuth, JobEnqueueOptions, Profile,
    PublicOrigin, Read, ResolvedConfig, Resource, Runtime, RuntimeBuilder, TestClock,
    auth::{PasswordHasher, PasswordHasherConfig, VerifyOutcome, generate_token},
    db, enqueue_in, guest_csrf_token,
    jiff::SignedDuration,
    jobs::ProcessOutcome,
    prelude::{
        Auth, BindingFormatExt, BindingPolicyExt, Cx, Delivery, Format, IdentityLoader, JobCx,
        ManagedAuth, Result, RouterBuilderExt, Scope,
    },
    toasty::Db as RawDb,
    toasty::{self, Executor},
    topcoat::{
        cookie::Cookie,
        router::{Body, Method, StatusCode, header, request::Request, response::Response},
    },
    with_framework_models,
};
use http_body_util::BodyExt;
use serde::{Deserialize, Serialize};

const ORIGIN: &str = "https://app.test";
type TestBackend = ManagedAuth<TestIdentity>;

#[derive(Clone, Debug, toasty::Model)]
struct Account {
    #[key]
    id: u64,
    password_hash: String,
}

impl cadre::AuthUser for Account {
    type Id = u64;

    fn id(&self) -> u64 {
        self.id
    }

    fn session_auth_hash(&self) -> &[u8] {
        self.password_hash.as_bytes()
    }
}

#[derive(Default)]
struct TestIdentity<const N: usize = 0>;

impl<const N: usize> IdentityLoader for TestIdentity<N> {
    type User = Account;
    type TenantId = u64;
    type Membership = u64;
    type BearerGrant = ();
    type SessionMeta = ();

    async fn load_user(&self, exec: &mut dyn Executor, id: u64) -> Result<Option<Account>> {
        Ok(Account::filter(Account::fields().id().eq(id))
            .first()
            .exec(exec)
            .await?)
    }

    async fn load_membership(
        &self,
        exec: &mut dyn Executor,
        tenant: &u64,
        user: &Account,
    ) -> Result<Option<u64>> {
        Ok(self
            .load_user(exec, user.id)
            .await?
            .filter(|account| &account.id == tenant)
            .map(|account| account.id))
    }
}

const PRIMARY_SCHEMA: cadre::Schema =
    cadre::Schema::sqlite(|| toasty::models!(Account), cadre::MigrationSet::new(&[]));

struct Record(u64);

impl Resource for Record {
    type TenantId = u64;

    fn tenant_id(&self) -> Option<&u64> {
        Some(&self.0)
    }
}

#[derive(Clone, Copy)]
struct Inspect;

impl Action for Inspect {
    type Backend = TestBackend;
    type Resource = Record;
    type Kind = Read;

    fn decide(
        self,
        user: &Account,
        membership: Option<&u64>,
        _: CredentialGrant<'_, ()>,
        record: &Record,
    ) -> Decision {
        if user.id == record.0 && membership == Some(&record.0) {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

impl DelegatedAction for Inspect {}

#[derive(Serialize, Deserialize)]
struct RecordJob(u64);

impl cadre::define::Job for RecordJob {
    type Inputs = cadre::Delegated<TestBackend>;
    const NAME: &'static str = "managed_auth.record";

    async fn run(self, _: &JobCx, _: Delivery, auth: Self::Inputs) -> Result<()> {
        let record = Record(self.0);
        let proof = auth.authorize_action(Inspect, &record).await?;
        assert_eq!(proof.user().id, self.0);
        Ok(())
    }
}

async fn login_form(cx: &Cx, auth: Auth<TestBackend>) -> Result<String> {
    assert!(auth.try_identity(cx)?.is_none());
    assert!(auth.identity(cx).is_err());
    assert!(Auth::<ManagedAuth<TestIdentity<1>>>::from_cx(cx).is_err());
    assert!(std::ptr::eq(
        auth.backend(cx)?,
        cadre::auth::Auth::<TestBackend>::backend(cx)?,
    ));
    guest_csrf_token(cx)
}

async fn login(cx: &Cx, auth: Auth<TestBackend>) -> Result<String> {
    assert!(auth.try_identity(cx)?.is_none());
    let mut db = db(cx)?;
    let user = Account::get_by_id(&mut db, 1).await?;
    let mut tx = db.begin().await?;
    let cookie = auth.login_in_tx(cx, &mut tx, &user).await?;
    enqueue_in(
        cx,
        &mut tx,
        RecordJob(user.id),
        JobEnqueueOptions::default().delegated(ActorId::from_display(user.id)),
    )
    .await?;
    tx.commit_and(cookie).await?;
    Ok(auth.identity(cx)?.csrf_token()?.to_owned())
}

async fn account(cx: &Cx, auth: Auth<TestBackend>) -> Result<String> {
    let identity = auth.identity(cx)?;
    assert!(identity.session_token_hash().is_some());
    Ok(format!(
        "{}:{}",
        identity.user().id,
        identity.recent_auth(Duration::from_secs(10)).await?
    ))
}

#[derive(Clone, Copy)]
struct Edit;

impl Action for Edit {
    type Backend = TestBackend;
    type Resource = Record;
    type Kind = cadre::Write;

    fn decide(
        self,
        user: &Account,
        _: Option<&u64>,
        _: CredentialGrant<'_, ()>,
        record: &Record,
    ) -> Decision {
        if user.id == record.0 {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

async fn edit_account(cx: &Cx, auth: Auth<TestBackend>) -> Result<String> {
    let identity = auth.identity(cx)?;
    let record = Record(identity.user().id);
    let mut db = db(cx)?;
    let mut tx = db.begin().await?;
    let proof = auth.authorize_in_tx(cx, &mut tx, Edit, &record).await?;
    let id = proof.user().id;
    tx.commit().await?;
    Ok(id.to_string())
}

async fn session_change(cx: &Cx, auth: Auth<TestBackend>, rotate: bool) -> Result<String> {
    let identity = auth.identity(cx)?;
    let mut db = db(cx)?;
    let mut tx = db.begin().await?;
    let cookie = if rotate {
        identity.rotate_in(&mut tx, ()).await?
    } else {
        identity.logout_in(&mut tx).await?
    };
    tx.commit_and(cookie).await?;
    assert!(identity.session_token_hash().is_none());
    Ok(match auth.try_identity(cx)? {
        Some(identity) => identity.csrf_token()?.to_owned(),
        None => String::new(),
    })
}

async fn rotate(cx: &Cx, auth: Auth<TestBackend>) -> Result<String> {
    session_change(cx, auth, true).await
}

async fn logout(cx: &Cx, auth: Auth<TestBackend>) -> Result<String> {
    session_change(cx, auth, false).await
}

async fn reset(cx: &Cx, auth: Auth<TestBackend>) -> Result<Response> {
    auth.clear_stale_session_response(cx, Scope::root().lit("login").get().url_static())
        .await
}

fn routes<const CONFIGURED: bool>(
    builder: RuntimeBuilder<CONFIGURED>,
) -> RuntimeBuilder<CONFIGURED> {
    let root = Scope::root();
    builder
        .auth_managed::<TestIdentity>()
        .queue::<DefaultQueue>()
        .jobs(|jobs| jobs.register_on::<DefaultQueue, RecordJob>())
        .mount(
            root.lit("login")
                .get()
                .route_deps(login_form)
                .protected(Guard::None, Access::Public)
                .format(Format::Html),
        )
        .mount(
            root.lit("login")
                .post()
                .route_deps(login)
                .guest_csrf()
                .protected(Guard::None, Access::Public)
                .format(Format::Html),
        )
        .mount(
            root.lit("account")
                .get()
                .route_deps(account)
                .protected(Guard::Session, Access::Authenticated)
                .format(Format::Html),
        )
        .mount(
            root.lit("account")
                .post()
                .route_deps(edit_account)
                .protected(Guard::Session, Access::Authenticated)
                .format(Format::Html),
        )
        .mount(
            root.lit("rotate")
                .post()
                .route_deps(rotate)
                .protected(Guard::Session, Access::Authenticated)
                .format(Format::Html),
        )
        .mount(
            root.lit("logout")
                .post()
                .route_deps(logout)
                .protected(Guard::Session, Access::Authenticated)
                .format(Format::Html),
        )
        .mount(
            root.lit("reset")
                .post()
                .route_deps(reset)
                .csrf_exempt()
                .protected(Guard::None, Access::Public)
                .format(Format::Html),
        )
}

async fn seed(mut db: RawDb) -> Account {
    Account::create()
        .id(1)
        .password_hash("original")
        .exec(&mut db)
        .await
        .unwrap()
}

async fn ready_app() -> Runtime {
    let db = RawDb::builder()
        .models(with_framework_models(PRIMARY_SCHEMA.models()).unwrap())
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db.push_schema().await.unwrap();
    seed(db.clone()).await;
    routes(Runtime::builder(db, Profile::Test).public_origin(PublicOrigin::parse(ORIGIN).unwrap()))
        .build_or_panic()
}

async fn request(
    app: &Runtime,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: impl Into<Body>,
) -> Response {
    let mut request = Request::builder().method(method).uri(path);
    for &(name, value) in headers {
        request = request.header(name, value);
    }
    app.router()
        .handle(request.body(body.into()).unwrap())
        .await
}

fn set_cookie(response: &Response) -> &str {
    response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
}

fn cookie_pair(response: &Response) -> String {
    set_cookie(response).split(';').next().unwrap().to_owned()
}

async fn body(response: Response) -> String {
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

async fn login_request(app: &Runtime, cookie: Option<&str>, token: &str) -> Response {
    let mut headers = vec![("content-type", "application/x-www-form-urlencoded")];
    headers.extend(cookie.map(|cookie| ("cookie", cookie)));
    request(
        app,
        Method::POST,
        "/login",
        &headers,
        format!("_csrf={token}"),
    )
    .await
}

async fn sign_in(app: &Runtime) -> Response {
    let form = request(app, Method::GET, "/login", &[], Body::empty()).await;
    let cookie = cookie_pair(&form);
    let response = login_request(app, Some(&cookie), &body(form).await).await;
    assert_eq!(response.status(), StatusCode::OK);
    response
}

#[tokio::test]
async fn managed_config_wires_http_identity_and_delegated_job() {
    let config = ResolvedConfig::from_toml_str_with_env(
        r#"
[app]
profile = "test"
public_origin = "https://app.test"
[auth]
cookie_base = "managed_session"
session_ttl_secs = 60
[databases.main]
memory = true
max_pool_size = 1
auto_schema = true
[jobs.queues.default]
"#,
        None,
        |_| None,
    )
    .unwrap();
    let clock = TestClock::new("2026-07-01T10:00:00Z".parse().unwrap());
    let app = routes(
        Runtime::from_config(config)
            .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
            .clock(clock.clone()),
    )
    .build()
    .await
    .unwrap();
    let mut user = seed(app.db().raw().unwrap()).await;

    let response = sign_in(&app).await;
    assert!(set_cookie(&response).contains("Max-Age=60"));
    let cookie = cookie_pair(&response);
    assert!(cookie.starts_with("__Host-managed_session="));
    let logged_in = request(
        &app,
        Method::GET,
        "/account",
        &[("cookie", &cookie)],
        Body::empty(),
    )
    .await;
    assert_eq!(body(logged_in).await, "1:true");
    clock.advance(SignedDuration::from_secs(2));
    let rotated = change_session(&app, "/rotate", &cookie, &body(response).await).await;
    assert_eq!(rotated.status(), StatusCode::OK);
    let cookie = cookie_pair(&rotated);
    let account = async || {
        request(
            &app,
            Method::GET,
            "/account",
            &[("cookie", &cookie)],
            Body::empty(),
        )
        .await
    };
    assert_eq!(body(account().await).await, "1:true");
    assert!(matches!(
        app.worker_pool_for::<DefaultQueue>()
            .unwrap()
            .process_one(CancellationToken::new())
            .await
            .unwrap(),
        ProcessOutcome::Acked { .. }
    ));
    clock.advance(SignedDuration::from_secs(8));
    assert_eq!(body(account().await).await, "1:false");
    let session = Cookie::parse_encoded(cookie.clone()).unwrap();
    let hash = cadre::topcoat::session::Token::decode(session.value())
        .unwrap()
        .hash();
    let backend = ManagedAuth::new(app.db().raw().unwrap(), TestIdentity::<0>);
    let mut handle = app.db();
    let mut tx = handle.begin().await.unwrap();
    assert!(
        backend
            .mark_reauthenticated_in_tx(&mut tx, &hash, cadre::Clock::now_utc(&clock))
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(body(account().await).await, "1:true");
    user.update()
        .password_hash("changed")
        .exec(&mut app.db())
        .await
        .unwrap();
    assert_eq!(account().await.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn reset_respects_live_lineage_and_requires_origin() {
    let app = ready_app().await;
    let login = sign_in(&app).await;
    let old = cookie_pair(&login);
    let csrf = body(login).await;
    let reset = async |cookie: &str, origin: &str| reset_session(&app, cookie, origin).await;

    let denied = reset(&old, "https://different.test").await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert!(!denied.headers().contains_key(header::SET_COOKIE));
    let active = reset(&old, "https://APP.test:443").await;
    assert_eq!(active.status(), StatusCode::CONFLICT);
    assert!(!active.headers().contains_key(header::SET_COOKIE));

    let rotated = change_session(&app, "/rotate", &old, &csrf).await;
    assert_eq!(rotated.status(), StatusCode::OK);
    let current = cookie_pair(&rotated);
    let superseded = reset(&old, ORIGIN).await;
    assert_eq!(superseded.status(), StatusCode::CONFLICT);
    assert!(!superseded.headers().contains_key(header::SET_COOKIE));

    let csrf = body(rotated).await;
    let logged_out = change_session(&app, "/logout", &current, &csrf).await;
    assert_eq!(logged_out.status(), StatusCode::OK);
    let unknown = format!(
        "__Host-cadre_session={}",
        generate_token().unwrap().encode()
    );
    for stale in [&*old, &*current, "__Host-cadre_session", &unknown] {
        let cleared = reset(stale, ORIGIN).await;
        assert_eq!(cleared.status(), StatusCode::SEE_OTHER);
        assert_eq!(cleared.headers()[header::LOCATION], "/login");
        assert!(set_cookie(&cleared).contains("Max-Age=0"));
    }
}

#[tokio::test]
async fn reset_clears_cookies_after_password_change_or_user_deletion() {
    for delete_user in [false, true] {
        let app = ready_app().await;
        let login = sign_in(&app).await;
        let old = cookie_pair(&login);
        let rotated = change_session(&app, "/rotate", &old, &body(login).await).await;
        assert_eq!(rotated.status(), StatusCode::OK);
        let current = cookie_pair(&rotated);

        let mut db = app.db();
        let mut user = Account::get_by_id(&mut db, 1).await.unwrap();
        if delete_user {
            user.delete().exec(&mut db).await.unwrap();
        } else {
            user.update()
                .password_hash("changed")
                .exec(&mut db)
                .await
                .unwrap();
        }
        for stale in [&old, &current] {
            let cleared = reset_session(&app, stale, ORIGIN).await;
            assert_eq!(cleared.status(), StatusCode::SEE_OTHER);
            assert!(set_cookie(&cleared).contains("Max-Age=0"));
        }
    }
}

async fn reset_session(app: &Runtime, cookie: &str, origin: &str) -> Response {
    request(
        app,
        Method::POST,
        "/reset",
        &[
            ("cookie", cookie),
            ("origin", origin),
            ("sec-fetch-site", "same-origin"),
        ],
        Body::empty(),
    )
    .await
}

async fn change_session(app: &Runtime, path: &str, cookie: &str, csrf: &str) -> Response {
    request(
        app,
        Method::POST,
        path,
        &[("cookie", cookie), ("x-csrf-token", csrf)],
        Body::empty(),
    )
    .await
}

#[tokio::test]
async fn guest_csrf_requires_matching_cookie_and_form_token() {
    let app = ready_app().await;
    let form = request(&app, Method::GET, "/login", &[], Body::empty()).await;
    let cookie = Cookie::parse_encoded(set_cookie(&form)).unwrap();
    assert_eq!(cookie.name(), "__Host-cadre_guest_csrf");
    assert_eq!(cookie.secure(), Some(true));
    assert_eq!(cookie.http_only(), Some(true));
    assert_eq!(
        cookie.same_site(),
        Some(cadre::topcoat::cookie::SameSite::Lax)
    );
    assert_eq!(cookie.path(), Some("/"));
    let pair = cookie_pair(&form);
    let token = body(form).await;
    let reused = request(
        &app,
        Method::GET,
        "/login",
        &[("cookie", &pair)],
        Body::empty(),
    )
    .await;
    assert!(!reused.headers().contains_key(header::SET_COOKIE));
    assert_eq!(body(reused).await, token);
    for (cookie, submitted) in [
        (None, token.as_str()),
        (Some(pair.as_str()), ""),
        (Some(pair.as_str()), "wrong"),
    ] {
        assert_eq!(
            login_request(&app, cookie, submitted).await.status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        login_request(&app, Some(&pair), &token).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn verifies_and_upgrades_only_a_matching_outdated_password() {
    let baseline = PasswordHasherConfig::fast_for_test();
    let old = PasswordHasher::new(baseline.clone()).unwrap();
    let current = PasswordHasher::new(baseline.with_params(64, 1, 1)).unwrap();
    let stored = old.hash_password("correct").await.unwrap();
    assert_eq!(
        current.verify_and_upgrade("correct", None).await.unwrap(),
        (VerifyOutcome::Invalid, None)
    );
    assert_eq!(
        current
            .verify_and_upgrade("wrong", Some(&stored))
            .await
            .unwrap(),
        (VerifyOutcome::Invalid, None)
    );
    let (outcome, upgraded) = current
        .verify_and_upgrade("correct", Some(&stored))
        .await
        .unwrap();
    assert_eq!(outcome, VerifyOutcome::Valid { needs_rehash: true });
    assert_eq!(
        current
            .verify_and_upgrade("correct", upgraded.as_deref())
            .await
            .unwrap(),
        (
            VerifyOutcome::Valid {
                needs_rehash: false
            },
            None
        )
    );
}

#[test]
fn managed_plan_uses_the_checked_auth_type() {
    use cadre::AppPlan;
    let _: AppPlan<(Auth<TestBackend>,)> = cadre::app!().auth_managed::<TestIdentity>();
}

#[test]
fn auth_is_a_zero_sized_copy_handle_and_delegated_resolves_to_itself() {
    fn copy_handle<T: Copy>() {}
    fn job_input<T: cadre::JobInputs<Values = T>>() {}
    copy_handle::<cadre::Auth<TestBackend>>();
    assert_eq!(std::mem::size_of::<Auth<TestBackend>>(), 0);
    job_input::<cadre::Delegated<TestBackend>>();
    job_input::<(cadre::Service<String>, cadre::Delegated<TestBackend>)>();
}

#[tokio::test]
async fn auth_accepts_guests_and_authenticated_requests_but_requires_the_layer() {
    let app = ready_app().await;
    let login = sign_in(&app).await;
    let cookie = cookie_pair(&login);
    let csrf = body(login).await;
    let response = change_session(&app, "/account", &cookie, &csrf).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, "1");

    async fn without_layer(cx: &Cx) -> Result<String> {
        assert!(Auth::<TestBackend>::from_cx(cx).is_err());
        Ok(String::new())
    }

    let router = cadre::Router::builder()
        .mount(Scope::root().get().route(without_layer))
        .build();
    let response = router.handle(Request::new(Body::empty())).await;
    assert_eq!(response.status(), StatusCode::OK);
}
