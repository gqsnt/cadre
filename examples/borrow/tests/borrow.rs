//! End-to-end tests through the in-process HTTP harness with an injected clock.

use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

use borrow::{
    calendar,
    models::{
        Condition, ConditionRecord, Loan, Location, Maintenance, MaintenanceStatus, Notification,
        OverdueMark, Reservation, ReservationEvent, ReservationStatus, Unit, User,
    },
    seed::{self, ALICE, BRUNO, DEMO_PASSWORD, EAST_STAFF, WEST_STAFF},
};
use cadre::{
    CancellationToken, PasswordHasher, Router, Runtime, TestClock, auth::PasswordHasherConfig,
    jobs::ProcessOutcome,
};
use http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::{SignedDuration, Timestamp};
use topcoat::router::{Body, RemoteAddr, response::Response};

const ORIGIN: &str = "https://borrow.test";

/// Thursday 17 December 2026, 09:00 in Paris.
fn t0() -> Timestamp {
    "2026-12-17T08:00:00Z".parse().unwrap()
}

fn paris(local: &str) -> Timestamp {
    format!("{local}[Europe/Paris]")
        .parse::<jiff::Zoned>()
        .unwrap()
        .timestamp()
}

async fn open(clock: &TestClock) -> Runtime {
    let app = borrow::app()
        .test()
        .clock(clock.clone())
        .config(|config| {
            config.set_public_origin(Some(ORIGIN.into()));
            config.auth_mut().cookie_base = Some("borrow_session".into());
        })
        .open()
        .await
        .unwrap();
    let hasher = PasswordHasher::new(PasswordHasherConfig::fast_for_test()).unwrap();
    seed::seed_with(&mut app.db(), &hasher).await.unwrap();
    app
}

async fn body(response: Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// A browser: cookie jar plus the last seen session CSRF token.
#[derive(Clone)]
struct Browser<'a> {
    router: &'a Router,
    jar: BTreeMap<String, String>,
    peer: u16,
}

impl<'a> Browser<'a> {
    fn new(router: &'a Router, peer: u16) -> Self {
        Self {
            router,
            jar: BTreeMap::new(),
            peer,
        }
    }

    fn cookie(&self) -> String {
        self.jar
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn keep(&mut self, response: &Response) {
        for value in response.headers().get_all(header::SET_COOKIE) {
            let raw = value.to_str().unwrap();
            let pair = raw.split(';').next().unwrap();
            let (name, value) = pair.split_once('=').unwrap();
            let expired = raw.to_ascii_lowercase().contains("max-age=0") || value.is_empty();
            if expired {
                self.jar.remove(name);
            } else {
                self.jar.insert(name.to_owned(), value.to_owned());
            }
        }
    }

    async fn get(&mut self, path: &str) -> (StatusCode, String) {
        let request = Request::get(format!("{ORIGIN}{path}"))
            .header(header::COOKIE, self.cookie())
            .extension(RemoteAddr(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                self.peer,
            )))
            .body(Body::empty())
            .unwrap();
        let response = self.router.handle(request).await;
        self.keep(&response);
        let status = response.status();
        (status, body(response).await)
    }

    async fn post(&mut self, path: &str, form: &[(&str, &str)]) -> (StatusCode, String) {
        let encoded = serde_urlencoded::to_string(form).unwrap();
        let request = Request::post(format!("{ORIGIN}{path}"))
            .header(header::COOKIE, self.cookie())
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .extension(RemoteAddr(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                self.peer,
            )))
            .body(Body::from(encoded))
            .unwrap();
        let response = self.router.handle(request).await;
        self.keep(&response);
        let status = response.status();
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default();
        let _ = body(response).await;
        (status, location)
    }

    /// Posts with the session CSRF token from `page`, then follows the redirect.
    async fn submit(&mut self, page: &str, action: &str, form: &[(&str, &str)]) -> String {
        let (_, html) = self.get(page).await;
        let token = csrf(&html);
        let mut fields = vec![("_csrf", token.as_str())];
        fields.extend_from_slice(form);
        let (status, location) = self.post(action, &fields).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "POST {action} -> {status}");
        let (status, html) = self.get(&location).await;
        assert_eq!(status, StatusCode::OK, "GET {location}");
        html
    }

    async fn login(&mut self, email: &str) -> String {
        self.login_with(email, DEMO_PASSWORD).await
    }

    async fn login_with(&mut self, email: &str, password: &str) -> String {
        let (status, html) = self.get("/login").await;
        assert_eq!(status, StatusCode::OK);
        let token = csrf(&html);
        let (status, location) = self
            .post(
                "/login",
                &[("_csrf", &token), ("email", email), ("password", password)],
            )
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "login {email}");
        location
    }
}

fn csrf(html: &str) -> String {
    let marker = "name=\"_csrf\" value=\"";
    let start = html
        .find(marker)
        .unwrap_or_else(|| panic!("csrf field missing in: {}", &html[..html.len().min(3000)]))
        + marker.len();
    let end = html[start..].find('"').unwrap() + start;
    html[start..end].to_owned()
}

async fn drain(app: &Runtime) -> usize {
    let arbiter = app.admission().expect("job admission");
    let mut done = 0;
    loop {
        match arbiter.process_one(CancellationToken::new()).await.unwrap() {
            ProcessOutcome::Idle => return done,
            ProcessOutcome::Acked { .. } => done += 1,
            other => panic!("unexpected job outcome {other:?}"),
        }
    }
}

async fn reservation(app: &Runtime, pickup: &str) -> Reservation {
    Reservation::filter(Reservation::fields().pickup_ref().eq(pickup))
        .first()
        .exec(&mut app.db())
        .await
        .unwrap()
        .unwrap()
}

