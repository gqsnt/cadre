//! End-to-end tests through Cadre's in-process HTTP harness with cookie jars,
//! an injected clock, the real worker admission path and the reminder routine.

use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

use atelier::{
    AppRoutes,
    jobs::{NoticeOutcome, SendNotice, deliver_notice},
    models::{
        Booking, BookingStatus, ClassSession, MailboxMessage, SessionId, SessionStatus, User,
        Workshop,
    },
    seed::{DEMO_PASSWORD, JULES_EMAIL, MANAGER_EMAIL, MEMBER_EMAILS, MINA_EMAIL, seed_with},
};
use cadre::{
    CancellationToken, Clock, PasswordHasher, Runtime, TestClock, auth::PasswordHasherConfig,
    jobs::ProcessOutcome,
};
use http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::{SignedDuration, Timestamp};
use topcoat::router::{Body, RemoteAddr};

const ORIGIN: &str = "https://atelier.test";
/// Monday 14 December 2026, 09:00 in Paris. The seed's "Saturday" is 19 December.
const T0: &str = "2026-12-14T08:00:00Z";
/// Saturday 19 December 2026, 10:00 Paris: the one-seat Wheel basics class.
const SAT_AM: &str = "2026-12-19T09:00:00Z";
/// Saturday 19 December 2026, 14:30 Paris: the full Wheel basics class with a queue.
const SAT_PM: &str = "2026-12-19T13:30:00Z";

async fn open(clock: &TestClock) -> Runtime {
    atelier::app()
        .test()
        .clock(clock.clone())
        .config(|config| {
            config.set_public_origin(Some(ORIGIN.into()));
            config.auth_mut().cookie_base = Some("atelier_session".into());
        })
        .open()
        .await
        .unwrap()
}

async fn open_seeded(clock: &TestClock) -> Runtime {
    let app = open(clock).await;
    let hash = PasswordHasher::new(PasswordHasherConfig::default())
        .unwrap()
        .hash_password(DEMO_PASSWORD)
        .await
        .unwrap();
    for expected in [true, false] {
        let mut db = app.db();
        let mut tx = db.begin().await.unwrap();
        assert_eq!(seed_with(&mut tx, &hash).await.unwrap(), expected);
        tx.commit().await.unwrap();
    }
    app
}

fn clock() -> TestClock {
    TestClock::new(T0.parse::<Timestamp>().unwrap())
}

/// A browser: a cookie jar and its own client IP.
struct Client<'a> {
    app: &'a Runtime,
    jar: BTreeMap<String, String>,
    peer: SocketAddr,
}

struct Page {
    status: StatusCode,
    location: Option<String>,
    body: String,
}

impl Page {
    fn csrf(&self) -> String {
        let at = self
            .body
            .find("name=\"_csrf\"")
            .expect("csrf field in page");
        let rest = &self.body[at..];
        let start = rest.find("value=\"").unwrap() + 7;
        let end = rest[start..].find('"').unwrap() + start;
        rest[start..end].to_owned()
    }
}

impl<'a> Client<'a> {
    fn new(app: &'a Runtime, n: u8) -> Self {
        Self {
            app,
            jar: BTreeMap::new(),
            peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, n)), 40000),
        }
    }

    fn cookie_header(&self) -> String {
        self.jar
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    async fn send(&mut self, req: http::request::Builder, body: Body) -> Page {
        let mut req = req.extension(RemoteAddr(self.peer));
        if !self.jar.is_empty() {
            req = req.header(header::COOKIE, self.cookie_header());
        }
        let res = self.app.router().handle(req.body(body).unwrap()).await;
        for value in res.headers().get_all(header::SET_COOKIE) {
            let raw = value.to_str().unwrap();
            let pair = raw.split(';').next().unwrap().trim();
            let (name, val) = pair.split_once('=').unwrap();
            let expired = raw.to_ascii_lowercase().contains("max-age=0") || val.is_empty();
            if expired {
                self.jar.remove(name);
            } else {
                self.jar.insert(name.to_owned(), val.to_owned());
            }
        }
        let status = res.status();
        let location = res
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_owned());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Page {
            status,
            location,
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

    /// Posts with the session CSRF token taken from `from` (any signed-in page).
    async fn act(&mut self, from: &str, path: &str, fields: &[(&str, &str)]) -> Page {
        let csrf = self.get(from).await.csrf();
        let mut all = vec![("_csrf", csrf.as_str())];
        all.extend_from_slice(fields);
        self.post(path, &all).await
    }

    /// Follows one redirect and returns the destination page (consuming any flash).
    async fn follow(&mut self, page: Page) -> Page {
        assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
        let to = page.location.expect("redirect location");
        self.get(&to).await
    }

    async fn login(&mut self, email: &str) {
        let csrf = self.get("/login").await.csrf();
        let page = self
            .post(
                "/login",
                &[
                    ("_csrf", &csrf),
                    ("email", email),
                    ("password", DEMO_PASSWORD),
                ],
            )
            .await;
        assert_eq!(
            page.status,
            StatusCode::SEE_OTHER,
            "login {email}: {}",
            page.body
        );
    }
}

async fn session_at(app: &Runtime, slug: &str, start: &str) -> ClassSession {
    let mut db = app.db();
    let workshop = Workshop::filter(Workshop::fields().slug().eq(slug))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    let start: Timestamp = start.parse().unwrap();
    ClassSession::filter(ClassSession::fields().workshop_id().eq(workshop.id))
        .exec(&mut db)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.starts_at == start)
        .expect("seeded class")
}

