use cadre::{PrimaryDb, define::Service as _};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use backroom::{
    ArchiveOrder, MailConfig, MailProvider, Mailer,
    auth::{
        BackroomAuth, BackroomIdentity, BearerScopes, RefundOrder, SESSION_COOKIE_BASE, SessionMeta,
    },
    handlers::{RefundDto, hash_secret},
    jobs::{NotifyRefund, SendWelcomeEmail},
    models::{AuditEvent, Membership, Order, OrderStatus, Org, Refund, Role, User},
    routes::AppRoutes,
};
use cadre::toasty_core::driver::operation::TransactionMode;
use cadre::{
    Access, ActorId, AuthBackend, BindingPolicyExt, CancellationToken, Clock, ConfigDocument, Cx,
    Data, DatabaseConfig, DefaultQueue, Driver, Guard, IdempotencyEntry, JobEnqueueOptions, Limit,
    PasswordHasher, Profile, PurgeExpiredFlash, PurgeExpiredIdempotency, Queue, ResolvedConfig,
    Result, Router, RouterBuilderExt, Scope, TestClock,
    auth::{
        Auth as StaticAuth, NewSession, PasswordHasherConfig, RotateOutcome, TenantScope,
        VerifyOutcome, token_hash_hex,
    },
    data::{CadreBearerToken, CadreSession, FlashEntry, OutboxEntry, OutboxState},
    define::Job as _,
    forms::ProblemBody,
    http::finalize_response,
    jobs::ProcessOutcome,
};
use http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::{SignedDuration, Timestamp};
use topcoat::router::{Body, RemoteAddr, response::Response};

const ORIGIN: &str = "https://backroom.test";
const SESSION_COOKIE: &str = "__Host-backroom_session";
const GUEST_CSRF_COOKIE: &str = "__Host-cadre_guest_csrf";
fn test_backroom() -> cadre::TestLoader<'static> {
    backroom::app()
        .test()
        .replace(MailProvider::default())
        .config(|config| {
            config.set_app_name("backroom".into());
            config.set_public_origin(Some(ORIGIN.into()));
            config.auth_mut().cookie_base = Some(SESSION_COOKIE_BASE.into());
            config.jobs_mut().lease_duration_secs = Some(60);
        })
}

const PEER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40000);

fn example_bin(name: &str) -> PathBuf {
    let compiled = std::env::var_os(format!("CARGO_BIN_EXE_{name}"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            // Cargo normally places integration tests under <profile>/deps.
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(name)
        });
    if compiled.is_file() {
        return compiled;
    }

    // A cached test binary may still point to a deleted worktree.
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").expect("Backroom manifest directory");
    let fallback = PathBuf::from(manifest)
        .join("../../target/debug")
        .join(name);
    assert!(
        fallback.is_file(),
        "Backroom executable missing at {} and {}",
        compiled.display(),
        fallback.display()
    );
    fallback
}

