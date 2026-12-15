#[path = "../../support/postgres.rs"]
mod support;
#[path = "support/config.rs"]
mod test_config;

use cadre::{BearerLabel, PrimaryDb};
use cadre::{
    BindingFormatExt, BindingPolicyExt, Clock, ConfigDocument, Cx, Format, Guard, Mountable,
    Result, RouteTree, RouterBuilderExt, Runtime, Scope, TestClock, auth::Access,
    data::OutboxEntry, define::Service as _,
};
use cadre::{CancellationToken, jobs::ProcessOutcome};
use dispatch_next::*;
use http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use topcoat::router::{Body, RemoteAddr, response::Response};

const ORIGIN: &str = "http://127.0.0.1:4108";
const PORTAL: &str = "https://portal.dispatch.example";

fn now() -> Timestamp {
    "2026-03-05T12:00:00Z".parse().unwrap()
}

const CONFIG: &str = include_str!("../cadre.toml");

struct CarrierProbe(Scope);

impl Mountable for CarrierProbe {
    fn mount_into(self, builder: topcoat::router::RouterBuilder) -> topcoat::router::RouterBuilder {
        builder.mount(
            self.0
                .lit("carrier-probe")
                .get()
                .route(async |_: &Cx| -> Result<()> { Err(CarrierGatewayError.into()) })
                .protected(Guard::None, Access::Public)
                .format(Format::Json),
        )
    }
}

impl RouteTree for CarrierProbe {
    fn root_scope(&self) -> &Scope {
        &self.0
    }
}

async fn fixture(url: &str, clock: TestClock) -> Result<(Runtime, Provider, AuditSink)> {
    let config = ConfigDocument::from_toml_str_with_env(CONFIG, None, |_| None)?;
    let payments = Provider::boot(cadre::Config(config.require()?))?;
    let audit = AuditSink::boot(cadre::Config(config.require()?))?;
    let app = app()
        .test()
        .postgres(url)
        .config_document(config)
        .replace(payments.clone())
        .replace(audit.clone())
        .clock(clock)
        .open()
        .await?;
    Ok((app, payments, audit))
}

async fn seed(runtime_app: &Runtime) -> Result<()> {
    let source = test_config::for_runtime(runtime_app);
    let runtime = app()
        .runtime()
        .config_document(ConfigDocument::from_toml_str_with_env(
            &source,
            None,
            |_| None,
        )?)
        .database::<PrimaryDb>()
        .database::<AnalyticsDb>()
        .clock(TestClock::new(now()))
        .open()
        .await?;
    seed_demo(&runtime).await
}

fn request(method: &str, path: &str) -> http::request::Builder {
    Request::builder()
        .method(method)
        .uri(format!("{ORIGIN}{path}"))
        .extension(RemoteAddr("127.0.0.1:33777".parse().unwrap()))
}

fn cookie(response: &Response, name: &str) -> String {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok()?.split(';').next())
        .find(|pair| pair.starts_with(&format!("{name}=")))
        .expect("expected Set-Cookie")
        .to_owned()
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

