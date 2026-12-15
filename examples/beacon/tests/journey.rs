#[path = "../../support/postgres.rs"]
mod support;
use beacon::{app, models::*, seed};
use cadre::{
    CancellationToken, ConfigDocument, PrimaryDb, Result, Runtime, RuntimeScope, TestClock,
    WebhookVerifier, jobs::ProcessOutcome,
};
use http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::{SignedDuration as D, Timestamp};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use topcoat::router::{Body, response::Response};

const CONFIG: &str = include_str!("../cadre.toml");
const ORIGIN: &str = "http://127.0.0.1:4106";
fn start() -> Timestamp {
    "2026-03-05T14:32:00Z".parse().unwrap()
}

#[tokio::test]
async fn migrations_match() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let config = cadre::DatabaseConfig {
        url: Some(pg.url.clone().into()),
        ..Default::default()
    };
    cadre::verify_schema_matches_migrations(&MAIN, &config, true).await?;
    cadre::verify_schema_matches_migrations(&ANALYTICS, &config, false).await
}

async fn fixture(url: &str, clock: TestClock) -> Result<(Runtime, RuntimeScope)> {
    let doc = ConfigDocument::from_toml_str_with_env(CONFIG, None, |_| None)?;
    let rt = app()
        .test()
        .postgres(url)
        .config_document(doc)
        .clock(clock.clone())
        .open()
        .await?;
    let source = isolated_config(&rt);
    let script = app()
        .runtime()
        .config_document(ConfigDocument::from_toml_str_with_env(
            &source,
            None,
            |_| None,
        )?)
        .database::<PrimaryDb>()
        .clock(clock)
        .open()
        .await?;
    seed::seed(&script).await?;
    seed::seed(&script).await?;
    Ok((rt, script))
}
async fn body(r: Response) -> String {
    String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
}
struct Browser<'a> {
    rt: &'a Runtime,
    jar: BTreeMap<String, String>,
    csrf: String,
}
impl<'a> Browser<'a> {
    fn new(rt: &'a Runtime) -> Self {
        Self {
            rt,
            jar: BTreeMap::new(),
            csrf: String::new(),
        }
    }
    async fn request(&mut self, path: &str, data: Option<&str>, status: StatusCode) -> String {
        let cookies = self
            .jar
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        let mut req = Request::builder()
            .uri(format!("{ORIGIN}{path}"))
            .header(header::COOKIE, cookies);
        let b = if let Some(form) = data {
            req = req
                .method("POST")
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            Body::from(format!("_csrf={}&{form}", self.csrf))
        } else {
            Body::empty()
        };
        let r = self.rt.router().handle(req.body(b).unwrap()).await;
        for cookie in r.headers().get_all(header::SET_COOKIE) {
            let (k, v) = cookie
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .split_once('=')
                .unwrap();
            self.jar.insert(k.into(), v.into());
        }
        let got = r.status();
        let html = body(r).await;
        assert_eq!(got, status, "{path} {html}");
        if let Some((_, tail)) = html.split_once("name=\"_csrf\" value=\"") {
            self.csrf = tail.split('"').next().unwrap().into();
        }
        html
    }
    async fn get(&mut self, path: &str) -> String {
        self.request(path, None, StatusCode::OK).await
    }
    async fn post(&mut self, path: &str, data: &str) {
        self.request(path, Some(data), StatusCode::SEE_OTHER).await;
    }
    async fn login(&mut self, name: &str) {
        self.get("/").await;
        self.post(
            "/login",
            &format!("email={name}%40beacon.example&password=beacon-demo"),
        )
        .await;
        self.get("/").await;
    }
}
async fn drain(rt: &Runtime) -> Result<()> {
    for _ in 0..50 {
        let mut idle = true;
        for worker in rt.admissions() {
            match worker.process_one(CancellationToken::new()).await? {
                ProcessOutcome::Idle => {}
                ProcessOutcome::Acked { .. } => idle = false,
                other => panic!("Unexpected delivery {other:?}"),
            }
        }
        if idle {
            return Ok(());
        }
    }
    panic!("worker did not drain")
}
async fn signal(rt: &Runtime, event: &str, seq: i64) -> Result<Value> {
    let stamp = rt.clock().now_utc().as_second();
    let verifier = WebhookVerifier::new(b"beacon-dev-monitor-inbound-secret-0001".to_vec())?;
    let raw = serde_json::to_vec(
        &json!({"event":event,"integration":"fjord-mail","sequence":seq,"fingerprint":"smtp","title":"Private latency event","severity":1}),
    )?;
    let sig = verifier.sign(stamp, &raw);
    let response = rt
        .router()
        .handle(
            Request::post(format!("{ORIGIN}/hooks/signals"))
                .header("x-webhook-timestamp", stamp)
                .header("x-webhook-signature", sig)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(raw))?,
        )
        .await;
    let status = response.status();
    let text = body(response).await;
    assert_eq!(status, 200, "{text}");
    Ok(serde_json::from_str(&text)?)
}
#[tokio::test]
async fn incident_timeline() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let clock = TestClock::new(start());
    let (rt, _) = fixture(&pg.url, clock.clone()).await?;
    let mut guest = Browser::new(&rt);
    let home = guest.get("/").await;
    assert!(home.contains("href=\"/app.css\""));
    let css = rt
        .router()
        .handle(Request::get(format!("{ORIGIN}/app.css")).body(Body::empty())?)
        .await;
    assert_eq!(css.status(), 200);
    assert!(
        css.headers()[header::CONTENT_TYPE]
            .to_str()?
            .starts_with("text/css")
    );
    assert!(body(css).await.contains(".seascape"));
    guest.get("/readyz").await;
    guest.get("/livez").await;
    guest
        .request("/status/lumen", None, StatusCode::NOT_FOUND)
        .await;
    let public = guest.get("/status/fjord").await;
    assert!(public.contains("All systems operational"));
    assert!(public.contains("Some API requests"));
    let mut manager = Browser::new(&rt);
    manager.login("ada").await;
    assert!(
        manager
            .get("/workspaces/1")
            .await
            .contains("manager fallback")
    );
    manager.get("/workspaces/1/settings").await;
    manager.get("/workspaces/1/ops").await;
    manager.request("/ops", None, StatusCode::SEE_OTHER).await;
    let id = signal(&rt, "a", 2).await?["incident"].as_i64().unwrap();
    assert_eq!(signal(&rt, "a", 2).await?["duplicate"], true);
    assert_eq!(signal(&rt, "b", 3).await?["incident"], id);
    assert_eq!(signal(&rt, "old", 1).await?["ignored"], true);
    drain(&rt).await?;
    let mut db = rt.db();
    let pages = Dispatch::all().exec(&mut db).await?;
    assert_eq!(pages.len(), 2);
    assert!(pages.iter().any(|d| d.recipient.starts_with("Lou")));
    clock.advance(D::from_mins(5));
    drain(&rt).await?;
    let ops = manager.get("/workspaces/1/ops").await;
    assert!(ops.contains("Kim · override"), "{ops}");
    let path = format!("/workspaces/1/incidents/{id}");
    let mut kim = Browser::new(&rt);
    kim.login("kim").await;
    kim.get(&path).await;
    kim.post(&path, "revision=1&event=acknowledge").await;
    kim.request(
        &path,
        Some("revision=2&event=publish&text=Forbidden"),
        StatusCode::FORBIDDEN,
    )
    .await;
    kim.post(&path, "revision=2&event=assign&value=3").await;
    kim.post(&path, "revision=3&event=note&text=Secret+diagnostic")
        .await;
    kim.post(&path, "revision=4&event=preview&text=Delivery+is+delayed")
        .await;
    assert!(kim.get(&path).await.contains("Delivery is delayed"));
    assert!(
        !guest
            .get("/status/fjord")
            .await
            .contains("Delivery is delayed")
    );
    manager
        .post(
            "/workspaces/1/settings",
            "kind=destination&text=receiver&online=false",
        )
        .await;
    kim.post(&path, "revision=4&event=publish&text=Delivery+is+delayed")
        .await;
    drain(&rt).await?;
    let public = guest.get("/status/fjord").await;
    assert!(public.contains("Delivery is delayed"));
    assert!(!public.contains("Secret diagnostic") && !public.contains("Private latency"));
    assert!(kim.get(&path).await.contains("Secret diagnostic"));
    guest
        .post(
            "/status/fjord/subscribe",
            "email=test%40example.com&component=1",
        )
        .await;
    let sub = Subscription::all().first().exec(&mut db).await?.unwrap();
    let link = format!("/subscriptions/{}", sub.token);
    guest.get(&link).await;
    assert!(
        !Subscription::all()
            .first()
            .exec(&mut db)
            .await?
            .unwrap()
            .confirmed
    );
    guest.post(&format!("{link}/confirm"), "").await;
    assert!(
        Subscription::all()
            .first()
            .exec(&mut db)
            .await?
            .unwrap()
            .confirmed
    );
    kim.request(
        &path,
        Some("revision=4&event=note&text=Stale"),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(
        Entry::filter(Entry::fields().incident().eq(id))
            .count()
            .exec(&mut db)
            .await?,
        5
    );
    let hook = Dispatch::filter(Dispatch::fields().kind().eq("webhook"))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    assert_eq!(hook.state, "queued");
    assert_eq!(hook.attempts, 1);
    manager
        .post(
            "/workspaces/1/settings",
            "kind=destination&text=receiver&online=true",
        )
        .await;
    let replay = format!("/workspaces/1/ops/replay/{}", hook.id);
    for _ in 0..2 {
        manager.post(&replay, "").await;
        drain(&rt).await?;
    }
    assert_eq!(Acceptance::all().count().exec(&mut db).await?, 1);
    assert!(
        manager
            .get("/workspaces/1/ops")
            .await
            .contains("duplicate accepted")
    );
    clock.advance(D::from_mins(11));
    kim.post(&path, "revision=5&event=identify&text=Queue+lock")
        .await;
    kim.post(&path, "revision=6&event=publish&text=Cause+identified")
        .await;
    drain(&rt).await?;
    let mail = Dispatch::filter(Dispatch::fields().kind().eq("email"))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    assert_eq!(mail.payload, "Cause identified");
    assert_eq!(mail.state, "sent");
    guest.get(&link).await;
    guest.post(&format!("{link}/unsubscribe"), "").await;
    kim.post(&path, "revision=7&event=monitor").await;
    clock.advance(D::from_mins(33));
    kim.post(&path, "revision=8&event=resolve&text=All+mail+delivered")
        .await;
    drain(&rt).await?;
    assert_eq!(
        Dispatch::filter(Dispatch::fields().kind().eq("email"))
            .count()
            .exec(&mut db)
            .await?,
        1
    );
    let public = guest.get("/status/fjord").await;
    assert!(public.contains("All systems operational") && public.contains("All mail delivered"));
    assert!(!public.contains("Secret diagnostic") && !public.contains("Queue lock"));
    let ops = manager.get("/workspaces/1/ops").await;
    assert!(ops.contains("67 min unavailable"), "{ops}");
    for _ in 0..2 {
        manager.post("/workspaces/1/ops/rebuild", "").await;
        drain(&rt).await?;
    }
    let mut dest = rt.db_for::<Analytics>()?;
    assert_eq!(
        Projection::filter(Projection::fields().workspace().eq(1))
            .count()
            .exec(&mut dest)
            .await?,
        3
    );
    assert_eq!(signal(&rt, "late", 2).await?["ignored"], true);
    assert_ne!(signal(&rt, "fresh", 4).await?["incident"], id);
    Ok(())
}

