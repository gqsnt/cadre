#[path = "../../support/postgres.rs"]
mod support;
use cadre::{Clock, ConfigDocument, PrimaryDb, Result, Runtime, TestClock};
use forge::{app, models::*, seed};
use jiff::Timestamp;
const CONFIG: &str = include_str!("../cadre.toml");
fn now() -> Timestamp {
    "2026-03-05T12:00:00Z".parse().unwrap()
}
async fn fixture(url: &str, clock: TestClock) -> Result<(Runtime, String, String)> {
    let config = ConfigDocument::from_toml_str_with_env(CONFIG, None, |_| None)?;
    let runtime = app()
        .test()
        .postgres(url)
        .config_document(config)
        .clock(clock.clone())
        .open()
        .await?;
    let url = runtime.config().unwrap().databases()["main"]
        .url
        .as_ref()
        .unwrap()
        .expose();
    let source = CONFIG.replace("\"postgresql://localhost/forge_main\"", &format!("{url:?}"));
    let scope = app()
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
    seed::seed(&scope).await?;
    seed::seed(&scope).await?;
    let draft = seed::key(&scope, true).await?;
    let read = seed::key(&scope, false).await?;
    Ok((runtime, draft, read))
}

use cadre::{CancellationToken, WebhookVerifier, jobs::ProcessOutcome};
use http::{Request, header};
use http_body_util::BodyExt;
use jiff::SignedDuration;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use topcoat::router::{Body, response::Response};

const ORIGIN: &str = "http://127.0.0.1:4107";
const PROJECT: &str = "/orgs/1/projects/1";
const API: &str = "/api/v1/orgs/1/projects/1/releases";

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
fn token(html: &str) -> String {
    html.split_once("name=\"_csrf\" value=\"")
        .unwrap_or_else(|| panic!("{html}"))
        .1
        .split('"')
        .next()
        .unwrap()
        .to_string()
}

struct Browser<'a> {
    app: &'a Runtime,
    jar: BTreeMap<String, String>,
    csrf: String,
}
impl<'a> Browser<'a> {
    fn new(app: &'a Runtime) -> Self {
        Self {
            app,
            jar: BTreeMap::new(),
            csrf: String::new(),
        }
    }
    async fn raw(&self, path: &str, data: Option<&str>) -> Response {
        let req = Request::builder().uri(format!("{ORIGIN}{path}")).header(
            header::COOKIE,
            self.jar
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; "),
        );
        let req = if let Some(form) = data {
            req.method("POST")
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={}&{form}", self.csrf)))
        } else {
            req.method("GET").body(Body::empty())
        };
        self.app.router().handle(req.unwrap()).await
    }
    async fn call(&mut self, path: &str, data: Option<&str>, expected: u16) -> Response {
        let response = self.raw(path, data).await;
        for cookie in response.headers().get_all(header::SET_COOKIE) {
            let (key, value) = cookie
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .split_once('=')
                .unwrap();
            self.jar.insert(key.into(), value.into());
        }
        if response.status() != expected {
            panic!(
                "{path} expected {expected}, got {} {}",
                response.status(),
                body(response).await
            )
        }
        response
    }
    async fn get(&mut self, path: &str) -> String {
        body(self.call(path, None, 200).await).await
    }
    async fn post(&mut self, path: &str, form: &str) -> String {
        self.call(path, Some(form), 303).await.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .to_owned()
    }
    async fn login(app: &'a Runtime, user: &str) -> Self {
        let mut browser = Self::new(app);
        browser.csrf = token(&browser.get("/login").await);
        let path = browser
            .post(
                "/login",
                &format!("email={user}%40forge.test&password=forge-demo"),
            )
            .await;
        assert_eq!(path, "/orgs/1/projects");
        browser.csrf = token(&browser.get(&path).await);
        browser
    }
}
async fn event(
    runtime: &Runtime,
    clock: &TestClock,
    run: i64,
    digest: &str,
    attempt: i64,
    sequence: i64,
    result: &str,
) -> Result<()> {
    let raw=json!({"project":1,"run_id":run,"attempt":attempt,"sequence":sequence,"commit":digest,"result":result}).to_string();
    let timestamp = clock.now_utc().as_second();
    let signature = WebhookVerifier::new(b"forge-development-repository-only-key".to_vec())?
        .sign(timestamp, raw.as_bytes());
    let request = Request::post(format!("{ORIGIN}/hooks/builds"))
        .header("x-webhook-timestamp", timestamp)
        .header("x-webhook-signature", signature)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(raw))?;
    let response = runtime.router().handle(request).await;
    assert_eq!(response.status(), 200, "{}", body(response).await);
    Ok(())
}
async fn drain(app: &Runtime) -> Result<()> {
    for _ in 0..15 {
        let mut idle = true;
        for worker in app.admissions() {
            if worker.process_one(CancellationToken::new()).await? != ProcessOutcome::Idle {
                idle = false;
            }
        }
        if idle {
            return Ok(());
        }
    }
    panic!("Queue did not drain");
}
async fn tick(app: &Runtime, clock: &TestClock) -> Result<()> {
    clock.advance(SignedDuration::from_mins(1));
    app.routine_runner().unwrap().tick_once().await?;
    Ok(())
}