fn attribute_after<'a>(html: &'a str, marker: &str) -> &'a str {
    html.split_once(marker)
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extension_hooks_report_rate_denials_and_correlated_gateway_errors() -> Result<()> {
    let clock = TestClock::new(now());
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, _, audit) = fixture(&pg.url, clock.clone()).await?;
    let probe = cadre::app!()
        .database::<PrimaryDb>(dispatch_next::PRIMARY_SCHEMA)
        .auth_managed::<DispatchIdentity>()
        .provide(audit.clone())
        .error_type::<dispatch_next::DispatchError>()
        .extend::<dispatch_next::DispatchHttp>()
        .routes_unchecked_with(|_| Ok(CarrierProbe(Scope::root())))
        .test()
        .postgres(&pg.url)
        .clock(clock.clone())
        .open()
        .await?;
    let router = app.router();
    let response = router
        .handle(request("GET", "/login").body(Body::empty())?)
        .await;
    let guest = cookie(&response, "cadre_dev_guest_csrf");
    let csrf = attribute_after(&body(response).await, "name=\"_csrf\" value=\"").to_owned();
    for _ in 0..5 {
        let response = router
            .handle(
                request("POST", "/login")
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header(header::COOKIE, &guest)
                    .body(Body::from(format!(
                        "email=invalid&password=example&_csrf={csrf}"
                    )))?,
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    let response = router
        .handle(
            request("POST", "/login")
                .header(header::ORIGIN, ORIGIN)
                .body(Body::empty())?,
        )
        .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(response.headers().contains_key(header::RETRY_AFTER));
    assert!(body(response).await.contains("Dispatch"));

    let response = probe
        .router()
        .handle(request("GET", "/carrier-probe").body(Body::empty())?)
        .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let correlation_id = response.headers()["x-correlation-id"].to_str()?.to_owned();
    let request_id = response.headers()["x-request-id"].to_str()?.to_owned();
    assert!(body(response).await.contains(&request_id));

    let events = audit.events();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.action == "rate_limit_check")
            .count(),
        6
    );
    assert!(events.iter().any(|event| event.detail["denied"] == true));
    assert!(
        events
            .iter()
            .any(|event| event.is_error && event.detail["correlation_id"] == correlation_id)
    );
    assert!(events.iter().all(|event| event.occurred_at == now()));

    clock.advance(SignedDuration::from_secs(12));
    let response = router
        .handle(
            request("POST", "/login")
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::COOKIE, &guest)
                .body(Body::from(format!(
                    "email=invalid&password=example&_csrf={csrf}"
                )))?,
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let recovered = audit.events().pop().unwrap();
    assert_eq!(recovered.action, "rate_limit_check");
    assert_eq!(recovered.detail["outcome"], "allowed");
    assert_eq!(recovered.occurred_at, clock.now_utc());

    let response = probe
        .router()
        .handle(request("GET", "/carrier-probe").body(Body::empty())?)
        .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let error = audit.events().pop().unwrap();
    assert_eq!(error.action, "http_server_error");
    assert_eq!(error.occurred_at, clock.now_utc());
    Ok(())
}

async fn drain(app: &Runtime) -> Result<()> {
    for _ in 0..50 {
        let mut idle = true;
        for worker in app.admissions() {
            match worker.process_one(CancellationToken::new()).await? {
                ProcessOutcome::Idle => {}
                ProcessOutcome::Acked { .. } => idle = false,
                outcome => panic!(
                    "Worker {outcome:?}: {:?}",
                    OutboxEntry::all().exec(&mut app.db()).await?
                ),
            }
        }
        if idle {
            return Ok(());
        }
    }
    panic!("worker failed to drain")
}
struct Browser<'a> {
    app: &'a Runtime,
    session: String,
    csrf: String,
    root: String,
}
impl<'a> Browser<'a> {
    async fn login(app: &'a Runtime, login: &str) -> Result<Self> {
        let router = app.router();
        let res = router
            .handle(request("GET", "/").body(Body::empty())?)
            .await;
        let guest = cookie(&res, "cadre_dev_guest_csrf");
        let html = body(res).await;
        assert!(html.contains("href=\"/app.css\""));
        let csrf = attribute_after(&html, "name=\"_csrf\" value=\"");
        let res=router.handle(request("POST","/login").header(header::ORIGIN,ORIGIN).header(header::COOKIE,guest).header(header::CONTENT_TYPE,"application/x-www-form-urlencoded").body(Body::from(format!("email={login}%40aster.example&password=dispatch-demo&_csrf={csrf}&next=https%3A%2F%2Fother.example")))?).await;
        assert_eq!(res.status(), 303, "{}", body(res).await);
        let session = cookie(&res, &app.profile().cookie_name("dispatch_next_session"));
        let root = res.headers()[header::LOCATION]
            .to_str()?
            .trim_end_matches("/orders")
            .to_owned();
        assert_eq!(root, "/orgs/1");
        let mut browser = Self {
            app,
            session,
            root,
            csrf: String::new(),
        };
        let html = browser.get("/orders").await?;
        browser.csrf = attribute_after(&html, "name=\"_csrf\" value=\"").to_owned();
        Ok(browser)
    }
    async fn get(&self, path: &str) -> Result<String> {
        let res = self
            .app
            .router()
            .handle(
                request("GET", &format!("{}{path}", self.root))
                    .header(header::COOKIE, &self.session)
                    .body(Body::empty())?,
            )
            .await;
        assert_eq!(res.status(), 200, "{path} · {}", body(res).await);
        Ok(body(res).await)
    }
    async fn post(&self, path: &str, data: &str) -> Result<Response> {
        Ok(self
            .app
            .router()
            .handle(
                request("POST", &format!("{}{path}", self.root))
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::COOKIE, &self.session)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(format!("_csrf={}&{data}", self.csrf)))?,
            )
            .await)
    }
    async fn submit(&self, path: &str, data: &str) -> Result<String> {
        let res = self.post(path, data).await?;
        assert_eq!(res.status(), 303, "{path} · {}", body(res).await);
        Ok(res.headers()[header::LOCATION]
            .to_str()?
            .trim_start_matches(&self.root)
            .to_owned())
    }
}

