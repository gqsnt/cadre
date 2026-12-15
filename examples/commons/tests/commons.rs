//! End-to-end tests over the in-process HTTP harness with an injected clock.

use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

use cadre::{CancellationToken, Clock, Profile, TestClock, jobs::ProcessOutcome};
use commons::{
    models::{
        Group, Invite, InviteStatus, Member, MemberStatus, Notification, Post, PostState, Reaction,
        ReactionKind, Report, ReportStatus, Thread, User, member_key,
    },
    seed::{COMMITTEE_SLUG, DEMO_PASSWORD, GARDEN_SLUG},
};
use http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use topcoat::router::{Body, RemoteAddr, Router, response::Response};

const ORIGIN: &str = "http://127.0.0.1:4103";

fn start() -> Timestamp {
    "2026-12-01T09:00:00Z".parse().unwrap()
}

async fn open(clock: &TestClock) -> cadre::Runtime {
    commons::app()
        .test()
        .profile(Profile::Development)
        .clock(clock.clone())
        .config(|config| config.set_public_origin(Some(ORIGIN.into())))
        .open()
        .await
        .unwrap()
}

/// A browser: cookie jar plus a stable peer address.
struct Browser<'a> {
    router: &'a Router,
    jar: BTreeMap<String, String>,
    peer: SocketAddr,
}

struct Page {
    status: StatusCode,
    location: Option<String>,
    content_type: Option<String>,
    body: String,
}

impl Page {
    fn csrf(&self) -> String {
        let marker = "name=\"_csrf\" value=\"";
        let start = self.body.find(marker).expect("page has a CSRF field") + marker.len();
        let end = self.body[start..].find('"').unwrap();
        self.body[start..start + end].to_owned()
    }
}

impl<'a> Browser<'a> {
    fn new(router: &'a Router, host: u8) -> Self {
        Self {
            router,
            jar: BTreeMap::new(),
            peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, host)), 40000),
        }
    }

    fn cookie_header(&self) -> String {
        self.jar
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    async fn send(&mut self, request: http::request::Builder, body: Body) -> Page {
        let mut request = request.extension(RemoteAddr(self.peer));
        if !self.jar.is_empty() {
            request = request.header(header::COOKIE, self.cookie_header());
        }
        let response: Response = self.router.handle(request.body(body).unwrap()).await;
        for value in response.headers().get_all(header::SET_COOKIE) {
            let pair = value.to_str().unwrap().split(';').next().unwrap();
            let (name, val) = pair.split_once('=').unwrap();
            let expired = value
                .to_str()
                .unwrap()
                .to_ascii_lowercase()
                .contains("max-age=0");
            if val.is_empty() || expired {
                self.jar.remove(name);
            } else {
                self.jar.insert(name.to_owned(), val.to_owned());
            }
        }
        let status = response.status();
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_owned());
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .map(|v| v.to_str().unwrap().to_owned());
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        Page {
            status,
            location,
            content_type,
            body: String::from_utf8(bytes.to_vec()).unwrap(),
        }
    }

    async fn get(&mut self, path: &str) -> Page {
        self.send(Request::get(format!("{ORIGIN}{path}")), Body::empty())
            .await
    }

    async fn post(&mut self, path: &str, fields: &[(&str, &str)]) -> Page {
        let form = serde_urlencoded::to_string(fields).unwrap();
        self.send(
            Request::post(format!("{ORIGIN}{path}"))
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded"),
            Body::from(form),
        )
        .await
    }

    /// Submits a form found on `page_path` with its CSRF token.
    async fn submit(&mut self, page_path: &str, action: &str, fields: &[(&str, &str)]) -> Page {
        let page = self.get(page_path).await;
        assert_eq!(
            page.status,
            StatusCode::OK,
            "GET {page_path}: {}",
            page.body
        );
        let csrf = page.csrf();
        let mut all = vec![("_csrf", csrf.as_str())];
        all.extend_from_slice(fields);
        self.post(action, &all).await
    }

    async fn login(&mut self, handle: &str) {
        let email = format!("{handle}@commons.test");
        let page = self
            .submit(
                "/login",
                "/login",
                &[("email", &email), ("password", DEMO_PASSWORD)],
            )
            .await;
        assert_eq!(
            page.status,
            StatusCode::SEE_OTHER,
            "login {handle}: {}",
            page.body
        );
        assert_eq!(page.location.as_deref(), Some("/"));
    }
}

async fn drain(app: &cadre::Runtime) -> usize {
    let arbiter = app.admission().expect("job admission");
    let mut acked = 0;
    loop {
        match arbiter.process_one(CancellationToken::new()).await.unwrap() {
            ProcessOutcome::Idle => return acked,
            ProcessOutcome::Acked { .. } => acked += 1,
            other => panic!("unexpected job outcome {other:?}"),
        }
    }
}

async fn user(db: &mut cadre::Db, handle: &str) -> User {
    User::filter(User::fields().handle().eq(handle))
        .first()
        .exec(db)
        .await
        .unwrap()
        .unwrap()
}

async fn group(db: &mut cadre::Db, slug: &str) -> Group {
    Group::filter(Group::fields().slug().eq(slug))
        .first()
        .exec(db)
        .await
        .unwrap()
        .unwrap()
}