#[tokio::test]
async fn journey() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let clock = TestClock::new(now());
    let (runtime, _, _) = fixture(&pg.url, clock.clone()).await?;
    let app = &runtime;
    let mut db = app.db();
    assert_eq!(Publication::all().count().exec(&mut db).await?, 5);
    let mut guest = Browser::new(app);
    for url in ["/", "/changelog/1"] {
        let page = guest.get(url).await;
        assert!(page.contains("href=\"/app.css\""));
        assert!(page.contains("Switchyard"));
        assert!(!page.contains("Inkwell") && !page.contains("Internal map"));
    }
    guest.call("/changelog/2", None, 404).await;
    let css = guest.call("/app.css", None, 200).await;
    assert!(
        css.headers()[header::CONTENT_TYPE]
            .to_str()?
            .starts_with("text/css")
    );
    assert_eq!(body(css).await, include_str!("../app.css"));
    let mut author = Browser::login(app, "mina").await;
    author.call("/releases/5", None, 404).await;
    author.call("/orgs/2/projects", None, 404).await;
    let mut theo = Browser::login(app, "theo").await;
    let mut iris = Browser::login(app, "iris").await;
    let mut kai = Browser::login(app, "kai").await;
    let mut admin = Browser::login(app, "ada").await;
    let mut manager = Browser::login(app, "luca").await;
    let settings = format!("{PROJECT}/settings");
    assert!(admin.get(&settings).await.contains("Project membership"));
    author.call(&settings, None, 403).await;
    let draft = "version=2.4.0&commit=1111111&target=production&notes=North+station";
    let path = author.post(&format!("{PROJECT}/releases"), draft).await;
    assert_eq!(path, "/releases/6");
    let base = format!("{PROJECT}{path}");
    let ask = format!("{base}/request");
    let review = format!("{base}/review");
    let edit = format!("{base}/edit");
    let manage = format!("{base}/manage");
    let vote = "revision=1&verdict=approve&reason=Ready";
    author.post(&ask, "revision=1").await;
    assert!(theo.get("/reviews").await.contains("North station"));
    author.call(&review, Some(vote), 403).await;
    theo.post(&review, vote).await;
    theo.call(&review, Some(vote), 409).await;
    iris.post(&review, vote).await;
    assert!(author.get(&path).await.contains("2 of 2 current"));
    let change = "revision=1&version=2.4.0&commit=2222222&target=production&notes=South+station";
    author.post(&edit, change).await;
    author.call(&edit, Some(change), 409).await;
    event(app, &clock, 10, "1111111", 1, 1, "success").await?;
    let page = author.get(&path).await;
    assert!(
        page.contains("0 of 2 current")
            && page.contains("Waiting for a successful build of 2222222")
    );
    assert!(page.contains("North station") && page.contains("South station"));
    author.post(&ask, "revision=2").await;
    theo.call(&review, Some(vote), 409).await;
    for (attempt, seq, result) in [(2, 2, "failure"), (2, 1, "success"), (1, 9, "success")] {
        event(app, &clock, 11, "2222222", attempt, seq, result).await?;
    }
    assert!(manager.get(&path).await.contains("attempt 2 is failure"));
    for _ in 0..2 {
        event(app, &clock, 11, "2222222", 2, 3, "success").await?;
    }
    assert_eq!(Observation::all().count().exec(&mut db).await?, 5);
    let approval = "revision=2&verdict=approve&reason=Good";
    theo.post(&review, approval).await;
    iris.post(&review, approval).await;
    app.routine_runner()
        .unwrap()
        .seed_cursor("forge.due", now())
        .await?;
    manager
        .post(&manage, "revision=2&action=schedule&due=2026-03-05T12%3A01")
        .await;
    assert!(manager.get(&path).await.contains("pending"));
    admin
        .post(&format!("{PROJECT}/members/2"), "role=revoked")
        .await;
    theo.call(&path, None, 404).await;
    tick(app, &clock).await?;
    drain(app).await?;
    let ops = manager.get("/operations").await;
    assert!(ops.contains("1 of 2 current approvals"), "{ops}");
    assert_eq!(Publication::all().count().exec(&mut db).await?, 5);
    kai.post(&review, approval).await;
    manager
        .post(&manage, "revision=2&action=schedule&due=2026-03-05T12%3A02")
        .await;
    admin
        .post(&format!("{PROJECT}/members/5"), "role=revoked")
        .await;
    tick(app, &clock).await?;
    drain(app).await?;
    assert!(
        admin
            .get(&path)
            .await
            .contains("Initiating manager lost access")
    );
    admin
        .post(&format!("{PROJECT}/members/5"), "role=manager")
        .await;
    manager
        .post(&manage, "revision=2&action=schedule&due=2026-03-05T12%3A03")
        .await;
    admin.post(&settings, "setting=failure&enabled=true").await;
    tick(app, &clock).await?;
    let (worker, manual) = tokio::join!(
        drain(app),
        manager.raw(&manage, Some("revision=2&action=publish"))
    );
    worker?;
    assert!(matches!(manual.status().as_u16(), 303 | 409));
    drain(app).await?;
    assert_eq!(Publication::all().count().exec(&mut db).await?, 6);
    assert_eq!(Notice::all().count().exec(&mut db).await?, 1);
    assert!(manager.get("/operations").await.contains("Retry notice"));
    admin.post(&settings, "setting=failure&enabled=false").await;
    let retry = format!("{PROJECT}/notices/1/retry");
    manager.post(&retry, "").await;
    manager.call(&retry, Some(""), 409).await;
    drain(app).await?;
    assert!(manager.get("/operations").await.contains("delivered"));
    assert_eq!(guest.get("/").await.matches("South station").count(), 1);
    assert_eq!(
        Notice::all().first().exec(&mut db).await?.unwrap().attempts,
        2
    );
    author
        .call(
            &edit,
            Some(&change.replace("revision=1", "revision=2")),
            409,
        )
        .await;
    author.post("/logout", "").await;
    author.call(&path, None, 303).await;
    Ok(())
}