const ORDER: &str = "reference=BOX99&destination=22+Rue+Neuve%2C+Lyon&grams=400&length_cm=25&width_cm=22&height_cm=12";
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desk_journey_timeout_tracking_and_settlement() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let clock = TestClock::new(now());
    let (app, provider, _) = fixture(&pg.url, clock.clone()).await?;
    seed(&app).await?;
    seed(&app).await?;
    let css = app
        .router()
        .handle(request("GET", "/app.css").body(Body::empty())?)
        .await;
    assert!(
        css.headers()[header::CONTENT_TYPE]
            .to_str()?
            .contains("text/css")
    );
    assert!(body(css).await.contains(".paper"));
    let b = Browser::login(&app, "admin").await?;
    for path in ["/orders", "/admin", "/shipments", "/invoices", "/ops"] {
        b.get(path).await?;
    }
    let html = b.get("/orders").await?;
    assert!(html.contains("rel=\"next\""));
    b.get(
        &attribute_after(&html, "rel=\"next\" href=\"")
            .replace("&amp;", "&")
            .replace(&b.root, ""),
    )
    .await?;
    b.submit("/admin/settings", "carrier=true&payments=false")
        .await?;
    let invalid = b
        .post("/orders", &ORDER.replace("grams=400", "grams=0"))
        .await?;
    assert_eq!(invalid.status(), 303);
    let flash = cookie(&invalid, &app.profile().cookie_name("cadre_flash"));
    let flashed = body(
        app.router()
            .handle(
                request("GET", "/orgs/1/orders")
                    .header(header::COOKIE, format!("{}; {flash}", b.session))
                    .body(Body::empty())?,
            )
            .await,
    )
    .await;
    assert!(flashed.contains("BOX99") && flashed.contains("grams ·"));
    let path = b.submit("/orders", ORDER).await?;
    let detail = b.get(&path).await?;
    let quote = attribute_after(&detail, "name=\"quote_id\" value=\"");
    let data = format!("quote_id={quote}");
    let buy = format!("{path}/buy");
    clock.advance(SignedDuration::from_mins(15));
    assert_eq!(b.post(&buy, &data).await?.status(), 409);
    b.submit(&format!("{path}/parcel/1"), ORDER).await?;
    let detail = b.get(&path).await?;
    let quote = attribute_after(&detail, "name=\"quote_id\" value=\"");
    let data = format!("quote_id={quote}");
    let (first, second) = tokio::join!(b.post(&buy, &data), b.post(&buy, &data));
    let mut codes = [first?.status().as_u16(), second?.status().as_u16()];
    codes.sort();
    assert_eq!(codes, [303, 409]);
    drain(&app).await?;
    let mut db = app.db();
    let pending = Operation::filter(Operation::fields().state().eq(OperationState::Pending))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    assert!(b.get("/ops").await?.contains("awaiting confirmation"));
    let op = format!("operation={}", pending.operation);
    b.submit("/ops/replay", &op).await?;
    b.submit("/ops/replay", &op).await?;
    drain(&app).await?;
    assert_eq!(
        ProviderReceipt::filter(ProviderReceipt::fields().operation().eq(&pending.operation))
            .count()
            .exec(&mut db)
            .await?,
        1
    );
    let s = Shipment::filter(Shipment::fields().reference().eq("BOX99"))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    let path = format!("/shipments/{}", s.id);
    b.get(&format!("{path}/label")).await?;
    b.submit(&format!("{path}/pickup"), "").await?;
    for stage in ["Collected", "InTransit", "Delivered"] {
        b.submit(&format!("{path}/advance"), &format!("stage={stage}"))
            .await?;
    }
    assert_eq!(b.post(&format!("{path}/cancel"), "").await?.status(), 409);
    let payload =
        serde_json::json!({"tenant":1,"shipment":s.id,"stage":"Collected","event":"late"})
            .to_string();
    let ts = clock.now_utc().as_second();
    for ok in [false, true, true] {
        let signed = if ok { payload.as_bytes() } else { b"bad" };
        let res = app
            .router()
            .handle(
                request("POST", "/hooks/carrier")
                    .header("x-webhook-timestamp", ts)
                    .header(
                        "x-webhook-signature",
                        format!("sha256={}", provider.carrier().sign(ts, signed)),
                    )
                    .body(Body::from(payload.clone()))?,
            )
            .await;
        assert_eq!(
            res.status(),
            if ok { 200 } else { 401 },
            "{}",
            body(res).await
        );
    }
    assert_eq!(
        Observation::filter(Observation::fields().event().eq("hook-late"))
            .count()
            .exec(&mut db)
            .await?,
        1
    );
    let public = body(
        app.router()
            .handle(request("GET", &format!("/track/{}", s.tracking_number)).body(Body::empty())?)
            .await,
    )
    .await;
    assert!(public.contains("Delivered") && public.contains("late update"));
    for secret in ["Rue Neuve", "BOX99", "Aster", "€"] {
        assert!(!public.contains(secret))
    }
    let mut analytics = app.db_for::<AnalyticsDb>()?;
    let t = s.tenant_id;
    let count = Settlement::filter(Settlement::fields().tenant_id().eq(t))
        .count()
        .exec(&mut analytics)
        .await?;
    Settlement::filter(Settlement::fields().tenant_id().eq(t))
        .delete()
        .exec(&mut analytics)
        .await?;
    for _ in 0..2 {
        b.submit("/ops/rebuild", "").await?;
        drain(&app).await?;
    }
    assert_eq!(
        Settlement::filter(Settlement::fields().tenant_id().eq(t))
            .count()
            .exec(&mut analytics)
            .await?,
        count
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_permissions_idempotency_and_refund_cap() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, provider, _) = fixture(&pg.url, TestClock::new(now())).await?;
    seed(&app).await?;
    let mut db = app.db();
    let user = Account::filter(Account::fields().email().eq("finance@aster.example"))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    let t = TenantId::try_from(1)?;
    let key = DispatchAuth::new(db.raw().unwrap(), DispatchIdentity)
        .issue_api_key(
            &user,
            &DispatchScopes {
                billing_refund: true,
                orders_read: true,
                ..Default::default()
            },
            BearerLabel::new("refunds")?,
            Some(t),
            None,
            now(),
        )
        .await?
        .token;
    let b = Browser::login(&app, "admin").await?;
    let client = b
        .post("/admin/client", "label=packing&scope=Shipping")
        .await?;
    assert_eq!(client.status(), 200, "{}", body(client).await);
    let token = body(client)
        .await
        .split_once("once.\n")
        .unwrap()
        .1
        .split('<')
        .next()
        .unwrap()
        .to_owned();
    let router = app.router();
    let api = |token: &str, path: &str, id: &str, payload: &str| {
        router.handle(
            request("POST", &format!("/api/v1/orgs/{path}"))
                .header(header::ORIGIN, PORTAL)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header("idempotency-key", id)
                .body(Body::from(payload.to_owned()))
                .unwrap(),
        )
    };
    let order = r#"{"reference":"WEB-71","destination":"22 Rue Verte, Lyon","grams":950,"length_cm":45,"width_cm":15,"height_cm":30}"#;
    assert_eq!(api(&key, "1/orders", "ship", order).await.status(), 403);
    assert!(
        !api(&token, "2/orders", "ship", order)
            .await
            .status()
            .is_success()
    );
    let import = api(&token, "1/orders", "ship", order).await;
    assert_eq!(import.status(), 201, "{}", body(import).await);
    let offer: Value = serde_json::from_str(&body(import).await)?;
    assert_eq!(offer["quotes"].as_array().unwrap().len(), 2);
    let replay: Value =
        serde_json::from_str(&body(api(&token, "1/orders", "ship", order).await).await)?;
    assert_eq!(offer, replay);
    let id = offer["order_id"].as_i64().unwrap();
    let path = format!("1/orders/{id}/buy");
    let choice = serde_json::json!({"quote_id":offer["quotes"][0]["quote_id"]}).to_string();
    assert_eq!(
        api(&token, "1/orders/8/buy", "foreign", &choice)
            .await
            .status(),
        404
    );
    assert_eq!(api(&token, &path, "ship", &choice).await.status(), 202);
    drain(&app).await?;
    let res = router
        .handle(
            request("GET", &format!("/api/v1/orgs/1/orders/{id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())?,
        )
        .await;
    assert!(body(res).await.contains("Labeled"));
    b.submit("/admin/settings", "carrier=false&payments=true")
        .await?;
    let path = "1/invoices/1/refunds";
    let data = r#"{"amount_cents":400,"reason":"Service adjustment"}"#;
    assert_eq!(api(&token, path, "r", data).await.status(), 403);
    assert_eq!(
        api(&key, "1/invoices/6/refunds", "r", data).await.status(),
        404
    );
    let (res, repeat) = tokio::join!(api(&key, path, "r", data), api(&key, path, "r", data));
    assert_eq!(res.status(), 202, "{}", body(res).await);
    let first = body(res).await;
    assert_eq!(repeat.status(), 202);
    assert_eq!(body(repeat).await, first);
    assert_eq!(Refund::all().count().exec(&mut db).await?, 1);
    assert_eq!(api(&key, path, "r2", data).await.status(), 409);
    assert_eq!(
        api(&key, path, "r", &data.replace("400", "100"))
            .await
            .status(),
        409
    );
    drain(&app).await?;
    let callback=serde_json::json!({"tenant":1,"operation":serde_json::from_str::<Value>(&first)?["operation"]}).to_string();
    let ts = now().as_second();
    for _ in 0..2 {
        let signed = provider.payments().sign(ts, callback.as_bytes());
        let res = router
            .handle(
                request("POST", "/hooks/payments")
                    .header("x-webhook-timestamp", ts)
                    .header("x-webhook-signature", format!("sha256={signed}"))
                    .body(Body::from(callback.clone()))?,
            )
            .await;
        assert_eq!(res.status(), 200, "{}", body(res).await);
    }
    drain(&app).await?;
    assert_eq!(
        Ledger::filter(Ledger::fields().cents().eq(-400))
            .count()
            .exec(&mut db)
            .await?,
        1
    );
    assert_eq!(body(api(&key, path, "r", data).await).await, first);
    let pending = api(&key, "1/invoices/2/refunds", "r3", data).await;
    assert_eq!(pending.status(), 202);
    let key_id = serde_json::from_str::<Value>(&body(pending).await)?["operation"]
        .as_str()
        .unwrap()
        .to_string();
    b.submit("/admin/member", &format!("account={}&role=Viewer", user.id))
        .await?;
    assert_eq!(api(&key, path, "r", data).await.status(), 403);
    let result = app
        .admission()
        .unwrap()
        .process_one(CancellationToken::new())
        .await?;
    assert!(
        matches!(result, ProcessOutcome::DeadLettered { .. }),
        "{result:?}"
    );
    assert!(
        ProviderReceipt::filter(ProviderReceipt::fields().operation().eq(&key_id))
            .first()
            .exec(&mut db)
            .await?
            .is_none()
    );
    assert!(b.get("/ops").await?.contains("Dead"));
    b.submit("/ops/replay", &format!("operation={key_id}"))
        .await?;
    drain(&app).await?;
    b.submit("/ops/replay", &format!("operation={key_id}"))
        .await?;
    drain(&app).await?;
    assert_eq!(Refund::all().count().exec(&mut db).await?, 2);
    let viewer = Browser::login(&app, "viewer").await?;
    assert_eq!(viewer.post("/orders", ORDER).await?.status(), 403);
    assert_eq!(viewer.post("/shipments/4/cancel", "").await?.status(), 403);
    assert_eq!(
        viewer
            .post("/admin/settings", "carrier=true&payments=true")
            .await?
            .status(),
        403
    );
    let tenant = Tenant::filter(Tenant::fields().id().eq(t))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    assert!(!tenant.carrier_timeout);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancellation_race_void_credit_and_reconciliation_sweep() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let clock = TestClock::new(now());
    let (app, _, _) = fixture(&pg.url, clock.clone()).await?;
    seed(&app).await?;
    let b = Browser::login(&app, "admin").await?;
    let mut db = app.db();
    b.submit("/admin/settings", "carrier=false&payments=true")
        .await?;
    b.submit("/shipments/4/pickup", "").await?;
    let (cancel, collect) = tokio::join!(
        b.post("/shipments/4/cancel", ""),
        b.post("/shipments/4/advance", "stage=Collected")
    );
    assert_eq!(collect?.status(), 303);
    let status = cancel?.status();
    let s = Shipment::filter(Shipment::fields().id().eq(ShipmentId::try_from(4)?))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    match s.status {
        ShipmentStatus::Cancelled => assert_eq!(status, 303),
        ShipmentStatus::Collected => assert_eq!(status, 409),
        _ => panic!("invalid state"),
    }
    b.submit("/invoices/5/charge", "").await?;
    drain(&app).await?;
    b.submit("/shipments/5/cancel", "").await?;
    let runner = app.routine_runner().unwrap();
    for _ in 0..2 {
        runner
            .seed_cursor("dispatch.reconcile", clock.now_utc())
            .await?;
        clock.advance(SignedDuration::from_mins(6));
        runner.tick_once().await?;
        drain(&app).await?;
    }
    let invoice = Invoice::filter(Invoice::fields().id().eq(InvoiceId::try_from(5)?))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    assert_eq!(invoice.status, InvoiceStatus::Refunded);
    let amounts = Ledger::filter(Ledger::fields().invoice_id().eq(invoice.id))
        .select(Ledger::fields().cents())
        .exec(&mut db)
        .await?;
    assert_eq!(amounts.len(), 2);
    assert_eq!(amounts.into_iter().sum::<i64>(), 0);
    assert!(b.get("/invoices").await?.contains("Carrier void"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn void_before_delivery_suppresses_charge() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, _, _) = fixture(&pg.url, TestClock::new(now())).await?;
    seed(&app).await?;
    let b = Browser::login(&app, "admin").await?;
    b.submit("/admin/settings", "carrier=false&payments=true")
        .await?;
    b.submit("/invoices/5/charge", "").await?;
    b.submit("/shipments/5/cancel", "").await?;
    let mut db = app.db();
    let shipment = Shipment::filter(Shipment::fields().id().eq(ShipmentId::try_from(5)?))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    assert_eq!(shipment.status, ShipmentStatus::Cancelled);
    let count =
        || ProviderReceipt::filter(ProviderReceipt::fields().operation().eq("charge-1-5")).count();
    assert_eq!(count().exec(&mut db).await?, 0);
    drain(&app).await?;
    let after = count().exec(&mut db).await?;
    assert_eq!(after, 0);
    let operation = Operation::filter(Operation::fields().operation().eq("charge-1-5"))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    assert_eq!(operation.state, OperationState::Suppressed);
    assert_eq!(
        b.post("/ops/replay", "operation=charge-1-5")
            .await?
            .status(),
        409
    );
    assert!(
        b.get("/invoices")
            .await?
            .contains("Charge stopped before acceptance")
    );
    assert_eq!(
        Ledger::filter(Ledger::fields().invoice_id().eq(InvoiceId::try_from(5)?))
            .count()
            .exec(&mut db)
            .await?,
        0
    );
    assert_eq!(
        Refund::filter(Refund::fields().invoice_id().eq(InvoiceId::try_from(5)?))
            .count()
            .exec(&mut db)
            .await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn accepted_charge_then_void_before_confirmation() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, _, _) = fixture(&pg.url, TestClock::new(now())).await?;
    seed(&app).await?;
    let b = Browser::login(&app, "admin").await?;
    b.submit("/admin/settings", "carrier=false&payments=true")
        .await?;
    b.submit("/invoices/5/charge", "").await?;
    drain(&app).await?;
    let mut db = app.db();
    let id = InvoiceId::try_from(5)?;
    let amounts =
        || Ledger::filter(Ledger::fields().invoice_id().eq(id)).select(Ledger::fields().cents());
    assert!(amounts().exec(&mut db).await?.is_empty());
    assert_eq!(
        ProviderReceipt::filter(ProviderReceipt::fields().operation().eq("charge-1-5"))
            .count()
            .exec(&mut db)
            .await?,
        1
    );
    b.submit("/shipments/5/cancel", "").await?;
    for op in ["charge-1-5", "charge-1-5", "credit-1-5", "credit-1-5"] {
        b.submit("/ops/replay", &format!("operation={op}")).await?;
        drain(&app).await?;
    }
    let mut legs = amounts().exec(&mut db).await?;
    legs.sort();
    assert_eq!(legs.len(), 2);
    assert!(legs[0] < 0 && legs[0] == -legs[1]);
    Ok(())
}

#[tokio::test]
async fn upgrade_preserves_pending_and_applied_operations() -> Result<()> {
    use toasty::{sql, stmt::Value};
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let config = cadre::DatabaseConfig {
        url: Some(pg.url.clone().into()),
        ..Default::default()
    };
    let mut db =
        cadre::connect_database(cadre::Driver::Postgres, &config, toasty::ModelSet::new()).await?;
    let mut tx = db.transaction().await?;
    sql::statement("CREATE SCHEMA dispatch_upgrade")
        .exec(&mut tx)
        .await?;
    sql::statement("SET LOCAL search_path TO dispatch_upgrade")
        .exec(&mut tx)
        .await?;
    let files = PRIMARY_SCHEMA.migrations();
    for (index, migration) in files.migrations()[..2].iter().enumerate() {
        for statement in migration
            .sql()
            .split("-- #[toasty::breakpoint]")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sql::statement(statement).exec(&mut tx).await?;
        }
        if index == 0 {
            sql::statement("INSERT INTO tenants VALUES (1, 'merchant', false, false)")
                .exec(&mut tx)
                .await?;
            sql::statement("INSERT INTO operations (tenant_id, operation, kind, job_id, applied, timeout, created_at) VALUES
            (1, 'one', 'Charge', 1, false, false, '2026-03-05T12:00:00Z'),
            (1, 'two', 'Refund', 2, true, true, '2026-03-05T12:00:00Z')").exec(&mut tx).await?;
        }
    }
    let rows = sql::query("SELECT operation, state::text FROM operations ORDER BY job_id")
        .exec(&mut tx)
        .await?;
    assert!(
        matches!(&rows[..],[Value::Record(a),Value::Record(b)] if a[..]==[Value::from("one"),Value::from("pending")] && b[..]==[Value::from("two"),Value::from("applied")])
    );
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn delegation_follows_the_live_actor_after_key_revocation() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, _, _) = fixture(&pg.url, TestClock::new(now())).await?;
    seed(&app).await?;
    let admin = Browser::login(&app, "admin").await?;
    admin
        .submit("/admin/settings", "carrier=false&payments=true")
        .await?;
    let mut db = app.db();
    let user = Account::filter(Account::fields().email().eq("finance@aster.example"))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    let auth = DispatchAuth::new(db.raw().unwrap(), DispatchIdentity);
    let key = auth
        .issue_api_key(
            &user,
            &DispatchScopes {
                billing_refund: true,
                ..Default::default()
            },
            BearerLabel::new("refund")?,
            Some(TenantId::try_from(1)?),
            None,
            now(),
        )
        .await?
        .token;
    let router = app.router();
    let reserve = |token: &str, id| {
        router.handle(
            request("POST", &format!("/api/v1/orgs/1/invoices/{id}/refunds"))
                .header(header::ORIGIN, PORTAL)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header("idempotency-key", format!("refund-{id}"))
                .body(Body::from(
                    r#"{"amount_cents":100,"reason":"Service adjustment"}"#,
                ))
                .unwrap(),
        )
    };
    let first = reserve(&key, 1).await;
    assert_eq!(first.status(), 202);
    let response: Value = serde_json::from_str(&body(first).await)?;
    let op = response["operation"].as_str().unwrap();
    assert_eq!(reserve(&key, 2).await.status(), 202);
    assert!(
        auth.revoke_bearer(&mut db, &cadre::auth::BearerHash::from_raw(&key), now())
            .await?
    );
    assert_eq!(reserve(&key, 1).await.status(), 401);
    let receipts = || ProviderReceipt::all().count();
    let before = receipts().exec(&mut db).await?;
    app.admission()
        .unwrap()
        .process_one(CancellationToken::new())
        .await?;
    assert_eq!(receipts().exec(&mut db).await?, before + 1);
    Account::filter(Account::fields().id().eq(user.id))
        .update()
        .disabled_at(now())
        .exec(&mut db)
        .await?;
    let outcome = app
        .admission()
        .unwrap()
        .process_one(CancellationToken::new())
        .await?;
    assert!(
        matches!(outcome, ProcessOutcome::DeadLettered { .. }),
        "{outcome:?}"
    );
    drain(&app).await?;
    assert_eq!(receipts().exec(&mut db).await?, before + 1);

    // Reconcile an accepted refund even though the original actor is now disabled.
    let entries = || Ledger::filter(Ledger::fields().operation().eq(op)).count();
    assert_eq!(entries().exec(&mut db).await?, 0);
    for _ in 0..2 {
        admin
            .submit("/ops/replay", &format!("operation={op}"))
            .await?;
        drain(&app).await?;
    }
    assert_eq!(entries().exec(&mut db).await?, 1);
    assert_eq!(receipts().exec(&mut db).await?, before + 1);

    // Independent credentials must not retrieve another actor's receipt.
    let owner = Account::filter(Account::fields().email().eq("admin@aster.example"))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    let other = auth
        .issue_api_key(
            &owner,
            &DispatchScopes {
                billing_refund: true,
                ..Default::default()
            },
            BearerLabel::new("other")?,
            Some(TenantId::try_from(1)?),
            None,
            now(),
        )
        .await?
        .token;
    let second = reserve(&other, 1).await;
    assert_eq!(second.status(), 202);
    let other_response: Value = serde_json::from_str(&body(second).await)?;
    assert_ne!(other_response["operation"].as_str().unwrap(), op);
    assert_eq!(Refund::all().count().exec(&mut db).await?, 3);
    Ok(())
}