const API: &str = "/api/v1/workspaces/1/incidents";
async fn api(
    rt: &Runtime,
    path: &str,
    token: &str,
    key: &str,
    data: Option<Value>,
    status: u16,
) -> Result<Value> {
    let req = Request::builder()
        .uri(format!("{ORIGIN}{path}"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("idempotency-key", key);
    let req = match data {
        Some(data) => req
            .method("POST")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&data)?))?,
        None => req.method("GET").body(Body::empty())?,
    };
    let r = rt.router().handle(req).await;
    let got = r.status();
    let raw = body(r).await;
    assert_eq!(got, status, "{path} {raw}");
    Ok(serde_json::from_str(&raw)?)
}
#[tokio::test]
async fn api_replay_early_ack_and_removed_member() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let clock = TestClock::new(start());
    let (rt, scope) = fixture(&pg.url, clock.clone()).await?;
    let reader = seed::key(&scope, true).await?;
    let token = seed::key(&scope, false).await?;
    let payload = json!({"service":1,"title":"Email delay","fingerprint":"smtp","severity":2});
    api(&rt, API, &reader, "list", None, 200).await?;
    api(&rt, API, &reader, "deny", Some(payload.clone()), 403).await?;
    let created = api(&rt, API, &token, "a", Some(payload.clone()), 200).await?;
    assert_eq!(
        created,
        api(&rt, API, &token, "a", Some(payload.clone()), 200).await?
    );
    let mut changed = payload.clone();
    changed["severity"] = json!(1);
    api(&rt, API, &token, "a", Some(changed), 409).await?;
    let id = created["incident"].as_i64().unwrap();
    let path = format!("{API}/{id}/acknowledge");
    let ack = json!({"revision":1});
    let first = api(&rt, &path, &token, "ack", Some(ack.clone()), 200).await?;
    let replay = api(&rt, &path, &token, "ack", Some(ack.clone()), 200).await?;
    assert_eq!(first, replay);
    assert_eq!(first["revision"], 2);
    api(&rt, &path, &token, "ack", Some(json!({"revision":2})), 409).await?;
    let mut db = rt.db();
    let rows = Acknowledgement::filter(Acknowledgement::fields().incident().eq(id))
        .exec(&mut db)
        .await?;
    assert_eq!(rows.len(), 1);
    let mut manager = Browser::new(&rt);
    manager.login("ada").await;
    manager
        .post(
            "/workspaces/1/incidents",
            "title=Another&fingerprint=other&service=1&severity=2",
        )
        .await;
    let next = Incident::filter(Incident::fields().fingerprint().eq("other"))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    manager
        .post(
            &format!("/workspaces/1/incidents/{}", next.id),
            "revision=1&event=assign&value=1",
        )
        .await;
    Member::filter(Member::fields().workspace().eq(1))
        .filter(Member::fields().account().eq(2))
        .delete()
        .exec(&mut db)
        .await?;
    let ack_denial = rt
        .router()
        .handle(
            Request::post(format!("{ORIGIN}{path}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("idempotency-key", "ack")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&ack)?))?,
        )
        .await;
    assert!(matches!(ack_denial.status().as_u16(), 401 | 403 | 404));
    let denial = rt
        .router()
        .handle(
            Request::post(format!("{ORIGIN}{API}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("idempotency-key", "a")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&payload)?))?,
        )
        .await;
    assert!(matches!(denial.status().as_u16(), 401 | 403 | 404));
    clock.advance(D::from_mins(10));
    // Both scheduled checks are overdue when a worker first picks them up.
    drain(&rt).await?;
    let rows = Dispatch::all().exec(&mut db).await?;
    assert_eq!(
        rows.iter()
            .filter(|d| d.incident == id && d.state == "cancelled")
            .count(),
        2
    );
    assert!(
        rows.iter()
            .any(|d| d.incident == next.id && d.recipient.contains("manager fallback"))
    );
    assert!(
        rows.iter()
            .any(|d| d.incident == next.id && d.recipient.contains("Kim"))
    );
    assert!(rows.iter().all(|d| !d.recipient.contains("Lou")));
    Ok(())
}

#[tokio::test]
async fn impact_overlap_maintenance_and_expiry() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let clock = TestClock::new(start());
    let (rt, _) = fixture(&pg.url, clock.clone()).await?;
    let mut db = rt.db();
    let mut admin = Browser::new(&rt);
    admin.login("ada").await;
    let mut guest = Browser::new(&rt);
    guest.get("/status/fjord").await;
    guest
        .post(
            "/status/fjord/subscribe",
            "email=late%40example.com&component=1",
        )
        .await;
    let link = format!(
        "/subscriptions/{}",
        Subscription::all()
            .first()
            .exec(&mut db)
            .await?
            .unwrap()
            .token
    );
    let config = "/workspaces/1/settings";
    admin.post(config,"kind=maintenance&component=1&starts=2026-03-05T14%3A30&ends=2026-03-05T15%3A30&text=Cache+upgrade").await;
    let mut ids = Vec::new();
    for severity in [2, 1] {
        admin
            .post(
                "/workspaces/1/incidents",
                &format!("title=Case&fingerprint=case{severity}&service=1&severity={severity}"),
            )
            .await;
        let id = Incident::all()
            .order_by(Incident::fields().id().desc())
            .first()
            .exec(&mut db)
            .await?
            .unwrap()
            .id;
        admin
            .post(
                &format!("/workspaces/1/incidents/{id}"),
                "event=publish&revision=1&text=Confirmed",
            )
            .await;
        if severity == 2 {
            // Internal severity affects availability immediately. Public impact
            // stays at the last deliberately published value.
            admin
                .post(
                    &format!("/workspaces/1/incidents/{id}"),
                    "event=severity&revision=2&value=1",
                )
                .await;
        }
        ids.push(id);
        clock.advance(D::from_mins(5));
    }
    assert!(guest.get("/status/fjord").await.contains("Outage</h1>"));
    admin
        .post(
            &format!("/workspaces/1/incidents/{}", ids[1]),
            "event=resolve&revision=2&text=Restored",
        )
        .await;
    assert!(guest.get("/status/fjord").await.contains("Degraded</h1>"));
    admin
        .post(
            &format!("/workspaces/1/incidents/{}", ids[0]),
            "event=resolve&revision=3&text=Restored",
        )
        .await;
    assert!(
        guest
            .get("/status/fjord")
            .await
            .contains("Maintenance</h1>")
    );
    drain(&rt).await?;
    let ops = admin.get("/workspaces/1/ops").await;
    assert!(ops.contains("28 min unavailable"), "{ops}");
    assert!(ops.contains("12 min planned maintenance"));
    clock.advance(D::from_hours(25));
    guest.get(&link).await;
    guest
        .request(&format!("{link}/confirm"), Some(""), StatusCode::CONFLICT)
        .await;
    assert!(
        !Subscription::all()
            .first()
            .exec(&mut db)
            .await?
            .unwrap()
            .confirmed
    );
    Ok(())
}

fn isolated_config(rt: &Runtime) -> String {
    let db = rt.config().unwrap().databases();
    let mut source = CONFIG.to_string();
    for name in ["main", "analytics"] {
        source = source.replace(
            &format!("postgresql://localhost/beacon_{name}"),
            db[name].url.as_ref().unwrap().expose(),
        );
    }
    source
}

#[tokio::test]
async fn restarted_worker_and_sweep() -> Result<()> {
    use cadre::Clock;
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let past = cadre::SystemClock.now_utc() - D::from_mins(10);
    let clock = TestClock::new(past);
    let (rt, _) = fixture(&pg.url, clock.clone()).await?;
    let id = signal(&rt, "start", 1).await?["incident"].as_i64().unwrap();
    // Start an independent production-shaped worker after both deadlines have passed.
    let doc = ConfigDocument::from_toml_str_with_env(&isolated_config(&rt), None, |_| None)?;
    let mut db = rt.db();
    let wait = async {
        loop {
            if Dispatch::filter(Dispatch::fields().state().eq("sent"))
                .count()
                .exec(&mut db)
                .await
                .unwrap()
                == 2
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(15),
        app().run_selected_until(&doc, &["beacon.deliver"], wait),
    )
    .await??;
    assert_eq!(Attempt::all().count().exec(&mut db).await?, 2);
    let mut admin = Browser::new(&rt);
    admin.login("ada").await;
    admin
        .post(
            "/workspaces/1/settings",
            "kind=destination&text=local&online=false",
        )
        .await;
    admin
        .post(
            &format!("/workspaces/1/incidents/{id}"),
            "event=publish&revision=1&text=Delayed",
        )
        .await;
    drain(&rt).await?;
    let runner = rt.routine_runner().unwrap();
    let minute = Timestamp::from_second(past.as_second() / 60 * 60)?;
    runner.seed_cursor("beacon.reconcile", minute).await?;
    clock.set(minute + D::from_mins(2));
    runner.tick_once().await?;
    drain(&rt).await?;
    let hook = Dispatch::filter(Dispatch::fields().kind().eq("webhook"))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    assert_eq!(hook.attempts, 2);
    admin
        .post(
            "/workspaces/1/settings",
            "kind=destination&text=local&online=true",
        )
        .await;
    clock.advance(D::from_mins(1));
    runner.tick_once().await?;
    drain(&rt).await?;
    assert_eq!(Acceptance::all().count().exec(&mut db).await?, 1);
    clock.advance(D::from_hours(4));
    runner
        .seed_cursor("beacon.reconcile", clock.now_utc() - D::from_mins(1))
        .await?;
    runner.tick_once().await?;
    assert!(
        Maintenance::all()
            .exec(&mut db)
            .await?
            .iter()
            .all(|m| m.state == "in progress")
    );
    Ok(())
}

#[tokio::test]
async fn tenant_boundaries_forms_and_reporting_recovery() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let clock = TestClock::new(start());
    let (rt, _) = fixture(&pg.url, clock.clone()).await?;
    let mut guest = Browser::new(&rt);
    guest
        .request(
            "/login",
            Some("email=ada%40beacon.example&password=beacon-demo"),
            StatusCode::FORBIDDEN,
        )
        .await;
    let bad = rt
        .router()
        .handle(
            Request::post(format!("{ORIGIN}/hooks/signals"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))?,
        )
        .await;
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    let mut sol = Browser::new(&rt);
    sol.login("sol").await;
    assert!(sol.get("/status/lumen").await.contains("Internal status"));
    let mut ada = Browser::new(&rt);
    ada.login("ada").await;
    ada.request("/status/lumen", None, StatusCode::NOT_FOUND)
        .await;
    ada.request("/workspaces/1/incidents/2", None, StatusCode::NOT_FOUND)
        .await;
    ada.request(
        "/workspaces/1/settings",
        Some("kind=mapping&id=1&team=3&component=1"),
        StatusCode::NOT_FOUND,
    )
    .await;
    ada.post(
        "/workspaces/1/incidents",
        "title=Keep+my+title&fingerprint=&severity=2&service=1",
    )
    .await;
    assert!(ada.get("/workspaces/1").await.contains("Keep my title"));
    ada.csrf.clear();
    ada.request(
        "/workspaces/1/settings",
        Some("kind=destination&online=false&text=Test"),
        StatusCode::FORBIDDEN,
    )
    .await;
    ada.get("/workspaces/1").await;
    // Simulate runtime analytics loss inside this test's disposable schema only.
    let mut analytics = rt.db_for::<Analytics>()?;
    toasty::sql::query("ALTER TABLE projections RENAME TO offline_projections")
        .exec(&mut analytics)
        .await?;
    let id = signal(&rt, "recovery", 1).await?["incident"]
        .as_i64()
        .unwrap();
    let ops = ada.get("/workspaces/1/ops").await;
    assert!(ops.contains("Reporting unavailable"), "{ops}");
    let mut retry = false;
    for worker in rt.admissions() {
        for _ in 0..5 {
            let outcome = worker.process_one(CancellationToken::new()).await?;
            match outcome {
                ProcessOutcome::Idle => break,
                ProcessOutcome::Acked { .. } => {}
                ProcessOutcome::Retried { .. } => retry = true,
                other => panic!("unexpected delivery {other:?}"),
            }
        }
    }
    assert!(retry);
    assert!(
        ada.get(&format!("/workspaces/1/incidents/{id}"))
            .await
            .contains("Private latency event")
    );
    toasty::sql::query("ALTER TABLE offline_projections RENAME TO projections")
        .exec(&mut analytics)
        .await?;
    clock.advance(D::from_mins(2));
    drain(&rt).await?;
    assert_eq!(Projection::all().count().exec(&mut analytics).await?, 2);
    // Loss of the primary acknowledgement after an analytics commit.
    let mut db = rt.db();
    ReportEvent::filter(ReportEvent::fields().workspace().eq(1))
        .update()
        .projected(false)
        .exec(&mut db)
        .await?;
    let runner = rt.routine_runner().unwrap();
    runner.seed_cursor("beacon.reconcile", start()).await?;
    runner.tick_once().await?;
    drain(&rt).await?;
    assert_eq!(
        Projection::filter(Projection::fields().workspace().eq(1))
            .count()
            .exec(&mut analytics)
            .await?,
        2
    );
    assert!(
        ada.get("/workspaces/1/ops")
            .await
            .contains("0 of 2 events pending")
    );
    Ok(())
}

#[test]
fn interval_union_excludes_outside_period_and_overlaps() {
    let t = start();
    let intervals = [(-30, 4), (1, 8), (3, 7), (8, 9), (12, 90), (63, 100)]
        .map(|(a, b)| (t + D::from_mins(a), t + D::from_mins(b)));
    assert_eq!(
        beacon::work::union_minutes(intervals, t, t + D::from_mins(15)),
        12
    );
}

#[tokio::test]
async fn distinguish_private_close_from_public_resolution() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (rt, _) = fixture(&pg.url, TestClock::new(start())).await?;
    let mut admin = Browser::new(&rt);
    admin.login("ada").await;
    let mut db = rt.db();
    for public in [false, true] {
        admin
            .post(
                "/workspaces/1/incidents",
                &format!("title=Case&fingerprint=probe{public}&service=1&severity=2"),
            )
            .await;
        let id = Incident::all()
            .order_by(Incident::fields().id().desc())
            .first()
            .exec(&mut db)
            .await?
            .unwrap()
            .id;
        let path = format!("/workspaces/1/incidents/{id}");
        admin
            .request(
                &path,
                Some("event=publish&revision=1&text=+++"),
                StatusCode::BAD_REQUEST,
            )
            .await;
        if public {
            admin
                .post(&path, "event=publish&revision=1&text=Tracking")
                .await;
            admin
                .request(
                    &path,
                    Some("event=resolve&revision=2"),
                    StatusCode::CONFLICT,
                )
                .await;
            let i = Incident::filter(Incident::fields().id().eq(id))
                .first()
                .exec(&mut db)
                .await?
                .unwrap();
            assert!(i.resolved.is_none());
            assert_eq!(i.revision, 2);
            admin
                .post(&path, "event=resolve&revision=2&text=Recovered")
                .await;
        } else {
            admin.post(&path, "event=resolve&revision=1").await;
        }
        let i = Incident::filter(Incident::fields().id().eq(id))
            .first()
            .exec(&mut db)
            .await?
            .unwrap();
        let publications = Publication::filter(Publication::fields().incident().eq(id))
            .exec(&mut db)
            .await?;
        assert!(i.resolved.is_some());
        assert_eq!(i.revision, if public { 3 } else { 2 });
        assert_eq!(publications.len(), if public { 2 } else { 0 });
    }
    Ok(())
}
