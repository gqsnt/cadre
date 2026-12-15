#[path = "../../support/postgres.rs"]
mod support;
use cadre::{
    CancellationToken, Clock, ConfigDocument, DatabaseConfig, Result, Runtime, TestClock,
    jobs::ProcessOutcome,
};
use http::{Request, header};
use http_body_util::BodyExt;
use jiff::SignedDuration;
use onsale::models::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use topcoat::router::Body;

const ORIGIN: &str = "http://127.0.0.1:4105";
const CONFIG: &str = include_str!("../cadre.toml");

#[tokio::test]
async fn migrations_match_models() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let config = DatabaseConfig {
        url: Some(pg.url.clone().into()),
        ..Default::default()
    };
    for (schema, main) in [(MAIN, true), (ANALYTICS, false)] {
        cadre::verify_schema_matches_migrations(&schema, &config, main).await?;
    }
    Ok(())
}

#[derive(Default)]
struct Browser {
    cookies: BTreeMap<String, String>,
    csrf: String,
}
impl Browser {
    async fn request(
        &mut self,
        app: &Runtime,
        path: &str,
        data: Option<&str>,
    ) -> (u16, String, String) {
        let builder = if let Some(form) = data {
            Request::post(format!("{ORIGIN}{path}"))
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("{form}&_csrf={}", self.csrf)))
        } else {
            Request::get(format!("{ORIGIN}{path}")).body(Body::empty())
        };
        let mut req = builder.unwrap();
        let cookies = self
            .cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        if !cookies.is_empty() {
            req.headers_mut()
                .insert(header::COOKIE, cookies.parse().unwrap());
        }
        let res = app.router().handle(req).await;
        let status = res.status().as_u16();
        let location = res
            .headers()
            .get(header::LOCATION)
            .map(|h| h.to_str().unwrap())
            .unwrap_or_default()
            .to_owned();
        for h in res.headers().get_all(header::SET_COOKIE) {
            let (k, v) = h
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .split_once('=')
                .unwrap();
            if v.is_empty() {
                self.cookies.remove(k);
            } else {
                self.cookies.insert(k.into(), v.into());
            }
        }
        if path == "/app.css" {
            assert!(
                res.headers()[header::CONTENT_TYPE]
                    .to_str()
                    .unwrap()
                    .starts_with("text/css")
            )
        }
        let html = String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec())
            .unwrap();
        if let Some((_, tail)) = html.split_once("name=\"_csrf\" value=\"") {
            self.csrf = tail.split('"').next().unwrap().into();
        }
        (status, location, html)
    }
    async fn get(&mut self, app: &Runtime, path: &str) -> String {
        let (code, _, html) = self.request(app, path, None).await;
        assert_eq!(code, 200, "GET {path} {html}");
        html
    }
    async fn post(&mut self, app: &Runtime, path: &str, data: &str) -> String {
        let (code, location, html) = self.request(app, path, Some(data)).await;
        assert_eq!(code, 303, "POST {path} {html}");
        location
    }
    async fn login(app: &Runtime, name: &str) -> Self {
        let mut b = Self::default();
        b.get(app, "/login").await;
        assert_eq!(
            b.post(
                app,
                "/login",
                &format!("email={name}%40onsale.test&password=afterhours")
            )
            .await,
            "/events"
        );
        b.get(app, "/events").await;
        b
    }
}

async fn drain(app: &Runtime) -> Result<()> {
    for _ in 0..50 {
        let mut idle = true;
        for worker in app.admissions() {
            match worker.process_one(CancellationToken::new()).await? {
                ProcessOutcome::Idle => (),
                ProcessOutcome::Acked { .. } => idle = false,
                other => panic!("Work failed: {other:?}"),
            }
        }
        if idle {
            return Ok(());
        }
    }
    panic!("work did not drain")
}

async fn api(app: &Runtime, key: &str, path: &str, data: Option<Value>) -> (u16, Value) {
    let builder = if data.is_some() {
        Request::post(format!("{ORIGIN}/api/v1/orgs/{path}"))
    } else {
        Request::get(format!("{ORIGIN}/api/v1/orgs/{path}"))
    };
    let res = app
        .router()
        .handle(
            builder
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .header("idempotency-key", "cart-1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(data.map(|v| v.to_string()).unwrap_or_default()))
                .unwrap(),
        )
        .await;
    let code = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        code,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&bytes))),
    )
}