async fn thread_titled(db: &mut cadre::Db, title: &str) -> Thread {
    Thread::filter(Thread::fields().title().eq(title))
        .first()
        .exec(db)
        .await
        .unwrap()
        .unwrap()
}

async fn notifications_for(db: &mut cadre::Db, handle: &str) -> Vec<Notification> {
    let u = user(db, handle).await;
    Notification::filter(Notification::fields().recipient_id().eq(u.id))
        .exec(db)
        .await
        .unwrap()
}

async fn helpful_count(db: &mut cadre::Db, post: commons::models::PostId) -> usize {
    Reaction::filter(Reaction::fields().post_id().eq(post))
        .exec(db)
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.kind == ReactionKind::Helpful)
        .count()
}

async fn seeded(clock: &TestClock) -> cadre::Runtime {
    let app = open(clock).await;
    assert!(
        commons::seed_demo(app.db().raw().unwrap(), clock.now_utc())
            .await
            .unwrap()
    );
    assert!(
        !commons::seed_demo(app.db().raw().unwrap(), clock.now_utc())
            .await
            .unwrap(),
        "seed is repeatable"
    );
    app
}

#[tokio::test]
async fn cli_migrates_fresh_database_and_describes_plan() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("cadre.toml");
    let settings = include_str!("../cadre.toml").replace(
        "commons.db",
        dir.path().join("commons.db").to_str().unwrap(),
    );
    std::fs::write(&config, settings).unwrap();
    let config = config.to_str().unwrap();

    let mut out = Vec::new();
    commons::app()
        .run_with(["commons", "--config", config, "migrate"], &mut out)
        .await
        .unwrap();
    assert!(
        String::from_utf8_lossy(&out).contains("1 app migrations applied"),
        "{}",
        String::from_utf8_lossy(&out)
    );
    out.clear();
    commons::app()
        .run_with(["commons", "--config", config, "check"], &mut out)
        .await
        .unwrap();
    assert_eq!(out, b"OK\n");

    out.clear();
    commons::app()
        .run_with(
            ["commons", "--config", config, "describe", "--json"],
            &mut out,
        )
        .await
        .unwrap();
    let plan: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(plan["databases"], json!(["main"]));
    let jobs = plan["jobs"].to_string();
    assert!(jobs.contains("commons.deliver_notifications"), "{jobs}");
    assert!(
        plan["routines"]
            .to_string()
            .contains("commons.expire_invites")
    );
    let routes = plan["routes"].as_array().unwrap();
    for (method, path) in [
        ("GET", "/"),
        ("GET", "/groups/{slug}"),
        ("GET", "/threads/{thread_id}"),
        ("POST", "/threads/{thread_id}/replies"),
        ("GET", "/groups/{slug}/manage"),
        ("POST", "/invites/{invite_id}/accept"),
        ("GET", "/assets/app.css"),
        ("GET", "/livez"),
    ] {
        assert!(
            routes
                .iter()
                .any(|r| r["method"] == method && r["path"] == path),
            "missing {method} {path}"
        );
    }

    // State lives in the SQLite file: write through HTTP, drop the runtime, reopen, read back.
    let db_path = dir.path().join("commons.db");
    let open_file = |path: std::path::PathBuf| {
        commons::app()
            .test()
            .profile(Profile::Development)
            .config(move |c| {
                c.set_public_origin(Some(ORIGIN.into()));
                let main = c.databases_mut().get_mut("main").expect("main database");
                main.path = Some(path);
                main.memory = false;
            })
            .open()
    };
    let first = open_file(db_path.clone()).await.unwrap();
    assert!(
        commons::seed_demo(first.db().raw().unwrap(), start())
            .await
            .unwrap()
    );
    {
        let mut rosa = Browser::new(first.router(), 5);
        rosa.login("rosa").await;
        let posted = rosa
            .submit(
                &format!("/groups/{GARDEN_SLUG}"),
                &format!("/groups/{GARDEN_SLUG}/threads"),
                &[
                    ("title", "Compost bin rota"),
                    ("body", "Who can turn the heap this week?"),
                ],
            )
            .await;
        assert_eq!(posted.status, StatusCode::SEE_OTHER, "{}", posted.body);
    }
    drop(first);
    let second = open_file(db_path).await.unwrap();
    assert!(
        !commons::seed_demo(second.db().raw().unwrap(), start())
            .await
            .unwrap()
    );
    let mut anon = Browser::new(second.router(), 6);
    let page = anon.get(&format!("/groups/{GARDEN_SLUG}")).await;
    assert!(
        page.body.contains("Compost bin rota"),
        "topic survived the restart"
    );
}

#[tokio::test]
async fn model_schema_matches_migrations() -> cadre::Result<()> {
    cadre::verify_schema_matches_migrations(&commons::PRIMARY_SCHEMA, &Default::default(), true)
        .await
}

#[test]
fn all_migration_files_are_embedded() -> cadre::Result<()> {
    let dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("migrations");
    let files = commons::PRIMARY_SCHEMA.migrations();
    assert_eq!(dir.read_dir()?.count(), files.migrations().len());
    for file in files.migrations() {
        let path = dir.join(format!("{:04}_{}.sql", file.id(), file.name()));
        assert_eq!(std::fs::read_to_string(path)?, file.sql());
    }
    Ok(())
}