#[tokio::test]
async fn schema_parity_on_postgres_18() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let cfg = cadre::DatabaseConfig {
        url: Some(pg.url.clone().into()),
        ..Default::default()
    };
    let mut db =
        cadre::connect_database(cadre::Driver::Postgres, &cfg, toasty::ModelSet::new()).await?;
    let version =
        toasty::sql::query("SELECT current_setting('server_version_num')::bigint / 10000")
            .exec(&mut db)
            .await?;
    use toasty::stmt::Value;
    assert!(matches!(&version[..],[Value::Record(row)] if row[..]==[Value::I64(18)]));
    cadre::verify_schema_matches_migrations(&SCHEMA, &cfg, true).await
}

async fn client(
    app: &Runtime,
    key: &str,
    path: &str,
    input: Option<&Value>,
    expected: u16,
) -> Result<Value> {
    let request = Request::builder()
        .uri(format!("{ORIGIN}{path}"))
        .header(header::AUTHORIZATION, format!("Bearer {key}"));
    let request = if let Some(v) = input {
        request
            .method("POST")
            .header("idempotency-key", "repeat")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))?
    } else {
        request.method("GET").body(Body::empty())?
    };
    let response = app.router().handle(request).await;
    let status = response.status();
    let raw = body(response).await;
    assert_eq!(status, expected, "{raw}");
    Ok(serde_json::from_str(&raw)?)
}