fn backroom_command<const N: usize>(directory: &Path, args: [&str; N]) -> String {
    let output = Command::new(example_bin("backroom"))
        .current_dir(directory)
        .args(args)
        .output()
        .expect("start Backroom");
    assert!(
        output.status.success(),
        "{args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn cli_help_works_without_config_or_database() {
    let directory = tempfile::tempdir().unwrap();
    let help = backroom_command(directory.path(), ["--help", "--config", "missing.toml"]);
    for command in ["migrate", "check", "describe"] {
        assert!(
            help.lines()
                .any(|line| line.split_whitespace().next() == Some(command))
        );
    }

    for command in ["seed", "cli"] {
        let output = Command::new(example_bin("backroom"))
            .current_dir(directory.path())
            .args([command, "--config", "missing.toml"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains(&format!("unrecognized subcommand '{command}'"))
        );
    }
    let output = Command::new(example_bin("backroom-reconcile-dead"))
        .current_dir(directory.path())
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("--limit"));
    assert!(help.contains("default: 50"));
    assert_eq!(directory.path().read_dir().unwrap().count(), 0);
}

#[tokio::test]
async fn cli_checks_describes_and_seeds_backroom() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path();
    std::fs::write(cwd.join("backroom.toml"), include_str!("../cadre.toml")).unwrap();

    backroom_command(cwd, ["--config", "backroom.toml", "migrate"]);
    assert_eq!(
        backroom_command(cwd, ["--config", "backroom.toml", "check"]),
        "OK\n"
    );
    let table = backroom_command(cwd, ["--config", "backroom.toml", "describe"]);
    assert!(table.starts_with("METHOD"));
    assert!(
        table
            .lines()
            .any(|line| line.contains("GET") && line.contains("/login"))
    );
    let description = backroom_command(cwd, ["--config", "backroom.toml", "describe", "--json"]);
    let description: serde_json::Value = serde_json::from_str(&description).unwrap();
    assert!(
        description["routes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|route| { route["method"] == "GET" && route["path"] == "/login" })
    );

    use std::any::type_name;
    let tree = backroom_command(
        cwd,
        ["--config", "backroom.toml", "describe", "--tree", "--json"],
    );
    let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
    let edges: Vec<_> = tree["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| edge["owner"] == type_name::<AppRoutes>())
        .map(|edge| {
            (
                edge["kind"].as_str().unwrap(),
                edge["target"].as_str().unwrap(),
            )
        })
        .collect();
    let expected = [
        ("service", type_name::<backroom::BrandService>()),
        ("auth", type_name::<BackroomAuth>()),
        ("database", type_name::<PrimaryDb>()),
        ("enqueue", type_name::<SendWelcomeEmail>()),
        ("enqueue", type_name::<NotifyRefund>()),
    ];
    assert_eq!(edges.len(), expected.len());
    for edge in expected {
        assert!(edges.contains(&edge), "missing {edge:?} in {edges:?}");
    }

    for _ in 0..2 {
        let output = Command::new(example_bin("backroom-seed"))
            .current_dir(cwd)
            .env("CADRE_CONFIG", cwd.join("backroom.toml"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let config = DatabaseConfig {
        path: Some(cwd.join("backroom.db")),
        ..DatabaseConfig::default()
    };
    let mut db =
        cadre::connect_database(Driver::Sqlite, &config, backroom::PRIMARY_SCHEMA.models())
            .await
            .unwrap();
    let orgs = Org::all().exec(&mut db).await.unwrap();
    let users = User::all().exec(&mut db).await.unwrap();
    let memberships = Membership::all().exec(&mut db).await.unwrap();
    let orders = Order::all().exec(&mut db).await.unwrap();
    assert_eq!(
        (orgs.len(), users.len(), memberships.len(), orders.len()),
        (1, 1, 1, 1)
    );
    assert_eq!(memberships[0].role, Role::Admin);
    assert_eq!(memberships[0].user_id, users[0].id);
    assert_eq!(memberships[0].org_id, orgs[0].id);
    assert_eq!(orders[0].org_id, orgs[0].id);
}

#[tokio::test]
async fn cli_migrates_a_fresh_production_database() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("backroom.db");
    let config_path = directory.path().join("cadre.toml");
    std::fs::write(
        &config_path,
        r#"
[app]
name = "backroom"
profile = "production"
public_origin = "https://backroom.test"
[databases.main]
path = "backroom.db"
auto_schema = false
[jobs]
lease_duration_secs = 60
[secrets]
master_key = "${secret:master}"
"#,
    )
    .unwrap();
    std::fs::write(
        directory.path().join("cadre.secrets.toml"),
        r#"master = "production-test-key-at-least-32-bytes""#,
    )
    .unwrap();
    let document = ConfigDocument::load_files(&config_path, None).unwrap();
    assert_eq!(document.profile(), Profile::Production);
    assert!(!path.exists());

    let output = backroom_command(directory.path(), ["migrate"]);
    assert!(output.contains("1 app migrations applied"));
    assert!(output.contains("framework migrations up to date"));

    let output = Command::new(example_bin("backroom-seed"))
        .current_dir(directory.path())
        .env("CADRE_CONFIG", &config_path)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("disabled in Production"));

    let database = DatabaseConfig {
        path: Some(path),
        auto_schema: false,
        ..DatabaseConfig::default()
    };
    let mut db =
        cadre::connect_database(Driver::Sqlite, &database, backroom::PRIMARY_SCHEMA.models())
            .await
            .unwrap();
    assert!(Order::all().exec(&mut db).await.unwrap().is_empty());
}

#[tokio::test]
async fn reconcile_dead_requeues_only_the_requested_batch() {
    let directory = tempfile::tempdir().unwrap();
    let mut db = test_backroom()
        .database_at::<PrimaryDb>(directory.path().join("backroom.db"))
        .open()
        .await
        .unwrap()
        .db();
    let now = Timestamp::now();
    let later = now.checked_add(SignedDuration::from_secs(60)).unwrap();
    let earlier = now.checked_sub(SignedDuration::from_secs(60)).unwrap();
    let candidates = [
        (OutboxState::Done, Some(later)),
        (OutboxState::Dead, Some(earlier)),
        (OutboxState::Dead, Some(now)),
        (OutboxState::Dead, None),
    ];
    for (state, deadline) in candidates
        .into_iter()
        .chain([(OutboxState::Dead, Some(later)); 11])
    {
        OutboxEntry::create()
            .queue(DefaultQueue::NAME)
            .state(state)
            .job_name(ArchiveOrder::NAME)
            .job_version(1)
            .payload_json("{}")
            .auth_kind("service")
            .generation(5)
            .attempt(5)
            .max_attempts(5)
            .run_at(later)
            .lease_until(Some(later))
            .last_error(Some("previous failure".to_owned()))
            .deadline_utc(deadline)
            .created_at(now)
            .exec(&mut db)
            .await
            .unwrap();
    }
    let filter = cadre::DeadFilter {
        job_name: None,
        limit: 10.try_into().unwrap(),
    };
    let mut tx = db.begin().await.unwrap();
    let report = cadre::requeue_dead(&mut tx, filter.clone(), now)
        .await
        .unwrap();
    assert_eq!(report.requeued, 10);
    tx.rollback().await.unwrap();
    let report = cadre::requeue_dead(&mut db.raw().unwrap(), filter, now)
        .await
        .unwrap();
    assert_eq!(report.requeued, 10);

    let rows = OutboxEntry::all()
        .order_by(OutboxEntry::fields().id().asc())
        .exec(&mut db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 15);
    assert_eq!(rows[0].state, OutboxState::Done);
    for (row, (_, deadline)) in rows[1..3].iter().zip(&candidates[1..3]) {
        assert_eq!(
            row.state,
            OutboxState::Dead,
            "expired deadline {deadline:?}"
        );
        assert_eq!(row.deadline_utc, *deadline);
        assert_eq!(row.last_error.as_deref(), Some("previous failure"));
    }
    for (row, deadline) in rows[3..13]
        .iter()
        .zip([None].into_iter().chain([Some(later); 9]))
    {
        assert_eq!(row.state, OutboxState::Ready);
        assert_eq!(row.attempt, 1);
        assert_eq!(row.run_at, now);
        assert_eq!(row.deadline_utc, deadline);
        assert!(row.lease_until.is_none());
        assert!(row.last_error.is_none());
    }
    for row in &rows[13..] {
        assert_eq!(row.state, OutboxState::Dead);
    }

    for mut row in rows.into_iter().skip(13) {
        row.update().deadline_utc(None).exec(&mut db).await.unwrap();
    }
    // Leave only the database settings in the script configuration.
    std::fs::write(
        directory.path().join("cadre.toml"),
        "[databases.main]\npath = 'backroom.db'\nauto_schema = false\n",
    )
    .unwrap();
    let output = Command::new(example_bin("backroom-reconcile-dead"))
        .current_dir(directory.path())
        .args(["--limit", "1"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows = OutboxEntry::all()
        .order_by(OutboxEntry::fields().id().asc())
        .exec(&mut db)
        .await
        .unwrap();
    assert_eq!(rows[13].state, OutboxState::Ready);
    assert_eq!(rows[14].state, OutboxState::Dead);
}

async fn body_string(res: topcoat::router::response::Response) -> String {
    let bytes = res
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    String::from_utf8(bytes.to_vec()).expect("utf8 body")
}

fn extract_cookie_pair(res: &topcoat::router::response::Response, name: &str) -> Option<String> {
    for val in res.headers().get_all(header::SET_COOKIE) {
        let s = val.to_str().ok()?;
        let pair = s.split(';').next()?.trim();
        if pair.starts_with(&format!("{name}=")) {
            return Some(pair.to_string());
        }
    }
    None
}

fn extract_hidden_csrf(html: &str) -> String {
    let marker = "name=\"_csrf\" value=\"";
    let start = html.find(marker).expect("csrf input in html") + marker.len();
    let end = html[start..].find('"').expect("closing quote") + start;
    html[start..end].to_string()
}

struct Seeded {
    org: Org,
    other_org: Org,
    admin: User,
    staff: User,
    order: Order,
    foreign_order: Order,
    bearer_raw: String,
}

async fn seed(db: &mut toasty::Db) -> Seeded {
    let org = Org::create().name("Acme").exec(db).await.unwrap();
    let other_org = Org::create().name("Beta").exec(db).await.unwrap();
    let hasher = PasswordHasher::new(PasswordHasherConfig::fast_for_test()).unwrap();

    let admin = User::create()
        .email("admin@acme.test")
        .name("Ada Admin")
        .password_hash(hasher.hash_password("correct-horse").await.unwrap())
        .exec(db)
        .await
        .unwrap();
    let staff = User::create()
        .email("staff@acme.test")
        .name("Sam Staff")
        .password_hash(hasher.hash_password("correct-horse").await.unwrap())
        .exec(db)
        .await
        .unwrap();

    Membership::create()
        .org_id(org.id)
        .user_id(admin.id)
        .role(Role::Admin)
        .exec(db)
        .await
        .unwrap();
    Membership::create()
        .org_id(org.id)
        .user_id(staff.id)
        .role(Role::Staff)
        .exec(db)
        .await
        .unwrap();

    let now = Timestamp::now();
    let order = Order::create()
        .org_id(org.id)
        .reference("INV-1001")
        .status(OrderStatus::Paid)
        .total_cents(1_000)
        .version(1)
        .created_at(now)
        .exec(db)
        .await
        .unwrap();
    let foreign_order = Order::create()
        .org_id(other_org.id)
        .reference("INV-9999")
        .status(OrderStatus::Paid)
        .total_cents(2_000)
        .version(1)
        .created_at(now)
        .exec(db)
        .await
        .unwrap();

    let bearer_raw = BackroomAuth::new(db.clone(), BackroomIdentity)
        .create_bearer_token(db, &admin, &BearerScopes { can_refund: true }, None, now)
        .await
        .unwrap();

    Seeded {
        org,
        other_org,
        admin,
        staff,
        order,
        foreign_order,
        bearer_raw,
    }
}

struct GuestCsrf {
    cookie: String,
    token: String,
}

async fn guest_csrf(router: &Router, routes: &AppRoutes) -> GuestCsrf {
    let res = router
        .handle(
            routes
                .login
                .url_static()
                .request(ORIGIN)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let cookie = extract_cookie_pair(&res, GUEST_CSRF_COOKIE).expect("guest CSRF cookie");
    let token = extract_hidden_csrf(&body_string(res).await);
    GuestCsrf { cookie, token }
}

async fn login_cookie(router: &Router, routes: &AppRoutes, email: &str, password: &str) -> String {
    let csrf = guest_csrf(router, routes).await;
    let req = login_request(routes, PEER)
        .header(header::COOKIE, &csrf.cookie)
        .body(Body::from(format!(
            "email={email}&password={password}&_csrf={}",
            csrf.token
        )))
        .unwrap();
    let res = router.handle(req).await;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert_eq!(res.headers()[header::LOCATION], "/");
    extract_cookie_pair(&res, SESSION_COOKIE).expect("session cookie")
}

fn login_request(routes: &AppRoutes, peer: SocketAddr) -> http::request::Builder {
    routes
        .login_submit
        .url_static()
        .request(ORIGIN)
        .extension(RemoteAddr(peer))
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
}

fn session_token(cookie: &str) -> topcoat::session::Token {
    let parsed = topcoat::cookie::Cookie::parse_encoded(cookie).unwrap();
    assert_eq!(parsed.name(), SESSION_COOKIE);
    topcoat::session::Token::decode(parsed.value()).unwrap()
}

async fn session_row(db: &mut toasty::Db, cookie: &str) -> CadreSession {
    let hash = token_hash_hex(&session_token(cookie).hash());
    CadreSession::filter(CadreSession::fields().token_hash().eq(hash))
        .first()
        .exec(db)
        .await
        .unwrap()
        .expect("managed session row")
}

#[tokio::test]
async fn refund_happy_path_redirects_and_enqueues_atomically() {
    let app = test_backroom().open().await.unwrap();
    let mut db = app.db();
    let s = seed(&mut db.raw().unwrap()).await;
    let router = app.router();
    let routes = AppRoutes::new();

    let cookie = login_cookie(router, &routes, &s.admin.email, "correct-horse").await;

    // Index page renders a typed link to the order show page under `/orgs/{org_id}`.
    let index_req = routes
        .orders
        .index
        .url(s.org.id)
        .unwrap()
        .request(ORIGIN)
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let index_res = router.handle(index_req).await;
    assert_eq!(index_res.status(), StatusCode::OK);
    let index_html = body_string(index_res).await;
    // Independent literal wire contract assertion (not derived from `routes`).
    let expected_show_path = format!("/orgs/{}/orders/{}", s.org.id, s.order.id);
    assert!(
        index_html.contains(&format!("href=\"{expected_show_path}\"")),
        "expected link to {expected_show_path}, got: {index_html}"
    );

    // Show page renders refund form with session CSRF token and exact wire action.
    let show_req = routes
        .orders
        .show
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let show_res = router.handle(show_req).await;
    assert_eq!(show_res.status(), StatusCode::OK);
    let html = body_string(show_res).await;
    assert!(html.contains("INV-1001"));
    assert!(html.contains(&format!("action=\"{expected_show_path}/refund\"")));
    let csrf = extract_hidden_csrf(&html);

    // Submit full refund via HTML form.
    let refund_req = routes
        .orders
        .refund_form
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!(
            "_csrf={csrf}&amount_cents=1000&reason=damaged+item"
        )))
        .unwrap();
    let refund_res = router.handle(refund_req).await;
    assert_eq!(refund_res.status(), StatusCode::SEE_OTHER);
    assert_eq!(refund_res.headers()[header::LOCATION], expected_show_path);

    let updated = Order::filter(Order::fields().id().eq(s.order.id))
        .exec(&mut db)
        .await
        .unwrap();
    assert_eq!(updated[0].status, OrderStatus::Refunded);
    assert_eq!(updated[0].version, 2);

    let refunds = Refund::filter(Refund::fields().order_id().eq(s.order.id))
        .exec(&mut db)
        .await
        .unwrap();
    assert_eq!(refunds.len(), 1);
    assert_eq!(refunds[0].amount_cents, 1_000);

    let jobs = OutboxEntry::filter(
        OutboxEntry::fields()
            .job_name()
            .eq("backroom.notify_refund"),
    )
    .exec(&mut db)
    .await
    .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].state, OutboxState::Ready);
    assert_eq!(jobs[0].generation, 0);
    assert!(jobs[0].deadline_utc.is_some());
}

#[tokio::test]
async fn legacy_mount_serves_renders_and_redirects_under_legacy_prefix() {
    let app = test_backroom().open().await.unwrap();
    let mut db = app.db();
    let s = seed(&mut db.raw().unwrap()).await;
    let router = app.router();
    let routes = AppRoutes::new();

    assert_ne!(routes.orders.index.id(), routes.legacy_orders.index.id());
    assert_ne!(routes.orders.show.id(), routes.legacy_orders.show.id());
    assert_ne!(
        routes.orders.refund_form.id(),
        routes.legacy_orders.refund_form.id()
    );

    let cookie = login_cookie(router, &routes, &s.admin.email, "correct-horse").await;
    let expected_legacy_show = format!("/legacy/orgs/{}/orders/{}", s.org.id, s.order.id);

    // Index under `/legacy/orgs/{org_id}/orders` links to `/legacy/...` (never leaks `/orgs/...`).
    let index_res = router
        .handle(
            routes
                .legacy_orders
                .index
                .url(s.org.id)
                .unwrap()
                .request(ORIGIN)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(index_res.status(), StatusCode::OK);
    let index_html = body_string(index_res).await;
    assert!(
        index_html.contains(&format!("href=\"{expected_legacy_show}\"")),
        "got: {index_html}"
    );

    // Show page under `/legacy/...` points its refund form action to `/legacy/.../refund`.
    let show_res = router
        .handle(
            routes
                .legacy_orders
                .show
                .url((s.org.id, s.order.id))
                .unwrap()
                .request(ORIGIN)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(show_res.status(), StatusCode::OK);
    let show_html = body_string(show_res).await;
    assert!(
        show_html.contains(&format!("action=\"{expected_legacy_show}/refund\"")),
        "got: {show_html}"
    );
    let csrf = extract_hidden_csrf(&show_html);

    // Posting to `/legacy/.../refund` commits and redirects 303 to `/legacy/...`!
    let refund_res = router
        .handle(
            routes
                .legacy_orders
                .refund_form
                .url((s.org.id, s.order.id))
                .unwrap()
                .request(ORIGIN)
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={csrf}&amount_cents=1000&reason=legacy+mount+refund"
                )))
                .unwrap(),
        )
        .await;
    assert_eq!(refund_res.status(), StatusCode::SEE_OTHER);
    assert_eq!(refund_res.headers()[header::LOCATION], expected_legacy_show);

    let updated = Order::filter(Order::fields().id().eq(s.order.id))
        .exec(&mut db)
        .await
        .unwrap();
    assert_eq!(updated[0].status, OrderStatus::Refunded);
}

#[tokio::test]
async fn staff_gets_403_and_cross_tenant_gets_404() {
    let app = test_backroom().open().await.unwrap();
    let db = app.db();
    let s = seed(&mut db.raw().unwrap()).await;
    let router = app.router();
    let routes = AppRoutes::new();

    let staff_cookie = login_cookie(router, &routes, &s.staff.email, "correct-horse").await;
    let admin_cookie = login_cookie(router, &routes, &s.admin.email, "correct-horse").await;

    let staff_session = session_row(&mut db.raw().unwrap(), &staff_cookie).await;

    let staff_refund = routes
        .orders
        .refund_form
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &staff_cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!(
            "_csrf={}&amount_cents=100&reason=nope",
            staff_session.csrf_token
        )))
        .unwrap();
    assert_eq!(
        router.handle(staff_refund).await.status(),
        StatusCode::FORBIDDEN
    );

    let cross_org_req = routes
        .orders
        .show
        .url((s.other_org.id, s.foreign_order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::COOKIE, &admin_cookie)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.handle(cross_org_req).await.status(),
        StatusCode::NOT_FOUND
    );

    let swapped_order_req = routes
        .orders
        .show
        .url((s.org.id, s.foreign_order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::COOKIE, &admin_cookie)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.handle(swapped_order_req).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn missing_csrf_gets_403_and_invalid_form_gets_422() {
    let app = test_backroom().open().await.unwrap();
    let db = app.db();
    let s = seed(&mut db.raw().unwrap()).await;
    let router = app.router();
    let routes = AppRoutes::new();

    let cookie = login_cookie(router, &routes, &s.admin.email, "correct-horse").await;
    let show_req = routes
        .orders
        .show
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let csrf = extract_hidden_csrf(&body_string(router.handle(show_req).await).await);

    let no_csrf = routes
        .orders
        .refund_form
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("amount_cents=100&reason=valid+reason"))
        .unwrap();
    assert_eq!(router.handle(no_csrf).await.status(), StatusCode::FORBIDDEN);

    let bad_input = routes
        .orders
        .refund_form
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!("_csrf={csrf}&amount_cents=0&reason=x")))
        .unwrap();
    let bad_res = router.handle(bad_input).await;
    assert_eq!(bad_res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        bad_res.headers()[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    let bad_html = body_string(bad_res).await;
    assert!(
        bad_html.contains("data-field=\"amount_cents\""),
        "got: {bad_html}"
    );
    assert!(
        bad_html.contains("data-field=\"reason\""),
        "got: {bad_html}"
    );

    // JSON API validation failure returns RFC 9457 application/problem+json with ALL field errors!
    let bad_api = routes
        .api_refund_json
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
        .header(header::AUTHORIZATION, format!("Bearer {}", s.bearer_raw))
        .header(header::CONTENT_TYPE, "application/json")
        .header("Idempotency-Key", "partial-refund")
        .body(Body::from(r#"{"amount_cents":0,"reason":"x"}"#))
        .unwrap();
    let bad_api_res = router.handle(bad_api).await;
    assert_eq!(bad_api_res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        bad_api_res.headers()[header::CONTENT_TYPE],
        "application/problem+json"
    );
    let problem: ProblemBody = serde_json::from_str(&body_string(bad_api_res).await).unwrap();
    assert_eq!(problem.status, 422);
    assert_eq!(problem.code, "validation_failed");
    assert_eq!(problem.errors.len(), 2);
    assert!(problem.errors.iter().any(|e| e.field == "amount_cents"));
    assert!(problem.errors.iter().any(|e| e.field == "reason"));
}

#[tokio::test]
async fn bearer_api_refund_works_and_session_cookie_is_not_bearer_fallback() {
    let app = test_backroom().open().await.unwrap();
    let mut db = app.db();
    let s = seed(&mut db.raw().unwrap()).await;
    let bearer = CadreBearerToken::filter(
        CadreBearerToken::fields()
            .user_id()
            .eq(s.admin.id.to_string()),
    )
    .first()
    .exec(&mut db)
    .await
    .unwrap()
    .expect("managed bearer row");
    assert_eq!(bearer.token_hash, hash_secret(&s.bearer_raw));
    assert_eq!(
        serde_json::from_str::<BearerScopes>(&bearer.grant_json).unwrap(),
        BearerScopes { can_refund: true },
    );
    let router = app.router();
    let routes = AppRoutes::new();

    let cookie = login_cookie(router, &routes, &s.admin.email, "correct-horse").await;
    let cookie_to_api = routes
        .api_refund_json
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .header("Idempotency-Key", "partial-refund")
        .body(Body::from(r#"{"amount_cents":400,"reason":"partial"}"#))
        .unwrap();
    assert_eq!(
        router.handle(cookie_to_api).await.status(),
        StatusCode::UNAUTHORIZED
    );

    let api_req = routes
        .api_refund_json
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
        .header(header::AUTHORIZATION, format!("Bearer {}", s.bearer_raw))
        .header(header::CONTENT_TYPE, "application/json")
        .header("Idempotency-Key", "partial-refund")
        .body(Body::from(r#"{"amount_cents":400,"reason":"partial"}"#))
        .unwrap();
    let res = router.handle(api_req).await;
    assert_eq!(res.status(), StatusCode::OK);
    let dto: RefundDto = serde_json::from_str(&body_string(res).await).unwrap();
    assert_eq!(dto.amount_cents, 400);
    assert_eq!(dto.status, OrderStatus::Paid);
}

#[tokio::test]
async fn api_refund_requires_idempotency_key() {
    let app = test_backroom().open().await.unwrap();
    let s = seed(&mut app.db().raw().unwrap()).await;
    let request = AppRoutes::new()
        .api_refund_json
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
        .header(header::AUTHORIZATION, format!("Bearer {}", s.bearer_raw))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"amount_cents":400,"reason":"partial"}"#))
        .unwrap();
    assert_eq!(
        app.router().handle(request).await.status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn api_refund_replays_only_the_matching_request() {
    const INPUT: &str = r#"{"amount_cents":1000,"reason":"full refund"}"#;
    let app = test_backroom().open().await.unwrap();
    let mut db = app.db();
    let s = seed(&mut db.raw().unwrap()).await;
    let url = AppRoutes::new()
        .api_refund_json
        .url((s.org.id, s.order.id))
        .unwrap();
    let submit = |body: &'static str| {
        app.router().handle(
            url.request(ORIGIN)
                .header(header::ORIGIN, ORIGIN)
                .header(header::AUTHORIZATION, format!("Bearer {}", s.bearer_raw))
                .header(header::CONTENT_TYPE, "application/json")
                .header("Idempotency-Key", "refund-retry")
                .body(Body::from(body))
                .unwrap(),
        )
    };

    let first = submit(INPUT).await;
    assert_eq!(first.status(), StatusCode::OK);
    let dto: RefundDto = serde_json::from_str(&body_string(first).await).unwrap();
    assert_eq!(dto.status, OrderStatus::Refunded);
    let retry = submit(INPUT).await;
    assert_eq!(retry.status(), StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<RefundDto>(&body_string(retry).await).unwrap(),
        dto
    );

    let conflict = submit(r#"{"amount_cents":500,"reason":"partial refund"}"#).await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let problem: ProblemBody = serde_json::from_str(&body_string(conflict).await).unwrap();
    assert_eq!(problem.code, "idempotency_conflict");

    let mut membership = Membership::filter(Membership::fields().org_id().eq(s.org.id))
        .filter(Membership::fields().user_id().eq(s.admin.id))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    membership
        .update()
        .role(Role::Staff)
        .exec(&mut db)
        .await
        .unwrap();
    let demoted = submit(INPUT).await;
    membership
        .update()
        .role(Role::Admin)
        .exec(&mut db)
        .await
        .unwrap();

    let mut bearer = CadreBearerToken::filter(
        CadreBearerToken::fields()
            .token_hash()
            .eq(hash_secret(&s.bearer_raw)),
    )
    .first()
    .exec(&mut db)
    .await
    .unwrap()
    .unwrap();
    bearer
        .update()
        .grant_json(serde_json::to_string(&BearerScopes { can_refund: false }).unwrap())
        .exec(&mut db)
        .await
        .unwrap();
    let narrowed = submit(INPUT).await;
    assert_eq!(
        (demoted.status(), narrowed.status()),
        (StatusCode::FORBIDDEN, StatusCode::FORBIDDEN),
        "demoted membership and narrowed bearer scope must both deny replay"
    );

    let refunds = Refund::filter(Refund::fields().order_id().eq(s.order.id))
        .exec(&mut db)
        .await
        .unwrap();
    assert_eq!(refunds.len(), 1);
    assert_eq!(refunds[0].id, dto.refund_id);
    assert_eq!(notify_refund_jobs(&mut db.raw().unwrap()).await.len(), 1);
}

#[tokio::test]
async fn over_refund_is_409_and_rolls_back_outbox_cleanly() {
    let app = test_backroom().open().await.unwrap();
    let mut db = app.db();
    let s = seed(&mut db.raw().unwrap()).await;
    let router = app.router();
    let routes = AppRoutes::new();

    let api_req = routes
        .api_refund_json
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
        .header(header::AUTHORIZATION, format!("Bearer {}", s.bearer_raw))
        .header(header::CONTENT_TYPE, "application/json")
        .header("Idempotency-Key", "over-refund-retry")
        .body(Body::from(r#"{"amount_cents":5000,"reason":"too much"}"#))
        .unwrap();
    let conflict_res = router.handle(api_req).await;
    assert_eq!(conflict_res.status(), StatusCode::CONFLICT);
    assert_eq!(
        conflict_res.headers()[header::CONTENT_TYPE],
        "application/problem+json"
    );
    let conflict_body: ProblemBody =
        serde_json::from_str(&body_string(conflict_res).await).unwrap();
    assert_eq!(conflict_body.code, "refund_exceeds_total");

    assert!(
        Refund::filter(Refund::fields().order_id().eq(s.order.id))
            .exec(&mut db)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        OutboxEntry::filter(
            OutboxEntry::fields()
                .job_name()
                .eq("backroom.notify_refund")
        )
        .exec(&mut db)
        .await
        .unwrap()
        .is_empty()
    );
    assert!(
        IdempotencyEntry::all()
            .exec(&mut db)
            .await
            .unwrap()
            .is_empty()
    );

    let retry = routes
        .api_refund_json
        .url((s.org.id, s.order.id))
        .unwrap()
        .request(ORIGIN)
        .header(header::ORIGIN, ORIGIN)
        .header(header::AUTHORIZATION, format!("Bearer {}", s.bearer_raw))
        .header(header::CONTENT_TYPE, "application/json")
        .header("Idempotency-Key", "over-refund-retry")
        .body(Body::from(
            r#"{"amount_cents":1000,"reason":"full refund"}"#,
        ))
        .unwrap();
    let response = router.handle(retry).await;
    assert_eq!(response.status(), StatusCode::OK);
    let dto: RefundDto = serde_json::from_str(&body_string(response).await).unwrap();
    assert_eq!(dto.amount_cents, 1000);
    assert_eq!(
        IdempotencyEntry::all().exec(&mut db).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn malformed_captures_return_400_on_pages_and_api() {
    let app = test_backroom().open().await.unwrap();
    let db = app.db();
    let _s = seed(&mut db.raw().unwrap()).await;
    let router = app.router();

    for (method, uri) in [
        (
            Method::GET,
            "https://backroom.test/orgs/not-a-number/orders",
        ),
        (Method::GET, "https://backroom.test/orgs/1/orders/0"),
        (
            Method::GET,
            "https://backroom.test/legacy/orgs/9223372036854775808/orders",
        ),
        (Method::GET, "https://backroom.test/orgs/1/orders/%FF"),
        (
            Method::POST,
            "https://backroom.test/api/v1/orgs/1/orders/bad/refunds",
        ),
    ] {
        let mut req = Request::builder()
            .method(method.clone())
            .uri(uri)
            .header(header::HOST, "backroom.test");
        if method == Method::POST {
            req = req.header(header::ORIGIN, ORIGIN);
        }
        let res = router.handle(req.body(Body::empty()).unwrap()).await;
        assert_eq!(
            res.status(),
            StatusCode::BAD_REQUEST,
            "expected 400 for {method} {uri}"
        );
    }
}

#[tokio::test]
async fn two_connection_sqlite_immediate_writer_exclusion() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("contention.db");
    let db = test_backroom()
        .database_at::<PrimaryDb>(&db_path)
        .open()
        .await
        .unwrap()
        .db();

    let mut conn_a = db.raw().unwrap().connection().await.unwrap();
    let mut conn_b = db.raw().unwrap().connection().await.unwrap();
    toasty::sql::query("PRAGMA busy_timeout = 0")
        .exec(&mut conn_b)
        .await
        .unwrap();

    let held = conn_a
        .transaction_builder()
        .mode(TransactionMode::Immediate)
        .begin()
        .await
        .unwrap();

    let second = conn_b
        .transaction_builder()
        .mode(TransactionMode::Immediate)
        .begin()
        .await;
    assert!(second.is_err());
    drop(second);

    held.rollback().await.unwrap();

    let after_release = conn_b
        .transaction_builder()
        .mode(TransactionMode::Immediate)
        .begin()
        .await
        .unwrap();
    after_release.rollback().await.unwrap();
}

#[tokio::test]
async fn logout_stale_cookie_and_test_clock_expiry_fail_closed() {
    let t0 = "2026-06-01T12:00:00Z".parse::<Timestamp>().unwrap();
    let clock = TestClock::new(t0);
    let app = test_backroom().clock(clock.clone()).open().await.unwrap();
    let db = app.db();
    let s = seed(&mut db.raw().unwrap()).await;
    let router = app.router();
    let routes = AppRoutes::new();

    assert_eq!(
        Profile::Test.cookie_name(SESSION_COOKIE_BASE),
        SESSION_COOKIE
    );

    let cookie = login_cookie(router, &routes, &s.admin.email, "correct-horse").await;

    // Home page recognizes the signed-in identity.
    let home_res = router
        .handle(
            routes
                .home
                .url_static()
                .request(ORIGIN)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(home_res.status(), StatusCode::OK);
    assert!(
        body_string(home_res)
            .await
            .contains("Signed in as Ada Admin")
    );

    // Extract CSRF from order show page, then POST /logout.
    let show_res = router
        .handle(
            routes
                .orders
                .show
                .url((s.org.id, s.order.id))
                .unwrap()
                .request(ORIGIN)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let csrf = extract_hidden_csrf(&body_string(show_res).await);

    let out_res = router
        .handle(
            routes
                .logout
                .url_static()
                .request(ORIGIN)
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={csrf}")))
                .unwrap(),
        )
        .await;
    assert_eq!(out_res.status(), StatusCode::SEE_OTHER);
    assert_eq!(out_res.headers()[header::LOCATION], "/");
    assert!(
        out_res
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|v| v.to_str().unwrap().contains("Max-Age=0"))
    );

    // Reusing the revoked session cookie:
    // - On safe public homepage (`GET /`) -> renders Guest (200) with NO Set-Cookie deletion!
    // - On protected tenant route (`/orgs/{org_id}/orders`) -> fails closed 401 with NO Set-Cookie!
    let stale_public = router
        .handle(
            routes
                .home
                .url_static()
                .request(ORIGIN)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(stale_public.status(), StatusCode::OK);
    assert_eq!(
        stale_public
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .count(),
        0
    );
    assert!(body_string(stale_public).await.contains("Guest"));

    let stale_protected = router
        .handle(
            routes
                .orders
                .index
                .url(s.org.id)
                .unwrap()
                .request(ORIGIN)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(stale_protected.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        stale_protected
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .count(),
        0
    );

    // Log in again and advance TestClock by 24h -> expires cleanly at `now >= expires_at`.
    let cookie2 = login_cookie(router, &routes, &s.admin.email, "correct-horse").await;
    clock.advance(SignedDuration::from_hours(24));
    let expired_res = router
        .handle(
            routes
                .orders
                .index
                .url(s.org.id)
                .unwrap()
                .request(ORIGIN)
                .header(header::COOKIE, &cookie2)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(expired_res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        expired_res
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .count(),
        0
    );
}

#[tokio::test]
async fn two_connection_sqlite_revocation_and_demotion_races_abort_recheck_with_zero_writes() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("recheck_race.db");
    let mut db_a = test_backroom()
        .database_at::<PrimaryDb>(&db_path)
        .open()
        .await
        .unwrap()
        .db();
    let s = seed(&mut db_a.raw().unwrap()).await;
    // Second completely independent Db pool against the same SQLite file (without re-running push_schema).
    let db_b = toasty::Db::builder()
        .models(toasty::models!(backroom::*))
        .connect(&format!("sqlite://{}", db_path.display()))
        .await
        .unwrap();

    // Test route that mints Proof, lets independent SQLite connection B mutate
    // auth state mid-flight, then enters BEGIN IMMEDIATE and runs proof.recheck(&mut tx).
    #[derive(Clone)]
    struct RaceState {
        db_b: toasty::Db,
        order: Order,
        admin_id: backroom::models::UserId,
    }

    async fn race_refund(
        cx: &Cx,
        (org_id, mode): (backroom::models::OrgId, String),
        st: RaceState,
        _body: Body,
    ) -> Result<&'static str> {
        // Request already passed AuthLayer admission as Admin; now independent SQLite
        // connection B revokes the session OR demotes Admin -> Staff mid-flight BEFORE tx begins!
        let mut conn_b = st.db_b.connection().await?;
        match mode.as_str() {
            "revoke" => {
                toasty::sql::statement(
                    "UPDATE cadre_sessions SET revoked_at = ?1 WHERE user_id = ?2",
                )
                .bind(format!("{:.9}", Timestamp::now()))
                .bind(st.admin_id.to_string())
                .exec(&mut conn_b)
                .await?;
            }
            "demote" => {
                toasty::sql::statement(
                    "UPDATE memberships SET role = 'staff' WHERE org_id = ?1 AND user_id = ?2",
                )
                .bind(org_id.get())
                .bind(st.admin_id.get())
                .exec(&mut conn_b)
                .await?;
            }
            _ => unreachable!(),
        }

        let mut db_a = cadre::db(cx)?;
        let mut tx = db_a.begin().await?;

        // Single-step authorize_in_tx must fail closed before any refund row is written!
        let proof =
            StaticAuth::<BackroomAuth>::authorize_in_tx(cx, &mut tx, RefundOrder, &st.order)
                .await?;

        Refund::create()
            .org_id(org_id)
            .order_id(st.order.id)
            .actor_id(proof.user().id)
            .amount_cents(500)
            .reason("should never commit".to_owned())
            .created_at(tx.now_utc())
            .exec(&mut tx)
            .await?;
        tx.commit().await?;
        Ok("committed")
    }

    let root = Scope::root();
    let orgs = root.lit("orgs").param::<backroom::models::OrgId>("org_id");
    let tenant = TenantScope::new(&orgs);
    let ep_login = root.lit("login").post();
    let ep_race = orgs.lit("race").param::<String>("mode").post();
    let ep_show = orgs
        .lit("orders")
        .param::<backroom::models::OrderId>("order_id")
        .get();

    async fn test_login(cx: &Cx, user: User, _body: Body) -> Result<&'static str> {
        StaticAuth::<BackroomAuth>::login(cx, &user).await?;
        Ok("ok")
    }
    async fn csrf_endpoint(
        cx: &Cx,
        (_org, _order): (backroom::models::OrgId, backroom::models::OrderId),
    ) -> Result<String> {
        Ok(StaticAuth::<BackroomAuth>::csrf_token(cx)?.to_owned())
    }

    let data = Data::new(db_a.raw().unwrap());
    let auth = StaticAuth::new(
        BackroomAuth::new(db_a.raw().unwrap(), BackroomIdentity),
        Profile::Test,
        SESSION_COOKIE_BASE,
    );
    let state = RaceState {
        db_b,
        order: s.order.clone(),
        admin_id: s.admin.id,
    };
    let router = Router::builder()
        .mount(&data)
        .mount(&auth)
        .mount(
            ep_login
                .route_with(s.admin.clone(), test_login)
                .protected(Guard::None, Access::Public),
        )
        .mount(
            ep_show
                .route(csrf_endpoint)
                .protected(Guard::Session, Access::tenant(&tenant)),
        )
        .mount(
            ep_race
                .route_with(state, race_refund)
                .protected(Guard::Session, Access::tenant(&tenant)),
        )
        .build();
    root.assert_all_mounted(&router);
    auth.assert_policies_valid(&router);

    // Case A: Concurrent session revocation on Connection B -> 401 and 0 refunds committed.
    let login_res = router
        .handle(
            ep_login
                .url_static()
                .request(ORIGIN)
                .header(header::ORIGIN, ORIGIN)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let cookie_a = extract_cookie_pair(&login_res, SESSION_COOKIE).unwrap();
    let csrf_a = body_string(
        router
            .handle(
                ep_show
                    .url((s.org.id, s.order.id))
                    .unwrap()
                    .request(ORIGIN)
                    .header(header::COOKIE, &cookie_a)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await,
    )
    .await;

    let revoke_res = router
        .handle(
            ep_race
                .url((s.org.id, "revoke".to_owned()))
                .unwrap()
                .request(ORIGIN)
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, &cookie_a)
                .header("x-csrf-token", &csrf_a)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(revoke_res.status(), StatusCode::UNAUTHORIZED);

    // Case B: Concurrent Admin -> Staff demotion on Connection B -> 403 and 0 refunds committed.
    let login_res_b = router
        .handle(
            ep_login
                .url_static()
                .request(ORIGIN)
                .header(header::ORIGIN, ORIGIN)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let cookie_b = extract_cookie_pair(&login_res_b, SESSION_COOKIE).unwrap();
    let csrf_b = body_string(
        router
            .handle(
                ep_show
                    .url((s.org.id, s.order.id))
                    .unwrap()
                    .request(ORIGIN)
                    .header(header::COOKIE, &cookie_b)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await,
    )
    .await;

    let demote_res = router
        .handle(
            ep_race
                .url((s.org.id, "demote".to_owned()))
                .unwrap()
                .request(ORIGIN)
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, &cookie_b)
                .header("x-csrf-token", &csrf_b)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(demote_res.status(), StatusCode::FORBIDDEN);

    assert!(
        Refund::filter(Refund::fields().order_id().eq(s.order.id))
            .exec(&mut db_a)
            .await
            .unwrap()
            .is_empty(),
        "no refund may commit after concurrent revocation or demotion"
    );
}

#[tokio::test]
async fn subsecond_sqlite_session_rotation_works_inside_final_second() {
    let db = test_backroom().open().await.unwrap().db();
    let s = seed(&mut db.raw().unwrap()).await;

    // Session created at T09:00:00.500000000Z with 1h TTL -> stored expires_at is
    // "2026-12-09T10:00:00.500000000Z" (Toasty SQLite {:.9} format).
    let t0 = "2026-12-09T09:00:00.500000000Z"
        .parse::<Timestamp>()
        .unwrap();
    let clock = TestClock::new(t0);
    let auth = StaticAuth::new(
        BackroomAuth::new(db.raw().unwrap(), BackroomIdentity),
        Profile::Test,
        SESSION_COOKIE_BASE,
    )
    .with_clock(clock.clone())
    .with_session_ttl(SignedDuration::from_hours(1));

    let root = Scope::root();
    let ep_login = root.lit("login").post();
    let ep_rotate = root.lit("rotate").post();
    let ep_whoami = root.lit("whoami").get();

    async fn do_login(cx: &Cx, user: User, _body: Body) -> Result<String> {
        StaticAuth::<BackroomAuth>::login(cx, &user).await?;
        Ok(StaticAuth::<BackroomAuth>::csrf_token(cx)?.to_owned())
    }
    async fn do_rotate(cx: &Cx, _body: Body) -> Result<String> {
        StaticAuth::<BackroomAuth>::rotate(cx).await?;
        Ok(StaticAuth::<BackroomAuth>::csrf_token(cx)?.to_owned())
    }
    async fn do_whoami(cx: &Cx) -> Result<String> {
        Ok(StaticAuth::<BackroomAuth>::user(cx)?.name.clone())
    }

    let router = Router::builder()
        .mount(&auth)
        .mount(
            ep_login
                .route_with(s.admin.clone(), do_login)
                .protected(Guard::None, Access::Public),
        )
        .mount(
            ep_rotate
                .route(do_rotate)
                .protected(Guard::Session, Access::Authenticated),
        )
        .mount(
            ep_whoami
                .route(do_whoami)
                .protected(Guard::Session, Access::Authenticated),
        )
        .build();
    root.assert_all_mounted(&router);
    auth.assert_policies_valid(&router);

    let login_res = router
        .handle(
            ep_login
                .url_static()
                .request(ORIGIN)
                .header(header::ORIGIN, ORIGIN)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(login_res.status(), StatusCode::OK);
    let cookie1 = extract_cookie_pair(&login_res, SESSION_COOKIE).unwrap();
    let csrf1 = body_string(login_res).await;

    // Advance to exact whole second 500ms BEFORE expiry ("2026-12-09T10:00:00Z").
    // With unformatted `now.to_string()`, '.' < 'Z' made SQLite `expires_at > ?1` false!
    clock.set("2026-12-09T10:00:00Z".parse::<Timestamp>().unwrap());

    let rot_res = router
        .handle(
            ep_rotate
                .url_static()
                .request(ORIGIN)
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, &cookie1)
                .header("x-csrf-token", &csrf1)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(
        rot_res.status(),
        StatusCode::OK,
        "rotation 500ms before sub-second expiry must succeed"
    );
    let cookie2 = extract_cookie_pair(&rot_res, SESSION_COOKIE).unwrap();
    assert_ne!(cookie1, cookie2);

    let who = router
        .handle(
            ep_whoami
                .url_static()
                .request(ORIGIN)
                .header(header::COOKIE, &cookie2)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(who.status(), StatusCode::OK);
    assert_eq!(body_string(who).await, "Ada Admin");

    // Advance exactly 1h from rotation time (2026-12-09T11:00:00Z) -> rotated session expires cleanly.
    clock.set("2026-12-09T11:00:00Z".parse::<Timestamp>().unwrap());
    let expired = router
        .handle(
            ep_whoami
                .url_static()
                .request(ORIGIN)
                .header(header::COOKIE, &cookie2)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(expired.status(), StatusCode::UNAUTHORIZED);
}

fn extract_next_href(html: &str) -> Option<String> {
    let marker = "rel=\"next\" href=\"";
    let start = html.find(marker)? + marker.len();
    let end = html[start..].find('"')? + start;
    Some(html[start..end].replace("&amp;", "&"))
}

#[tokio::test]
async fn orders_index_cursor_pagination_and_test_clock_outbox_timestamps() {
    let clock = TestClock::new("2026-12-09T12:00:00Z".parse::<Timestamp>().unwrap());
    let app = test_backroom().clock(clock.clone()).open().await.unwrap();
    let mut db = app.db();
    let s = seed(&mut db.raw().unwrap()).await;

    // Seed 27 additional orders for org 1 (28 total -> spans 2 default pages of 25).
    for i in 2..=28 {
        Order::create()
            .org_id(s.org.id)
            .reference(format!("INV-{i:04}"))
            .status(OrderStatus::Paid)
            .total_cents(1_000)
            .version(1)
            .created_at(clock.now_utc())
            .exec(&mut db)
            .await
            .unwrap();
    }
    // Give admin membership in other_org so we can test cross-tenant cursor replay cleanly.
    Membership::create()
        .org_id(s.other_org.id)
        .user_id(s.admin.id)
        .role(Role::Admin)
        .exec(&mut db)
        .await
        .unwrap();

    let router = app.router();
    let routes = AppRoutes::new();
    let cookie = login_cookie(router, &routes, &s.admin.email, "correct-horse").await;

    // 1. Page through all 28 orders on BOTH `/orgs/{org_id}/orders` and `/legacy/orgs/{org_id}/orders`.
    let mut captured_org1_cursor = String::new();
    for prefix in [
        format!("/orgs/{}/orders", s.org.id),
        format!("/legacy/orgs/{}/orders", s.org.id),
    ] {
        let p1 = router
            .handle(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{ORIGIN}{prefix}"))
                    .header(header::HOST, "backroom.test")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(p1.status(), StatusCode::OK);
        let html1 = body_string(p1).await;
        let next_href = extract_next_href(&html1).expect("page 1 must render rel=next link");
        assert!(
            next_href.starts_with(&format!("{prefix}?per_page=25&cursor=")),
            "unexpected next link: {next_href}"
        );
        if captured_org1_cursor.is_empty() {
            captured_org1_cursor = next_href
                .split("cursor=")
                .nth(1)
                .expect("cursor param")
                .to_owned();
        }
        assert!(html1.contains("INV-0028"));
        assert!(!html1.contains("INV-1001"));

        let p2 = router
            .handle(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("{ORIGIN}{next_href}"))
                    .header(header::HOST, "backroom.test")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(p2.status(), StatusCode::OK);
        let html2 = body_string(p2).await;
        assert!(html2.contains("INV-1001"));
        assert!(
            extract_next_href(&html2).is_none(),
            "page 2 is the last page"
        );
    }

    // 2. A cursor can only be reused on the same tenant and route.
    for path in [
        format!("/orgs/{}/orders", s.other_org.id),
        format!("/legacy/orgs/{}/orders", s.org.id),
    ] {
        let response = router
            .handle(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!(
                        "{ORIGIN}{path}?per_page=25&cursor={captured_org1_cursor}"
                    ))
                    .header(header::HOST, "backroom.test")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
    }

    // 3. Refund via Bearer API uses TestClock for both Refund.created_at and OutboxEntry timestamps!
    let api_res = router
        .handle(
            routes
                .api_refund_json
                .url((s.org.id, s.order.id))
                .unwrap()
                .request(ORIGIN)
                .header(header::ORIGIN, ORIGIN)
                .header(header::AUTHORIZATION, format!("Bearer {}", s.bearer_raw))
                .header(header::CONTENT_TYPE, "application/json")
                .header("Idempotency-Key", "partial-refund")
                .body(Body::from(r#"{"amount_cents":500,"reason":"partial"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(api_res.status(), StatusCode::OK);

    let jobs = OutboxEntry::filter(
        OutboxEntry::fields()
            .job_name()
            .eq("backroom.notify_refund"),
    )
    .exec(&mut db)
    .await
    .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].created_at, clock.now_utc());
    assert_eq!(
        jobs[0].deadline_utc,
        Some(
            clock
                .now_utc()
                .checked_add(SignedDuration::from_hours(23))
                .unwrap()
        )
    );
}

#[tokio::test]
async fn signup_unique_email_422_remember_me_login_custom_session_and_audit_trail() {
    let clock = TestClock::new("2026-12-09T10:00:00Z".parse::<Timestamp>().unwrap());
    let app = test_backroom().clock(clock.clone()).open().await.unwrap();
    let mut db = app.db();
    let router = app.router();
    let routes = AppRoutes::new();

    // 1. Atomic signup creates User + Org + Membership + custom CadreSession with user-agent metadata + AuditEvent + welcome Outbox!
    let csrf = guest_csrf(router, &routes).await;
    let signup_res = router
        .handle(
            routes
                .signup
                .url_static()
                .request(ORIGIN)
                .extension(RemoteAddr(PEER))
                .header(header::COOKIE, &csrf.cookie)
                .header(header::ORIGIN, ORIGIN)
                .header(header::USER_AGENT, "CadreBrowser/1.0")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "email=founder%40nova.test&name=Nora&org_name=Nova+Labs&password=correct-horse-battery&_csrf={}", csrf.token
                )))
                .unwrap(),
        )
        .await;
    assert_eq!(signup_res.status(), StatusCode::SEE_OTHER);
    let redirect_loc = signup_res.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        redirect_loc.starts_with("/orgs/") && redirect_loc.ends_with("/orders"),
        "expected redirect to new org orders index, got: {redirect_loc}"
    );
    let signup_cookie = extract_cookie_pair(&signup_res, SESSION_COOKIE)
        .expect("signup must stage session cookie after tx commit");
    let flash_cookie = extract_cookie_pair(&signup_res, "__Host-cadre_flash")
        .expect("signup must stage authenticated flash nonce cookie");

    // Newly signed-up user immediately sees the consume-once welcome flash banner bound to their new session!
    let orders_res = router
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{ORIGIN}{redirect_loc}"))
                .header(header::HOST, "backroom.test")
                .header(header::COOKIE, format!("{signup_cookie}; {flash_cookie}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(orders_res.status(), StatusCode::OK);
    let orders_html = body_string(orders_res).await;
    assert!(
        orders_html.contains("Welcome to Backroom!"),
        "expected signup flash banner on first GET, got: {orders_html}"
    );

    // Replaying the same flash cookie on a second GET discloses NOTHING (consume-once)!
    let orders_replay = router
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{ORIGIN}{redirect_loc}"))
                .header(header::HOST, "backroom.test")
                .header(header::COOKIE, format!("{signup_cookie}; {flash_cookie}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(orders_replay.status(), StatusCode::OK);
    assert!(
        !body_string(orders_replay)
            .await
            .contains("Welcome to Backroom!"),
        "replayed flash cookie must disclose nothing"
    );

    // Custom session metadata (user_agent), AuditEvent, and welcome Outbox all persisted atomically!
    assert_eq!(CadreSession::all().exec(&mut db).await.unwrap().len(), 1);
    let signup_session = session_row(&mut db.raw().unwrap(), &signup_cookie).await;
    let meta: SessionMeta = serde_json::from_str(&signup_session.meta_json).unwrap();
    assert_eq!(meta.user_agent, "CadreBrowser/1.0");
    let welcome_jobs = OutboxEntry::filter(
        OutboxEntry::fields()
            .job_name()
            .eq("backroom.send_welcome_email"),
    )
    .exec(&mut db)
    .await
    .unwrap();
    assert_eq!(welcome_jobs.len(), 1);
    assert_eq!(welcome_jobs[0].queue, DefaultQueue::NAME);
    assert_eq!(welcome_jobs[0].created_at, clock.now_utc());

    // 2. Duplicate signup email hits real SQLite UNIQUE(email) -> field-level 422 on "email" with ZERO cookie or side effects!
    let dup_res = router
        .handle(
            routes
                .signup
                .url_static()
                .request(ORIGIN)
                .extension(RemoteAddr(PEER))
                .header(header::COOKIE, &csrf.cookie)
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "email=founder%40nova.test&name=Clone&org_name=Evil+Org&password=correct-horse-battery&_csrf={}", csrf.token
                )))
                .unwrap(),
        )
        .await;
    assert_eq!(dup_res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        extract_cookie_pair(&dup_res, SESSION_COOKIE).is_none(),
        "rolled-back signup must stage ZERO cookies"
    );
    let dup_html = body_string(dup_res).await;
    assert!(
        dup_html.contains("data-field=\"email\""),
        "expected field-level email error, got: {dup_html}"
    );
    // Still only 1 welcome outbox job & 1 org!
    let orgs = Org::filter(Org::fields().name().eq("Evil Org"))
        .exec(&mut db)
        .await
        .unwrap();
    assert_eq!(orgs.len(), 0);

    // 3. Login with remember_me=true updates last_login_at, stores User-Agent, writes AuditEvent,
    //    and survives 29 days on TestClock (expiring at 30 days)!
    clock.advance(SignedDuration::from_hours(1));
    let login_res = router
        .handle(
            login_request(&routes, PEER)
                .header(header::COOKIE, &csrf.cookie)
                .header(header::USER_AGENT, "MobileApp/2.0")
                .body(Body::from(format!(
                    "email=founder%40nova.test&password=correct-horse-battery&remember_me=true&_csrf={}", csrf.token
                )))
                .unwrap(),
        )
        .await;
    assert_eq!(login_res.status(), StatusCode::SEE_OTHER);
    let remembered_cookie = extract_cookie_pair(&login_res, SESSION_COOKIE).unwrap();

    let updated_user = User::filter(User::fields().email().eq("founder@nova.test"))
        .exec(&mut db)
        .await
        .unwrap();
    assert_eq!(updated_user[0].last_login_at, Some(clock.now_utc()));
    assert!(updated_user[0].password_hash.starts_with("$argon2id$"));

    clock.advance(SignedDuration::from_hours(24 * 29));
    let still_alive = router
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{ORIGIN}{redirect_loc}"))
                .header(header::HOST, "backroom.test")
                .header(header::COOKIE, &remembered_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(still_alive.status(), StatusCode::OK);

    // 4. Atomic logout revokes session + records AuditEvent("logout")!
    let remembered_session = session_row(&mut db.raw().unwrap(), &remembered_cookie).await;
    let meta: SessionMeta = serde_json::from_str(&remembered_session.meta_json).unwrap();
    assert_eq!(meta.user_agent, "MobileApp/2.0");
    let logout_res = router
        .handle(
            routes
                .logout
                .url_static()
                .request(ORIGIN)
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, &remembered_cookie)
                .header("x-csrf-token", &remembered_session.csrf_token)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(logout_res.status(), StatusCode::SEE_OTHER);

    let audits = AuditEvent::filter(AuditEvent::fields().user_id().eq(updated_user[0].id))
        .exec(&mut db)
        .await
        .unwrap();
    let actions: Vec<&str> = audits.iter().map(|a| a.action.as_str()).collect();
    assert!(actions.contains(&"signup"), "audits={actions:?}");
    assert!(actions.contains(&"login"), "audits={actions:?}");
    assert!(actions.contains(&"logout"), "audits={actions:?}");
}

// ---------------------------------------------------------------------------
// Module #5 (`cadre-jobs`) end-to-end vertical slice.
// ---------------------------------------------------------------------------

async fn notify_refund_jobs(db: &mut toasty::Db) -> Vec<OutboxEntry> {
    OutboxEntry::filter(
        OutboxEntry::fields()
            .job_name()
            .eq("backroom.notify_refund"),
    )
    .exec(db)
    .await
    .unwrap()
}

#[tokio::test]
async fn m5_livez_and_readyz_flip_on_supervisor_drain() {
    let clock = TestClock::new("2026-12-09T12:00:00Z".parse::<Timestamp>().unwrap());
    let app = test_backroom().clock(clock).open().await.unwrap();
    let router = app.router();
    let supervisor = app.supervisor_handle();

    // Independent literal wire paths (not derived from `routes`).
    let get = |path: &str| {
        Request::builder()
            .method(Method::GET)
            .uri(format!("{ORIGIN}{path}"))
            .header(header::HOST, "backroom.test")
            .body(Body::empty())
            .unwrap()
    };

    assert_eq!(router.handle(get("/livez")).await.status(), StatusCode::OK);
    assert_eq!(router.handle(get("/readyz")).await.status(), StatusCode::OK);

    supervisor.mark_draining();

    assert_eq!(
        router.handle(get("/readyz")).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(router.handle(get("/livez")).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn m5_html_refund_enqueues_notify_refund_and_worker_delivers_exactly_once() {
    let clock = TestClock::new("2026-12-09T12:00:00Z".parse::<Timestamp>().unwrap());
    let mail = MailProvider::default();
    let app = test_backroom()
        .clock(clock.clone())
        .replace(mail.clone())
        .open()
        .await
        .unwrap();
    let mut db = app.db();
    let s = seed(&mut db.raw().unwrap()).await;
    let router = app.router();
    let routes = AppRoutes::new();

    let cookie = login_cookie(router, &routes, &s.admin.email, "correct-horse").await;
    let show_res = router
        .handle(
            routes
                .orders
                .show
                .url((s.org.id, s.order.id))
                .unwrap()
                .request(ORIGIN)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(show_res.status(), StatusCode::OK);
    let csrf = extract_hidden_csrf(&body_string(show_res).await);

    let refund_res = router
        .handle(
            routes
                .orders
                .refund_form
                .url((s.org.id, s.order.id))
                .unwrap()
                .request(ORIGIN)
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={csrf}&amount_cents=1000&reason=damaged+item"
                )))
                .unwrap(),
        )
        .await;
    assert_eq!(refund_res.status(), StatusCode::SEE_OTHER);

    let queued = notify_refund_jobs(&mut db.raw().unwrap()).await;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].state, OutboxState::Ready);
    assert_eq!(queued[0].queue, DefaultQueue::NAME);
    assert_eq!(app.admissions().len(), 1);
    let arbiter = app.admission().unwrap();

    let mut tx = db.begin().await.unwrap();
    let archive_id = arbiter
        .producer()
        .enqueue_with(
            &mut tx,
            ArchiveOrder {
                org_id: s.org.id,
                order_id: s.order.id,
            },
            JobEnqueueOptions::default()
                .run_at(clock.now_utc() + SignedDuration::from_mins(1))
                .delegated(ActorId::new(s.admin.id.to_string())),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(mail.dispatch_attempts(), 0);

    let outcome = arbiter.process_one(CancellationToken::new()).await.unwrap();
    assert!(
        matches!(outcome, ProcessOutcome::Acked { .. }),
        "expected Acked, got {outcome:?}"
    );
    // The archive is scheduled for later, so no more work is due.
    let idle = arbiter.process_one(CancellationToken::new()).await.unwrap();
    assert!(matches!(idle, ProcessOutcome::Idle), "got {idle:?}");

    let sent = mail.sent_messages();
    assert_eq!(sent.len(), 1, "exactly one deduplicated receipt");
    assert!(sent[0].subject.contains("INV-1001"), "got {:?}", sent[0]);
    assert!(sent[0].body.contains("1000"), "got {:?}", sent[0]);
    assert_eq!(mail.dispatch_attempts(), 1);

    let done = notify_refund_jobs(&mut db.raw().unwrap()).await;
    assert_eq!(done[0].state, OutboxState::Done);
    let archive = OutboxEntry::filter(OutboxEntry::fields().id().eq(archive_id))
        .exec(&mut db)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(archive.queue, DefaultQueue::NAME);
    assert_eq!(archive.state, OutboxState::Ready);
}

#[tokio::test]
async fn m5_notify_refund_past_max_age_dead_letters_with_zero_dispatches() {
    let clock = TestClock::new("2026-12-09T12:00:00Z".parse::<Timestamp>().unwrap());
    let mail = MailProvider::default();
    let app = test_backroom()
        .clock(clock.clone())
        .replace(mail.clone())
        .open()
        .await
        .unwrap();
    let db = app.db();
    let s = seed(&mut db.raw().unwrap()).await;
    let router = app.router();
    let routes = AppRoutes::new();

    let api_res = router
        .handle(
            routes
                .api_refund_json
                .url((s.org.id, s.order.id))
                .unwrap()
                .request(ORIGIN)
                .header(header::ORIGIN, ORIGIN)
                .header(header::AUTHORIZATION, format!("Bearer {}", s.bearer_raw))
                .header(header::CONTENT_TYPE, "application/json")
                .header("Idempotency-Key", "partial-refund")
                .body(Body::from(r#"{"amount_cents":500,"reason":"partial"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(api_res.status(), StatusCode::OK);

    let queued = notify_refund_jobs(&mut db.raw().unwrap()).await;
    assert_eq!(queued.len(), 1);
    let deadline = queued[0].deadline_utc.expect("NotifyRefund has MAX_AGE");
    assert_eq!(
        deadline,
        clock
            .now_utc()
            .checked_add(SignedDuration::from_hours(23))
            .unwrap()
    );

    // Advance past the 23h MAX_AGE deadline before any worker claims the job.
    clock.advance(SignedDuration::from_hours(23) + SignedDuration::from_secs(1));
    assert!(clock.now_utc() > deadline);

    let arbiter = app.admission().unwrap();
    let outcome = arbiter.process_one(CancellationToken::new()).await.unwrap();
    assert!(
        matches!(
            outcome,
            ProcessOutcome::DeadLetteredAtClaim { .. } | ProcessOutcome::DeadLettered { .. }
        ),
        "expected dead-letter, got {outcome:?}"
    );

    assert_eq!(mail.dispatch_attempts(), 0);
    assert!(mail.sent_messages().is_empty());
    let dead = notify_refund_jobs(&mut db.raw().unwrap()).await;
    assert_eq!(dead[0].state, OutboxState::Dead);
}

#[tokio::test]
async fn m5_routine_purge_expired_flash_sweeps_only_expired_rows() {
    let t0 = "2026-12-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let clock = TestClock::new(t0);
    let app = test_backroom().clock(clock.clone()).open().await.unwrap();
    let mut db = app.db();

    let expired = FlashEntry::create()
        .nonce_hash("expired-nonce")
        .recipient_hash("r")
        .destination("/")
        .payload_json("{}")
        .expires_at(t0.checked_add(SignedDuration::from_mins(5)).unwrap())
        .created_at(t0)
        .exec(&mut db)
        .await
        .unwrap();
    let alive = FlashEntry::create()
        .nonce_hash("alive-nonce")
        .recipient_hash("r")
        .destination("/")
        .payload_json("{}")
        .expires_at(t0.checked_add(SignedDuration::from_hours(2)).unwrap())
        .created_at(t0)
        .exec(&mut db)
        .await
        .unwrap();

    let runner = app.routine_runner().expect("automatic housekeeping");
    let description = app.describe();
    for name in [PurgeExpiredFlash::NAME, PurgeExpiredIdempotency::NAME] {
        let mut routines = description.routines.iter().filter(|r| r.name == name);
        assert!(routines.next().unwrap().enabled);
        assert!(routines.next().is_none());
    }
    assert_eq!(runner.tick_once().await.unwrap(), 0);
    clock.advance(SignedDuration::from_hours(1));
    assert_eq!(runner.tick_once().await.unwrap(), 2);
    assert_eq!(runner.tick_once().await.unwrap(), 0);

    let remaining = FlashEntry::all().exec(&mut db).await.unwrap();
    assert_eq!(remaining.len(), 1, "only the non-expired row survives");
    assert_eq!(remaining[0].id, alive.id);
    assert_ne!(remaining[0].id, expired.id);
    assert_eq!(remaining[0].nonce_hash, "alive-nonce");
}

#[tokio::test]
async fn m5_cadre_app_rejects_duplicate_service_registration() {
    let result = cadre::app!()
        .database::<cadre::PrimaryDb>(backroom::PRIMARY_SCHEMA)
        .service::<MailProvider>()
        .service::<MailProvider>()
        .bind_routes(|(): ()| cadre::RouteSet::new(&cadre::Scope::root()))
        .test()
        .open()
        .await;
    let Err(errors) = result else {
        panic!("duplicate service registration must fail startup");
    };
    assert!(
        errors.to_string().contains("MailProvider"),
        "errors={errors}"
    );
}

#[tokio::test]
async fn production_config_derives_keys_and_accepts_receipts_across_rotation() {
    const OLD_MASTER: &str = "0123456789abcdef0123456789abcdef";
    const NEW_MASTER: &str = "9876543210fedcba9876543210fedcba";
    const BASE: &str = r#"
[app]
name = "backroom"
profile = "production"
public_origin = "https://backroom.test"
[jobs]
lease_duration_secs = 60
[services.mail]
from = "receipts@backroom.example"
api_key = "${secret:mail}"
[secrets]
master_key = "${secret:master}"
"#;

    let load = |kid, master, previous| {
        let base = format!("{BASE}key_id = '{kid}'\n{previous}");
        let secrets =
            format!("master = '{master}'\nold = '{OLD_MASTER}'\nmail = 'resolved-mail-key'");
        ConfigDocument::from_toml_str_with_env(&base, secrets.as_str(), |_| None).unwrap()
    };
    let old = load("old", OLD_MASTER, "");
    let rotated = load(
        "new",
        NEW_MASTER,
        "[secrets.previous_keys]\nold = '${secret:old}'",
    );
    let same_master = load("old", OLD_MASTER, "");
    let old_keys = old.derived_keys().unwrap();
    let same_keys = same_master.derived_keys().unwrap();
    let rotated_keys = rotated.derived_keys().unwrap();
    assert_eq!(old_keys.cursor_key.expose(), same_keys.cursor_key.expose());
    assert_eq!(old_keys.flash_key.expose(), same_keys.flash_key.expose());
    assert_ne!(old_keys.cursor_key.expose(), old_keys.flash_key.expose());
    assert_ne!(
        old_keys.cursor_key.expose(),
        rotated_keys.cursor_key.expose()
    );
    assert_ne!(old_keys.flash_key.expose(), rotated_keys.flash_key.expose());
    assert!(!format!("{old_keys:?}").contains(OLD_MASTER));

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("backroom.db");
    let database = DatabaseConfig {
        path: Some(path.clone()),
        ..DatabaseConfig::default()
    };
    let models = cadre::with_framework_models(backroom::PRIMARY_SCHEMA.models()).unwrap();
    let mut db = cadre::connect_database(Driver::Sqlite, &database, models)
        .await
        .unwrap();
    db.push_schema().await.unwrap();
    let seeded = seed(&mut db).await;
    drop(db);

    // Register the baseline for a database provisioned before Backroom used migrations.
    let mut db = test_backroom()
        .database_at::<PrimaryDb>(&path)
        .open()
        .await
        .unwrap()
        .db();
    let orders = Order::all().exec(&mut db).await.unwrap();
    assert!(orders.iter().any(|order| order.id == seeded.order.id));

    let clock = TestClock::new("2026-12-09T12:00:00Z".parse().unwrap());
    let build = async |config: ConfigDocument<'static>| {
        let mail = config.require::<MailConfig>().unwrap();
        assert_eq!(mail.api_key.expose(), "resolved-mail-key");
        assert!(format!("{mail:?}").contains("[REDACTED]"));
        assert!(!format!("{mail:?}").contains("resolved-mail-key"));
        backroom::app()
            .test()
            .clock(clock.clone())
            .database_at::<PrimaryDb>(&path)
            .config_document(config)
            .open()
            .await
            .unwrap()
    };
    let old = build(old).await;
    let rotated = build(rotated).await;
    assert_eq!(rotated.profile(), Profile::Production);
    let request = |target: &str| {
        Request::get(format!("{ORIGIN}{target}"))
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        rotated.router().handle(request("/readyz")).await.status(),
        StatusCode::OK
    );

    let routes = AppRoutes::new();
    let receipt = routes
        .orders
        .receipt
        .url((seeded.org.id, seeded.order.id))
        .unwrap();
    for (app, kid, other, expected) in [
        (&old, "old", &rotated, StatusCode::OK),
        (&rotated, "new", &old, StatusCode::FORBIDDEN),
    ] {
        let config = app.config().unwrap();
        let signing = cadre::SignedUrlConfig::new(
            &config.app().name,
            config.derived_keys().signed_url_keys.clone(),
            SignedDuration::from_hours(1),
        )
        .unwrap();
        let href = cadre::auth::sign_url(
            &signing,
            &clock,
            Method::GET,
            routes.orders.receipt_leaf_name(),
            receipt.as_ref(),
            SignedDuration::from_mins(15),
        )
        .unwrap();
        assert!(href.as_ref().contains(&format!("kid={kid}")));
        assert_eq!(
            app.router().handle(request(href.as_ref())).await.status(),
            StatusCode::OK
        );
        assert_eq!(
            other.router().handle(request(href.as_ref())).await.status(),
            expected
        );
    }
}

#[tokio::test]
async fn committed_backroom_config_loads_and_builds_the_app() {
    let directory = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let config = ResolvedConfig::load_from_dir(&directory).unwrap();
    let source = directory.join("cadre.toml");
    assert_eq!(config.app().name, "backroom");
    assert_eq!(config.profile(), Profile::Development);
    assert_eq!(config.public_origin(), Some("http://127.0.0.1:3000"));
    assert_eq!(config.server().drain_timeout_secs, 25);
    let database = &config.databases()["main"];
    assert_eq!(backroom::PRIMARY_SCHEMA.driver(), Driver::Sqlite);
    assert_eq!(database.path.as_deref(), Some(Path::new("backroom.db")));
    assert!(database.auto_schema);
    assert_eq!(
        config.auth().cookie_base.as_deref(),
        Some(SESSION_COOKIE_BASE)
    );

    let mail_config = config.require::<MailConfig>().unwrap();
    assert_eq!(mail_config.from, "receipts@backroom.example");
    assert_eq!(mail_config.api_key.expose(), "dev-local-mail-key");
    let mail = MailProvider::boot(mail_config.into()).unwrap();
    assert_eq!(mail.sender(), Some("receipts@backroom.example"));
    let directory = tempfile::tempdir().unwrap();
    let build = || {
        backroom::app()
            .test()
            .config_document(ConfigDocument::load_files(&source, None).unwrap())
            .database_at::<PrimaryDb>(directory.path().join("backroom.db"))
    };
    let app = build().open().await.unwrap();
    let config = app.config().unwrap();
    assert_eq!(config.jobs().lease_duration_secs, Some(60));
    assert_eq!(app.bind_addr(), "127.0.0.1:3000");
    let description = app.describe();
    assert_eq!(description.limits.len(), 1);
    assert_eq!(description.limits[0].name, Mailer::NAME);
    assert_eq!(description.limits[0].max, 2);
    for (name, limit, priority) in [
        (ArchiveOrder::NAME, None, "normal"),
        (NotifyRefund::NAME, Some(Mailer::NAME), "high"),
        (SendWelcomeEmail::NAME, Some(Mailer::NAME), "normal"),
    ] {
        let job = description
            .jobs
            .iter()
            .find(|job| job.name == name)
            .unwrap();
        assert_eq!(job.limit, limit);
        assert_eq!(job.priority, priority);
    }
    let seeded = seed(&mut app.db_for::<PrimaryDb>().unwrap().raw().unwrap()).await;
    drop(app);

    let restarted = build().open().await.unwrap();
    let orders = Order::all().exec(&mut restarted.db()).await.unwrap();
    assert!(orders.iter().any(|order| order.id == seeded.order.id));
}

#[tokio::test]
async fn committed_branding_config_renders_on_the_home_page() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let config = ResolvedConfig::load_from_dir(&manifest).unwrap();
    let document = ConfigDocument::load_files(manifest.join("cadre.toml"), None).unwrap();
    let html = branding_home(document, config.public_origin().unwrap()).await;
    assert!(html.contains("<h1>Backroom</h1>"));
    assert!(html.contains("href=\"mailto:support@backroom.example\""));
}

#[tokio::test]
async fn branding_defaults_only_when_absent_and_renders_custom_settings() {
    let source = r#"
[app]
profile = "test"
public_origin = "https://shop.example"
[services.mail]
from = "shop@example.com"
api_key = "test"
"#;
    let document =
        |source: &str| ConfigDocument::from_toml_str_with_env(source, None, |_| None).unwrap();
    let html = branding_home(document(source), "https://shop.example").await;
    assert!(html.contains("<h1>Backroom</h1>"));
    assert!(html.contains("href=\"mailto:support@backroom.example\""));

    let custom = format!(
        "{source}\n[services.branding]\ncompany_name = 'North Shop'\nsupport_email = 'help@north.example'"
    );
    let html = branding_home(document(&custom), "https://shop.example").await;
    assert!(html.contains("<h1>North Shop</h1>"));
    assert!(html.contains("href=\"mailto:help@north.example\""));
    assert!(!html.contains("support@backroom.example"));
}

async fn branding_home(document: ConfigDocument<'_>, origin: &str) -> String {
    let directory = tempfile::tempdir().unwrap();
    let app = backroom::app()
        .test()
        .database_at::<PrimaryDb>(directory.path().join("backroom.db"))
        .config_document(document)
        .open()
        .await
        .unwrap();

    let response = app
        .router()
        .handle(
            AppRoutes::new()
                .home
                .url_static()
                .request(origin)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    body_string(response).await
}

#[tokio::test]
async fn m5_archive_order_requires_live_delegated_admin_authority() {
    #[derive(Debug, Clone, Copy)]
    enum Authority {
        Admin,
        DemotedAfterEnqueue,
        OtherTenant,
        Service,
    }

    for (authority, expected_error) in [
        (Authority::Admin, None),
        (
            Authority::DemotedAfterEnqueue,
            Some("delegated_authorization_denied"),
        ),
        (
            Authority::OtherTenant,
            Some("delegated_authorization_hidden"),
        ),
        (Authority::Service, Some("delegated_authority_required")),
    ] {
        let clock = TestClock::new("2026-12-09T12:00:00Z".parse::<Timestamp>().unwrap());
        let app = test_backroom().clock(clock.clone()).open().await.unwrap();
        let mut db = app.db_for::<PrimaryDb>().unwrap();
        let s = seed(&mut db.raw().unwrap()).await;
        let order = match authority {
            Authority::OtherTenant => s.foreign_order,
            _ => s.order,
        };
        let options = match authority {
            Authority::Service => JobEnqueueOptions::default(),
            _ => JobEnqueueOptions::default().delegated(ActorId::new(s.admin.id.to_string())),
        };
        let mut tx = db.begin().await.unwrap();
        let arbiter = app.admission().unwrap();
        let result = arbiter
            .producer()
            .enqueue_with(
                &mut tx,
                ArchiveOrder {
                    org_id: order.org_id,
                    order_id: order.id,
                },
                options,
            )
            .await;
        tx.commit().await.unwrap();

        if matches!(authority, Authority::Service) {
            let error = result.unwrap_err().to_string();
            assert!(error.contains(expected_error.unwrap()), "{error}");
            assert!(OutboxEntry::all().exec(&mut db).await.unwrap().is_empty());
            let stored = Order::filter(Order::fields().id().eq(order.id))
                .exec(&mut db)
                .await
                .unwrap()
                .remove(0);
            assert_eq!(stored.status, order.status);
            assert_eq!(stored.version, order.version);
            continue;
        }
        let id = result.unwrap();
        if matches!(authority, Authority::DemotedAfterEnqueue) {
            let changed = toasty::sql::statement(
                "UPDATE memberships SET role = 'staff' WHERE user_id = ?1 AND org_id = ?2",
            )
            .bind(s.admin.id.get())
            .bind(s.org.id.get())
            .exec(&mut db)
            .await
            .unwrap();
            assert_eq!(changed, 1);
        }

        let outcome = arbiter.process_one(CancellationToken::new()).await.unwrap();
        let outbox = OutboxEntry::filter(OutboxEntry::fields().id().eq(id))
            .exec(&mut db)
            .await
            .unwrap()
            .remove(0);
        let stored_order = Order::filter(Order::fields().id().eq(order.id))
            .exec(&mut db)
            .await
            .unwrap()
            .remove(0);

        if let Some(expected_error) = expected_error {
            assert_eq!(
                outcome,
                ProcessOutcome::DeadLettered { id },
                "{authority:?}"
            );
            assert_eq!(outbox.state, OutboxState::Dead);
            assert!(
                outbox
                    .last_error
                    .as_deref()
                    .unwrap()
                    .starts_with(&format!("dead_letter: {expected_error}")),
                "{authority:?}: {:?}",
                outbox.last_error
            );
            assert_eq!(stored_order.status, order.status);
            assert_eq!(stored_order.version, order.version);
        } else {
            assert_eq!(outcome, ProcessOutcome::Acked { id });
            assert_eq!(outbox.state, OutboxState::Done);
            assert_eq!(stored_order.status, OrderStatus::Archived);
        }
    }
}

async fn dispatch_at_boundary(router: &Router, req: Request<Body>) -> Response {
    let mut res = router.handle(req).await;
    finalize_response(&mut res, Profile::Test);
    res
}

#[tokio::test]
async fn sixth_signup_attempt_is_rate_limited() {
    let clock = TestClock::new("2026-12-09T12:00:00Z".parse().unwrap());
    let app = test_backroom().clock(clock).open().await.unwrap();
    let router = app.router();
    let routes = AppRoutes::new();

    let csrf = guest_csrf(router, &routes).await;
    for attempt in 1..=6 {
        let form = format!(
            "email=new{attempt}%40example.test&name=New+User&org_name=New+Org&password=correct-horse&_csrf={}",
            csrf.token
        );
        let req = routes
            .signup
            .url_static()
            .request(ORIGIN)
            .extension(RemoteAddr(PEER))
            .header(header::COOKIE, &csrf.cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form))
            .unwrap();
        let res = dispatch_at_boundary(router, req).await;
        if attempt <= 5 {
            assert_eq!(res.status(), StatusCode::SEE_OTHER);
        } else {
            assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(res.headers()[header::RETRY_AFTER], "12");
            assert!(!res.headers().contains_key(header::SET_COOKIE));
        }
    }
}

#[tokio::test]
async fn login_and_signup_require_guest_csrf() {
    let app = test_backroom().open().await.unwrap();
    let mut db = app.db();
    let seeded = seed(&mut db.raw().unwrap()).await;
    let router = app.router();
    let routes = AppRoutes::new();
    let csrf = guest_csrf(router, &routes).await;
    let login = async |cookie: &str, submitted: &str| {
        let form = serde_urlencoded::to_string([
            ("email", seeded.admin.email.as_str()),
            ("password", "correct-horse"),
            ("_csrf", submitted),
        ])
        .unwrap();
        router
            .handle(
                login_request(&routes, PEER)
                    .header(header::COOKIE, cookie)
                    .body(Body::from(form))
                    .unwrap(),
            )
            .await
    };

    for (cookie, submitted) in [
        ("", csrf.token.as_str()),
        (csrf.cookie.as_str(), ""),
        (csrf.cookie.as_str(), "mismatch"),
    ] {
        let res = login(cookie, submitted).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        assert!(extract_cookie_pair(&res, SESSION_COOKIE).is_none());
    }
    let signup = router
        .handle(
            routes
                .signup
                .url_static()
                .request(ORIGIN)
                .extension(RemoteAddr(PEER))
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "email=new%40example.test&name=New&org_name=New+Org&password=correct-horse",
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(signup.status(), StatusCode::FORBIDDEN);
    assert!(CadreSession::all().exec(&mut db).await.unwrap().is_empty());

    let res = login(&csrf.cookie, &csrf.token).await;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let cookie = extract_cookie_pair(&res, SESSION_COOKIE).unwrap();
    assert_eq!(
        session_row(&mut db.raw().unwrap(), &cookie).await.user_id,
        seeded.admin.id.to_string()
    );
}

#[tokio::test]
async fn password_change_invalidates_an_existing_session() {
    let app = test_backroom().open().await.unwrap();
    let mut db = app.db();
    let mut seeded = seed(&mut db.raw().unwrap()).await;
    let router = app.router();
    let routes = AppRoutes::new();
    let old_cookie = login_cookie(router, &routes, &seeded.admin.email, "correct-horse").await;
    let orders = |cookie: &str| {
        routes
            .orders
            .index
            .url(seeded.org.id)
            .unwrap()
            .request(ORIGIN)
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        router.handle(orders(&old_cookie)).await.status(),
        StatusCode::OK
    );

    let hasher = PasswordHasher::new(PasswordHasherConfig::fast_for_test()).unwrap();
    seeded
        .admin
        .update()
        .password_hash(hasher.hash_password("replacement-password").await.unwrap())
        .exec(&mut db)
        .await
        .unwrap();

    let stale = router.handle(orders(&old_cookie)).await;
    assert_eq!(stale.status(), StatusCode::UNAUTHORIZED);
    assert!(!stale.headers().contains_key(header::SET_COOKIE));
    let new_cookie =
        login_cookie(router, &routes, &seeded.admin.email, "replacement-password").await;
    assert_eq!(
        router.handle(orders(&new_cookie)).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn session_reset_preserves_active_successor_and_clears_expired_lineage() {
    let clock = TestClock::new("2026-12-09T12:00:00Z".parse().unwrap());
    let app = test_backroom().clock(clock.clone()).open().await.unwrap();
    let db = app.db();
    let seeded = seed(&mut db.raw().unwrap()).await;
    let router = app.router();
    let routes = AppRoutes::new();
    let old_cookie = login_cookie(router, &routes, &seeded.admin.email, "correct-horse").await;
    let old_hash = session_token(&old_cookie).hash();
    let new_hash = topcoat::session::Token::random().hash();
    let now = clock.now_utc();
    let backend = BackroomAuth::new(db.raw().unwrap(), BackroomIdentity);
    assert_eq!(
        backend
            .rotate_session(
                &old_hash,
                NewSession {
                    user: &seeded.admin,
                    token_hash: &new_hash,
                    csrf_token: "successor-csrf",
                    expires_at: now + SignedDuration::from_hours(1),
                    created_at: now,
                    meta: &SessionMeta::default()
                },
                now
            )
            .await
            .unwrap(),
        RotateOutcome::Rotated
    );
    let reset = |origin: &str| {
        routes
            .session_reset
            .url_static()
            .request(ORIGIN)
            .header(header::ORIGIN, origin)
            .header(header::COOKIE, &old_cookie)
            .body(Body::empty())
            .unwrap()
    };
    let foreign = router.handle(reset("https://elsewhere.test")).await;
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
    assert!(!foreign.headers().contains_key(header::SET_COOKIE));
    let barrier = router.handle(reset(ORIGIN)).await;
    assert_eq!(barrier.status(), StatusCode::CONFLICT);
    assert!(!barrier.headers().contains_key(header::SET_COOKIE));

    clock.advance(SignedDuration::from_hours(1));
    let clearable = router.handle(reset(ORIGIN)).await;
    assert_eq!(clearable.status(), StatusCode::SEE_OTHER);
    assert_eq!(clearable.headers()[header::LOCATION], "/login");
    assert!(
        clearable
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|header| {
                let value = header.to_str().unwrap();
                value.starts_with("__Host-backroom_session=") && value.contains("Max-Age=0")
            })
    );
}

#[tokio::test]
async fn login_upgrades_a_valid_lower_cost_password_hash() {
    let clock = TestClock::new("2026-12-09T12:00:00Z".parse().unwrap());
    let app = test_backroom().clock(clock).open().await.unwrap();
    let mut db = app.db();
    let config = PasswordHasherConfig::fast_for_test();
    let legacy_hasher = PasswordHasher::new(config.clone().with_params(16, 1, 1)).unwrap();
    let current_hasher = PasswordHasher::new(config).unwrap();
    let password = "correct-horse";
    let old_hash = legacy_hasher.hash_password(password).await.unwrap();
    assert_eq!(
        current_hasher
            .verify_password(password, Some(&old_hash))
            .await
            .unwrap(),
        VerifyOutcome::Valid { needs_rehash: true }
    );
    let user = User::create()
        .email("legacy@example.test")
        .name("Legacy User")
        .password_hash(old_hash.clone())
        .exec(&mut db)
        .await
        .unwrap();
    let router = app.router();
    let routes = AppRoutes::new();

    let cookie = login_cookie(router, &routes, &user.email, password).await;
    let home = router
        .handle(
            routes
                .home
                .url_static()
                .request(ORIGIN)
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert!(body_string(home).await.contains("Signed in as Legacy User"));

    let stored = User::filter(User::fields().id().eq(user.id))
        .exec(&mut db)
        .await
        .unwrap()
        .remove(0);
    assert_ne!(stored.password_hash, old_hash);
    assert!(stored.password_hash.starts_with("$argon2id$"));
    assert_eq!(
        current_hasher
            .verify_password(password, Some(&stored.password_hash))
            .await
            .unwrap(),
        VerifyOutcome::Valid {
            needs_rehash: false
        }
    );
}

#[tokio::test]
async fn m5_5_sixth_login_attempt_is_429_with_retry_after_and_peer_isolation() {
    let clock = TestClock::new("2026-12-09T12:00:00Z".parse().unwrap());
    let app = test_backroom().clock(clock.clone()).open().await.unwrap();
    let db = app.db();
    let seeded = seed(&mut db.raw().unwrap()).await;
    let router = app.router();
    let routes = AppRoutes::new();
    let csrf = guest_csrf(router, &routes).await;
    let login = |email, password, peer| {
        let form = serde_urlencoded::to_string([
            ("email", email),
            ("password", password),
            ("_csrf", csrf.token.as_str()),
        ])
        .unwrap();
        login_request(&routes, peer)
            .header(header::COOKIE, &csrf.cookie)
            .body(Body::from(form))
            .unwrap()
    };

    let mut invalid_credentials = None;
    for email in [
        seeded.admin.email.as_str(),
        "unknown@acme.test",
        seeded.admin.email.as_str(),
        "unknown@acme.test",
        seeded.admin.email.as_str(),
    ] {
        let res = dispatch_at_boundary(router, login(email, "wrong-password", PEER)).await;
        assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            res.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        assert!(!res.headers().contains_key(header::SET_COOKIE));
        let html = body_string(res).await;
        assert!(html.contains("data-problem-code=\"invalid_credentials\""));
        assert_eq!(
            &html,
            invalid_credentials.get_or_insert_with(|| html.clone())
        );
    }

    // Even correct credentials are blocked after five attempts from this IP.
    let limited = |peer| login(&seeded.admin.email, "correct-horse", peer);
    let same_ip_new_port = SocketAddr::new(PEER.ip(), 40001);
    let res = dispatch_at_boundary(router, limited(same_ip_new_port)).await;
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(res.headers()[header::RETRY_AFTER], "12");
    assert!(!res.headers().contains_key(header::SET_COOKIE));

    clock.set(clock.now_utc() + SignedDuration::from_hours(1));
    let res = dispatch_at_boundary(router, limited(PEER)).await;
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(res.headers()[header::RETRY_AFTER], "12");

    clock.advance_monotonic(Duration::from_secs(12));
    let res = dispatch_at_boundary(router, limited(PEER)).await;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert!(extract_cookie_pair(&res, SESSION_COOKIE).is_some());
    let res = dispatch_at_boundary(router, limited(PEER)).await;
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(res.headers()[header::RETRY_AFTER], "12");

    let second_peer = SocketAddr::from(([127, 0, 0, 2], 40000));
    let res = dispatch_at_boundary(router, limited(second_peer)).await;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert!(extract_cookie_pair(&res, SESSION_COOKIE).is_some());
}

#[tokio::test]
async fn m5_5_login_next_redirect_enforces_k14_safe_local_targets() {
    let clock = TestClock::new("2026-12-09T12:00:00Z".parse().unwrap());
    let app = test_backroom().clock(clock.clone()).open().await.unwrap();
    let db = app.db();
    let seeded = seed(&mut db.raw().unwrap()).await;
    let router = app.router();
    let routes = AppRoutes::new();

    let csrf = guest_csrf(router, &routes).await;
    for (target, expected) in [
        ("/orgs/1/orders", "/orgs/1/orders"),
        ("https://evil.example", "/"),
        ("//evil.example", "/"),
        (r"/\evil", "/"),
        ("/%2f/evil", "/"),
        ("/_topcoat/x", "/"),
    ] {
        let form = serde_urlencoded::to_string([
            ("email", seeded.admin.email.as_str()),
            ("password", "correct-horse"),
            ("next", target),
            ("_csrf", &csrf.token),
        ])
        .unwrap();
        let req = login_request(&routes, PEER)
            .header(header::COOKIE, &csrf.cookie)
            .body(Body::from(form))
            .unwrap();
        let res = dispatch_at_boundary(router, req).await;
        assert_eq!(res.status(), StatusCode::SEE_OTHER, "next={target}");
        assert_eq!(res.headers()[header::LOCATION], expected, "next={target}");
        assert!(extract_cookie_pair(&res, SESSION_COOKIE).is_some());
        clock.advance_monotonic(Duration::from_secs(12));
    }
}

#[tokio::test]
async fn m5_5_signed_order_receipt_and_headers_boundary() {
    let clock = TestClock::new("2026-12-09T12:00:00Z".parse().unwrap());
    let app = test_backroom().clock(clock.clone()).open().await.unwrap();
    let mut db = app.db();
    let seeded = seed(&mut db.raw().unwrap()).await;
    let router = app.router();
    let routes = AppRoutes::new();
    let cookie = login_cookie(router, &routes, &seeded.admin.email, "correct-horse").await;
    let receipt_request = |method, target: &str| {
        Request::builder()
            .method(method)
            .uri(format!("{ORIGIN}{target}"))
            .extension(RemoteAddr(PEER))
            .body(Body::empty())
            .unwrap()
    };

    let mut signed_hrefs = Vec::new();
    for (orders, prefix, leaf_name) in [
        (&routes.orders, "/orgs", "orders.receipt"),
        (
            &routes.legacy_orders,
            "/legacy/orgs",
            "legacy_orders.receipt",
        ),
    ] {
        assert_eq!(orders.receipt_leaf_name(), leaf_name);
        let show = orders
            .show
            .url((seeded.org.id, seeded.order.id))
            .unwrap()
            .request(ORIGIN)
            .extension(RemoteAddr(PEER))
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap();
        let res = dispatch_at_boundary(router, show).await;
        assert_eq!(res.status(), StatusCode::OK);
        let html = body_string(res).await;
        let path = format!(
            "{prefix}/{}/orders/{}/receipt",
            seeded.org.id, seeded.order.id
        );
        let (_, href_and_rest) = html
            .split_once(&format!("href=\"{path}?"))
            .expect("receipt link");
        let (query, _) = href_and_rest.split_once('"').unwrap();
        let href = format!("{path}?{}", query.replace("&amp;", "&"));
        assert!(href.contains("&sig="));

        let res = dispatch_at_boundary(router, receipt_request(Method::GET, &href)).await;
        assert_eq!(res.status(), StatusCode::OK);
        for (name, value) in [
            (header::REFERRER_POLICY, "no-referrer"),
            (header::CACHE_CONTROL, "private, no-store"),
        ] {
            assert_eq!(res.headers().get_all(&name).iter().count(), 1);
            assert_eq!(res.headers()[name], value);
        }
        let receipt = body_string(res).await;
        assert!(receipt.contains("Receipt for INV-1001"));
        assert!(receipt.contains("1000 cents - paid"));
        assert!(!receipt.contains("<form"));
        signed_hrefs.push(href);
    }

    let [href, legacy_href] = signed_hrefs.as_slice() else {
        unreachable!("both order mounts were exercised")
    };
    let (target_without_sig, sig) = href.rsplit_once("&sig=").unwrap();
    let replacement = if sig.starts_with('A') { 'B' } else { 'A' };
    let tampered = format!("{target_without_sig}&sig={replacement}{}", &sig[1..]);
    let (path, query) = href.split_once('?').unwrap();
    let legacy_path = legacy_href.split_once('?').unwrap().0;
    let replayed = format!("{legacy_path}?{query}");

    for (method, target) in [
        (Method::GET, path),
        (Method::GET, tampered.as_str()),
        (Method::HEAD, href.as_str()),
        (Method::GET, replayed.as_str()),
    ] {
        let res = dispatch_at_boundary(router, receipt_request(method.clone(), target)).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{method} {target}");
    }

    // A valid signature grants access only while the order belongs to the signed org.
    let changed = toasty::sql::statement("UPDATE orders SET org_id = ?1 WHERE id = ?2")
        .bind(seeded.other_org.id.get())
        .bind(seeded.order.id.get())
        .exec(&mut db)
        .await
        .unwrap();
    assert_eq!(changed, 1);
    let res = dispatch_at_boundary(router, receipt_request(Method::GET, href)).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    clock.advance(SignedDuration::from_mins(15) + SignedDuration::from_secs(1));
    let res = dispatch_at_boundary(router, receipt_request(Method::GET, href)).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn m5_5_runtime_upgrade_origin_rejects_foreign_origin() {
    let clock = TestClock::new("2026-12-09T12:00:00Z".parse().unwrap());
    let app = test_backroom().clock(clock).open().await.unwrap();
    let router = app.router();
    let routes = AppRoutes::new();
    let req = routes
        .home
        .url_static()
        .request(ORIGIN)
        .extension(RemoteAddr(PEER))
        .header(header::SEC_WEBSOCKET_PROTOCOL, "topcoat-runtime")
        .header(header::ORIGIN, "https://foreign.test")
        .body(Body::empty())
        .unwrap();

    let res = dispatch_at_boundary(router, req).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        res.headers()[header::CONTENT_TYPE],
        "application/problem+json"
    );
    assert_eq!(res.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(res.headers()[header::CACHE_CONTROL], "private, no-store");
    let problem: ProblemBody = serde_json::from_str(&body_string(res).await).unwrap();
    assert_eq!(problem.code, "runtime_upgrade_origin_denied");
}

#[tokio::test]
async fn model_schema_matches_migrations() -> cadre::Result<()> {
    cadre::verify_schema_matches_migrations(&backroom::PRIMARY_SCHEMA, &Default::default(), true)
        .await
}

#[test]
fn all_migration_files_are_embedded() -> cadre::Result<()> {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest directory");
    let dir = std::path::Path::new(&manifest_dir).join("migrations");
    let files = backroom::PRIMARY_SCHEMA.migrations();
    assert_eq!(dir.read_dir()?.count(), files.migrations().len());
    for file in files.migrations() {
        let path = dir.join(format!("{:04}_{}.sql", file.id(), file.name()));
        assert_eq!(std::fs::read_to_string(path)?, file.sql());
    }
    Ok(())
}