#[tokio::test]
async fn stylesheet_is_served_and_linked() {
    let clock = TestClock::new(start());
    let app = open(&clock).await;
    let mut anon = Browser::new(app.router(), 2);
    let home = anon.get("/").await;
    assert_eq!(home.status, StatusCode::OK);
    assert!(home.body.contains("href=\"/assets/app.css\""));
    let css = anon.get("/assets/app.css").await;
    assert_eq!(css.status, StatusCode::OK);
    assert!(css.content_type.unwrap().starts_with("text/css"));
    assert!(css.body.contains("--primary"));
    for probe in ["/livez", "/readyz"] {
        assert_eq!(anon.get(probe).await.status, StatusCode::OK);
    }
}

#[tokio::test]
async fn blank_install_allows_signup_and_rejects_duplicates() {
    let clock = TestClock::new(start());
    let app = open(&clock).await;
    let mut b = Browser::new(app.router(), 3);
    let empty = b.get("/").await;
    assert!(empty.body.contains("No public groups yet"));
    let fields = [
        ("display_name", "June Park"),
        ("handle", "june"),
        ("email", "june@example.test"),
        ("password", "a-long-password"),
    ];
    let page = b.submit("/signup", "/signup", &fields).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    let home = b.get("/").await;
    assert!(home.body.contains("Welcome to Commons, June Park."));
    assert!(home.body.contains("Sign out"));

    let mut other = Browser::new(app.router(), 4);
    let dup = other
        .submit(
            "/signup",
            "/signup",
            &[
                ("display_name", "J"),
                ("handle", "june2"),
                ("email", "june@example.test"),
                ("password", "a-long-password"),
            ],
        )
        .await;
    assert_eq!(dup.status, StatusCode::SEE_OTHER, "{}", dup.body);
    assert_eq!(dup.location.as_deref(), Some("/signup"));
    let again = other.get("/signup").await;
    assert!(again.body.contains("This email is already registered."));
    assert!(
        again.body.contains("value=\"june2\""),
        "typed handle preserved"
    );
    let bad = other
        .submit(
            "/signup",
            "/signup",
            &[
                ("display_name", "Jo"),
                ("handle", "no spaces!"),
                ("email", "x@example.test"),
                ("password", "short"),
            ],
        )
        .await;
    assert_eq!(bad.status, StatusCode::SEE_OTHER);
    let shown = other.get("/signup").await;
    assert!(shown.body.contains("data-flash-error=\"handle\""));
    assert!(shown.body.contains("data-flash-error=\"password\""));
    assert!(shown.body.contains("value=\"Jo\""), "name preserved");
    assert!(!shown.body.contains("short"), "password never echoed");
    // Wrong password: refused with the email kept.
    let wrong = other
        .submit(
            "/login",
            "/login",
            &[
                ("email", "june@example.test"),
                ("password", "not-the-password"),
            ],
        )
        .await;
    assert_eq!(wrong.status, StatusCode::SEE_OTHER);
    let login = other.get("/login").await;
    assert!(login.body.contains("Email or password is wrong."));
    assert!(login.body.contains("value=\"june@example.test\""));
}