#[tokio::test]
async fn scoped_api_replay_and_refusals() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (runtime, write, read) = fixture(&pg.url, TestClock::new(now())).await?;
    let app = &runtime;
    let payload =
        json!({"version":"2.5.0","target":"production","commit":"ea5e005","notes":"Harbor"});
    assert_eq!(
        client(app, &read, API, None, 200).await?["releases"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    client(app, &read, API, Some(&payload), 403).await?;
    client(app, &read, "/api/v1/orgs/1/projects/2/releases", None, 404).await?;
    let (one, two) = tokio::join!(
        client(app, &write, API, Some(&payload), 201),
        client(app, &write, API, Some(&payload), 201)
    );
    assert_eq!(one?, two?);
    let mut altered = payload.clone();
    altered["notes"] = json!("Another");
    client(app, &write, API, Some(&altered), 409).await?;
    assert_eq!(Release::all().count().exec(&mut app.db()).await?, 6);
    let request = Request::post(format!("{ORIGIN}/hooks/builds"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))?;
    assert_eq!(app.router().handle(request).await.status(), 401);
    let mut admin = Browser::login(app, "ada").await;
    admin
        .post(&format!("{PROJECT}/members/1"), "role=revoked")
        .await;
    client(app, &write, API, Some(&payload), 404).await?;
    assert_eq!(Release::all().count().exec(&mut app.db()).await?, 6);
    Ok(())
}

#[tokio::test]
async fn change_request_staging_and_revision_race() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let clock = TestClock::new(now());
    let (runtime, _, _) = fixture(&pg.url, clock.clone()).await?;
    let app = &runtime;
    let mut author = Browser::login(app, "mina").await;
    let mut manager = Browser::login(app, "luca").await;
    let mut reviewer = Browser::login(app, "theo").await;
    let mut admin = Browser::login(app, "ada").await;
    let create = format!("{PROJECT}/releases");
    let first = "version=3.0.0&target=staging&commit=abc1234&notes=Test+notes";
    let invalid = first.replace("abc1234", "abcdxyz");
    assert_eq!(author.post(&create, &invalid).await, "/orgs/1/projects");
    let old = author.get("/orgs/1/projects").await;
    assert!(old.contains("lowercase hexadecimal") && old.contains("abcdxyz"));
    let path = author.post(&create, first).await;
    let ask = format!("{PROJECT}{path}/request");
    let review = format!("{PROJECT}{path}/review");
    let edit = format!("{PROJECT}{path}/edit");
    let manage = format!("{PROJECT}{path}/manage");
    author.post(&ask, "revision=1").await;
    event(app, &clock, 20, "abc1234", 1, 1, "success").await?;
    reviewer
        .post(&review, "revision=1&verdict=changes&reason=Clarify")
        .await;
    manager.post(&manage, "revision=1&action=publish").await;
    assert!(author.get(&path).await.contains("Changes requested"));
    let new = format!("revision=1&{}", first.replace("Test", "Better"));
    author.post(&edit, &new).await;
    author.post(&ask, "revision=2").await;
    reviewer
        .post(&review, "revision=2&verdict=approve&reason=Done")
        .await;
    manager
        .post(&manage, "revision=2&action=schedule&due=2026-03-05T12%3A01")
        .await;
    app.routine_runner()
        .unwrap()
        .seed_cursor("forge.due", now())
        .await?;
    tick(app, &clock).await?;
    let settings = format!("{PROJECT}/settings");
    admin.post(&settings, "setting=staging&enabled=false").await;
    drain(app).await?;
    assert!(manager.get(&path).await.contains("staging is disabled"));
    admin.post(&settings, "setting=staging&enabled=true").await;
    let latest = new
        .replace("revision=1", "revision=2")
        .replace("Better", "Third");
    let (revise, publish) = tokio::join!(
        author.raw(&edit, Some(&latest)),
        manager.raw(&manage, Some("revision=2&action=publish"))
    );
    assert!(matches!(
        (revise.status().as_u16(), publish.status().as_u16()),
        (303, 409) | (409, 303)
    ));
    let mut db = app.db();
    if revise.status() == 303 {
        assert_eq!(Publication::all().count().exec(&mut db).await?, 5);
        author.post(&ask, "revision=3").await;
        reviewer
            .post(&review, "revision=3&verdict=approve&reason=Ok")
            .await;
        manager.post(&manage, "revision=3&action=publish").await;
    }
    assert_eq!(Publication::all().count().exec(&mut db).await?, 6);
    let output = Publication::filter_by_release(ReleaseId::new(6)?)
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    assert_eq!(
        output.notes,
        if revise.status() == 303 {
            "Third notes"
        } else {
            "Better notes"
        }
    );
    assert!(!Browser::new(app).get("/").await.contains("3.0.0"));
    let path2 = author.post(&create, first).await;
    author
        .post(&format!("{PROJECT}{path2}/request"), "revision=1")
        .await;
    reviewer
        .post(
            &format!("{PROJECT}{path2}/review"),
            "revision=1&verdict=approve&reason=Ok",
        )
        .await;
    manager
        .post(
            &format!("{PROJECT}{path2}/manage"),
            "revision=1&action=publish",
        )
        .await;
    assert!(manager.get(&path2).await.contains("already published"));
    assert_eq!(Publication::all().count().exec(&mut db).await?, 6);
    assert_eq!(Notice::all().count().exec(&mut db).await?, 1);

    // A worker already holding a queued attempt must honor cancellation.
    let third = author.post(&create, &first.replace("3.0.0", "3.1.0")).await;
    author
        .post(&format!("{PROJECT}{third}/request"), "revision=1")
        .await;
    reviewer
        .post(
            &format!("{PROJECT}{third}/review"),
            "revision=1&verdict=approve&reason=Ok",
        )
        .await;
    let manage3 = format!("{PROJECT}{third}/manage");
    manager
        .post(
            &manage3,
            "revision=1&action=schedule&due=2026-03-05T12%3A02",
        )
        .await;
    tick(app, &clock).await?;
    manager.post(&manage3, "revision=1&action=cancel").await;
    drain(app).await?;
    assert_eq!(Publication::all().count().exec(&mut db).await?, 6);

    // Advance well beyond any session or typical job lifetime. The sweep
    // creates fresh delegated work only when this row is actually due.
    let fourth = author.post(&create, &first.replace("3.0.0", "3.2.0")).await;
    author
        .post(&format!("{PROJECT}{fourth}/request"), "revision=1")
        .await;
    reviewer
        .post(
            &format!("{PROJECT}{fourth}/review"),
            "revision=1&verdict=approve&reason=Ok",
        )
        .await;
    manager
        .post(
            &format!("{PROJECT}{fourth}/manage"),
            "revision=1&action=schedule&due=2026-09-10T12%3A01",
        )
        .await;
    clock.set("2026-09-10T12:00:00Z".parse()?);
    app.routine_runner().unwrap().tick_once().await?;
    drain(app).await?;
    assert_eq!(Publication::all().count().exec(&mut db).await?, 6);
    tick(app, &clock).await?;
    drain(app).await?;
    assert_eq!(Publication::all().count().exec(&mut db).await?, 7);
    assert_eq!(Notice::all().count().exec(&mut db).await?, 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_form_keeps_original_revision_and_cannot_overwrite_newer_edit() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, _, _) = fixture(&pg.url, TestClock::new(now())).await?;
    let mut author = Browser::login(&app, "mina").await;
    let original = "version=2.4.0&commit=1111111&target=production&notes=North+station";
    let path = author.post(&format!("{PROJECT}/releases"), original).await;
    let edit = format!("{PROJECT}{path}/edit");
    author
        .post(
            &edit,
            "revision=1&version=2.4.0&commit=2222222&target=production&notes=South+station",
        )
        .await;
    let back = author
        .post(
            &edit,
            "revision=1&version=2.4&commit=1111111&target=production&notes=North+station",
        )
        .await;
    let html = author.get(&back).await;
    let form = html
        .split_once(&format!("action=\"{edit}\""))
        .unwrap()
        .1
        .split_once("</form>")
        .unwrap()
        .0;
    let rev = form
        .split_once("name=\"revision\" value=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    assert_eq!(rev, "1");
    assert!(form.contains("The release changed") && !form.contains("Save new revision"));
    assert!(form.contains("value=\"1111111\"") && form.contains("North station"));
    let res = author
        .raw(&edit, Some(&format!("revision={rev}&{original}")))
        .await;
    let id = path
        .rsplit('/')
        .next()
        .unwrap()
        .parse::<ReleaseId>()
        .unwrap();
    let revisions = Revision::filter(Revision::fields().release().eq(id))
        .count()
        .exec(&mut app.db())
        .await?;
    assert_eq!(revisions, 2);
    assert_eq!(res.status(), 409);
    Ok(())
}

#[tokio::test]
async fn invalid_edit_and_missing_base() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, _, _) = fixture(&pg.url, TestClock::new(now())).await?;
    let mut author = Browser::login(&app, "mina").await;
    let original = "version=2.4.0&commit=1111111&target=production&notes=North+station";
    let path = author.post(&format!("{PROJECT}/releases"), original).await;
    let edit = format!("{PROJECT}{path}/edit");
    author.call(&edit, Some(original), 400).await;
    author
        .call(&edit, Some(&format!("revision=abc&{original}")), 400)
        .await;
    let back = author
        .post(
            &edit,
            "revision=1&version=2.4.0&commit=123&target=production&notes=West+station",
        )
        .await;
    let html = author.get(&back).await;
    assert!(html.contains("West station") && html.contains("Save new revision"));
    author
        .post(
            &edit,
            "revision=1&version=2.4.0&commit=3333333&target=production&notes=West+station",
        )
        .await;
    let page = author.get(&path).await;
    assert!(page.contains("3333333") && page.contains("West station"));
    Ok(())
}