async fn latest_for(app: &Runtime, email: &str) -> Reservation {
    let user = user(app, email).await;
    Reservation::filter(Reservation::fields().member_id().eq(user.id))
        .order_by(Reservation::fields().id().desc())
        .first()
        .exec(&mut app.db())
        .await
        .unwrap()
        .unwrap()
}

async fn user(app: &Runtime, email: &str) -> User {
    User::filter(User::fields().email().eq(email))
        .first()
        .exec(&mut app.db())
        .await
        .unwrap()
        .unwrap()
}

async fn unit(app: &Runtime, serial: &str) -> Unit {
    Unit::filter(Unit::fields().serial().eq(serial))
        .first()
        .exec(&mut app.db())
        .await
        .unwrap()
        .unwrap()
}

async fn desk(app: &Runtime, slug: &str) -> Location {
    Location::filter(Location::fields().slug().eq(slug))
        .first()
        .exec(&mut app.db())
        .await
        .unwrap()
        .unwrap()
}

async fn mailbox(app: &Runtime, email: &str) -> Vec<Notification> {
    let user = user(app, email).await;
    Notification::filter(Notification::fields().user_id().eq(user.id))
        .exec(&mut app.db())
        .await
        .unwrap()
}

#[tokio::test]
async fn cli_migrates_checks_and_describes_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("cadre.toml");
    let settings = include_str!("../cadre.toml")
        .replace("borrow.db", dir.path().join("borrow.db").to_str().unwrap());
    std::fs::write(&config, settings).unwrap();
    let config = config.to_str().unwrap();

    let mut out = Vec::new();
    borrow::app()
        .run_with(["borrow", "--config", config, "migrate"], &mut out)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&out).contains("1 app migrations applied"));
    out.clear();
    borrow::app()
        .run_with(["borrow", "--config", config, "check"], &mut out)
        .await
        .unwrap();
    assert_eq!(out, b"OK\n");
    out.clear();
    borrow::app()
        .run_with(
            ["borrow", "--config", config, "describe", "--json"],
            &mut out,
        )
        .await
        .unwrap();
    let text = String::from_utf8(out).unwrap();
    let described: serde_json::Value = serde_json::from_str(&text).unwrap();
    let routes = described["routes"].as_array().unwrap();
    for (method, path) in [
        ("GET", "/"),
        ("GET", "/catalog"),
        ("GET", "/items/{slug}"),
        ("POST", "/items/{slug}/reserve"),
        ("GET", "/loans"),
        ("POST", "/loans/{reservation_id}/cancel"),
        ("GET", "/desk"),
        (
            "POST",
            "/desk/{location_id}/reservations/{reservation_id}/checkout",
        ),
        ("POST", "/desk/{location_id}/loans/{loan_id}/return"),
        ("GET", "/inventory"),
        (
            "POST",
            "/inventory/{location_id}/maintenance/{maintenance_id}/complete",
        ),
        ("GET", "/assets/app.css"),
        ("GET", "/livez"),
        ("GET", "/readyz"),
    ] {
        assert!(
            routes
                .iter()
                .any(|r| r["method"] == method && r["path"] == path),
            "missing {method} {path}"
        );
    }
    assert!(text.contains("borrow.send_notice"));
    assert!(text.contains("borrow.overdue_reminder"));
    assert!(text.contains("borrow.lending_sweep"));
}

#[tokio::test]
async fn state_survives_a_process_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("borrow.db");
    let clock = TestClock::new(t0());
    let hasher = PasswordHasher::new(PasswordHasherConfig::fast_for_test()).unwrap();
    {
        let app = borrow::app()
            .test()
            .clock(clock.clone())
            .database_at::<cadre::PrimaryDb>(&path)
            .open()
            .await
            .unwrap();
        seed::seed_with(&mut app.db(), &hasher).await.unwrap();
        seed::seed_with(&mut app.db(), &hasher).await.unwrap();
    }
    let app = borrow::app()
        .test()
        .clock(clock.clone())
        .database_at::<cadre::PrimaryDb>(&path)
        .open()
        .await
        .unwrap();
    let units = Unit::all().exec(&mut app.db()).await.unwrap();
    assert_eq!(units.len(), 11, "seed is repeatable, not duplicated");
    assert_eq!(
        reservation(&app, "BR-DEM-001").await.status,
        ReservationStatus::Collected
    );
    assert_eq!(unit(&app, "CAM-W-01").await.condition, Condition::Damaged);
}

#[tokio::test]
async fn stylesheet_health_and_public_pages() {
    let clock = TestClock::new(t0());
    let app = open(&clock).await;
    let mut visitor = Browser::new(app.router(), 41000);
    for path in ["/livez", "/readyz"] {
        assert_eq!(visitor.get(path).await.0, StatusCode::OK);
    }
    let response = app
        .router()
        .handle(
            Request::get(format!("{ORIGIN}/assets/app.css"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/css")
    );
    let css = body(response).await;
    assert!(css.contains(".cell-free") && css.contains("--paper"));

    let (status, html) = visitor.get("/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("href=\"/assets/app.css\""));
    assert!(html.contains("East Desk") && html.contains("<svg"));

    let (status, html) = visitor.get("/catalog?category=camping").await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("Ridge 2 backpacking tent"));
    assert!(!html.contains("StageKeys"));
    // Six models, four per page.
    let (_, page1) = visitor.get("/catalog").await;
    assert!(page1.contains("rel=\"next\"") && page1.contains("Page 1 of 2"));
    let (_, page2) = visitor.get("/catalog?page=2").await;
    assert!(page2.contains("Page 2 of 2") && page2.contains("Camp lantern pair"));
    let (status, html) = visitor
        .get("/catalog?start=2026-12-01&end=2026-12-03")
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("Dates not applied"));

    let (status, html) = visitor.get("/items/ridge-2-tent").await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("Log in to reserve"));
    assert!(html.contains("Availability legend"));
    // Visitors never see borrower details.
    assert!(!html.contains("Alice") && !html.contains("BR-DEM-002") && !html.contains("M-1000"));
    assert_eq!(visitor.get("/items/nope").await.0, StatusCode::NOT_FOUND);
    let (status, location) = visitor.post("/loans/1/cancel", &[]).await;
    assert_ne!(status, StatusCode::OK, "{location}");
    let request = Request::get(format!("{ORIGIN}/loans"))
        .header(header::ACCEPT, "text/html")
        .body(Body::empty())
        .unwrap();
    let response = app.router().handle(request).await;
    assert_eq!(
        response.status(),
        StatusCode::SEE_OTHER,
        "guests are sent to log in"
    );
    assert_eq!(response.headers()[header::LOCATION], "/login");
}

