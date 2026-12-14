mod support;
#[path = "support/config.rs"]
mod test_config;

use cadre::{BearerLabel, PrimaryDb};
use cadre::{
    BindingFormatExt, BindingPolicyExt, Clock, ConfigDocument, Cx, Format, Guard, Mountable,
    Result, RouteTree, RouterBuilderExt, Runtime, Scope, TestClock, auth::Access,
    data::OutboxEntry, define::Service as _,
};
use dispatch::{
    Account, AnalyticsDb, AuditSink, CarrierGatewayError, DailyMetric, DispatchAuth,
    DispatchIdentity, DispatchScopes, Invoice, PaymentGateway, Shipment, Tenant, app, seed_demo,
};
use http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use topcoat::router::{Body, RemoteAddr, response::Response};

const ORIGIN: &str = "http://127.0.0.1:4000";
const PORTAL: &str = "https://portal.dispatch.example";

fn now() -> Timestamp {
    "2026-03-05T12:00:00Z".parse().unwrap()
}

const CONFIG: &str = include_str!("../cadre.toml");

#[test]
fn tenant_routes_mount_every_endpoint_under_a_custom_prefix() {
    let root = Scope::root();
    let tenant = root.lit("clients").param::<dispatch::TenantId>("tenant_id");
    let routes = dispatch::routes::TenantsRoutes::under(&tenant);
    let router =
        cadre::TypedMountable::mount_into_builder(routes, topcoat::router::Router::builder())
            .build();
    root.assert_all_mounted(&router);
}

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

async fn fixture(url: &str, clock: TestClock) -> Result<(Runtime, PaymentGateway, AuditSink)> {
    let config = ConfigDocument::from_toml_str_with_env(CONFIG, None, |_| None)?;
    let payments = PaymentGateway::boot(cadre::Config(config.require()?))?;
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

#[tokio::test]
async fn seeded_browser_flow_handles_guest_csrf_flash_cursors_and_signed_labels() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, _, _) = fixture(&pg.url, TestClock::new(now())).await?;
    seed(&app).await?;
    seed(&app).await?;

    let mut db = app.db();
    let tenant = Tenant::all().first().exec(&mut db).await?.unwrap();
    assert_eq!(Shipment::all().count().exec(&mut db).await?, 1);
    assert_eq!(Invoice::all().count().exec(&mut db).await?, 1);
    assert_eq!(
        DailyMetric::all()
            .count()
            .exec(&mut app.db_for::<AnalyticsDb>()?)
            .await?,
        1
    );

    let router = app.router();
    for path in ["/livez", "/readyz"] {
        let response = router
            .handle(request("GET", path).body(Body::empty())?)
            .await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    let index = format!("/tenants/{}/shipments", tenant.id);
    let response = router
        .handle(request("GET", &index).body(Body::empty())?)
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::LOCATION], "/login");

    let response = router
        .handle(request("GET", "/login").body(Body::empty())?)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let guest = cookie(&response, "cadre_dev_guest_csrf");
    let html = body(response).await;
    let csrf = attribute_after(&html, "name=\"_csrf\" value=\"");
    let response = router
        .handle(request("POST", "/login")
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, guest)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!("email=admin%40dispatch.example&password=dispatch-demo&_csrf={csrf}&next=https%3A%2F%2Fother.example")))?)
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::LOCATION], index);
    let session = cookie(&response, &app.profile().cookie_name("dispatch_session"));

    let response = router
        .handle(
            request("GET", &index)
                .header(header::COOKIE, &session)
                .body(Body::empty())?,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = body(response).await;
    let csrf = attribute_after(&html, "name=\"_csrf\" value=\"");
    let submit = |reference, score| {
        request("POST", &index)
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, &session)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!(
                "reference={reference}&risk_score={score}&_csrf={csrf}"
            )))
    };
    let response = router.handle(submit("BLOCKED", "100")?).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let flash = cookie(&response, &app.profile().cookie_name("cadre_flash"));
    let response = router
        .handle(
            request("GET", &index)
                .header(header::COOKIE, format!("{session}; {flash}"))
                .body(Body::empty())?,
        )
        .await;
    assert!(
        body(response)
            .await
            .contains("Shipment declined by fraud policy")
    );
    assert_eq!(Shipment::all().count().exec(&mut db).await?, 1);

    let response = router.handle(submit("BROWSER-SHIPMENT", "")?).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let flash = cookie(&response, &app.profile().cookie_name("cadre_flash"));
    let response = router
        .handle(
            request("GET", &format!("{index}?per_page=1"))
                .header(header::COOKIE, format!("{session}; {flash}"))
                .body(Body::empty())?,
        )
        .await;
    let html = body(response).await;
    assert!(html.contains("Shipment created."));
    assert!(html.contains("BROWSER-SHIPMENT"));
    let next = attribute_after(&html, "rel=\"next\" href=\"").replace("&amp;", "&");
    let response = router
        .handle(
            request("GET", &next)
                .header(header::COOKIE, &session)
                .body(Body::empty())?,
        )
        .await;
    let html = body(response).await;
    assert!(html.contains("DEMO-SHIPMENT"));
    let label = attribute_after(&html, "href=\"").replace("&amp;", "&");
    let response = router
        .handle(request("GET", &label).body(Body::empty())?)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body(response).await.contains("DSP-DEMO"));
    let unsigned = label.split_once('?').unwrap().0;
    let response = router
        .handle(request("GET", unsigned).body(Body::empty())?)
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = router
        .handle(request("GET", "/tenants/0/shipments").body(Body::empty())?)
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let mut account = Account::all().first().exec(&mut db).await?.unwrap();
    account
        .update()
        .disabled_at(Some(now()))
        .exec(&mut db)
        .await?;
    let denied = router
        .handle(
            request("GET", &index)
                .header(header::COOKIE, &session)
                .body(Body::empty())?,
        )
        .await;
    assert_eq!(denied.status(), StatusCode::SEE_OTHER);
    assert_eq!(denied.headers()[header::LOCATION], "/login");
    account
        .update()
        .disabled_at(None::<Timestamp>)
        .exec(&mut db)
        .await?;

    let response = router
        .handle(
            request("POST", "/logout")
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, &session)
                .header("x-csrf-token", csrf)
                .body(Body::empty())?,
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let response = router
        .handle(
            request("GET", &index)
                .header(header::COOKIE, &session)
                .body(Body::empty())?,
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    Ok(())
}