async fn bookings_for(app: &Runtime, session: SessionId) -> Vec<Booking> {
    let mut db = app.db();
    let mut rows = Booking::filter(Booking::fields().session_id().eq(session))
        .exec(&mut db)
        .await
        .unwrap();
    rows.sort_by_key(|b| b.id);
    rows
}

async fn user_id(app: &Runtime, email: &str) -> atelier::models::UserId {
    let mut db = app.db();
    User::filter(User::fields().email().eq(email))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap()
        .id
}

async fn mail_for(app: &Runtime, email: &str) -> Vec<MailboxMessage> {
    let uid = user_id(app, email).await;
    let mut db = app.db();
    MailboxMessage::filter(MailboxMessage::fields().user_id().eq(uid))
        .exec(&mut db)
        .await
        .unwrap()
}

/// Runs the real worker admission loop until no job is due.
async fn drain_jobs(app: &Runtime) -> usize {
    let arbiter = app.admission().expect("worker admission");
    let mut acked = 0;
    loop {
        match arbiter.process_one(CancellationToken::new()).await.unwrap() {
            ProcessOutcome::Idle => return acked,
            ProcessOutcome::Acked { .. } => acked += 1,
            other => panic!("unexpected job outcome {other:?}"),
        }
    }
}

fn confirmed(rows: &[Booking]) -> usize {
    rows.iter()
        .filter(|b| b.status == BookingStatus::Confirmed)
        .count()
}

#[tokio::test]
async fn model_schema_matches_migrations() -> cadre::Result<()> {
    cadre::verify_schema_matches_migrations(&atelier::PRIMARY_SCHEMA, &Default::default(), true)
        .await
}

#[test]
fn all_migration_files_are_embedded() -> cadre::Result<()> {
    let dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("migrations");
    let files = atelier::PRIMARY_SCHEMA.migrations();
    assert_eq!(dir.read_dir()?.count(), files.migrations().len());
    for file in files.migrations() {
        let path = dir.join(format!("{:04}_{}.sql", file.id(), file.name()));
        assert_eq!(std::fs::read_to_string(path)?, file.sql());
    }
    Ok(())
}

#[tokio::test]
async fn cli_migrates_a_fresh_database_and_describes_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("cadre.toml");
    let settings = include_str!("../cadre.toml").replace(
        "atelier.db",
        dir.path().join("atelier.db").to_str().unwrap(),
    );
    std::fs::write(&config, settings).unwrap();
    let config = config.to_str().unwrap();

    let mut out = Vec::new();
    atelier::app()
        .run_with(["atelier", "--config", config, "migrate"], &mut out)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&out).contains("1 app migrations applied"));

    out.clear();
    atelier::app()
        .run_with(
            ["atelier", "--config", config, "describe", "--json"],
            &mut out,
        )
        .await
        .unwrap();
    let description: serde_json::Value = serde_json::from_slice(&out).unwrap();
    let routes = description["routes"].as_array().unwrap();
    for (method, path) in [
        ("GET", "/workshops/{slug}"),
        ("POST", "/classes/{session_id}/reserve"),
        ("GET", "/teach/classes/{session_id}"),
        ("POST", "/manage/classes/{session_id}"),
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
    let text = description.to_string();
    assert!(text.contains("atelier.send_notice"));
    assert!(text.contains("atelier.reminder_sweep"));
}