#[tokio::test]
async fn sale_to_settlement() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, clock, seed) = fixture(&pg).await?;
    let mut db = app.db();
    let mut guest = Browser::default();
    let html = guest.get(&app, "/events").await;
    assert!(
        html.contains("href=\"/app.css\"")
            && html.contains("Low Tide")
            && !html.contains("Harbor Nights"),
        "{html}"
    );
    assert!(guest.get(&app, "/app.css").await.contains("--primary"));
    let mut host = Browser::login(&app, "host").await;
    let office = "/orgs/1/events";
    assert!(host.get(&app, office).await.contains("Harbor Nights"));
    assert!(matches!(
        host.request(&app, "/orgs/2/events", None).await.0,
        403 | 404
    ));
    host.post(&app, "/orgs/1/events/1/publish", "").await;
    let mut buyer = Browser::login(&app, "buyer").await;
    assert!(
        buyer
            .get(&app, "/events/harbor-nights")
            .await
            .contains("Floor")
    );
    let held = buyer
        .post(
            &app,
            "/events/harbor-nights/holds",
            "floor=2&balcony=0&key=a",
        )
        .await;
    assert_eq!(held, "/checkout/1");
    assert!(buyer.get(&app, &held).await.contains("€48.00"));
    buyer.post(&app, "/checkout/1/pay", "mode=duplicate").await;
    assert_eq!(Order::all().count().exec(&mut db).await?, 1);
    drain(&app).await?;
    assert_eq!(Ticket::all().count().exec(&mut db).await?, 2);
    let token = Ticket::all()
        .order_by(Ticket::fields().id().asc())
        .first()
        .exec(&mut db)
        .await?
        .unwrap()
        .token;
    assert!(buyer.get(&app, "/tickets").await.contains(&token));
    buyer
        .post(
            &app,
            "/tickets/1/transfer",
            "recipient=friend%40onsale.test",
        )
        .await;
    let mut friend = Browser::login(&app, "friend").await;
    assert!(
        friend
            .get(&app, "/tickets")
            .await
            .contains("Accept transfer")
    );
    assert_eq!(friend.request(&app, &held, None).await.0, 403);
    // A valid session is insufficient. Neither the wrong owner nor the wrong
    // invitee can change the pending transfer.
    assert_eq!(
        friend
            .request(
                &app,
                "/tickets/1/transfer",
                Some("recipient=buyer%40onsale.test")
            )
            .await
            .0,
        403
    );
    assert_eq!(
        buyer.request(&app, "/transfers/1/accept", Some("")).await.0,
        403
    );
    friend.post(&app, "/transfers/1/accept", "").await;
    assert_eq!(
        friend
            .request(&app, "/transfers/1/accept", Some(""))
            .await
            .0,
        409
    );
    let next = Ticket::filter(Ticket::fields().id().eq(TicketId::new(1)?))
        .first()
        .exec(&mut db)
        .await?
        .unwrap()
        .token;
    assert_ne!(token, next);
    assert!(!buyer.get(&app, "/tickets").await.contains(&next));
    assert!(friend.get(&app, "/tickets").await.contains(&next));
    let mut left = Browser::login(&app, "door").await;
    let mut right = Browser::login(&app, "door2").await;
    let gate = "/gate/1";
    assert_eq!(right.request(&app, "/gate/5", None).await.0, 403);
    assert_eq!(buyer.request(&app, gate, None).await.0, 403);
    assert_eq!(buyer.request(&app, "/ops", None).await.0, 403);
    left.post(&app, "/gate/2", &format!("token={next}")).await;
    assert!(left.get(&app, "/gate/2").await.contains("Wrong event"));
    // Simulate unavailable reporting storage on this test's private schema.
    let mut reporting = app.db_for::<Reports>()?;
    toasty::sql::statement("ALTER TABLE entries RENAME TO unavailable")
        .exec(&mut reporting)
        .await?;
    assert!(host.get(&app, office).await.contains("Offline"));
    left.post(&app, gate, &format!("token={token}")).await;
    assert!(left.get(&app, gate).await.contains("Void"));
    let data = format!("token={next}");
    let _ = tokio::join!(left.post(&app, gate, &data), right.post(&app, gate, &data));
    let scans = [left.get(&app, gate).await, right.get(&app, gate).await];
    for outcome in ["Accepted", "Already used"] {
        assert_eq!(scans.iter().filter(|s| s.contains(outcome)).count(), 1);
    }
    toasty::sql::statement("ALTER TABLE unavailable RENAME TO entries")
        .exec(&mut reporting)
        .await?;
    assert_eq!(Admission::all().count().exec(&mut db).await?, 1);
    assert_eq!(
        host.request(&app, "/orgs/1/events/1/tickets/1/refund", Some(""))
            .await
            .0,
        409
    );
    host.post(&app, "/orgs/1/events/1/tickets/2/refund", "")
        .await;
    assert_eq!(
        buyer
            .request(
                &app,
                "/tickets/2/transfer",
                Some("recipient=friend%40onsale.test")
            )
            .await
            .0,
        409
    );
    host.post(&app, "/orgs/1/events/1/notify", "message=Doors+open+early")
        .await;
    drain(&app).await?;
    assert!(
        buyer
            .get(&app, "/tickets")
            .await
            .contains("Doors open early")
    );
    assert_eq!(
        Ledger::all()
            .exec(&mut db)
            .await?
            .iter()
            .map(|l| l.amount)
            .sum::<i64>(),
        2400
    );
    let mut ops = Browser::login(&app, "ops").await;
    assert!(
        ops.get(&app, "/ops")
            .await
            .contains("2 awaiting acknowledgement")
    );
    for path in ["/ops/reconcile", "/ops/rebuild", "/ops/reconcile"] {
        ops.post(&app, path, "").await;
        drain(&app).await?;
    }
    let report = Entry::all().exec(&mut app.db_for::<Reports>()?).await?;
    assert_eq!(report.len(), 2);
    assert_eq!(report.iter().map(|e| e.amount).sum::<i64>(), 2400);
    let last = "/events/last-light/holds";
    // The second category is sold out. A failed mixed cart must leave no reservation.
    assert_eq!(
        buyer.post(&app, last, "floor=1&balcony=1&key=mixed").await,
        "/events/last-light"
    );
    assert_eq!(Hold::all().count().exec(&mut db).await?, 1);
    let (a, b) = tokio::join!(
        buyer.post(&app, last, "floor=1&balcony=0&key=b"),
        friend.post(&app, last, "floor=1&balcony=0&key=c")
    );
    assert_ne!(a, b);
    assert_eq!(Hold::all().count().exec(&mut db).await?, 2);
    let winner = if a == "/checkout/2" {
        &mut buyer
    } else {
        &mut friend
    };
    winner.post(&app, "/checkout/2/pay", "mode=delay").await;
    clock.advance(SignedDuration::from_mins(10));
    assert_eq!(
        buyer.post(&app, last, "floor=1&balcony=0&key=d").await,
        "/checkout/3"
    );
    ops.post(&app, "/ops/reconcile", "").await;
    drain(&app).await?;
    assert_eq!(
        Refund::filter(Refund::fields().confirmed().eq(true))
            .count()
            .exec(&mut db)
            .await?,
        2
    );
    assert_eq!(Order::all().count().exec(&mut db).await?, 1);
    let key = onsale::partner_key(&seed).await?;
    let path = "1/events/1/holds";
    let cart = json!({"floor":1,"balcony":1});
    let (code, receipt) = api(&app, &key, path, Some(cart.clone())).await;
    assert_eq!(code, 200, "{receipt}");
    assert_eq!(receipt, api(&app, &key, path, Some(cart)).await.1);
    assert_eq!(
        api(&app, &key, path, Some(json!({"floor":2,"balcony":0})))
            .await
            .0,
        409
    );
    assert!(matches!(
        api(&app, &key, "2/events/3", None).await.0,
        403 | 404
    ));
    assert_eq!(api(&app, &key, "1/events/1", None).await.0, 200);
    let body=json!({"reference":"provider-45","hold":receipt["hold"],"amount":6000,"currency":"EUR","success":true}).to_string();
    let stamp = clock.now_utc().as_second();
    let verifier = cadre::WebhookVerifier::new(b"onsale-development-payments-only-4105".to_vec())?;
    for signature in [
        "invalid".into(),
        verifier.sign(stamp, body.as_bytes()),
        verifier.sign(stamp, body.as_bytes()),
    ] {
        let result = app
            .router()
            .handle(
                Request::post(format!("{ORIGIN}/hooks/payments"))
                    .header("x-webhook-timestamp", stamp)
                    .header("x-webhook-signature", &signature)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.clone()))?,
            )
            .await;
        assert_eq!(
            result.status().as_u16(),
            if signature == "invalid" { 401 } else { 200 }
        );
    }
    let changed = body.replace("6000", "6001");
    let changed_sig = verifier.sign(stamp, changed.as_bytes());
    let res = app
        .router()
        .handle(
            Request::post(format!("{ORIGIN}/hooks/payments"))
                .header("x-webhook-timestamp", stamp)
                .header("x-webhook-signature", changed_sig)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(changed))?,
        )
        .await;
    assert_eq!(res.status().as_u16(), 409);
    assert_eq!(api(&app, &key, "1/orders/4", None).await.1["state"], "paid");
    assert_eq!(Order::all().count().exec(&mut db).await?, 2);
    Ok(())
}