#[tokio::test]
async fn bearer_routes_enforce_policies_and_enqueue_once_per_idempotency_scope() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, payments, _) = fixture(&pg.url, TestClock::new(now())).await?;
    seed(&app).await?;
    let mut db = app.db();
    let tenant = Tenant::all().first().exec(&mut db).await?.unwrap();
    let owner = Account::all().first().exec(&mut db).await?.unwrap();
    let invoice = Invoice::all().first().exec(&mut db).await?.unwrap();
    let token = DispatchAuth::new(db.raw().unwrap(), DispatchIdentity)
        .issue_api_key(
            &owner,
            &DispatchScopes {
                shipments_write: true,
                billing_refund: true,
                analytics_read: true,
            },
            BearerLabel::new("http test")?,
            Some(tenant.id),
            None,
            now(),
        )
        .await?
        .token;
    let router = app.router();
    let root = format!("/api/v1/tenants/{}", tenant.id);
    let shipments = format!("{root}/shipments");
    let refunds = format!("{root}/invoices/{}/refunds", invoice.id);

    for path in [&shipments, &refunds] {
        let response = router
            .handle(
                request("OPTIONS", path)
                    .header(header::ORIGIN, PORTAL)
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                    .header(
                        header::ACCESS_CONTROL_REQUEST_HEADERS,
                        "authorization,content-type,idempotency-key",
                    )
                    .body(Body::empty())?,
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
            PORTAL
        );
        assert_eq!(response.headers()[header::ACCESS_CONTROL_MAX_AGE], "600");
    }
    let post = |path, key| {
        request("POST", path)
            .header(header::ORIGIN, PORTAL)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header("idempotency-key", key)
    };
    let oversized = post(&shipments, "oversized").body(Body::from(" ".repeat(32 * 1024 + 1)))?;
    assert_eq!(
        router.handle(oversized).await.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );

    let payload = r#"{"reference":"API-SHIPMENT","risk_score":4}"#;
    let response = router
        .handle(post(&shipments, "same-key").body(Body::from(payload))?)
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let first = body(response).await;
    let response = router
        .handle(post(&shipments, "same-key").body(Body::from(payload))?)
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(body(response).await, first);

    let response = router
        .handle(post(&shipments, "same-key").body(Body::from(r#"{"reference":"DIFFERENT"}"#))?)
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let response = router
        .handle(
            post(&shipments, "fraud")
                .body(Body::from(r#"{"reference":"FRAUD","risk_score":100}"#))?,
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(body(response).await.contains("fraud_blocked"));

    for _ in 0..2 {
        let response = router
            .handle(post(&refunds, "same-key").body(Body::from("{}"))?)
            .await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }

    let response = router
        .handle(
            request("GET", &format!("{root}/analytics"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())?,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let metrics: Value = serde_json::from_str(&body(response).await)?;
    assert_eq!(metrics[0]["shipment_count"], 1);

    let payload = format!(r#"{{"invoice_id":{}}}"#, invoice.id);
    let verifier = payments.webhook_verifier();
    let timestamp = now().as_second();
    let webhook = |signature: String| {
        request("POST", "/webhooks/payments")
            .header(header::ORIGIN, "https://payments.example")
            .header("x-webhook-timestamp", timestamp)
            .header("x-webhook-signature", format!("sha256={signature}"))
            .body(Body::from(payload.clone()))
    };
    let response = router
        .handle(webhook(verifier.sign(timestamp, b"other"))?)
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    for _ in 0..2 {
        let response = router
            .handle(webhook(verifier.sign(timestamp, payload.as_bytes()))?)
            .await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }

    let outbox = OutboxEntry::all().exec(&mut db).await?;
    assert_eq!(outbox.len(), 3);
    let refund = outbox
        .iter()
        .find(|row| row.job_name == "dispatch.issue_refund")
        .unwrap();
    assert_eq!(
        serde_json::from_str::<cadre::ActorId>(refund.delegated_actor_json.as_deref().unwrap())?,
        cadre::ActorId::from_display(owner.id)
    );
    assert!(
        outbox
            .iter()
            .any(|row| row.job_name == "dispatch.process_payment_webhook" && row.job_version == 2)
    );
    assert_eq!(
        outbox
            .iter()
            .filter(|row| row.job_name == "dispatch.process_payment_webhook")
            .count(),
        1
    );
    assert!(
        outbox.iter().any(
            |entry| entry.job_name == "dispatch.issue_refund" && entry.auth_kind == "delegated"
        )
    );
    assert_eq!(Shipment::all().count().exec(&mut db).await?, 2);
    Ok(())
}

#[tokio::test]
async fn extension_hooks_report_rate_denials_and_correlated_gateway_errors() -> Result<()> {
    let clock = TestClock::new(now());
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, _, audit) = fixture(&pg.url, clock.clone()).await?;
    let probe = cadre::app!()
        .database::<PrimaryDb>(dispatch::PRIMARY_SCHEMA)
        .auth_managed::<DispatchIdentity>()
        .provide(audit.clone())
        .error_type::<dispatch::DispatchError>()
        .extend::<dispatch::DispatchHttp>()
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

#[tokio::test]
async fn refund_replay_after_invoice_changes() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, _, _) = fixture(&pg.url, TestClock::new(now())).await?;
    seed(&app).await?;
    let mut db = app.db();
    let tenant = Tenant::all().first().exec(&mut db).await?.unwrap();
    let owner = Account::all().first().exec(&mut db).await?.unwrap();
    let invoice = Invoice::all().first().exec(&mut db).await?.unwrap();
    let token = DispatchAuth::new(db.raw().unwrap(), DispatchIdentity)
        .issue_api_key(
            &owner,
            &DispatchScopes {
                shipments_write: false,
                billing_refund: true,
                analytics_read: false,
            },
            BearerLabel::new("http test")?,
            Some(tenant.id),
            None,
            now(),
        )
        .await?
        .token;
    let router = app.router();
    let root = format!("/api/v1/tenants/{}", tenant.id);
    let refunds = format!("{root}/invoices/{}/refunds", invoice.id);
    let submit = |key: &'static str, data: &'static str| {
        router.handle(
            request("POST", &refunds)
                .header(header::ORIGIN, PORTAL)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header("idempotency-key", key)
                .body(Body::from(data))
                .unwrap(),
        )
    };
    let first = submit("one", "{}").await;
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    let receipt = body(first).await;
    Invoice::filter(Invoice::fields().id().eq(invoice.id))
        .update()
        .status(dispatch::InvoiceStatus::Refunded)
        .exec(&mut db)
        .await?;
    let replay = submit("one", "{}").await;
    assert_eq!(replay.status(), StatusCode::ACCEPTED);
    assert_eq!(body(replay).await, receipt);
    let conflict = submit("one", r#"{"reason":"changed"}"#).await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert!(body(conflict).await.contains("idempotency_conflict"));
    let fresh = submit("two", "{}").await;
    assert_eq!(fresh.status(), StatusCode::CONFLICT);
    assert!(body(fresh).await.contains("invoice_not_refundable"));
    dispatch::Membership::filter(dispatch::Membership::fields().account_id().eq(owner.id))
        .filter(dispatch::Membership::fields().tenant_id().eq(tenant.id))
        .update()
        .role(dispatch::Role::Viewer)
        .exec(&mut db)
        .await?;
    let denied = submit("one", "{}").await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        OutboxEntry::all()
            .exec(&mut db)
            .await?
            .iter()
            .filter(|e| e.job_name == "dispatch.issue_refund")
            .count(),
        1
    );
    Ok(())
}