#[tokio::test]
async fn camera_weekend_walkthrough_with_damage_replacement_repair_and_expiry() {
    let clock = TestClock::new(t0());
    let app = open(&clock).await;
    let router = app.router();
    let east = desk(&app, "east-desk").await;

    // Alice finds a camera at East Desk for the weekend.
    let mut alice = Browser::new(router, 41001);
    assert_eq!(alice.login(ALICE).await, "/loans");
    let (_, html) = alice
        .get("/catalog?start=2026-12-19&end=2026-12-21&category=camera&location=east-desk")
        .await;
    assert!(html.contains("Fieldcam X100"));
    assert!(html.contains("East Desk: 2 free for these dates"));
    let east_id = east.id.to_string();
    let html = alice
        .submit(
            "/items/fieldcam-x100",
            "/items/fieldcam-x100/reserve",
            &[
                ("location", &east_id),
                ("start", "2026-12-19"),
                ("end", "2026-12-21"),
            ],
        )
        .await;
    assert!(html.contains("Reserved Fieldcam X100"), "{html}");
    let alice_booking = latest_for(&app, ALICE).await;
    assert_eq!(alice_booking.unit_id, Some(unit(&app, "CAM-E-01").await.id));
    assert_eq!(alice_booking.pickup_deadline, paris("2026-12-19T18:00"));
    assert_eq!(alice_booking.due_at, paris("2026-12-21T10:00"));

    // A new member signs up and books the adjacent interval [21, 23): same unit is fine.
    let mut carla = Browser::new(router, 41002);
    let (_, html) = carla.get("/signup").await;
    let token = csrf(&html);
    let (status, location) = carla
        .post(
            "/signup",
            &[
                ("_csrf", &token),
                ("name", "Carla Roux"),
                ("email", "carla@example.test"),
                ("password", "a-long-password"),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, html) = carla.get(&location).await;
    assert!(html.contains("Your member reference is M-"));
    let html = carla
        .submit(
            "/items/fieldcam-x100",
            "/items/fieldcam-x100/reserve",
            &[
                ("location", &east_id),
                ("start", "2026-12-21"),
                ("end", "2026-12-23"),
            ],
        )
        .await;
    assert!(html.contains("Reserved Fieldcam X100"));
    let carla_booking = latest_for(&app, "carla@example.test").await;
    assert_eq!(
        carla_booking.unit_id, alice_booking.unit_id,
        "adjacent intervals share a unit"
    );
    assert_eq!(drain(&app).await, 2, "two confirmations delivered locally");

    // Saturday 11:00: East staff looks up the pickup and checks it out.
    clock.set(paris("2026-12-19T11:00"));
    let mut staff = Browser::new(router, 41003);
    assert_eq!(staff.login(EAST_STAFF).await, "/desk");
    let lookup = format!("/desk?ref={}", alice_booking.pickup_ref);
    let (status, html) = staff.get(&lookup).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("Alice Martin") && html.contains("CAM-E-01"));
    let checkout = format!(
        "/desk/{}/reservations/{}/checkout",
        east.id, alice_booking.id
    );
    let html = staff
        .submit(
            &lookup,
            &checkout,
            &[
                ("unit", &alice_booking.unit_id.unwrap().to_string()),
                ("version", &alice_booking.version.to_string()),
                ("member_ref", "M-999999"),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert!(html.contains("does not match the borrower"));
    assert!(
        Loan::all().exec(&mut app.db()).await.unwrap().len() == 1,
        "only the seeded loan"
    );
    let html = staff
        .submit(
            &lookup,
            &checkout,
            &[
                ("unit", &alice_booking.unit_id.unwrap().to_string()),
                ("version", &alice_booking.version.to_string()),
                ("member_ref", "m-100001"),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert!(html.contains("Checked out serial CAM-E-01"), "{html}");
    let loan = Loan::filter(Loan::fields().reservation_id().eq(alice_booking.id))
        .first()
        .exec(&mut app.db())
        .await
        .unwrap()
        .unwrap();

    // Monday 09:30: returned damaged. Carla's later booking moves to the other serial.
    clock.set(paris("2026-12-21T09:30"));
    // Sessions last 24 hours; desk staff log in each morning.
    staff.login(EAST_STAFF).await;
    let ret = format!("/desk/{}/loans/{}/return", east.id, loan.id);
    let html = staff
        .submit(
            "/desk",
            &ret,
            &[
                ("condition", "damaged"),
                ("note", "Cracked lens hood"),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert!(html.contains("Repair opened"), "{html}");
    assert!(html.contains("1 later booking(s) moved"));
    let moved = reservation(&app, &carla_booking.pickup_ref).await;
    assert_eq!(moved.status, ReservationStatus::Booked);
    assert_eq!(moved.unit_id, Some(unit(&app, "CAM-E-02").await.id));
    let kinds: Vec<String> =
        ReservationEvent::filter(ReservationEvent::fields().reservation_id().eq(moved.id))
            .exec(&mut app.db())
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect();
    assert_eq!(
        kinds,
        ["booked", "reassigned"],
        "history kept, never rewritten"
    );
    drain(&app).await;
    carla
        .login_with("carla@example.test", "a-long-password")
        .await;
    let (_, html) = carla.get("/loans").await;
    assert!(html.contains("CAM-E-02") && html.contains("Changed unit: Fieldcam X100"));

    // A duplicate return submission changes nothing.
    let html = staff
        .submit(
            "/desk",
            &ret,
            &[("condition", "good"), ("note", ""), ("confirm", "yes")],
        )
        .await;
    assert!(html.contains("Already returned"));
    let damaged = unit(&app, "CAM-E-01").await;
    assert_eq!(damaged.condition, Condition::Damaged);
    let records = ConditionRecord::filter(ConditionRecord::fields().unit_id().eq(damaged.id))
        .exec(&mut app.db())
        .await
        .unwrap();
    assert_eq!(
        records
            .iter()
            .filter(|r| r.event.starts_with("returned"))
            .count(),
        1
    );

    // Public page shows the repair, still no borrower details.
    let mut visitor = Browser::new(router, 41004);
    let (_, html) = visitor.get("/items/fieldcam-x100").await;
    assert!(html.contains("East Desk · 2 units, 1 in repair"));
    assert!(!html.contains("Carla") && !html.contains(&moved.pickup_ref));

    // Staff closes the repair; the camera is bookable again.
    let repair = Maintenance::filter(Maintenance::fields().unit_id().eq(damaged.id))
        .first()
        .exec(&mut app.db())
        .await
        .unwrap()
        .unwrap();
    let unit_page = format!("/inventory/{}/units/{}", east.id, damaged.id);
    let complete = format!("/inventory/{}/maintenance/{}/complete", east.id, repair.id);
    let html = staff
        .submit(
            &unit_page,
            &complete,
            &[("note", "New hood fitted"), ("confirm", "yes")],
        )
        .await;
    assert!(
        html.contains("Repair closed. Serial CAM-E-01 is bookable again."),
        "{html}"
    );
    assert_eq!(unit(&app, "CAM-E-01").await.condition, Condition::Good);
    let html = staff
        .submit(&unit_page, &complete, &[("note", ""), ("confirm", "yes")])
        .await;
    assert!(html.contains("already closed"));

    // A second hold expires uncollected: visible on access before any sweep ran.
    alice.login(ALICE).await;
    let html = alice
        .submit(
            "/items/camp-lantern-pair",
            "/items/camp-lantern-pair/reserve",
            &[
                ("location", &east_id),
                ("start", "2026-12-22"),
                ("end", "2026-12-23"),
            ],
        )
        .await;
    assert!(html.contains("Reserved Camp lantern pair"));
    let hold = latest_for(&app, ALICE).await;
    clock.set(paris("2026-12-22T18:00:01"));
    alice.login(ALICE).await;
    staff.login(EAST_STAFF).await;
    let (_, html) = alice.get("/loans").await;
    assert!(html.contains("Expired uncollected"));
    assert_eq!(
        reservation(&app, &hold.pickup_ref).await.status,
        ReservationStatus::Booked
    );
    let html = staff
        .submit(
            "/desk",
            &format!("/desk/{}/reservations/{}/checkout", east.id, hold.id),
            &[
                ("unit", &hold.unit_id.unwrap().to_string()),
                ("version", &hold.version.to_string()),
                ("member_ref", "M-100001"),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert!(html.contains("has expired"));
    assert_eq!(
        reservation(&app, &hold.pickup_ref).await.status,
        ReservationStatus::Expired
    );
    drain(&app).await;
    assert!(
        mailbox(&app, ALICE)
            .await
            .iter()
            .any(|n| n.subject == "Hold expired: Camp lantern pair")
    );
}

#[tokio::test]
async fn last_unit_contention_lets_exactly_one_member_win() {
    let clock = TestClock::new(t0());
    let app = open(&clock).await;
    let router = app.router();
    let east = desk(&app, "east-desk").await.id.to_string();
    let mut alice = Browser::new(router, 42001);
    alice.login(ALICE).await;
    let mut carla = Browser::new(router, 42002);
    // Register a second member directly via the signup form.
    let (_, html) = carla.get("/signup").await;
    let token = csrf(&html);
    carla
        .post(
            "/signup",
            &[
                ("_csrf", &token),
                ("name", "Carla"),
                ("email", "carla@example.test"),
                ("password", "a-long-password"),
            ],
        )
        .await;
    let (_, a_page) = alice.get("/items/camp-lantern-pair").await;
    let (_, c_page) = carla.get("/items/camp-lantern-pair").await;
    let (a_token, c_token) = (csrf(&a_page), csrf(&c_page));
    let form = |t: &str| {
        vec![
            ("_csrf".to_owned(), t.to_owned()),
            ("location".to_owned(), east.clone()),
            ("start".to_owned(), "2026-12-26".to_owned()),
            ("end".to_owned(), "2026-12-28".to_owned()),
        ]
    };
    let (af, cf) = (form(&a_token), form(&c_token));
    let a_fields: Vec<(&str, &str)> = af.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let c_fields: Vec<(&str, &str)> = cf.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let mut a2 = alice.clone();
    let mut c2 = carla.clone();
    let path = "/items/camp-lantern-pair/reserve";
    let ((sa, la), (sc, lc)) = tokio::join!(a2.post(path, &a_fields), c2.post(path, &c_fields));
    assert_eq!((sa, sc), (StatusCode::SEE_OTHER, StatusCode::SEE_OTHER));
    alice.jar = a2.jar;
    carla.jar = c2.jar;
    let (_, a_html) = alice.get(&la).await;
    let (_, c_html) = carla.get(&lc).await;
    let wins = [&a_html, &c_html]
        .iter()
        .filter(|h| h.contains("Reserved Camp lantern pair"))
        .count();
    let losses = [&a_html, &c_html]
        .iter()
        .filter(|h| h.contains("No Camp lantern pair is free at East Desk"))
        .count();
    assert_eq!((wins, losses), (1, 1));
    let lantern = unit(&app, "LNT-E-01").await;
    let holds = Reservation::filter(Reservation::fields().unit_id().eq(Some(lantern.id)))
        .exec(&mut app.db())
        .await
        .unwrap();
    assert_eq!(holds.len(), 1);
    // The losing form keeps its values.
    let loser = if a_html.contains("Reserved") {
        &c_html
    } else {
        &a_html
    };
    assert!(loser.contains("value=\"2026-12-26\""));
}

#[test]
fn calendar_rules_across_daylight_saving_changes() {
    // Spring forward on Sunday 28 March 2027: 02:00 does not exist in Paris.
    let now: Timestamp = "2027-03-20T08:00:00Z".parse().unwrap();
    let w = calendar::booking_window("2027-03-27", "2027-03-29", now).unwrap();
    assert_eq!(w.pickup_deadline.to_string(), "2027-03-27T17:00:00Z"); // 18:00 CET
    assert_eq!(w.due_at.to_string(), "2027-03-29T08:00:00Z"); // 10:00 CEST
    let gap = calendar::local_instant("2027-03-28".parse().unwrap(), 2);
    assert!(gap.is_err(), "skipped wall time is rejected");
    // Fall back on Sunday 31 October 2027: 02:00 happens twice.
    let fold = calendar::local_instant("2027-10-31".parse().unwrap(), 2);
    assert!(fold.is_err(), "ambiguous wall time is rejected");
    let w = calendar::booking_window(
        "2027-10-30",
        "2027-11-01",
        "2027-10-20T08:00:00Z".parse().unwrap(),
    )
    .unwrap();
    assert_eq!(w.due_at.to_string(), "2027-11-01T09:00:00Z"); // 10:00 CET
    assert!(calendar::fmt_instant(w.pickup_deadline).ends_with("18:00 CEST"));

    // Bounds and the same-day pickup cut-off.
    let now = paris("2026-12-17T18:30");
    assert_eq!(
        calendar::booking_window("2026-12-17", "2026-12-18", now)
            .unwrap_err()
            .field,
        "start"
    );
    assert_eq!(
        calendar::booking_window("2026-12-18", "2026-12-18", now)
            .unwrap_err()
            .field,
        "end"
    );
    assert_eq!(
        calendar::booking_window("2026-12-18", "2027-01-02", now)
            .unwrap_err()
            .field,
        "end"
    );
    assert!(
        calendar::booking_window("2026-12-18", "2027-01-01", now).is_ok(),
        "14 days"
    );
    assert!(calendar::overlaps(
        "2026-12-19".parse().unwrap(),
        "2026-12-21".parse().unwrap(),
        "2026-12-20".parse().unwrap(),
        None
    ));
    assert!(!calendar::overlaps(
        "2026-12-21".parse().unwrap(),
        "2026-12-23".parse().unwrap(),
        "2026-12-19".parse().unwrap(),
        Some("2026-12-21".parse().unwrap())
    ));
}

#[tokio::test]
async fn adjacent_bookings_across_dst_share_the_last_unit() {
    let clock = TestClock::new(paris("2027-03-20T09:00"));
    let app = open(&clock).await;
    let router = app.router();
    let east = desk(&app, "east-desk").await.id.to_string();
    let mut alice = Browser::new(router, 43001);
    alice.login(ALICE).await;
    let item = "/items/camp-lantern-pair";
    let reserve = "/items/camp-lantern-pair/reserve";
    let first = alice
        .submit(
            item,
            reserve,
            &[
                ("location", &east),
                ("start", "2027-03-26"),
                ("end", "2027-03-28"),
            ],
        )
        .await;
    assert!(first.contains("Reserved"));
    let second = alice
        .submit(
            item,
            reserve,
            &[
                ("location", &east),
                ("start", "2027-03-28"),
                ("end", "2027-03-30"),
            ],
        )
        .await;
    assert!(
        second.contains("Reserved"),
        "[26,28) and [28,30) do not overlap"
    );
    let third = alice
        .submit(
            item,
            reserve,
            &[
                ("location", &east),
                ("start", "2027-03-27"),
                ("end", "2027-03-29"),
            ],
        )
        .await;
    assert!(third.contains("No Camp lantern pair is free"));
    let booked = latest_for(&app, ALICE).await;
    assert_eq!(booked.start_date, "2027-03-28");
    assert_eq!(booked.pickup_deadline.to_string(), "2027-03-28T16:00:00Z"); // 18:00 CEST
}

#[tokio::test]
async fn desks_are_isolated_and_members_are_refused() {
    let clock = TestClock::new(paris("2026-12-24T11:00"));
    let app = open(&clock).await;
    let router = app.router();
    let east = desk(&app, "east-desk").await;
    let tent = reservation(&app, "BR-DEM-002").await; // West Desk booking
    let guitar = Loan::all()
        .first()
        .exec(&mut app.db())
        .await
        .unwrap()
        .unwrap(); // East loan

    let mut west = Browser::new(router, 44001);
    assert_eq!(west.login(WEST_STAFF).await, "/desk");
    let (_, html) = west.get("/desk").await;
    assert!(html.contains("West Desk") && !html.contains("Bruno"));
    let token = csrf(&html);
    // West staff cannot act on East Desk's loan, even with a crafted POST.
    let (status, _) = west
        .post(
            &format!("/desk/{}/loans/{}/return", east.id, guitar.id),
            &[
                ("_csrf", &token),
                ("condition", "good"),
                ("note", ""),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = west
        .get(&format!("/inventory/{}/units/{}", east.id, guitar.unit_id))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // East staff cannot see West's pickup reference.
    let mut east_staff = Browser::new(router, 44002);
    east_staff.login(EAST_STAFF).await;
    let (_, html) = east_staff
        .get(&format!("/desk?ref={}", tent.pickup_ref))
        .await;
    assert!(html.contains("No pickup BR-DEM-002 at East Desk"));
    assert!(!html.contains("Alice"));

    // Members are refused at the desk with a 403, buttons hidden or not.
    let mut alice = Browser::new(router, 44003);
    alice.login(ALICE).await;
    assert_eq!(alice.get("/desk").await.0, StatusCode::FORBIDDEN);
    assert_eq!(alice.get("/inventory").await.0, StatusCode::FORBIDDEN);
    let (_, html) = alice.get("/loans").await;
    let token = csrf(&html);
    let (status, _) = alice
        .post(
            &format!("/desk/{}/loans/{}/return", east.id, guitar.id),
            &[("_csrf", &token), ("condition", "good"), ("confirm", "yes")],
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Bruno cannot cancel Alice's booking.
    let mut bruno = Browser::new(router, 44004);
    bruno.login(BRUNO).await;
    let (_, html) = bruno.get("/loans").await;
    let token = csrf(&html);
    let (status, _) = bruno
        .post(&format!("/loans/{}/cancel", tent.id), &[("_csrf", &token)])
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        reservation(&app, "BR-DEM-002").await.status,
        ReservationStatus::Booked
    );
    // Missing CSRF is refused.
    let (status, _) = alice.post(&format!("/loans/{}/cancel", tent.id), &[]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Alice cancels her own booking.
    let html = alice
        .submit("/loans", &format!("/loans/{}/cancel", tent.id), &[])
        .await;
    assert!(html.contains("Cancelled BR-DEM-002"));
    assert_eq!(
        reservation(&app, "BR-DEM-002").await.status,
        ReservationStatus::Cancelled
    );
}

#[tokio::test]
async fn overdue_blocks_new_bookings_and_reminds_once_per_local_day() {
    let clock = TestClock::new(t0());
    let app = open(&clock).await;
    let router = app.router();
    let east = desk(&app, "east-desk").await;
    let runner = app.routine_runner().expect("routine runner");

    // Bruno's guitar has been overdue since yesterday 10:00.
    let mut bruno = Browser::new(router, 45001);
    bruno.login(BRUNO).await;
    let (_, html) = bruno.get("/loans").await;
    assert!(html.contains("You have an overdue loan"));
    let east_id = east.id.to_string();
    let html = bruno
        .submit(
            "/items/stagekeys-61",
            "/items/stagekeys-61/reserve",
            &[
                ("location", &east_id),
                ("start", "2026-12-20"),
                ("end", "2026-12-22"),
            ],
        )
        .await;
    assert!(html.contains("Return the overdue Parlor acoustic guitar first"));
    assert!(
        html.contains("value=\"2026-12-20\""),
        "form values preserved"
    );

    // Alice books the only guitar for tomorrow; it is still out on the overdue loan.
    let mut alice = Browser::new(router, 45002);
    alice.login(ALICE).await;
    let html = alice
        .submit(
            "/items/parlor-guitar",
            "/items/parlor-guitar/reserve",
            &[
                ("location", &east_id),
                ("start", "2026-12-18"),
                ("end", "2026-12-20"),
            ],
        )
        .await;
    assert!(html.contains("Reserved Parlor acoustic guitar"));
    let waiting = latest_for(&app, ALICE).await;

    // The sweep queues one reminder per local date however often it runs.
    clock.advance(SignedDuration::from_mins(6));
    assert!(runner.tick_once().await.unwrap() >= 1);
    clock.advance(SignedDuration::from_mins(6));
    runner.tick_once().await.unwrap();
    assert_eq!(
        OverdueMark::all().exec(&mut app.db()).await.unwrap().len(),
        1
    );
    drain(&app).await;
    let overdue = |n: &Vec<Notification>| {
        n.iter()
            .filter(|n| n.subject.starts_with("Overdue"))
            .count()
    };
    assert_eq!(overdue(&mailbox(&app, BRUNO).await), 1);

    // Next morning: still overdue, Alice's pickup day. The sweep displaces her booking.
    clock.set(paris("2026-12-18T09:00"));
    runner.tick_once().await.unwrap();
    assert_eq!(
        OverdueMark::all().exec(&mut app.db()).await.unwrap().len(),
        2
    );
    let flagged = reservation(&app, &waiting.pickup_ref).await;
    assert_eq!(flagged.status, ReservationStatus::Attention);
    assert_eq!(flagged.unit_id, None);

    // The guitar comes back before the worker runs: the queued reminder is stale and dropped.
    let mut staff = Browser::new(router, 45003);
    staff.login(EAST_STAFF).await;
    let (_, html) = staff.get("/desk").await;
    assert!(html.contains("Needs attention") && html.contains(&waiting.pickup_ref));
    let loan = Loan::all()
        .first()
        .exec(&mut app.db())
        .await
        .unwrap()
        .unwrap();
    let html = staff
        .submit(
            "/desk",
            &format!("/desk/{}/loans/{}/return", east.id, loan.id),
            &[("condition", "good"), ("note", ""), ("confirm", "yes")],
        )
        .await;
    assert!(html.contains("Returned serial GTR-E-01. Logged as late."));
    drain(&app).await;
    assert_eq!(
        overdue(&mailbox(&app, BRUNO).await),
        1,
        "stale reminder after return"
    );

    // The good return placed Alice's waiting booking back on the guitar.
    let placed = reservation(&app, &waiting.pickup_ref).await;
    assert_eq!(placed.status, ReservationStatus::Booked);
    assert_eq!(placed.unit_id, Some(loan.unit_id));
    assert!(
        mailbox(&app, ALICE)
            .await
            .iter()
            .any(|n| n.subject == "Action needed: Parlor acoustic guitar")
    );
}

#[tokio::test]
async fn maintenance_windows_move_flag_and_refuse_conflicts() {
    let clock = TestClock::new(t0());
    let app = open(&clock).await;
    let router = app.router();
    let east = desk(&app, "east-desk").await;
    let east_id = east.id.to_string();
    let mut alice = Browser::new(router, 46001);
    alice.login(ALICE).await;
    let html = alice
        .submit(
            "/items/fieldcam-x100",
            "/items/fieldcam-x100/reserve",
            &[
                ("location", &east_id),
                ("start", "2026-12-28"),
                ("end", "2026-12-30"),
            ],
        )
        .await;
    assert!(html.contains("Reserved"));
    let booking = latest_for(&app, ALICE).await;
    let cam1 = unit(&app, "CAM-E-01").await;
    let cam2 = unit(&app, "CAM-E-02").await;
    assert_eq!(booking.unit_id, Some(cam1.id));

    let mut staff = Browser::new(router, 46002);
    staff.login(EAST_STAFF).await;
    let page1 = format!("/inventory/{}/units/{}", east.id, cam1.id);
    let page2 = format!("/inventory/{}/units/{}", east.id, cam2.id);
    // Missing confirmation is refused and nothing is written.
    let html = staff
        .submit(
            &page1,
            &format!("{page1}/maintenance"),
            &[
                ("start", "2026-12-29"),
                ("end", "2026-12-31"),
                ("reason", "Sensor clean"),
                ("confirm", ""),
            ],
        )
        .await;
    assert!(html.contains("Tick the box"));
    assert!(html.contains("value=\"Sensor clean\""));
    assert!(
        Maintenance::filter(Maintenance::fields().unit_id().eq(cam1.id))
            .exec(&mut app.db())
            .await
            .unwrap()
            .is_empty()
    );
    // A window on CAM-E-01 moves the booking to CAM-E-02.
    let html = staff
        .submit(
            &page1,
            &format!("{page1}/maintenance"),
            &[
                ("start", "2026-12-29"),
                ("end", "2026-12-31"),
                ("reason", "Sensor clean"),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert!(
        html.contains("1 booking(s) moved, 0 need attention"),
        "{html}"
    );
    assert_eq!(
        reservation(&app, &booking.pickup_ref).await.unit_id,
        Some(cam2.id)
    );
    // A window on CAM-E-02 as well leaves no unit: the booking needs attention.
    let html = staff
        .submit(
            &page2,
            &format!("{page2}/maintenance"),
            &[
                ("start", "2026-12-27"),
                ("end", "2026-12-29"),
                ("reason", "Firmware"),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert!(
        html.contains("0 booking(s) moved, 1 need attention"),
        "{html}"
    );
    let flagged = reservation(&app, &booking.pickup_ref).await;
    assert_eq!(flagged.status, ReservationStatus::Attention);
    // Maintenance cannot cover a unit that is out on loan.
    let guitar = unit(&app, "GTR-E-01").await;
    let guitar_page = format!("/inventory/{}/units/{}", east.id, guitar.id);
    let html = staff
        .submit(
            &guitar_page,
            &format!("{guitar_page}/maintenance"),
            &[
                ("start", "2026-12-17"),
                ("end", "2026-12-19"),
                ("reason", "Restring"),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert!(html.contains("is on loan in that window"));
    // Closing the CAM-E-02 window early places the waiting booking again.
    let window = Maintenance::filter(Maintenance::fields().unit_id().eq(cam2.id))
        .first()
        .exec(&mut app.db())
        .await
        .unwrap()
        .unwrap();
    let html = staff
        .submit(
            &page2,
            &format!("/inventory/{}/maintenance/{}/complete", east.id, window.id),
            &[("note", "Done early"), ("confirm", "yes")],
        )
        .await;
    assert!(
        html.contains("1 waiting booking(s) now have a unit"),
        "{html}"
    );
    let placed = reservation(&app, &booking.pickup_ref).await;
    assert_eq!(
        (placed.status, placed.unit_id),
        (ReservationStatus::Booked, Some(cam2.id))
    );
    let closed = Maintenance::filter(Maintenance::fields().id().eq(window.id))
        .first()
        .exec(&mut app.db())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(closed.status, MaintenanceStatus::Closed);
    // A new unit with a duplicate serial is a field error; a fresh one is added.
    let model = placed.model_id.to_string();
    let html = staff
        .submit(
            "/inventory",
            &format!("/inventory/{}/units", east.id),
            &[
                ("model", &model),
                ("serial", "CAM-E-02"),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert!(html.contains("That serial is already registered"));
    let html = staff
        .submit(
            "/inventory",
            &format!("/inventory/{}/units", east.id),
            &[
                ("model", &model),
                ("serial", "cam-e-03"),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert!(html.contains("serial CAM-E-03"));
}

#[tokio::test]
async fn expired_booking_skips_notice() {
    let clock = TestClock::new(paris("2026-12-18T12:00"));
    let app = open(&clock).await;
    let mut alice = Browser::new(app.router(), 41001);
    alice.login(ALICE).await;
    let east = desk(&app, "east-desk").await;
    let html = alice
        .submit(
            "/items/fieldcam-x100",
            "/items/fieldcam-x100/reserve",
            &[
                ("location", &east.id.to_string()),
                ("start", "2026-12-19"),
                ("end", "2026-12-21"),
            ],
        )
        .await;
    assert!(html.contains("Reserved Fieldcam X100"));
    clock.set(paris("2026-12-19T18:01"));
    drain(&app).await;
    let count = mailbox(&app, ALICE)
        .await
        .iter()
        .filter(|n| n.subject.starts_with("Reserved: Fieldcam"))
        .count();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn handover_rejects_replaced_unit() {
    let clock = TestClock::new(t0());
    let app = open(&clock).await;
    let mut alice = Browser::new(app.router(), 41001);
    alice.login(ALICE).await;
    let east = desk(&app, "east-desk").await;
    let html = alice
        .submit(
            "/items/fieldcam-x100",
            "/items/fieldcam-x100/reserve",
            &[
                ("location", &east.id.to_string()),
                ("start", "2026-12-19"),
                ("end", "2026-12-21"),
            ],
        )
        .await;
    assert!(html.contains("Reserved Fieldcam X100"));
    clock.set(paris("2026-12-19T11:00"));
    let booking = latest_for(&app, ALICE).await;
    let mut staff = Browser::new(app.router(), 41002);
    staff.login(EAST_STAFF).await;
    let lookup = format!("/desk?ref={}", booking.pickup_ref);
    let (_, html) = staff.get(&lookup).await;
    assert!(html.contains("verified serial CAM-E-01"));
    let token = csrf(&html);
    let cam1 = unit(&app, "CAM-E-01").await;
    let page = format!("/inventory/{}/units/{}", east.id, cam1.id);
    staff
        .submit(
            &page,
            &format!("{page}/maintenance"),
            &[
                ("start", "2026-12-20"),
                ("end", "2026-12-22"),
                ("reason", "Sensor clean"),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert_eq!(
        reservation(&app, &booking.pickup_ref).await.unit_id,
        Some(unit(&app, "CAM-E-02").await.id)
    );
    let checkout = format!("/desk/{}/reservations/{}/checkout", east.id, booking.id);
    let (status, where_to) = staff
        .post(
            &checkout,
            &[
                ("_csrf", &token),
                ("unit", &cam1.id.to_string()),
                ("version", &booking.version.to_string()),
                ("member_ref", "M-100001"),
                ("confirm", "yes"),
            ],
        )
        .await;
    let loans = Loan::filter(Loan::fields().reservation_id().eq(booking.id))
        .exec(&mut app.db())
        .await
        .unwrap();
    assert!(loans.is_empty());
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, fresh) = staff.get(&where_to).await;
    assert!(fresh.contains("Assignment changed") && fresh.contains("verified serial CAM-E-02"));
    let live = reservation(&app, &booking.pickup_ref).await;
    let fields = [
        ("unit", live.unit_id.unwrap().to_string()),
        ("version", live.version.to_string()),
    ];
    for (field, val) in &fields {
        assert!(fresh.contains(&format!("name=\"{field}\" value=\"{val}\"")));
    }
    let result = staff
        .submit(
            &lookup,
            &checkout,
            &[
                ("unit", &fields[0].1),
                ("version", &fields[1].1),
                ("member_ref", "M-100001"),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert!(result.contains("Checked out serial CAM-E-02"), "{result}");
}

#[tokio::test]
async fn move_during_checkout_rejects_stale_version() {
    let clock = TestClock::new(t0());
    let app = open(&clock).await;
    let mut alice = Browser::new(app.router(), 41001);
    alice.login(ALICE).await;
    let east = desk(&app, "east-desk").await;
    let html = alice
        .submit(
            "/items/fieldcam-x100",
            "/items/fieldcam-x100/reserve",
            &[
                ("location", &east.id.to_string()),
                ("start", "2026-12-19"),
                ("end", "2026-12-21"),
            ],
        )
        .await;
    assert!(html.contains("Reserved Fieldcam X100"));
    clock.set(paris("2026-12-19T11:00"));
    let booking = latest_for(&app, ALICE).await;
    let mut staff = Browser::new(app.router(), 41002);
    staff.login(EAST_STAFF).await;
    let lookup = format!("/desk?ref={}", booking.pickup_ref);
    let (_, html) = staff.get(&lookup).await;
    assert!(html.contains("verified serial CAM-E-01"));
    let token = csrf(&html);
    let cam1 = unit(&app, "CAM-E-01").await;

    // Simulate the unit becoming unfit without an assignment sweep.
    Unit::filter(Unit::fields().id().eq(cam1.id))
        .update()
        .condition(Condition::Damaged)
        .exec(&mut app.db())
        .await
        .unwrap();
    let checkout = format!("/desk/{}/reservations/{}/checkout", east.id, booking.id);
    let version = booking.version.to_string();
    let original = cam1.id.to_string();
    let submit = [
        ("_csrf", token.as_str()),
        ("member_ref", "M-100001"),
        ("unit", &original),
        ("version", &version),
        ("confirm", "yes"),
    ];
    let (status, to) = staff.post(&checkout, &submit).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, fresh) = staff.get(&to).await;
    assert!(fresh.contains("Assignment changed") && fresh.contains("verified serial CAM-E-02"));
    let current = reservation(&app, &booking.pickup_ref).await;
    assert!(current.version > booking.version);
    assert_eq!(current.status, ReservationStatus::Booked);
    let replacement = unit(&app, "CAM-E-02").await.id;
    assert_eq!(current.unit_id, Some(replacement));
    // The displayed unit matches, but the submitted assignment version is old.
    let mut stale = submit;
    let replacement_id = replacement.to_string();
    stale[2] = ("unit", &replacement_id);
    let (_, to) = staff.post(&checkout, &stale).await;
    assert!(staff.get(&to).await.1.contains("Assignment changed"));
    assert_eq!(
        Loan::filter(Loan::fields().reservation_id().eq(booking.id))
            .count()
            .exec(&mut app.db())
            .await
            .unwrap(),
        0
    );
}