async fn fixture(pg: &support::Postgres) -> Result<(Runtime, TestClock, cadre::RuntimeScope)> {
    let clock = TestClock::new("2026-03-05T12:00:00Z".parse()?);
    let app = onsale::app()
        .test()
        .postgres(&pg.url)
        .clock(clock.clone())
        .config_document(ConfigDocument::from_toml_str_with_env(
            CONFIG,
            None,
            |_| None,
        )?)
        .open()
        .await?;
    let databases = app.config().unwrap().databases();
    let source = CONFIG.replace(
        "postgresql://localhost/onsale_main",
        databases["main"].url.as_ref().unwrap().expose(),
    );
    let seed = onsale::app()
        .runtime()
        .config_document(ConfigDocument::from_toml_str_with_env(
            &source,
            None,
            |_| None,
        )?)
        .database::<cadre::PrimaryDb>()
        .clock(clock.clone())
        .open()
        .await?;
    onsale::seed_demo(&seed).await?;
    onsale::seed_demo(&seed).await?;
    Ok((app, clock, seed))
}

#[tokio::test]
async fn signup_short_sale_and_scan_refund_race() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, clock, _seed) = fixture(&pg).await?;
    let mut db = app.db();
    let mut user = Browser::default();
    let signup = "email=fan%40onsale.test&password=summerfest";
    assert_eq!(user.request(&app, "/signup", Some(signup)).await.0, 403);
    user.get(&app, "/login").await;
    user.post(&app, "/signup", signup).await;
    assert!(user.get(&app, "/events").await.contains("fan@onsale.test"));
    let mut host = Browser::login(&app, "host").await;
    let mut door = Browser::login(&app, "door").await;
    let office = "/orgs/1/events";
    let create = "title=Night+Swim&venue=Jetty&terms=Doors+at+seven&opens=2026-03-05T12%3A00&closes=2026-03-05T12%3A03&starts=2026-03-05T19%3A00&floor_price=1234&floor_count=5&balcony_price=2356&balcony_count=5&staff=door%40onsale.test";
    host.post(&app, office, create).await;
    let show = Event::filter(Event::fields().title().eq("Night Swim"))
        .first()
        .exec(&mut db)
        .await?
        .expect("new draft");
    host.post(&app, "/orgs/1/events/6/publish", "").await;
    let path = format!("/events/{}/holds", show.slug);
    assert_eq!(
        user.post(&app, &path, "floor=1&balcony=0&key=a").await,
        "/checkout/1"
    );
    assert_eq!(
        Hold::all().first().exec(&mut db).await?.unwrap().until,
        show.closes
    );
    user.post(&app, "/checkout/1/pay", "mode=failure").await;
    assert_eq!(Payment::all().count().exec(&mut db).await?, 0);
    user.post(&app, "/checkout/1/pay", "mode=success").await;
    drain(&app).await?;
    let t = Ticket::all().first().exec(&mut db).await?.unwrap();
    let data = format!("token={}", t.token);
    let (mut other, mut actor) = (
        Browser::login(&app, "other").await,
        Browser::login(&app, "ops").await,
    );
    assert!(matches!(
        other
            .request(&app, "/orgs/2/events/6/tickets/1/refund", Some(""))
            .await
            .0,
        403 | 404
    ));
    // Both events belong to the same manager. Ticket 1 belongs to event 6.
    assert_eq!(
        host.request(&app, "/orgs/1/events/1/tickets/1/refund", Some(""))
            .await
            .0,
        404
    );
    assert_eq!(Refund::all().count().exec(&mut db).await?, 0);
    assert_eq!(
        Ticket::all().first().exec(&mut db).await?.unwrap().state,
        "valid"
    );
    actor.post(&app, "/ops/replay/2", "").await;
    assert_eq!(Order::all().count().exec(&mut db).await?, 1);
    let (_, attempt) = tokio::join!(
        door.post(&app, "/gate/6", &data),
        host.request(&app, "/orgs/1/events/6/tickets/1/refund", Some(""))
    );
    drain(&app).await?;
    let scans = Admission::all().count().exec(&mut db).await?;
    let refunds = Refund::all().count().exec(&mut db).await?;
    assert_eq!(scans + refunds, 1);
    assert_eq!(attempt.0, if refunds == 1 { 303 } else { 409 });
    assert_eq!(
        user.post(&app, &path, "floor=1&balcony=0&key=b").await,
        "/checkout/2"
    );
    user.post(&app, "/checkout/2/pay", "mode=delay").await;
    clock.set(show.closes);
    assert_eq!(
        user.post(&app, &path, "floor=1&balcony=0&key=c").await,
        format!("/events/{}", show.slug)
    );
    assert!(user.get(&app, "/checkout/2").await.contains("Hold expired"));
    for runner in app.routine_runners() {
        runner.tick_once().await?;
    }
    clock.advance(SignedDuration::from_mins(1));
    for runner in app.routine_runners() {
        runner.tick_once().await?;
    }
    drain(&app).await?;
    assert_eq!(
        Payment::filter(Payment::fields().matched().eq(false))
            .count()
            .exec(&mut db)
            .await?,
        1
    );
    host.post(&app, "/orgs/1/events/6/close", "").await;
    user.post(&app, "/logout", "").await;
    assert!(!user.get(&app, "/events").await.contains("fan@onsale.test"));
    Ok(())
}