#[tokio::test]
async fn same_author_project_and_revision() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, _, _) = fixture(&pg.url, TestClock::new(now())).await?;
    let mut author = Browser::login(&app, "mina").await;
    let url = format!("{PROJECT}/releases");
    let a = author
        .post(
            &url,
            "version=2.4.0&commit=1111111&target=production&notes=North",
        )
        .await;
    let b = author
        .post(
            &url,
            "version=2.4.0&commit=1111111&target=production&notes=South",
        )
        .await;
    let id = |s: &str| s.rsplit('/').next().unwrap().parse::<ReleaseId>().unwrap();
    let mut db = app.db();
    let row_a = Release::filter_by_id(id(&a))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    let row_b = Release::filter_by_id(id(&b))
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    assert_ne!(row_a.id, row_b.id);
    assert_eq!(
        (row_a.project, row_a.author, row_a.revision),
        (row_b.project, row_b.author, row_b.revision)
    );
    author
        .post(
            &format!("{PROJECT}{a}/edit"),
            "revision=1&version=2.4.1&commit=2222222&target=production&notes=North+updated",
        )
        .await;
    for (path, head, notes, saves) in [(&a, 2, "North updated", 1), (&b, 1, "South", 0)] {
        let r = Release::filter_by_id(id(path))
            .first()
            .exec(&mut db)
            .await?
            .unwrap();
        assert_eq!(r.revision, head);
        let revisions = Revision::filter(Revision::fields().release().eq(r.id))
            .exec(&mut db)
            .await?;
        assert_eq!(revisions.len() as i64, head);
        assert!(
            revisions
                .iter()
                .any(|v| v.number == head && v.notes == notes)
        );
        let events = Audit::filter(Audit::fields().release().eq(r.id))
            .exec(&mut db)
            .await?;
        assert_eq!(
            events
                .iter()
                .filter(|e| e.event.starts_with("Saved r2"))
                .count(),
            saves
        );
    }
    Ok(())
}