#[tokio::test]
async fn neighbour_journey_join_reply_mention_invite_mute_leave() {
    let clock = TestClock::new(start());
    let app = seeded(&clock).await;
    let mut db = app.db();

    // Outsiders see the public group but nothing of the private committee.
    let mut anon = Browser::new(app.router(), 10);
    let home = anon.get("/").await;
    assert!(home.body.contains("Riverside Seed Exchange"));
    assert!(
        !home.body.contains("Elm Court"),
        "private title leaked on discovery"
    );
    assert!(!home.body.contains("Boiler"));
    let hidden = anon.get(&format!("/groups/{COMMITTEE_SLUG}")).await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);
    assert!(!hidden.body.contains("Elm Court"));
    let boiler = thread_titled(&mut db, "Boiler replacement quotes").await;
    assert_eq!(
        anon.get(&format!("/threads/{}", boiler.id)).await.status,
        StatusCode::NOT_FOUND
    );
    let search = anon.get("/search?q=boiler").await;
    assert!(
        !search.body.contains("Boiler replacement"),
        "search leaked private thread"
    );
    let tom = anon.get("/people/tom").await;
    assert_eq!(tom.status, StatusCode::OK);
    assert!(!tom.body.contains("Elm Court") && !tom.body.contains("Bike storage"));

    // Olu finds the seed exchange and joins after a deliberate confirmation.
    let mut olu = Browser::new(app.router(), 11);
    olu.login("olu").await;
    let garden_path = format!("/groups/{GARDEN_SLUG}");
    let garden_page = olu.get(&garden_path).await;
    assert!(garden_page.body.contains("Join this group"));
    assert!(garden_page.body.contains("Tomato seed swap"));
    let confirm = olu.get(&format!("{garden_path}/join")).await;
    assert!(confirm.body.contains("Join Riverside Seed Exchange?"));
    let garden = group(&mut db, GARDEN_SLUG).await;
    let me = user(&mut db, "olu").await;
    assert!(
        Member::filter(Member::fields().key().eq(member_key(garden.id, me.id)))
            .first()
            .exec(&mut db)
            .await
            .unwrap()
            .is_none(),
        "GET must not join"
    );
    let joined = olu
        .submit(
            &format!("{garden_path}/join"),
            &format!("{garden_path}/join"),
            &[],
        )
        .await;
    assert_eq!(joined.status, StatusCode::SEE_OTHER);
    let after = olu.get(&garden_path).await;
    assert!(after.body.contains("You joined Riverside Seed Exchange"));
    assert!(after.body.contains("You are a member"));

    // A repeat join is a state conflict, even though the actor can see the group.
    let duplicate = olu
        .post(&format!("{garden_path}/join"), &[("_csrf", &after.csrf())])
        .await;
    assert_eq!(duplicate.status, StatusCode::CONFLICT);
    assert!(duplicate.body.contains("already a member"));

    // Reply quoting Li's post and mentioning Li (and himself): one notification for Li, none for Olu.
    let swap = thread_titled(&mut db, "Tomato seed swap: Saturday at the community hall").await;
    let li = user(&mut db, "li_wei").await;
    let li_post = Post::filter(Post::fields().thread_id().eq(swap.id))
        .filter(Post::fields().author_id().eq(li.id))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    let thread_path = format!("/threads/{}", swap.id);
    let quote = olu
        .get(&format!("{thread_path}?reply_to={}", li_post.id))
        .await;
    assert!(quote.body.contains("Replying to Li Wei"));
    let before = notifications_for(&mut db, "li_wei").await.len();
    let posted = olu
        .submit(
            &thread_path,
            &format!("{thread_path}/replies"),
            &[
                ("body", "Count me in, @li_wei! I'll bring pots. -- @olu"),
                ("parent_id", &li_post.id.to_string()),
            ],
        )
        .await;
    assert_eq!(posted.status, StatusCode::SEE_OTHER, "{}", posted.body);
    assert!(drain(&app).await >= 1);
    assert!(drain(&app).await == 0);
    let li_notes = notifications_for(&mut db, "li_wei").await;
    assert_eq!(
        li_notes.len(),
        before + 1,
        "reply + mention collapse into one notification"
    );
    assert!(
        notifications_for(&mut db, "olu").await.is_empty(),
        "self-mention suppressed"
    );
    let shown = olu.get(&thread_path).await;
    assert!(shown.body.contains("Count me in"));
    assert!(
        shown.body.contains("data-quote"),
        "reply shows quoted context"
    );

    let mut li_browser = Browser::new(app.router(), 12);
    li_browser.login("li_wei").await;
    let li_inbox = li_browser.get("/inbox").await;
    assert!(li_inbox.body.contains("Olu Adeyemi"));
    assert!(li_inbox.body.contains("mentioned you in"));

    // Accept the committee invitation: confirmation page first, then exactly once.
    let committee = group(&mut db, COMMITTEE_SLUG).await;
    let invite = Invite::filter(Invite::fields().email().eq("olu@commons.test"))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    let inbox = olu.get("/inbox").await;
    assert!(
        inbox.body.contains("Elm Court Building Committee"),
        "invitee sees the invitation"
    );
    let invite_path = format!("/invites/{}", invite.id);
    let accept_path = format!("{invite_path}/accept");
    let accepted = olu.submit(&invite_path, &accept_path, &[]).await;
    assert_eq!(accepted.status, StatusCode::SEE_OTHER, "{}", accepted.body);
    assert_eq!(
        accepted.location.as_deref(),
        Some(format!("/groups/{COMMITTEE_SLUG}").as_str())
    );
    let csrf = olu.get("/inbox").await.csrf();
    let replay = olu.post(&accept_path, &[("_csrf", &csrf)]).await;
    assert_eq!(replay.status, StatusCode::CONFLICT, "invitation replay");
    assert!(replay.body.contains("already accepted"));
    let private = olu.get(&format!("/groups/{COMMITTEE_SLUG}")).await;
    assert!(private.body.contains("Boiler replacement quotes"));
    assert!(
        olu.get("/search?q=boiler")
            .await
            .body
            .contains("Boiler replacement quotes")
    );

    // Mute a private thread, then Tom mentions Olu there: nothing arrives.
    let bikes = thread_titled(&mut db, "Bike storage in the courtyard").await;
    let bikes_path = format!("/threads/{}", bikes.id);
    let muted = olu
        .submit(&bikes_path, &format!("{bikes_path}/mute"), &[])
        .await;
    assert_eq!(muted.status, StatusCode::SEE_OTHER);
    let mut tom = Browser::new(app.router(), 13);
    tom.login("tom").await;
    let tom_reply = tom
        .submit(
            &bikes_path,
            &format!("{bikes_path}/replies"),
            &[("body", "@olu what do you think about a rack?")],
        )
        .await;
    assert_eq!(tom_reply.status, StatusCode::SEE_OTHER);
    // A mention in an unmuted private thread does arrive.
    let boiler_path = format!("/threads/{}", boiler.id);
    tom.submit(
        &boiler_path,
        &format!("{boiler_path}/replies"),
        &[("body", "@olu welcome! The private quotes are above.")],
    )
    .await;
    drain(&app).await;
    let olu_notes = notifications_for(&mut db, "olu").await;
    assert_eq!(
        olu_notes.len(),
        1,
        "muted thread suppressed, unmuted delivered"
    );
    assert_eq!(olu_notes[0].thread_id, boiler.id);
    let badge = olu.get("/inbox").await;
    assert!(badge.body.contains("data-inbox-unread=\"1\""));
    assert!(badge.body.contains("private quotes"));

    // Leave: the private group, its search hits, profile entries and inbox items vanish at once.
    let left = olu
        .submit(
            &format!("/groups/{COMMITTEE_SLUG}"),
            &format!("/groups/{COMMITTEE_SLUG}/leave"),
            &[],
        )
        .await;
    assert_eq!(left.status, StatusCode::SEE_OTHER);
    assert_eq!(left.location.as_deref(), Some("/"));
    assert_eq!(
        olu.get(&format!("/groups/{COMMITTEE_SLUG}")).await.status,
        StatusCode::NOT_FOUND
    );
    assert!(!olu.get("/search?q=boiler").await.body.contains("Boiler"));
    let after_leave = olu.get("/inbox").await;
    assert!(
        after_leave.body.contains("data-inbox-unread=\"0\""),
        "stale private notification counted"
    );
    assert!(
        !after_leave.body.contains("private quotes"),
        "private excerpt leaked after leaving"
    );
    assert!(
        olu.get("/")
            .await
            .body
            .contains("You left Elm Court Building Committee.")
    );
    assert!(
        !olu.get("/").await.body.contains("Elm Court"),
        "private group still listed after leaving"
    );
    assert!(!olu.get("/people/tom").await.body.contains("Elm Court"));

    // The former member's stale tab cannot reply.
    let stale = olu
        .post(
            &format!("{boiler_path}/replies"),
            &[("_csrf", &csrf), ("body", "still here?")],
        )
        .await;
    assert_eq!(
        stale.status,
        StatusCode::NOT_FOUND,
        "former member hidden from private thread"
    );
    assert!(!stale.body.contains("Boiler"));
    let _ = committee;
}