#[tokio::test]
async fn stylesheet_is_served_and_linked() {
    let clock = clock();
    let app = open(&clock).await;
    let mut guest = Client::new(&app, 1);
    let res = app
        .router()
        .handle(
            Request::get(format!("{ORIGIN}/assets/app.css"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        res.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/css")
    );
    let css = res.into_body().collect().await.unwrap().to_bytes();
    assert!(css.len() > 1000);
    assert!(String::from_utf8_lossy(&css).contains("--primary"));
    let home = guest.get("/").await;
    assert_eq!(home.status, StatusCode::OK);
    assert!(home.body.contains("href=\"/assets/app.css\""));
    // A blank install still allows registration and shows a useful empty programme.
    assert!(home.body.contains("Nothing scheduled this week"));
    let csrf = guest.get("/signup").await.csrf();
    let page = guest
        .post(
            "/signup",
            &[
                ("_csrf", &csrf),
                ("name", "First Member"),
                ("email", "first@example.test"),
                ("password", "a-long-password"),
            ],
        )
        .await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    let programme = guest.follow(page).await;
    assert!(programme.body.contains("Welcome, First Member!"));
    assert!(programme.body.contains("No classes match"));
}

/// The brief's walkthrough, end to end.
#[tokio::test]
async fn walkthrough_from_programme_to_class_cancellation() {
    let clock = clock();
    let app = open_seeded(&clock).await;
    let am = session_at(&app, "wheel-basics", SAT_AM).await;
    let routes = AppRoutes::new();

    // Guest browses: home, Saturday ceramics, Mina's profile, the workshop.
    let mut guest = Client::new(&app, 1);
    let home = guest.get("/").await;
    assert_eq!(home.status, StatusCode::OK);
    assert!(home.body.contains("Wheel basics"));
    let filtered = guest
        .get("/workshops?discipline=ceramics&date=2026-12-19")
        .await;
    assert!(filtered.body.contains("Wheel basics"));
    assert!(!filtered.body.contains("Street portraits"));
    assert!(filtered.body.contains("Last seat available"));
    assert!(filtered.body.contains("Full · 1 waiting"));
    let nothing = guest.get("/workshops?q=underwater+basket").await;
    assert!(nothing.body.contains("No classes match"));
    let bad = guest.get("/workshops?discipline=knitting").await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    let mina = guest.get("/instructors/mina-okafor").await;
    assert!(mina.body.contains("Ceramicist"));
    assert!(mina.body.contains("Wheel basics"));
    let workshop = guest.get("/workshops/wheel-basics").await;
    assert!(workshop.body.contains("Join free to book"));
    assert!(workshop.body.contains("10:00–12:30 Paris time (CET)"));
    let signup_link = format!("/signup?workshop=wheel-basics&amp;selected={}", am.id);
    assert!(workshop.body.contains(&signup_link), "{}", workshop.body);
    assert!(!workshop.body.contains("Roster"));

    // Signup keeps the chosen date, then reserve the last seat.
    let signup = guest
        .get(&format!("/signup?workshop=wheel-basics&selected={}", am.id))
        .await;
    let csrf = signup.csrf();
    let selected = am.id.to_string();
    let created = guest
        .post(
            "/signup",
            &[
                ("_csrf", &csrf),
                ("name", "Eva Rossi"),
                ("email", "eva@example.test"),
                ("password", "eva-long-password"),
                ("workshop", "wheel-basics"),
                ("selected", &selected),
            ],
        )
        .await;
    assert_eq!(
        created.location.as_deref(),
        Some(format!("/workshops/wheel-basics?selected={}", am.id).as_str())
    );
    let back = guest.follow(created).await;
    assert!(back.body.contains("Welcome, Eva Rossi!"));
    assert!(back.body.contains("Reserve a seat"));
    let eva = &mut guest;
    let reserve = routes.reserve.url(am.id).unwrap().as_str().to_owned();
    let done = eva.act("/bookings", &reserve, &[]).await;
    let bookings = eva.follow(done).await;
    assert!(bookings.body.contains("Seat confirmed"));
    assert!(bookings.body.contains("1 upcoming · 0 waiting"));
    assert_eq!(confirmed(&bookings_for(&app, am.id).await), 4);

    // Ana finds it full: queueing needs explicit consent, then shows her position.
    let mut ana = Client::new(&app, 2);
    ana.login(MEMBER_EMAILS[0]).await;
    let page = ana.get("/workshops/wheel-basics").await;
    assert!(page.body.contains("Join the waiting list"));
    let waitlist = routes.waitlist.url(am.id).unwrap().as_str().to_owned();
    let refused = ana.act("/bookings", &waitlist, &[]).await;
    let refused = ana.follow(refused).await;
    assert!(
        refused
            .body
            .contains("Tick the box to agree to automatic booking")
    );
    let queued = ana
        .act("/bookings", &waitlist, &[("auto_promote", "true")])
        .await;
    let queued = ana.follow(queued).await;
    assert!(queued.body.contains("You are number 1 on the waiting list"));
    let direct = ana.act("/bookings", &reserve, &[]).await;
    assert!(
        ana.follow(direct)
            .await
            .body
            .contains("already have a place")
    );

    // Eva cancels: Ana is promoted in the same transaction and emailed by the worker.
    let eva_id = user_id(&app, "eva@example.test").await;
    let eva_booking = bookings_for(&app, am.id)
        .await
        .into_iter()
        .find(|b| b.user_id == eva_id)
        .expect("eva's booking");
    let cancel = routes
        .cancel_booking
        .url(eva_booking.id)
        .unwrap()
        .as_str()
        .to_owned();
    let cancelled = eva.act("/bookings", &cancel, &[]).await;
    assert!(
        eva.follow(cancelled)
            .await
            .body
            .contains("Booking cancelled")
    );
    let ana_id = user_id(&app, MEMBER_EMAILS[0]).await;
    let ana_row = bookings_for(&app, am.id)
        .await
        .into_iter()
        .find(|b| b.user_id == ana_id)
        .unwrap();
    assert_eq!(ana_row.status, BookingStatus::Confirmed);
    let ana_page = ana.get("/bookings").await;
    assert!(ana_page.body.contains("0 waiting"), "{}", ana_page.body);
    assert!(drain_jobs(&app).await >= 2);
    let ana_mail = mail_for(&app, MEMBER_EMAILS[0]).await;
    assert!(
        ana_mail
            .iter()
            .any(|m| m.subject.starts_with("A seat opened"))
    );
    let mailbox = ana.get("/mailbox").await;
    assert!(mailbox.body.contains("A seat opened"));
    // Eva's confirmation was queued but she cancelled before delivery: stale, not sent.
    assert!(mail_for(&app, "eva@example.test").await.is_empty());

    // Rosters: Mina yes, Jules no, members no.
    let roster = routes.roster.url(am.id).unwrap().to_string();
    let mut mina = Client::new(&app, 3);
    mina.login(MINA_EMAIL).await;
    let page = mina.get(&roster).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Ana Lima"));
    assert!(page.body.contains("Attendance opens when the class starts"));
    let mut jules = Client::new(&app, 4);
    jules.login(JULES_EMAIL).await;
    let refused = jules.get(&roster).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert!(
        refused
            .body
            .contains("Class rosters open only for the class's own instructor")
    );
    assert_eq!(ana.get(&roster).await.status, StatusCode::FORBIDDEN);
    assert_eq!(ana.get("/manage").await.status, StatusCode::FORBIDDEN);
    assert_eq!(mina.get("/manage").await.status, StatusCode::FORBIDDEN);
    let cancel_class = routes.cancel_class.url(am.id).unwrap().as_str().to_owned();
    let csrf = jules.get("/teach").await.csrf();
    let forbidden = jules
        .post(
            &cancel_class,
            &[("_csrf", &csrf), ("reason", "Not my class")],
        )
        .await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN);
    // An anonymous visitor cannot reach member pages at all.
    let anonymous = Client::new(&app, 9).get("/bookings").await;
    assert!(anonymous.status.is_redirection(), "{}", anonymous.status);
    assert!(anonymous.location.unwrap().starts_with("/login"));

    // The manager cancels the class with a reason: everyone is informed, nobody promoted.
    let pm = session_at(&app, "wheel-basics", SAT_PM).await;
    let mut claire = Client::new(&app, 5);
    claire.login(MANAGER_EMAIL).await;
    assert!(claire.get("/manage").await.body.contains("Studio admin"));
    let short = claire
        .act(&roster, &cancel_class, &[("reason", "no")])
        .await;
    assert!(claire.follow(short).await.body.contains("field-error"));
    let done = claire
        .act(
            &roster,
            &cancel_class,
            &[("reason", "The kiln is being repaired.")],
        )
        .await;
    assert!(
        claire
            .follow(done)
            .await
            .body
            .contains("4 participant(s) will be informed")
    );
    let rows = bookings_for(&app, am.id).await;
    assert!(rows.iter().all(|b| !b.status.is_active()));
    assert_eq!(
        rows.iter()
            .filter(|b| b.status == BookingStatus::ClassCancelled)
            .count(),
        4
    );
    let again = claire
        .act(
            &roster,
            &cancel_class,
            &[("reason", "The kiln is being repaired.")],
        )
        .await;
    assert!(
        claire
            .follow(again)
            .await
            .body
            .contains("cancelled this class")
    );
    drain_jobs(&app).await;
    let ana_mail = mail_for(&app, MEMBER_EMAILS[0]).await;
    assert!(
        ana_mail
            .iter()
            .any(|m| m.subject.starts_with("Cancelled: Wheel basics") && m.body.contains("kiln"))
    );
    let workshop = ana.get("/workshops/wheel-basics").await;
    assert!(
        workshop
            .body
            .contains("Cancelled by the studio: The kiln is being repaired.")
    );
    // The other class was untouched.
    assert_eq!(confirmed(&bookings_for(&app, pm.id).await), 3);
}

#[tokio::test]
async fn simultaneous_last_seat_submissions_confirm_exactly_one() {
    let clock = clock();
    let app = open_seeded(&clock).await;
    let am = session_at(&app, "wheel-basics", SAT_AM).await;
    let reserve = AppRoutes::new()
        .reserve
        .url(am.id)
        .unwrap()
        .as_str()
        .to_owned();
    let mut ana = Client::new(&app, 2);
    ana.login(MEMBER_EMAILS[0]).await;
    let mut jules_member = Client::new(&app, 3);
    // Jules is an instructor, but not of this class, so may book it.
    jules_member.login(JULES_EMAIL).await;
    let a = ana.get("/bookings").await.csrf();
    let b = jules_member.get("/bookings").await.csrf();
    let (fa, fb) = ([("_csrf", a.as_str())], [("_csrf", b.as_str())]);
    let (ra, rb) = tokio::join!(ana.post(&reserve, &fa), jules_member.post(&reserve, &fb));
    let locations = [ra.location.clone().unwrap(), rb.location.clone().unwrap()];
    assert_eq!(
        locations.iter().filter(|l| *l == "/bookings").count(),
        1,
        "{locations:?}"
    );
    let rows = bookings_for(&app, am.id).await;
    assert_eq!(confirmed(&rows), 4, "capacity is never exceeded");
    let page = if ra.location.as_deref() == Some("/bookings") {
        jules_member.follow(rb).await
    } else {
        ana.follow(ra).await
    };
    assert!(
        page.body
            .contains("This class is full. Join the waiting list")
    );
}

/// FIFO by join time, then by ID for exact ties; capacity increases promote first.
#[tokio::test]
async fn queue_promotes_in_fifo_order_with_ties_broken_by_id() {
    let clock = clock();
    let app = open_seeded(&clock).await;
    let pm = session_at(&app, "wheel-basics", SAT_PM).await;
    let routes = AppRoutes::new();
    let waitlist = routes.waitlist.url(pm.id).unwrap().as_str().to_owned();
    // Dev queued 300 minutes before T0 in the seed. Three more join at the same instant.
    let mut clients = Vec::new();
    for (n, name) in ["Kim", "Lou", "Max"].into_iter().enumerate() {
        let mut c = Client::new(&app, 20 + n as u8);
        let csrf = c.get("/signup").await.csrf();
        let email = format!("{}@example.test", name.to_lowercase());
        let page = c
            .post(
                "/signup",
                &[
                    ("_csrf", &csrf),
                    ("name", name),
                    ("email", &email),
                    ("password", "long-enough-pw"),
                ],
            )
            .await;
        assert_eq!(page.status, StatusCode::SEE_OTHER);
        let queued = c
            .act("/bookings", &waitlist, &[("auto_promote", "true")])
            .await;
        let page = c.follow(queued).await;
        assert!(
            page.body
                .contains(&format!("You are number {} on the waiting list", n + 2))
        );
        clients.push((c, email));
    }
    let rows = bookings_for(&app, pm.id).await;
    let waiting: Vec<_> = rows
        .iter()
        .filter(|b| b.status == BookingStatus::Waiting)
        .collect();
    assert_eq!(waiting.len(), 4);
    assert!(
        waiting[1].joined_at == waiting[2].joined_at
            && waiting[2].joined_at == waiting[3].joined_at
    );

    // Ben cancels his confirmed seat: Dev (earliest join) is promoted, not the tie group.
    let mut ben = Client::new(&app, 30);
    ben.login(MEMBER_EMAILS[1]).await;
    let ben_id = user_id(&app, MEMBER_EMAILS[1]).await;
    let ben_booking = rows.iter().find(|b| b.user_id == ben_id).unwrap();
    let cancel = routes
        .cancel_booking
        .url(ben_booking.id)
        .unwrap()
        .as_str()
        .to_owned();
    ben.act("/bookings", &cancel, &[]).await;
    let dev_id = user_id(&app, MEMBER_EMAILS[3]).await;
    let rows = bookings_for(&app, pm.id).await;
    assert_eq!(
        rows.iter().find(|b| b.user_id == dev_id).unwrap().status,
        BookingStatus::Confirmed
    );

    // The manager adds two seats: the two lowest IDs among the tied group are promoted.
    let mut claire = Client::new(&app, 31);
    claire.login(MANAGER_EMAIL).await;
    let edit = routes.edit_class.url(pm.id).unwrap().to_string();
    let update = routes.update_class.url(pm.id).unwrap().as_str().to_owned();
    let mina_profile = pm.instructor_id.to_string();
    let saved = claire
        .act(
            &edit,
            &update,
            &[
                ("instructor_id", &mina_profile),
                ("date", "2026-12-19"),
                ("start_time", "14:30"),
                ("capacity", "5"),
            ],
        )
        .await;
    assert!(
        claire
            .follow(saved)
            .await
            .body
            .contains("2 person(s) promoted")
    );
    let rows = bookings_for(&app, pm.id).await;
    let tied: Vec<_> = rows
        .iter()
        .filter(|b| b.joined_at == clock.now_utc())
        .collect();
    assert_eq!(tied.len(), 3);
    assert_eq!(tied[0].status, BookingStatus::Confirmed);
    assert_eq!(tied[1].status, BookingStatus::Confirmed);
    assert_eq!(tied[2].status, BookingStatus::Waiting);
    assert_eq!(confirmed(&rows), 5);

    // Capacity can never drop below the confirmed count; nothing changes.
    let refused = claire
        .act(
            &edit,
            &update,
            &[
                ("instructor_id", &mina_profile),
                ("date", "2026-12-19"),
                ("start_time", "14:30"),
                ("capacity", "2"),
            ],
        )
        .await;
    let page = claire.follow(refused).await;
    assert!(
        page.body
            .contains("Capacity cannot go below the 5 confirmed seat(s)")
    );
    assert!(page.body.contains("value=\"2\""), "old input is preserved");
    let session = session_at(&app, "wheel-basics", SAT_PM).await;
    assert_eq!(session.capacity, 5);
    // A DST-ambiguous local time is refused rather than guessed.
    let create = routes.create_class.url_static().as_str().to_owned();
    let wid = session.workshop_id.to_string();
    let ambiguous = claire
        .act(
            "/manage",
            &create,
            &[
                ("workshop_id", &wid),
                ("instructor_id", &mina_profile),
                ("date", "2027-03-28"),
                ("start_time", "02:30"),
                ("capacity", "4"),
            ],
        )
        .await;
    assert!(
        claire
            .follow(ambiguous)
            .await
            .body
            .contains("skipped or repeated by a daylight-saving change")
    );
}

#[tokio::test]
async fn repeated_cancellation_changes_nothing_the_second_time() {
    let clock = clock();
    let app = open_seeded(&clock).await;
    let pm = session_at(&app, "wheel-basics", SAT_PM).await;
    let routes = AppRoutes::new();
    let mut ana = Client::new(&app, 2);
    ana.login(MEMBER_EMAILS[0]).await;
    let ana_id = user_id(&app, MEMBER_EMAILS[0]).await;
    let booking = bookings_for(&app, pm.id)
        .await
        .into_iter()
        .find(|b| b.user_id == ana_id)
        .unwrap();
    let cancel = routes
        .cancel_booking
        .url(booking.id)
        .unwrap()
        .as_str()
        .to_owned();
    let first = ana.act("/bookings", &cancel, &[]).await;
    assert!(ana.follow(first).await.body.contains("Booking cancelled"));
    let second = ana.act("/bookings", &cancel, &[]).await;
    assert!(
        ana.follow(second)
            .await
            .body
            .contains("already closed. Nothing changed")
    );
    let rows = bookings_for(&app, pm.id).await;
    assert_eq!(confirmed(&rows), 3, "one promotion, not two");
    assert_eq!(
        rows.iter()
            .filter(|b| b.status == BookingStatus::Waiting)
            .count(),
        0
    );
    // Another member cannot even see Ana's booking.
    let mut ben = Client::new(&app, 3);
    ben.login(MEMBER_EMAILS[1]).await;
    assert_eq!(
        ben.act("/bookings", &cancel, &[]).await.status,
        StatusCode::NOT_FOUND
    );
    // Exactly one promotion notice is delivered, and redelivery is a no-op.
    drain_jobs(&app).await;
    let dev_mail = mail_for(&app, MEMBER_EMAILS[3]).await;
    assert_eq!(dev_mail.len(), 1);
    let dev_id = user_id(&app, MEMBER_EMAILS[3]).await;
    let dev_booking = bookings_for(&app, pm.id)
        .await
        .into_iter()
        .find(|b| b.user_id == dev_id)
        .unwrap();
    let mut db = app.db();
    let again = deliver_notice(
        &mut db,
        &SendNotice::new(dev_booking.id, atelier::jobs::Notice::Promoted),
        clock.now_utc(),
    )
    .await
    .unwrap();
    assert_eq!(again, NoticeOutcome::AlreadyDelivered);
    assert_eq!(mail_for(&app, MEMBER_EMAILS[3]).await.len(), 1);
}

#[tokio::test]
async fn reminders_are_queued_once_and_rechecked_before_delivery() {
    let clock = clock();
    let app = open_seeded(&clock).await;
    let runner = app.routine_runner().expect("routines");
    runner.tick_once().await.unwrap();
    // Tomorrow 18:00 Paris street portraits (Ana) is inside 24 h at T0 + 10 h.
    clock.advance(SignedDuration::from_hours(10));
    runner.tick_once().await.unwrap();
    let soon = session_at(&app, "street-portraits", "2026-12-15T17:00:00Z").await;
    let ana_booking = bookings_for(&app, soon.id).await.remove(0);
    assert!(ana_booking.reminder_queued_at.is_some());
    // The Saturday classes are more than 24 hours away: no reminder yet.
    let am = session_at(&app, "wheel-basics", SAT_AM).await;
    assert!(
        bookings_for(&app, am.id)
            .await
            .iter()
            .all(|b| b.reminder_queued_at.is_none())
    );
    // A second sweep does not queue it again.
    clock.advance(SignedDuration::from_mins(15));
    runner.tick_once().await.unwrap();
    assert_eq!(drain_jobs(&app).await, 1);
    let mail = mail_for(&app, MEMBER_EMAILS[0]).await;
    assert_eq!(mail.len(), 1);
    assert!(mail[0].subject.contains("Street portraits"));
    assert!(mail[0].body.contains("Paris time"));

    // Stale reminder: Chloé's Saturday reminder is queued, then the class is cancelled
    // before the worker runs. The reminder is skipped; the cancellation is delivered.
    let t_sat_eve = "2026-12-18T12:00:00Z".parse::<Timestamp>().unwrap();
    clock.advance(t_sat_eve.duration_since(clock.now_utc()));
    runner.tick_once().await.unwrap();
    let chloe_id = user_id(&app, MEMBER_EMAILS[2]).await;
    let chloe_am = bookings_for(&app, am.id)
        .await
        .into_iter()
        .find(|b| b.user_id == chloe_id)
        .unwrap();
    assert!(chloe_am.reminder_queued_at.is_some());
    let mut mina = Client::new(&app, 3);
    mina.login(MINA_EMAIL).await;
    let roster = AppRoutes::new().roster.url(am.id).unwrap().to_string();
    let cancel = AppRoutes::new()
        .cancel_class
        .url(am.id)
        .unwrap()
        .as_str()
        .to_owned();
    mina.act(&roster, &cancel, &[("reason", "Mina is unwell today.")])
        .await;
    drain_jobs(&app).await;
    let chloe_mail = mail_for(&app, MEMBER_EMAILS[2]).await;
    assert!(
        chloe_mail
            .iter()
            .all(|m| !m.subject.starts_with("Reminder:")),
        "{chloe_mail:?}"
    );
    assert!(
        chloe_mail
            .iter()
            .any(|m| m.subject.starts_with("Cancelled: Wheel basics"))
    );

    // A reminder that wakes after the class started is stale too.
    let pm = session_at(&app, "wheel-basics", SAT_PM).await;
    let ben_id = user_id(&app, MEMBER_EMAILS[1]).await;
    let ben_pm = bookings_for(&app, pm.id)
        .await
        .into_iter()
        .find(|b| b.user_id == ben_id)
        .unwrap();
    clock.advance(pm.starts_at.duration_since(clock.now_utc()));
    let mut db = app.db();
    let late = deliver_notice(
        &mut db,
        &SendNotice::new(ben_pm.id, atelier::jobs::Notice::Reminder),
        clock.now_utc(),
    )
    .await
    .unwrap();
    assert_eq!(late, NoticeOutcome::Stale);
}

#[tokio::test]
async fn changes_close_exactly_at_start_and_attendance_opens_then() {
    let clock = clock();
    let app = open_seeded(&clock).await;
    let routes = AppRoutes::new();
    let hand_sun = session_at(&app, "hand-building", "2026-12-20T09:00:00Z").await;
    let reserve = routes.reserve.url(hand_sun.id).unwrap().as_str().to_owned();
    // One second before the start: still open. (Sign in after moving the clock.)
    clock
        .advance(hand_sun.starts_at.duration_since(clock.now_utc()) - SignedDuration::from_secs(1));
    let mut ben = Client::new(&app, 2);
    ben.login(MEMBER_EMAILS[1]).await;
    let mut chloe = Client::new(&app, 3);
    chloe.login(MEMBER_EMAILS[2]).await;
    let ok = ben.act("/bookings", &reserve, &[]).await;
    assert_eq!(ok.location.as_deref(), Some("/bookings"));
    let mut mina = Client::new(&app, 4);
    mina.login(MINA_EMAIL).await;
    let ben_id = user_id(&app, MEMBER_EMAILS[1]).await;
    let ben_booking = bookings_for(&app, hand_sun.id)
        .await
        .into_iter()
        .find(|b| b.user_id == ben_id)
        .unwrap();
    let attend = routes
        .attendance
        .url((hand_sun.id, ben_booking.id))
        .unwrap()
        .as_str()
        .to_owned();
    let roster = routes.roster.url(hand_sun.id).unwrap().to_string();
    let early = mina.act(&roster, &attend, &[("attended", "true")]).await;
    assert!(
        mina.follow(early)
            .await
            .body
            .contains("Attendance can be recorded once the class has started")
    );
    // Exactly at the start: closed for bookings and cancellations, open for attendance.
    clock.advance(SignedDuration::from_secs(1));
    let late = chloe.act("/bookings", &reserve, &[]).await;
    assert!(
        chloe
            .follow(late)
            .await
            .body
            .contains("This class has started")
    );
    let cancel = routes
        .cancel_booking
        .url(ben_booking.id)
        .unwrap()
        .as_str()
        .to_owned();
    let late_cancel = ben.act("/bookings", &cancel, &[]).await;
    assert!(
        ben.follow(late_cancel)
            .await
            .body
            .contains("This class has started")
    );
    let present = mina.act(&roster, &attend, &[("attended", "true")]).await;
    assert!(mina.follow(present).await.body.contains("Attendance saved"));
    let row = bookings_for(&app, hand_sun.id)
        .await
        .into_iter()
        .find(|b| b.user_id == ben_id)
        .unwrap();
    assert_eq!(row.attended, Some(true));
    assert_eq!(row.status, BookingStatus::Confirmed);
    let page = ben.get("/bookings").await;
    assert!(page.body.contains("Attended"));
    let session = session_at(&app, "hand-building", "2026-12-20T09:00:00Z").await;
    assert_eq!(session.status, SessionStatus::Scheduled);
}

#[tokio::test]
async fn manager_creates_an_instructor_workshop_and_date() {
    let clock = clock();
    let app = open_seeded(&clock).await;
    let mut claire = Client::new(&app, 2);
    claire.login(MANAGER_EMAIL).await;
    let created = claire
        .act(
            "/manage",
            "/manage/instructors",
            &[
                ("instructor_name", "Rosa Vidal"),
                ("instructor_slug", "rosa-vidal"),
                ("craft", "Printmaker"),
                ("bio", "Linocut and risograph."),
                ("account_email", MEMBER_EMAILS[3]),
            ],
        )
        .await;
    assert!(
        claire
            .follow(created)
            .await
            .body
            .contains("Instructor Rosa Vidal saved")
    );
    let dup = claire
        .act(
            "/manage",
            "/manage/instructors",
            &[
                ("instructor_name", "Rosa Again"),
                ("instructor_slug", "rosa-vidal"),
                ("craft", "x"),
                ("bio", "y"),
                ("account_email", ""),
            ],
        )
        .await;
    let page = claire.follow(dup).await;
    assert!(page.body.contains("This URL name is already used"));
    assert!(page.body.contains("Rosa Again"), "old input preserved");
    let ws = claire
        .act(
            "/manage",
            "/manage/workshops",
            &[
                ("title", "Lino printing"),
                ("workshop_slug", "lino-printing"),
                ("discipline", "photography"),
                ("level", "beginner"),
                ("summary", "Carve and print."),
                ("materials", "Provided"),
                ("access", "Step-free"),
                ("location", "Studio"),
                ("duration_minutes", "90"),
            ],
        )
        .await;
    assert!(
        claire
            .follow(ws)
            .await
            .body
            .contains("Workshop Lino printing saved")
    );
    let mut db = app.db();
    let workshop = Workshop::filter(Workshop::fields().slug().eq("lino-printing"))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    let rosa = atelier::models::Instructor::filter(
        atelier::models::Instructor::fields()
            .slug()
            .eq("rosa-vidal"),
    )
    .first()
    .exec(&mut db)
    .await
    .unwrap()
    .unwrap();
    let (wid, iid) = (workshop.id.to_string(), rosa.id.to_string());
    let past = claire
        .act(
            "/manage",
            "/manage/classes",
            &[
                ("workshop_id", &wid),
                ("instructor_id", &iid),
                ("date", "2026-12-01"),
                ("start_time", "10:00"),
                ("capacity", "4"),
            ],
        )
        .await;
    assert!(
        claire
            .follow(past)
            .await
            .body
            .contains("Pick a date and time in the future")
    );
    let ok = claire
        .act(
            "/manage",
            "/manage/classes",
            &[
                ("workshop_id", &wid),
                ("instructor_id", &iid),
                ("date", "2026-12-22"),
                ("start_time", "19:00"),
                ("capacity", "4"),
            ],
        )
        .await;
    assert!(
        claire
            .follow(ok)
            .await
            .body
            .contains("Lino printing scheduled for Tue 22 Dec, 19:00–20:30 Paris time (CET)")
    );
    // Dev now teaches: his account was promoted and he can open his own roster.
    let mut dev = Client::new(&app, 3);
    dev.login(MEMBER_EMAILS[3]).await;
    let teach = dev.get("/teach").await;
    assert_eq!(teach.status, StatusCode::OK);
    assert!(teach.body.contains("Lino printing"));
}

#[tokio::test]
async fn database_rejects_empty_capacity_and_backwards_times() {
    let clock = clock();
    let app = open_seeded(&clock).await;
    let template = session_at(&app, "wheel-basics", SAT_AM).await;
    let pm = session_at(&app, "wheel-basics", SAT_PM).await;
    let ana_id = user_id(&app, MEMBER_EMAILS[0]).await;
    let mut db = app.db();
    let start: Timestamp = SAT_AM.parse().unwrap();
    for (capacity, end) in [
        (0, start + SignedDuration::from_hours(1)),
        (4, start - SignedDuration::from_hours(1)),
    ] {
        let mut tx = db.begin().await.unwrap();
        let result = ClassSession::create()
            .workshop_id(template.workshop_id)
            .instructor_id(template.instructor_id)
            .starts_at(start)
            .ends_at(end)
            .capacity(capacity)
            .status(SessionStatus::Scheduled)
            .cancel_reason(None)
            .version(1)
            .exec(&mut tx)
            .await;
        assert!(
            result.is_err(),
            "capacity {capacity}, end {end} must be refused"
        );
        drop(tx);
    }
    // Two active bookings for one member and class are refused by the unique slot.
    let mut tx = db.begin().await.unwrap();
    let duplicate = Booking::create()
        .session_id(pm.id)
        .user_id(ana_id)
        .status(BookingStatus::Waiting)
        .active_slot(Some(atelier::models::active_slot(pm.id, ana_id)))
        .auto_promote(true)
        .joined_at(start)
        .confirmed_at(None)
        .closed_at(None)
        .attended(None)
        .reminder_queued_at(None)
        .exec(&mut tx)
        .await;
    assert!(duplicate.is_err());
}

#[tokio::test]
async fn guest_forms_submit_a_date_only_when_one_was_chosen() {
    // A real browser serializes even an empty hidden input. An empty string
    // cannot deserialize as a SessionId, so omit the field on plain sign-in.
    let app = open_seeded(&clock()).await;
    let am = session_at(&app, "wheel-basics", SAT_AM).await;
    let mut guest = Client::new(&app, 91);
    for route in ["/login", "/signup"] {
        let blank = guest.get(route).await;
        assert_eq!(blank.status, StatusCode::OK);
        assert!(!blank.body.contains("name=\"selected\""));
        let target = format!("{route}?workshop=wheel-basics&selected={}", am.id);
        let picked = guest.get(&target).await;
        assert!(
            picked
                .body
                .contains(&format!("name=\"selected\" value=\"{}\"", am.id))
        );
    }
    let csrf = guest.get("/login").await.csrf();
    let result = guest
        .post(
            "/login",
            &[
                ("_csrf", &csrf),
                ("email", MANAGER_EMAIL),
                ("password", DEMO_PASSWORD),
            ],
        )
        .await;
    assert_eq!(result.location.as_deref(), Some("/manage"));
}