#[tokio::test]
async fn revision_insert_failure_rolls_back_earlier_head_update() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, _, _) = fixture(&pg.url, TestClock::new(now())).await?;
    let mut author = Browser::login(&app, "mina").await;
    let path = author
        .post(
            &format!("{PROJECT}/releases"),
            "version=2.4.0&commit=1111111&target=production&notes=North",
        )
        .await;
    let id = path
        .rsplit('/')
        .next()
        .unwrap()
        .parse::<ReleaseId>()
        .unwrap();
    let mut db = app.db();
    // Deliberately preoccupy the next revision number to fail after advance().
    Revision::create()
        .release(id)
        .number(2)
        .version("2.4.1")
        .digest("3333333")
        .target("production")
        .notes("collision")
        .created_at(now())
        .exec(&mut db)
        .await?;
    let response = author
        .raw(
            &format!("{PROJECT}{path}/edit"),
            Some("revision=1&version=2.4.1&commit=2222222&target=production&notes=North+updated"),
        )
        .await;
    let head = Release::filter_by_id(id)
        .first()
        .exec(&mut db)
        .await?
        .unwrap();
    let events = Audit::filter(Audit::fields().release().eq(id))
        .exec(&mut db)
        .await?;
    let saves = events
        .iter()
        .filter(|e| e.event.starts_with("Saved r2"))
        .count();
    assert_eq!(response.status(), 409);
    assert_eq!(head.revision, 1);
    assert_eq!(saves, 0);
    Ok(())
}