#[tokio::test]
async fn moderation_reports_locks_and_wrong_group_authority() {
    let clock = TestClock::new(start());
    let app = seeded(&clock).await;
    let mut db = app.db();
    let garden = group(&mut db, GARDEN_SLUG).await;
    let slugs = thread_titled(&mut db, "Slugs ate all my lettuce").await;
    let slugs_path = format!("/threads/{}", slugs.id);
    let report = Report::filter(Report::fields().group_id().eq(garden.id))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    let resolve = format!("/groups/{GARDEN_SLUG}/manage/reports/{}/resolve", report.id);

    // A plain member cannot open the manage page or resolve, even by posting directly.
    let mut li = Browser::new(app.router(), 20);
    li.login("li_wei").await;
    assert_eq!(
        li.get(&format!("/groups/{GARDEN_SLUG}/manage"))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let csrf = li.get("/").await.csrf();
    let denied_lock = li
        .post(
            &format!("{slugs_path}/lock"),
            &[("_csrf", &csrf), ("lock", "true"), ("note", "")],
        )
        .await;
    assert_eq!(denied_lock.status, StatusCode::FORBIDDEN);
    assert!(
        denied_lock
            .body
            .contains("Only this group&#39;s moderators")
    );
    let refused = li
        .post(
            &resolve,
            &[("_csrf", &csrf), ("decision", "hide"), ("reason", "trying")],
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert!(refused.body.contains("Only this group&#39;s moderators"));

    // Priya moderates the committee, not the garden: the garden report is out of reach
    // both via the garden URL (403) and by swapping it under her own group (404).
    let mut priya = Browser::new(app.router(), 21);
    priya.login("priya").await;
    let pcsrf = priya.get("/").await.csrf();
    let wrong = priya
        .post(
            &resolve,
            &[
                ("_csrf", &pcsrf),
                ("decision", "dismiss"),
                ("reason", "not mine"),
            ],
        )
        .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    let swapped = priya
        .post(
            &format!(
                "/groups/{COMMITTEE_SLUG}/manage/reports/{}/resolve",
                report.id
            ),
            &[
                ("_csrf", &pcsrf),
                ("decision", "dismiss"),
                ("reason", "swap ids"),
            ],
        )
        .await;
    assert_eq!(swapped.status, StatusCode::NOT_FOUND);
    // Last moderator protection: the committee's only moderator cannot leave.
    let last = priya
        .post(
            &format!("/groups/{COMMITTEE_SLUG}/leave"),
            &[("_csrf", &pcsrf)],
        )
        .await;
    assert_eq!(last.status, StatusCode::CONFLICT);
    assert!(last.body.contains("at least one moderator"));

    // Sam (garden moderator) hides the reported post; counts drop immediately.
    let mut sam = Browser::new(app.router(), 22);
    sam.login("sam").await;
    let list_before = sam.get(&format!("/groups/{GARDEN_SLUG}")).await;
    assert!(
        list_before.body.contains("data-replies=\"2\""),
        "{}",
        list_before.body
    );
    let manage = sam.get(&format!("/groups/{GARDEN_SLUG}/manage")).await;
    assert!(manage.body.contains("Unkind to a beginner"));
    let hidden = sam
        .submit(
            &format!("/groups/{GARDEN_SLUG}/manage"),
            &resolve,
            &[
                ("decision", "hide"),
                ("reason", "Personal attack on a newcomer"),
            ],
        )
        .await;
    assert_eq!(hidden.status, StatusCode::SEE_OTHER, "{}", hidden.body);
    let again = sam
        .submit(
            &format!("/groups/{GARDEN_SLUG}/manage"),
            &resolve,
            &[("decision", "dismiss"), ("reason", "double click")],
        )
        .await;
    assert_eq!(again.status, StatusCode::CONFLICT, "report handled once");
    let rude = Post::filter(Post::fields().id().eq(report.post_id))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rude.state, PostState::Hidden);
    let closed = Report::filter(Report::fields().id().eq(report.id))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(closed.status, ReportStatus::Actioned);
    assert_eq!(
        closed.resolution.as_deref(),
        Some("Personal attack on a newcomer")
    );
    let thread_page = li.get(&slugs_path).await;
    assert!(thread_page.body.contains("Hidden by a moderator"));
    assert!(
        !thread_page.body.contains("shouldn&#39;t be gardening")
            && !thread_page.body.contains("shouldn't be gardening")
    );
    let list_after = sam.get(&format!("/groups/{GARDEN_SLUG}")).await;
    assert!(
        list_after.body.contains("data-replies=\"1\""),
        "reply counter is not stale"
    );
    assert!(
        sam.get(&format!("/groups/{GARDEN_SLUG}/manage"))
            .await
            .body
            .contains("hid post")
    );

    // Lock: Li loaded the thread before the lock; the stale form is refused and nothing is written.
    let li_page = li.get(&slugs_path).await;
    let li_csrf = li_page.csrf();
    let locked = sam
        .submit(
            &slugs_path,
            &format!("{slugs_path}/lock"),
            &[("lock", "true"), ("note", "Cooling off")],
        )
        .await;
    assert_eq!(locked.status, StatusCode::SEE_OTHER);
    let posts_before = Post::filter(Post::fields().thread_id().eq(slugs.id))
        .exec(&mut db)
        .await
        .unwrap()
        .len();
    let late = li
        .post(
            &format!("{slugs_path}/replies"),
            &[("_csrf", &li_csrf), ("body", "one more tip")],
        )
        .await;
    assert_eq!(late.status, StatusCode::CONFLICT);
    assert!(late.body.contains("locked"));
    assert_eq!(
        Post::filter(Post::fields().thread_id().eq(slugs.id))
            .exec(&mut db)
            .await
            .unwrap()
            .len(),
        posts_before
    );
    assert!(li.get(&slugs_path).await.body.contains("Cooling off"));
    // Locking twice is a no-op, unlocking reopens replies.
    let twice = sam
        .submit(
            &slugs_path,
            &format!("{slugs_path}/lock"),
            &[("lock", "true"), ("note", "")],
        )
        .await;
    assert_eq!(twice.status, StatusCode::SEE_OTHER);
    sam.submit(
        &slugs_path,
        &format!("{slugs_path}/lock"),
        &[("lock", "false"), ("note", "")],
    )
    .await;
    let reopened = li
        .submit(
            &slugs_path,
            &format!("{slugs_path}/replies"),
            &[("body", "Thanks everyone")],
        )
        .await;
    assert_eq!(reopened.status, StatusCode::SEE_OTHER);

    // Removing a member: a mention queued before removal is not delivered, and their stale tab is refused.
    let li_user = user(&mut db, "li_wei").await;
    let swap = thread_titled(&mut db, "Tomato seed swap: Saturday at the community hall").await;
    let swap_path = format!("/threads/{}", swap.id);
    let li_swap_csrf = li.get(&swap_path).await.csrf();
    let before = notifications_for(&mut db, "li_wei").await.len();
    sam.submit(
        &swap_path,
        &format!("{swap_path}/replies"),
        &[("body", "@li_wei can you bring the yellow pears?")],
    )
    .await;
    let removed = sam
        .submit(
            &format!("/groups/{GARDEN_SLUG}/manage"),
            &format!("/groups/{GARDEN_SLUG}/manage/members/{}/remove", li_user.id),
            &[("reason", "Repeated spam")],
        )
        .await;
    assert_eq!(removed.status, StatusCode::SEE_OTHER, "{}", removed.body);
    drain(&app).await;
    assert_eq!(
        notifications_for(&mut db, "li_wei").await.len(),
        before,
        "removed recipient got pending work"
    );
    let blocked = li
        .post(
            &format!("{swap_path}/replies"),
            &[("_csrf", &li_swap_csrf), ("body", "hello?")],
        )
        .await;
    assert_eq!(blocked.status, StatusCode::FORBIDDEN);
    assert!(blocked.body.contains("removed you"));
    let rejoin = li
        .post(
            &format!("/groups/{GARDEN_SLUG}/join"),
            &[("_csrf", &li_swap_csrf)],
        )
        .await;
    assert_eq!(
        rejoin.status,
        StatusCode::FORBIDDEN,
        "removed member cannot rejoin by themselves"
    );
    let membership = Member::filter(Member::fields().key().eq(member_key(garden.id, li_user.id)))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(membership.status, MemberStatus::Removed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_lock_and_reply_never_leave_a_reply_after_the_lock() {
    let clock = TestClock::new(start());
    let app = seeded(&clock).await;
    let mut db = app.db();
    let swap = thread_titled(&mut db, "Tomato seed swap: Saturday at the community hall").await;
    let path = format!("/threads/{}", swap.id);
    let mut sam = Browser::new(app.router(), 50);
    sam.login("sam").await;
    let mut li = Browser::new(app.router(), 51);
    li.login("li_wei").await;
    for round in 0..4 {
        let lock_csrf = sam.get(&path).await.csrf();
        let reply_csrf = li.get(&path).await.csrf();
        let before = Post::filter(Post::fields().thread_id().eq(swap.id))
            .exec(&mut db)
            .await
            .unwrap()
            .len();
        let body = format!("race reply {round}");
        let (lock_path, reply_path) = (format!("{path}/lock"), format!("{path}/replies"));
        let lock_fields = [
            ("_csrf", lock_csrf.as_str()),
            ("lock", "true"),
            ("note", "race"),
        ];
        let reply_fields = [("_csrf", reply_csrf.as_str()), ("body", body.as_str())];
        let (locked, replied) = tokio::join!(
            sam.post(&lock_path, &lock_fields),
            li.post(&reply_path, &reply_fields)
        );
        assert_eq!(locked.status, StatusCode::SEE_OTHER);
        let after = Post::filter(Post::fields().thread_id().eq(swap.id))
            .exec(&mut db)
            .await
            .unwrap()
            .len();
        match replied.status {
            StatusCode::SEE_OTHER => assert_eq!(
                after,
                before + 1,
                "accepted reply was committed before the lock"
            ),
            StatusCode::CONFLICT => assert_eq!(after, before, "refused reply left nothing behind"),
            other => panic!("unexpected reply status {other}: {}", replied.body),
        }
        let thread = thread_titled(&mut db, &swap.title).await;
        assert!(thread.locked);
        let unlock_csrf = sam.get(&path).await.csrf();
        sam.post(
            &format!("{path}/lock"),
            &[("_csrf", &unlock_csrf), ("lock", "false"), ("note", "")],
        )
        .await;
    }
}

#[tokio::test]
async fn reactions_toggle_idempotently_and_invites_expire() {
    let clock = TestClock::new(start());
    let app = seeded(&clock).await;
    let mut db = app.db();
    let swap = thread_titled(&mut db, "Tomato seed swap: Saturday at the community hall").await;
    let opener = Post::filter(Post::fields().thread_id().eq(swap.id))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    let path = format!("/threads/{}", swap.id);
    let react = format!("/posts/{}/react", opener.id);
    let mut sam = Browser::new(app.router(), 30);
    sam.login("sam").await;
    for expected in [1, 0, 1, 0, 1] {
        let page = sam.submit(&path, &react, &[("kind", "helpful")]).await;
        assert_eq!(page.status, StatusCode::SEE_OTHER);
        assert_eq!(helpful_count(&mut db, opener.id).await, expected);
    }
    // Outsiders cannot react even if they craft the request.
    let mut mara = Browser::new(app.router(), 31);
    mara.login("mara").await;
    let csrf = mara.get("/").await.csrf();
    let refused = mara
        .post(&react, &[("_csrf", &csrf), ("kind", "thanks")])
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);

    // Mara's invitation lapsed: the operation refuses it even before any sweep ran.
    let expired = Invite::filter(Invite::fields().email().eq("mara@commons.test"))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(expired.status, InviteStatus::Pending);
    let late = mara
        .post(
            &format!("/invites/{}/accept", expired.id),
            &[("_csrf", &csrf)],
        )
        .await;
    assert_eq!(late.status, StatusCode::GONE);
    // Someone else's invitation is refused without revealing the group.
    let olus = Invite::filter(Invite::fields().email().eq("olu@commons.test"))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    let theirs = mara.get(&format!("/invites/{}", olus.id)).await;
    assert_eq!(theirs.status, StatusCode::FORBIDDEN);
    assert!(!theirs.body.contains("Elm Court"));

    // Moderator invites by address; the invite expires after 48 hours of injected time.
    let mut priya = Browser::new(app.router(), 32);
    priya.login("priya").await;
    let manage = format!("/groups/{COMMITTEE_SLUG}/manage");
    let sent = priya
        .submit(
            &manage,
            &format!("{manage}/invites"),
            &[("email", "Mara@Commons.test")],
        )
        .await;
    assert_eq!(sent.status, StatusCode::SEE_OTHER, "{}", sent.body);
    let fresh = Invite::filter(Invite::fields().email().eq("mara@commons.test"))
        .exec(&mut db)
        .await
        .unwrap()
        .into_iter()
        .max_by_key(|i| i.id)
        .unwrap();
    clock.advance(SignedDuration::from_hours(49));
    let mut tx = db.begin().await.unwrap();
    let swept = commons::jobs::expire_invites(&mut tx, clock.now_utc())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        swept, 3,
        "Mara's old and new invitations and Olu's unused one all lapsed"
    );
    // Sessions also lapsed over two days; sign in again first.
    mara.login("mara").await;
    let csrf = mara.get("/").await.csrf();
    assert_eq!(
        mara.post(
            &format!("/invites/{}/accept", fresh.id),
            &[("_csrf", &csrf)]
        )
        .await
        .status,
        StatusCode::GONE
    );
    let swept_again = {
        let mut tx = db.begin().await.unwrap();
        let n = commons::jobs::expire_invites(&mut tx, clock.now_utc())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        n
    };
    assert_eq!(swept_again, 0);
}

#[tokio::test]
async fn notification_delivery_is_idempotent_and_respects_preferences() {
    let clock = TestClock::new(start());
    let app = seeded(&clock).await;
    let mut db = app.db();
    let beans = thread_titled(&mut db, "Who has spare runner bean seeds?").await;
    let path = format!("/threads/{}", beans.id);

    // Priya (thread author) switches the garden to mentions-only: a plain reply does not notify her.
    let mut priya = Browser::new(app.router(), 40);
    priya.login("priya").await;
    let pref = priya
        .submit(
            &format!("/groups/{GARDEN_SLUG}"),
            &format!("/groups/{GARDEN_SLUG}/preferences"),
            &[("notify", "mentions"), ("back", "group")],
        )
        .await;
    assert_eq!(pref.status, StatusCode::SEE_OTHER);
    let before = notifications_for(&mut db, "priya").await.len();
    let mut sam = Browser::new(app.router(), 41);
    sam.login("sam").await;
    sam.submit(
        &path,
        &format!("{path}/replies"),
        &[("body", "I have some purple podded ones.")],
    )
    .await;
    drain(&app).await;
    assert_eq!(notifications_for(&mut db, "priya").await.len(), before);
    // A direct mention still arrives.
    sam.submit(
        &path,
        &format!("{path}/replies"),
        &[("body", "@priya shall I drop them by?")],
    )
    .await;
    drain(&app).await;
    let notes = notifications_for(&mut db, "priya").await;
    assert_eq!(notes.len(), before + 1);

    // Editing the post re-enqueues delivery for the same event: nothing new is written.
    let post_id = notes.iter().max_by_key(|n| n.id).unwrap().post_id;
    let edited = sam
        .submit(
            &format!("/posts/{post_id}/edit"),
            &format!("/posts/{post_id}/edit"),
            &[("body", "@priya shall I drop them by tomorrow?")],
        )
        .await;
    assert_eq!(edited.status, StatusCode::SEE_OTHER, "{}", edited.body);
    assert_eq!(drain(&app).await, 1);
    assert_eq!(notifications_for(&mut db, "priya").await.len(), before + 1);

    // Mark read clears the badge; another person's notification ID is not found.
    let inbox = priya.get("/inbox").await;
    assert!(
        inbox
            .body
            .contains(&format!("data-inbox-unread=\"{}\"", before + 1)),
        "{}",
        inbox.body
    );
    let read_all = priya.submit("/inbox", "/inbox/read", &[]).await;
    assert_eq!(read_all.status, StatusCode::SEE_OTHER);
    assert!(
        priya
            .get("/inbox")
            .await
            .body
            .contains("data-inbox-unread=\"0\"")
    );
    let li_note = notifications_for(&mut db, "li_wei").await.remove(0);
    let csrf = priya.get("/inbox").await.csrf();
    assert_eq!(
        priya
            .post(&format!("/inbox/{}/read", li_note.id), &[("_csrf", &csrf)])
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    // Validation keeps the typed text; an empty reply is refused.
    let empty = sam
        .submit(&path, &format!("{path}/replies"), &[("body", "")])
        .await;
    assert_eq!(empty.status, StatusCode::SEE_OTHER);
    assert_eq!(empty.location.as_deref(), Some(path.as_str()));
    assert!(
        sam.get(&path)
            .await
            .body
            .contains("data-flash-error=\"body\"")
    );

    // Retract leaves a tombstone and keeps the replies after it.
    let mine = Post::filter(Post::fields().thread_id().eq(beans.id))
        .exec(&mut db)
        .await
        .unwrap();
    let sam_user = user(&mut db, "sam").await;
    let first_sam = mine.iter().find(|p| p.author_id == sam_user.id).unwrap();
    let retracted = sam
        .submit(&path, &format!("/posts/{}/retract", first_sam.id), &[])
        .await;
    assert_eq!(retracted.status, StatusCode::SEE_OTHER);
    let page = sam.get(&path).await;
    assert!(page.body.contains("Retracted by its author"));
    assert!(page.body.contains("shall I drop them by"));
    // Others cannot edit or retract it.
    let pcsrf = priya.get(&path).await.csrf();
    let not_author = priya
        .post(
            &format!("/posts/{}/edit", mine.last().unwrap().id),
            &[("_csrf", &pcsrf), ("body", "rewrite")],
        )
        .await;
    assert_eq!(not_author.status, StatusCode::FORBIDDEN);
}
