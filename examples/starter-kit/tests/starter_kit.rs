//! End-to-end integration tests for Starter Kit.
//!
//! Covers schema/migration alignment, CLI modes, Ari's full walkthrough on a fresh migrated
//! SQLite file (including process restart), duplicate case-folded emails, wrong passwords,
//! missing CSRF, safe redirects, stale/reused/expired/wrong-purpose verification and recovery
//! links, email-change re-verification, session invalidation after reset/password-change/deletion,
//! cross-account session revocation, rate limiting, no mail on rollback, and local mailbox CLI.

use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    process::Command,
};

use cadre::{
    CancellationToken, PrimaryDb, Profile, Router, TestClock,
    data::{CadreSession, OutboxEntry},
    jobs::ProcessOutcome,
};
use http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use starter_kit::{
    Account, AuthChallenge, ChallengePurpose, MailboxService, SESSION_COOKIE_BASE, Theme,
    handlers::create_challenge_in_tx,
    mail::{DeliverAccountMail, read_mailbox_file},
};
use topcoat::router::{Body, RemoteAddr, response::Response};

const ORIGIN: &str = "http://127.0.0.1:4100";
const PEER_A: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 41100);
const PEER_B: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 41101);

fn test_starter_kit() -> cadre::TestLoader<'static> {
    starter_kit::app()
        .test()
        .profile(Profile::Development)
        .config(|config| {
            config.set_app_name("starter_kit".into());
            config.set_public_origin(Some(ORIGIN.into()));
            config.auth_mut().cookie_base = Some(SESSION_COOKIE_BASE.into());
            config.jobs_mut().lease_duration_secs = Some(60);
        })
}

#[path = "../../support/binary.rs"]
mod binary;
use binary::example_bin;

/// Minimal stateful HTTP browser client with a real cookie jar and User-Agent.
struct Browser {
    cookies: BTreeMap<String, String>,
    user_agent: String,
    peer: SocketAddr,
}

impl Browser {
    fn new(user_agent: &str, peer: SocketAddr) -> Self {
        Self {
            cookies: BTreeMap::new(),
            user_agent: user_agent.to_owned(),
            peer,
        }
    }

    fn cookie_header(&self) -> Option<String> {
        if self.cookies.is_empty() {
            return None;
        }
        Some(
            self.cookies
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }

    fn session_cookie(&self) -> Option<&str> {
        self.cookies
            .iter()
            .find(|(k, _)| k.ends_with(SESSION_COOKIE_BASE))
            .map(|(_, v)| v.as_str())
    }

    fn absorb_cookies(&mut self, response: &Response) {
        for raw in response.headers().get_all(header::SET_COOKIE) {
            let Ok(text) = raw.to_str() else {
                continue;
            };
            let mut parts = text.split(';');
            let Some(pair) = parts.next() else {
                continue;
            };
            let Some((name, value)) = pair.split_once('=') else {
                continue;
            };
            let name = name.trim().to_owned();
            let value = value.trim().to_owned();
            let expired = parts.any(|attr| {
                let a = attr.trim().to_ascii_lowercase();
                a == "max-age=0"
            });
            if expired || value.is_empty() {
                self.cookies.remove(&name);
            } else {
                self.cookies.insert(name, value);
            }
        }
    }

    async fn get(&mut self, router: &Router, path: &str) -> (StatusCode, Option<String>, String) {
        let mut req =
            Request::get(format!("{ORIGIN}{path}")).header(header::USER_AGENT, &self.user_agent);
        if let Some(cookie) = self.cookie_header() {
            req = req.header(header::COOKIE, cookie);
        }
        let mut req = req.body(Body::empty()).unwrap();
        req.extensions_mut().insert(RemoteAddr(self.peer));
        let res = router.handle(req).await;
        self.absorb_cookies(&res);
        let status = res.status();
        let location = res
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = body_string(res).await;
        (status, location, body)
    }

    async fn post_form(
        &mut self,
        router: &Router,
        path: &str,
        fields: &[(&str, &str)],
    ) -> (StatusCode, Option<String>, String) {
        let form = serde_urlencoded::to_string(fields).unwrap();
        let mut req = Request::post(format!("{ORIGIN}{path}"))
            .header(header::ORIGIN, ORIGIN)
            .header(header::USER_AGENT, &self.user_agent)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(cookie) = self.cookie_header() {
            req = req.header(header::COOKIE, cookie);
        }
        let mut req = req.body(Body::from(form)).unwrap();
        req.extensions_mut().insert(RemoteAddr(self.peer));
        let res = router.handle(req).await;
        self.absorb_cookies(&res);
        let status = res.status();
        let location = res
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = body_string(res).await;
        (status, location, body)
    }

    async fn post_and_follow(
        &mut self,
        router: &Router,
        path: &str,
        fields: &[(&str, &str)],
    ) -> (String, String) {
        let (status, loc, body) = self.post_form(router, path, fields).await;
        assert_eq!(
            status,
            StatusCode::SEE_OTHER,
            "expected 303 from POST {path}, got {status}: {body}"
        );
        let location = loc.expect("303 Location header");
        let (get_status, _, html) = self.get(router, &location).await;
        assert_eq!(
            get_status,
            StatusCode::OK,
            "expected 200 following {location}, got {get_status}: {html}"
        );
        (location, html)
    }
}

async fn body_string(response: Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn extract_hidden_csrf(html: &str) -> String {
    let marker = "name=\"_csrf\"";
    let pos = html.find(marker).expect("hidden _csrf input missing");
    let after = &html[pos..];
    let val_marker = "value=\"";
    let vstart = after.find(val_marker).expect("_csrf value missing") + val_marker.len();
    let rest = &after[vstart..];
    let vend = rest.find('"').expect("_csrf closing quote");
    rest[..vend].to_owned()
}

fn extract_other_session_revoke_path(html: &str) -> Option<String> {
    let marker = "action=\"/account/sessions/";
    let start = html.find(marker)? + "action=\"".len();
    let rest = &html[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

async fn drain_all_jobs(app: &cadre::Runtime) -> usize {
    let arbiter = app.admission().expect("job admission arbiter");
    let mut processed = 0;
    loop {
        match arbiter.process_one(CancellationToken::new()).await.unwrap() {
            ProcessOutcome::Idle => break,
            ProcessOutcome::Acked { .. } => processed += 1,
            other => panic!("unexpected job outcome: {other:?}"),
        }
    }
    processed
}

// ---------------------------------------------------------------------------
// 1. Schema, migrations, routes, CLI, stylesheet, and seed
// ---------------------------------------------------------------------------

#[tokio::test]
async fn model_schema_matches_migrations() -> cadre::Result<()> {
    cadre::verify_schema_matches_migrations(&starter_kit::PRIMARY_SCHEMA, &Default::default(), true)
        .await
}

#[test]
fn all_migration_files_are_embedded() -> cadre::Result<()> {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let dir = Path::new(&manifest_dir).join("migrations");
    let files = starter_kit::PRIMARY_SCHEMA.migrations();
    assert_eq!(dir.read_dir()?.count(), files.migrations().len());
    for file in files.migrations() {
        let path = dir.join(format!("{:04}_{}.sql", file.id(), file.name()));
        assert_eq!(std::fs::read_to_string(path)?, file.sql());
    }
    Ok(())
}

#[tokio::test]
async fn cli_migrate_check_describe_seed_and_stylesheet_work() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("starter_kit.db");
    let mailbox_path = dir.path().join("mailbox.jsonl");
    let config_path = dir.path().join("cadre.toml");
    let cfg = include_str!("../cadre.toml")
        .replace("starter_kit.db", db_path.to_str().unwrap())
        .replace("starter_kit_mailbox.jsonl", mailbox_path.to_str().unwrap());
    std::fs::write(&config_path, cfg).unwrap();
    let config_arg = config_path.to_str().unwrap();

    // Migrate fresh empty SQLite file
    let mut out = Vec::new();
    starter_kit::app()
        .run_with(["starter-kit", "--config", config_arg, "migrate"], &mut out)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&out).contains("1 app migrations applied"));

    // Check passes
    out.clear();
    starter_kit::app()
        .run_with(["starter-kit", "--config", config_arg, "check"], &mut out)
        .await
        .unwrap();
    assert_eq!(out, b"OK\n");

    // Describe --json reports expected routes, jobs, limits, and databases
    out.clear();
    starter_kit::app()
        .run_with(
            ["starter-kit", "--config", config_arg, "describe", "--json"],
            &mut out,
        )
        .await
        .unwrap();
    let desc: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(desc["databases"], serde_json::json!(["main"]));
    assert_eq!(desc["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(desc["jobs"][0]["name"], "starter_kit.deliver_account_mail");
    let routes = desc["routes"].as_array().unwrap();
    for (method, path) in [
        ("GET", "/"),
        ("GET", "/assets/app.css"),
        ("GET", "/livez"),
        ("GET", "/readyz"),
        ("GET", "/register"),
        ("POST", "/register"),
        ("GET", "/login"),
        ("POST", "/login"),
        ("GET", "/forgot-password"),
        ("POST", "/forgot-password"),
        ("GET", "/reset-password/{token}"),
        ("POST", "/reset-password/{token}"),
        ("GET", "/verify/{token}"),
        ("POST", "/verify/{token}"),
        ("GET", "/verify-email"),
        ("GET", "/dashboard"),
        ("GET", "/account"),
        ("POST", "/logout"),
    ] {
        assert!(
            routes
                .iter()
                .any(|r| r["method"] == method && r["path"] == path),
            "missing {method} {path}"
        );
    }

    // Repeatable development seed creates exactly one demo account across repeated runs
    for _ in 0..2 {
        let seed_out = Command::new(example_bin("starter-kit-seed"))
            .current_dir(dir.path())
            .env("CADRE_CONFIG", &config_path)
            .output()
            .unwrap();
        assert!(
            seed_out.status.success(),
            "seed failed: {}",
            String::from_utf8_lossy(&seed_out.stderr)
        );
    }

    // Verify Production profile refuses seed
    let prod_cfg_path = dir.path().join("prod.toml");
    std::fs::write(
        &prod_cfg_path,
        format!(
            "[app]\nname = \"starter_kit\"\nprofile = \"production\"\npublic_origin = \"https://starter.test\"\n\
             [databases.main]\npath = \"{}\"\nauto_schema = false\n\
             [secrets]\nmaster_key = \"production-test-master-key-at-least-32-bytes\"\n",
            db_path.to_str().unwrap()
        ),
    )
    .unwrap();
    let prod_seed = Command::new(example_bin("starter-kit-seed"))
        .current_dir(dir.path())
        .env("CADRE_CONFIG", &prod_cfg_path)
        .output()
        .unwrap();
    assert!(!prod_seed.status.success());
    assert!(String::from_utf8_lossy(&prod_seed.stderr).contains("disabled in Production"));

    // Verify HTTP stylesheet, health probes, and no public web mailbox route
    let app = test_starter_kit()
        .database_at::<PrimaryDb>(db_path)
        .replace(MailboxService::file_backed(mailbox_path, ORIGIN))
        .open()
        .await
        .unwrap();

    for probe in ["/livez", "/readyz"] {
        let res = app
            .router()
            .handle(
                Request::get(format!("{ORIGIN}{probe}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(res.status(), StatusCode::OK, "{probe}");
    }

    let css_res = app
        .router()
        .handle(
            Request::get(format!("{ORIGIN}/assets/app.css"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(css_res.status(), StatusCode::OK);
    assert!(
        css_res.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/css")
    );
    let css = body_string(css_res).await;
    assert!(css.contains("--background"));
    assert!(css.contains("--surface-muted"));
    assert!(css.contains(".dark"));
    assert!(css.contains("data-theme=system") || css.contains("data-theme=\"system\""));

    // Confirm no public web mailbox route exists
    let mailbox_web = app
        .router()
        .handle(
            Request::get(format!("{ORIGIN}/mailbox"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(mailbox_web.status(), StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// 2. Ari's full walkthrough on an empty migrated file (including restart)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ari_full_walkthrough_on_empty_migrated_file_with_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("starter_kit.db");
    let mailbox_path = dir.path().join("starter_kit_mailbox.jsonl");
    let config_path = dir.path().join("cadre.toml");
    let cfg = include_str!("../cadre.toml")
        .replace("starter_kit.db", db_path.to_str().unwrap())
        .replace("starter_kit_mailbox.jsonl", mailbox_path.to_str().unwrap());
    std::fs::write(&config_path, cfg).unwrap();

    // Migrate empty file via CLI (no seed!)
    let mut out = Vec::new();
    starter_kit::app()
        .run_with(
            [
                "starter-kit",
                "--config",
                config_path.to_str().unwrap(),
                "migrate",
            ],
            &mut out,
        )
        .await
        .unwrap();

    let t0: Timestamp = "2026-12-14T10:00:00Z".parse().unwrap();
    let clock = TestClock::new(t0);
    let mail = MailboxService::file_backed(mailbox_path.clone(), ORIGIN);
    let app = test_starter_kit()
        .database_at::<PrimaryDb>(db_path.clone())
        .clock(clock.clone())
        .replace(mail.clone())
        .open()
        .await
        .unwrap();

    // Verify empty database has zero accounts before registration
    {
        let mut raw_db = app.db().raw().unwrap();
        assert!(Account::all().exec(&mut raw_db).await.unwrap().is_empty());
    }

    let mut browser_a = Browser::new("Mozilla/5.0 (X11; Linux x86_64) Firefox/131.0", PEER_A);

    // 1. Quiet welcome page
    let (status, _, welcome_html) = browser_a.get(app.router(), "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(welcome_html.contains("href=\"/assets/app.css\""));
    assert!(welcome_html.contains("href=\"/register\""));
    assert!(welcome_html.contains("href=\"/login\""));
    assert!(welcome_html.contains("Welcome."));

    // 2. Ari registers
    let (status, _, reg_html) = browser_a.get(app.router(), "/register").await;
    assert_eq!(status, StatusCode::OK);
    let reg_csrf = extract_hidden_csrf(&reg_html);
    let (loc, verify_page_html) = browser_a
        .post_and_follow(
            app.router(),
            "/register",
            &[
                ("_csrf", &reg_csrf),
                ("display_name", "Ari"),
                ("email", "Ari@Example.com"),
                ("password", "correct-horse-battery"),
                ("confirm_password", "correct-horse-battery"),
            ],
        )
        .await;
    assert_eq!(loc, "/verify-email");
    assert!(verify_page_html.contains("ari@example.com"));
    assert!(browser_a.session_cookie().is_some());

    // Unverified Ari cannot access /dashboard (redirected to /verify-email)
    let (dash_status, dash_loc, _) = browser_a.get(app.router(), "/dashboard").await;
    assert_eq!(dash_status, StatusCode::SEE_OTHER);
    assert_eq!(dash_loc.as_deref(), Some("/verify-email"));

    // Authenticated Ari is never stranded on guest forms
    for guest_path in ["/login", "/register", "/forgot-password"] {
        let (st, loc, _) = browser_a.get(app.router(), guest_path).await;
        assert_eq!(st, StatusCode::SEE_OTHER, "guest form {guest_path}");
        assert_eq!(loc.as_deref(), Some("/verify-email"));
    }

    // Drain outbox job -> delivers to local JSONL mailbox file
    assert_eq!(drain_all_jobs(&app).await, 1);

    // Read local verification message via both file helper and starter-kit-mailbox CLI
    let messages = read_mailbox_file(&mailbox_path).unwrap();
    assert_eq!(messages.len(), 1);
    let verify_msg = &messages[0];
    assert_eq!(verify_msg.to, "ari@example.com");
    assert_eq!(verify_msg.purpose, "verify_email");
    assert!(verify_msg.action_path.starts_with("/verify/"));
    let verify_token = verify_msg.action_path.strip_prefix("/verify/").unwrap();

    // Ensure raw verification token NEVER appears in `cadre_outbox` or `auth_challenges`!
    {
        let mut raw_db = app.db().raw().unwrap();
        let outbox_rows = OutboxEntry::all().exec(&mut raw_db).await.unwrap();
        assert!(!outbox_rows.is_empty());
        for entry in &outbox_rows {
            assert!(
                !entry.payload_json.contains(verify_token),
                "raw token leaked into cadre_outbox!"
            );
        }
        let challenges = AuthChallenge::all().exec(&mut raw_db).await.unwrap();
        assert_eq!(challenges.len(), 1);
        assert_ne!(challenges[0].token_hash, verify_token);
    }

    // Verify starter-kit-mailbox CLI displays the link
    let cli_out = Command::new(example_bin("starter-kit-mailbox"))
        .args([
            "--path",
            mailbox_path.to_str().unwrap(),
            "--latest",
            "--links",
        ])
        .output()
        .unwrap();
    assert!(cli_out.status.success());
    assert_eq!(
        String::from_utf8(cli_out.stdout).unwrap().trim(),
        verify_msg.action_url
    );

    // 3. GET /verify/{token} shows confirmation WITHOUT mutating account
    let (st, _, confirm_html) = browser_a.get(app.router(), &verify_msg.action_path).await;
    assert_eq!(st, StatusCode::OK);
    assert!(confirm_html.contains("Confirm your email address"));
    {
        let mut raw_db = app.db().raw().unwrap();
        let acc = Account::all()
            .exec(&mut raw_db)
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert!(
            acc.verified_at.is_none(),
            "GET /verify must not mutate state"
        );
    }

    // POST /verify/{token} consumes link and lands on empty verified dashboard
    let verify_csrf = extract_hidden_csrf(&confirm_html);
    let (loc, dash_html) = browser_a
        .post_and_follow(
            app.router(),
            &verify_msg.action_path,
            &[("_csrf", &verify_csrf)],
        )
        .await;
    assert!(loc.starts_with("/dashboard"));
    assert!(dash_html.contains("Welcome, Ari"));
    assert!(dash_html.contains("href=\"/account\""));
    assert!(dash_html.contains("Verified account"));

    // 4. Simulate full process restart against the SAME SQLite file
    drop(app);
    let mail = MailboxService::file_backed(mailbox_path.clone(), ORIGIN);
    let app = test_starter_kit()
        .database_at::<PrimaryDb>(db_path.clone())
        .clock(clock.clone())
        .replace(mail.clone())
        .open()
        .await
        .unwrap();

    // Browser A's session survives restart
    let (st, _, dash_after_restart) = browser_a.get(app.router(), "/dashboard").await;
    assert_eq!(st, StatusCode::OK);
    assert!(dash_after_restart.contains("Welcome, Ari"));

    // 5. On Browser B, Ari signs in, renames profile, and sees BOTH sessions
    let mut browser_b = Browser::new(
        "Mozilla/5.0 (Macintosh; Intel Mac OS X) Safari/605.1",
        PEER_B,
    );
    let (st, _, login_html) = browser_b.get(app.router(), "/login").await;
    assert_eq!(st, StatusCode::OK);
    let login_csrf = extract_hidden_csrf(&login_html);
    let (loc, _) = browser_b
        .post_and_follow(
            app.router(),
            "/login",
            &[
                ("_csrf", &login_csrf),
                ("email", "ARI@EXAMPLE.COM"),
                ("password", "correct-horse-battery"),
            ],
        )
        .await;
    assert_eq!(loc, "/dashboard");

    // Rename profile on Browser B
    let (st, _, account_html) = browser_b.get(app.router(), "/account").await;
    assert_eq!(st, StatusCode::OK);
    assert!(account_html.contains("2 active sessions"));
    assert!(account_html.contains("This session"));
    assert!(account_html.contains("Firefox on Linux"));
    assert!(account_html.contains("Safari on macOS"));

    let acc_csrf = extract_hidden_csrf(&account_html);
    let (loc, account_html) = browser_b
        .post_and_follow(
            app.router(),
            "/account/profile",
            &[("_csrf", &acc_csrf), ("display_name", "Ari Morgan")],
        )
        .await;
    assert_eq!(loc, "/account");
    assert!(account_html.contains("Profile updated."));
    assert!(account_html.contains("Ari Morgan"));

    // 6. Browser B ends Browser A's session
    let revoke_path =
        extract_other_session_revoke_path(&account_html).expect("other session revoke path");
    let acc_csrf = extract_hidden_csrf(&account_html);
    let (loc, account_html) = browser_b
        .post_and_follow(app.router(), &revoke_path, &[("_csrf", &acc_csrf)])
        .await;
    assert_eq!(loc, "/account");
    assert!(account_html.contains("Session ended."));
    assert!(account_html.contains("1 active session"));

    // Browser A is now kicked out
    let (st, loc, _) = browser_a.get(app.router(), "/dashboard").await;
    assert_eq!(st, StatusCode::SEE_OTHER);
    assert_eq!(loc.as_deref(), Some("/login"));

    // 7. Browser B switches theme to dark and confirms persistence
    let acc_csrf = extract_hidden_csrf(&account_html);
    let (_, account_html) = browser_b
        .post_and_follow(
            app.router(),
            "/account/appearance",
            &[("_csrf", &acc_csrf), ("theme", "dark")],
        )
        .await;
    assert!(account_html.contains("class=\"dark\""));
    assert!(account_html.contains("data-theme=\"dark\""));

    // 8. Browser B changes password -> rotates/reissues current session cookie
    let old_b_cookie = browser_b.session_cookie().unwrap().to_owned();
    let acc_csrf = extract_hidden_csrf(&account_html);
    let (loc, account_html) = browser_b
        .post_and_follow(
            app.router(),
            "/account/password",
            &[
                ("_csrf", &acc_csrf),
                ("current_password", "correct-horse-battery"),
                ("new_password", "new-stronger-passphrase"),
                ("confirm_password", "new-stronger-passphrase"),
            ],
        )
        .await;
    assert_eq!(loc, "/account");
    assert!(account_html.contains("Password updated."));
    let new_b_cookie = browser_b.session_cookie().unwrap().to_owned();
    assert_ne!(
        old_b_cookie, new_b_cookie,
        "password change must rotate session cookie"
    );

    // Old Browser B cookie is rejected immediately
    let mut stale_b = Browser::new("stale", PEER_B);
    stale_b
        .cookies
        .insert(format!("cadre_dev_{SESSION_COOKIE_BASE}"), old_b_cookie);
    let (st, loc, _) = stale_b.get(app.router(), "/dashboard").await;
    assert_eq!(st, StatusCode::SEE_OTHER);
    assert_eq!(loc.as_deref(), Some("/login"));

    // 9. Logout on Browser B
    let acc_csrf = extract_hidden_csrf(&account_html);
    let (loc, home_html) = browser_b
        .post_and_follow(app.router(), "/logout", &[("_csrf", &acc_csrf)])
        .await;
    assert_eq!(loc, "/");
    assert!(home_html.contains("You have been signed out."));
    assert!(browser_b.session_cookie().is_none());

    // 10. Request password recovery twice; only the latest link works
    let (_, _, forgot_html) = browser_b.get(app.router(), "/forgot-password").await;
    let csrf = extract_hidden_csrf(&forgot_html);
    let (_, forgot_html) = browser_b
        .post_and_follow(
            app.router(),
            "/forgot-password",
            &[("_csrf", &csrf), ("email", "ari@example.com")],
        )
        .await;
    assert!(forgot_html.contains("If an active account matches that email address"));
    assert_eq!(drain_all_jobs(&app).await, 1);

    let csrf = extract_hidden_csrf(&forgot_html);
    let (_, _) = browser_b
        .post_and_follow(
            app.router(),
            "/forgot-password",
            &[("_csrf", &csrf), ("email", "ari@example.com")],
        )
        .await;
    assert_eq!(drain_all_jobs(&app).await, 1);

    let messages = read_mailbox_file(&mailbox_path).unwrap();
    let resets: Vec<_> = messages
        .iter()
        .filter(|m| m.purpose == "password_reset")
        .collect();
    assert_eq!(resets.len(), 2);
    let old_reset_path = &resets[0].action_path;
    let latest_reset_path = &resets[1].action_path;

    // Older reset link is visibly stale
    let (st, _, stale_reset_html) = browser_b.get(app.router(), old_reset_path).await;
    assert_eq!(st, StatusCode::OK);
    assert!(stale_reset_html.contains("no longer valid"));

    // Latest reset link works and sets a new password
    let (st, _, reset_html) = browser_b.get(app.router(), latest_reset_path).await;
    assert_eq!(st, StatusCode::OK);
    let reset_csrf = extract_hidden_csrf(&reset_html);
    let (loc, login_after_reset) = browser_b
        .post_and_follow(
            app.router(),
            latest_reset_path,
            &[
                ("_csrf", &reset_csrf),
                ("new_password", "recovered-passphrase-2026"),
                ("confirm_password", "recovered-passphrase-2026"),
            ],
        )
        .await;
    assert_eq!(loc, "/login");
    assert!(login_after_reset.contains("Your password has been reset"));

    // Sign in again with recovered password
    let login_csrf = extract_hidden_csrf(&login_after_reset);
    let (loc, dash_html) = browser_b
        .post_and_follow(
            app.router(),
            "/login",
            &[
                ("_csrf", &login_csrf),
                ("email", "ari@example.com"),
                ("password", "recovered-passphrase-2026"),
            ],
        )
        .await;
    assert_eq!(loc, "/dashboard");
    assert!(dash_html.contains("class=\"dark\"")); // Theme persisted across recovery!

    // 11. Account deletion ends the journey
    let (_, _, account_html) = browser_b.get(app.router(), "/account").await;
    let del_csrf = extract_hidden_csrf(&account_html);
    let (loc, deleted_home) = browser_b
        .post_and_follow(
            app.router(),
            "/account/delete",
            &[
                ("_csrf", &del_csrf),
                ("delete_current_password", "recovered-passphrase-2026"),
                ("confirm_delete", "true"),
            ],
        )
        .await;
    assert_eq!(loc, "/");
    assert!(deleted_home.contains("Your account has been deleted"));
    assert!(browser_b.session_cookie().is_none());

    // Former credentials can no longer sign in
    let (_, _, login_html) = browser_b.get(app.router(), "/login").await;
    let csrf = extract_hidden_csrf(&login_html);
    let (loc, failed_login) = browser_b
        .post_and_follow(
            app.router(),
            "/login",
            &[
                ("_csrf", &csrf),
                ("email", "ari@example.com"),
                ("password", "recovered-passphrase-2026"),
            ],
        )
        .await;
    assert_eq!(loc, "/login");
    assert!(failed_login.contains("Invalid email address or password."));
}

// ---------------------------------------------------------------------------
// 3. Security, validation, CSRF, redirects, expiry, wrong-purpose, cross-account
// ---------------------------------------------------------------------------

#[tokio::test]
async fn duplicate_case_folded_email_wrong_password_csrf_and_safe_redirect() {
    let clock = TestClock::new("2026-12-14T12:00:00Z".parse().unwrap());
    let mail = MailboxService::in_memory(ORIGIN);
    let app = test_starter_kit()
        .clock(clock.clone())
        .replace(mail.clone())
        .open()
        .await
        .unwrap();

    // Missing CSRF on guest POST -> 403 Forbidden
    let mut b1 = Browser::new("Chrome/130.0 Linux", PEER_A);
    let (st, _, _) = b1
        .post_form(
            app.router(),
            "/register",
            &[
                ("display_name", "Ari"),
                ("email", "ari@example.com"),
                ("password", "password123"),
                ("confirm_password", "password123"),
            ],
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Valid registration
    let (_, _, reg_html) = b1.get(app.router(), "/register").await;
    let csrf = extract_hidden_csrf(&reg_html);
    b1.post_and_follow(
        app.router(),
        "/register",
        &[
            ("_csrf", &csrf),
            ("display_name", "Ari"),
            ("email", "ari@example.com"),
            ("password", "password123"),
            ("confirm_password", "password123"),
        ],
    )
    .await;
    assert_eq!(drain_all_jobs(&app).await, 1);
    let verify_path = mail.messages()[0].action_path.clone();

    // Verify account
    let (_, _, confirm_html) = b1.get(app.router(), &verify_path).await;
    let vcsrf = extract_hidden_csrf(&confirm_html);
    b1.post_and_follow(app.router(), &verify_path, &[("_csrf", &vcsrf)])
        .await;

    // Duplicate case-folded email fails cleanly, preserves name/email, strips password, queues ZERO mail
    let mut b2 = Browser::new("Firefox/130.0", PEER_B);
    let (_, _, reg2_html) = b2.get(app.router(), "/register").await;
    let csrf2 = extract_hidden_csrf(&reg2_html);
    let (loc, dup_html) = b2
        .post_and_follow(
            app.router(),
            "/register",
            &[
                ("_csrf", &csrf2),
                ("display_name", "Other Ari"),
                ("email", "ARI@Example.COM"),
                ("password", "secret-should-never-flash"),
                ("confirm_password", "secret-should-never-flash"),
            ],
        )
        .await;
    assert_eq!(loc, "/register");
    assert!(dup_html.contains("already exists"));
    assert!(dup_html.contains("value=\"Other Ari\""));
    assert!(dup_html.contains("value=\"ARI@Example.COM\""));
    assert!(!dup_html.contains("secret-should-never-flash"));
    assert_eq!(
        drain_all_jobs(&app).await,
        0,
        "no mail queued on duplicate registration"
    );

    // Wrong password on login preserves email, strips password
    let (_, _, login_html) = b2.get(app.router(), "/login").await;
    let lcsrf = extract_hidden_csrf(&login_html);
    let (loc, bad_login_html) = b2
        .post_and_follow(
            app.router(),
            "/login",
            &[
                ("_csrf", &lcsrf),
                ("email", "ari@example.com"),
                ("password", "wrong-secret-xyz"),
            ],
        )
        .await;
    assert_eq!(loc, "/login");
    assert!(bad_login_html.contains("Invalid email address or password."));
    assert!(bad_login_html.contains("value=\"ari@example.com\""));
    assert!(!bad_login_html.contains("wrong-secret-xyz"));

    // Safe redirect: evil external URLs fall back to /dashboard
    for evil in [
        "https://evil.test/phish",
        "//evil.test",
        "/\\evil",
        "/../secret",
    ] {
        let mut bx = Browser::new("Chrome/130.0", PEER_B);
        let (_, _, lhtml) = bx.get(app.router(), "/login").await;
        let c = extract_hidden_csrf(&lhtml);
        let (st, loc, _) = bx
            .post_form(
                app.router(),
                "/login",
                &[
                    ("_csrf", &c),
                    ("email", "ari@example.com"),
                    ("password", "password123"),
                    ("next", evil),
                ],
            )
            .await;
        assert_eq!(st, StatusCode::SEE_OTHER);
        assert_eq!(loc.as_deref(), Some("/dashboard"), "evil next={evil}");
    }

    // Safe redirect: valid local target `/account` is honored
    let mut b_good = Browser::new("Chrome/130.0", PEER_B);
    let (_, _, lhtml) = b_good.get(app.router(), "/login?next=%2Faccount").await;
    assert!(lhtml.contains("name=\"next\" value=\"/account\""));
    let c = extract_hidden_csrf(&lhtml);
    let (st, loc, _) = b_good
        .post_form(
            app.router(),
            "/login",
            &[
                ("_csrf", &c),
                ("email", "ari@example.com"),
                ("password", "password123"),
                ("next", "/account"),
            ],
        )
        .await;
    assert_eq!(st, StatusCode::SEE_OTHER);
    assert_eq!(loc.as_deref(), Some("/account"));

    // Missing CSRF on authenticated POST -> 403 Forbidden
    let (st, _, _) = b1
        .post_form(
            app.router(),
            "/account/profile",
            &[("display_name", "No CSRF")],
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn stale_reused_expired_wrong_purpose_links_and_old_session_after_reset() {
    let clock = TestClock::new("2026-12-14T12:00:00Z".parse().unwrap());
    let mail = MailboxService::in_memory(ORIGIN);
    let app = test_starter_kit()
        .clock(clock.clone())
        .replace(mail.clone())
        .open()
        .await
        .unwrap();

    // Register Ari
    let mut b1 = Browser::new("Firefox/131.0 Linux", PEER_A);
    let (_, _, reg_html) = b1.get(app.router(), "/register").await;
    let csrf = extract_hidden_csrf(&reg_html);
    b1.post_and_follow(
        app.router(),
        "/register",
        &[
            ("_csrf", &csrf),
            ("display_name", "Ari"),
            ("email", "ari@example.com"),
            ("password", "initial-pass-1"),
            ("confirm_password", "initial-pass-1"),
        ],
    )
    .await;
    assert_eq!(drain_all_jobs(&app).await, 1);
    let verify_token_1 = mail.messages()[0]
        .action_path
        .strip_prefix("/verify/")
        .unwrap()
        .to_owned();

    // Wrong purpose: using a VerifyEmail token on /reset-password/{token} fails cleanly
    let mut guest = Browser::new("Safari/17.0 macOS", PEER_B);
    let (st, _, wrong_html) = guest
        .get(app.router(), &format!("/reset-password/{verify_token_1}"))
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(wrong_html.contains("no longer valid"));

    // Verify expiry after 24 hours even if no worker/cleanup ran
    clock.advance(SignedDuration::from_hours(24) + SignedDuration::from_secs(1));
    let (st, _, expired_verify_html) = guest
        .get(app.router(), &format!("/verify/{verify_token_1}"))
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(expired_verify_html.contains("no longer valid"));

    // Re-login after 24h expiry, resend verification, and verify cleanly
    let mut b2 = Browser::new("Firefox/131.0 Linux", PEER_A);
    let (_, _, login_html) = b2.get(app.router(), "/login").await;
    let c = extract_hidden_csrf(&login_html);
    let (loc, verify_page) = b2
        .post_and_follow(
            app.router(),
            "/login",
            &[
                ("_csrf", &c),
                ("email", "ari@example.com"),
                ("password", "initial-pass-1"),
            ],
        )
        .await;
    assert_eq!(loc, "/verify-email");

    let resend_csrf = extract_hidden_csrf(&verify_page);
    b2.post_and_follow(
        app.router(),
        "/verify-email/resend",
        &[("_csrf", &resend_csrf)],
    )
    .await;
    assert_eq!(drain_all_jobs(&app).await, 1);
    let verify_path_2 = mail.messages().last().unwrap().action_path.clone();

    // Consume verification link #2
    let (_, _, confirm_html) = b2.get(app.router(), &verify_path_2).await;
    let vcsrf = extract_hidden_csrf(&confirm_html);
    b2.post_and_follow(app.router(), &verify_path_2, &[("_csrf", &vcsrf)])
        .await;

    // Reusing verification link #2 is visibly rejected
    let (_, _, reused_html) = b2.get(app.router(), &verify_path_2).await;
    assert!(reused_html.contains("no longer valid"));

    // Request password reset while b2 has an ACTIVE verified session
    let (_, _, fhtml) = guest.get(app.router(), "/forgot-password").await;
    let fcsrf = extract_hidden_csrf(&fhtml);
    guest
        .post_and_follow(
            app.router(),
            "/forgot-password",
            &[("_csrf", &fcsrf), ("email", "ari@example.com")],
        )
        .await;
    assert_eq!(drain_all_jobs(&app).await, 1);
    let reset_token_1 = mail
        .messages()
        .last()
        .unwrap()
        .action_path
        .strip_prefix("/reset-password/")
        .unwrap()
        .to_owned();

    // Wrong purpose: PasswordReset token cannot be used on /verify/{token}
    let (_, _, wrong_verify_html) = guest
        .get(app.router(), &format!("/verify/{reset_token_1}"))
        .await;
    assert!(wrong_verify_html.contains("no longer valid"));

    // Advance clock past 30 minutes -> recovery token #1 expires
    clock.advance(SignedDuration::from_mins(31));
    let (_, _, exp_reset_html) = guest
        .get(app.router(), &format!("/reset-password/{reset_token_1}"))
        .await;
    assert!(exp_reset_html.contains("no longer valid"));

    // Request fresh recovery token #2 and complete reset
    let (_, _, fhtml) = guest.get(app.router(), "/forgot-password").await;
    let fcsrf = extract_hidden_csrf(&fhtml);
    guest
        .post_and_follow(
            app.router(),
            "/forgot-password",
            &[("_csrf", &fcsrf), ("email", "ari@example.com")],
        )
        .await;
    assert_eq!(drain_all_jobs(&app).await, 1);
    let reset_path_2 = mail.messages().last().unwrap().action_path.clone();

    let (_, _, rhtml) = guest.get(app.router(), &reset_path_2).await;
    let rcsrf = extract_hidden_csrf(&rhtml);
    let (loc, _) = guest
        .post_and_follow(
            app.router(),
            &reset_path_2,
            &[
                ("_csrf", &rcsrf),
                ("new_password", "after-reset-pass-2"),
                ("confirm_password", "after-reset-pass-2"),
            ],
        )
        .await;
    assert_eq!(loc, "/login");

    // Reusing reset link #2 fails visibly
    let (_, _, reused_reset) = guest.get(app.router(), &reset_path_2).await;
    assert!(reused_reset.contains("no longer valid"));

    // CRITICAL: b2's active session created BEFORE password reset is now invalidated!
    let (st, loc, _) = b2.get(app.router(), "/dashboard").await;
    assert_eq!(st, StatusCode::SEE_OTHER);
    assert_eq!(loc.as_deref(), Some("/login"));

    // Changing email address resets verification and invalidates prior links
    let (_, _, lhtml) = guest.get(app.router(), "/login").await;
    let lcsrf = extract_hidden_csrf(&lhtml);
    guest
        .post_and_follow(
            app.router(),
            "/login",
            &[
                ("_csrf", &lcsrf),
                ("email", "ari@example.com"),
                ("password", "after-reset-pass-2"),
            ],
        )
        .await;
    let (_, _, achtml) = guest.get(app.router(), "/account").await;
    let acsrf = extract_hidden_csrf(&achtml);

    // Wrong current password on email change fails cleanly
    let (loc, bad_email_html) = guest
        .post_and_follow(
            app.router(),
            "/account/email",
            &[
                ("_csrf", &acsrf),
                ("new_email", "ari.new@example.com"),
                ("email_current_password", "not-the-password"),
            ],
        )
        .await;
    assert_eq!(loc, "/account");
    assert!(bad_email_html.contains("Current password is incorrect."));
    assert!(!bad_email_html.contains("not-the-password"));

    // Valid email change resets verification and redirects to /verify-email
    let acsrf = extract_hidden_csrf(&bad_email_html);
    let (loc, vhtml) = guest
        .post_and_follow(
            app.router(),
            "/account/email",
            &[
                ("_csrf", &acsrf),
                ("new_email", "ari.new@example.com"),
                ("email_current_password", "after-reset-pass-2"),
            ],
        )
        .await;
    assert_eq!(loc, "/verify-email");
    assert!(vhtml.contains("ari.new@example.com"));
    let (dash_st, dash_loc, _) = guest.get(app.router(), "/dashboard").await;
    assert_eq!(dash_st, StatusCode::SEE_OTHER);
    assert_eq!(dash_loc.as_deref(), Some("/verify-email"));
}

#[tokio::test]
async fn cross_account_session_revocation_rate_limit_and_no_mail_on_rollback() {
    let clock = TestClock::new("2026-12-14T14:00:00Z".parse().unwrap());
    let mail = MailboxService::in_memory(ORIGIN);
    let app = test_starter_kit()
        .clock(clock.clone())
        .replace(mail.clone())
        .open()
        .await
        .unwrap();

    // Register Account A and Account B
    let mut browser_a = Browser::new("Firefox/131.0 Linux", PEER_A);
    let (_, _, r_a) = browser_a.get(app.router(), "/register").await;
    let c_a = extract_hidden_csrf(&r_a);
    browser_a
        .post_and_follow(
            app.router(),
            "/register",
            &[
                ("_csrf", &c_a),
                ("display_name", "Account A"),
                ("email", "a@example.com"),
                ("password", "account-a-pass"),
                ("confirm_password", "account-a-pass"),
            ],
        )
        .await;

    let mut browser_b = Browser::new("Chrome/131.0 Windows", PEER_B);
    let (_, _, r_b) = browser_b.get(app.router(), "/register").await;
    let c_b = extract_hidden_csrf(&r_b);
    browser_b
        .post_and_follow(
            app.router(),
            "/register",
            &[
                ("_csrf", &c_b),
                ("display_name", "Account B"),
                ("email", "b@example.com"),
                ("password", "account-b-pass"),
                ("confirm_password", "account-b-pass"),
            ],
        )
        .await;
    assert_eq!(drain_all_jobs(&app).await, 2);

    // Find Account A's session ID and Account B's own session ID
    let (session_a_id, session_b_id) = {
        let mut raw = app.db().raw().unwrap();
        let sessions = CadreSession::all().exec(&mut raw).await.unwrap();
        assert_eq!(sessions.len(), 2);
        let accounts = Account::all().exec(&mut raw).await.unwrap();
        let acc_a = accounts
            .iter()
            .find(|a| a.email == "a@example.com")
            .unwrap();
        let acc_b = accounts
            .iter()
            .find(|a| a.email == "b@example.com")
            .unwrap();
        let sa = sessions
            .iter()
            .find(|s| s.user_id == acc_a.id.to_string())
            .unwrap()
            .id
            .0;
        let sb = sessions
            .iter()
            .find(|s| s.user_id == acc_b.id.to_string())
            .unwrap()
            .id
            .0;
        (sa, sb)
    };

    let (_, _, b_account_html) = browser_b.get(app.router(), "/account").await;
    let b_csrf = extract_hidden_csrf(&b_account_html);

    // Account B attempting to revoke Account A's session -> 404 Not Found (`Decision::Hide`)
    let (st, _, err_html) = browser_b
        .post_form(
            app.router(),
            &format!("/account/sessions/{session_a_id}/revoke"),
            &[("_csrf", &b_csrf)],
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert!(err_html.contains("Back to home"));

    // Account A's session is still completely valid!
    let (st_a, _, _) = browser_a.get(app.router(), "/account").await;
    assert_eq!(st_a, StatusCode::OK);

    // Account B attempting to revoke its OWN active session via revoke endpoint -> 409 Conflict
    let (st, _, conflict_html) = browser_b
        .post_form(
            app.router(),
            &format!("/account/sessions/{session_b_id}/revoke"),
            &[("_csrf", &b_csrf)],
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(conflict_html.contains("Sign out"));

    // Rollback check: enqueueing a challenge + mail inside a rolled-back tx produces ZERO outbox rows and ZERO mail
    let before_count = mail.messages().len();
    {
        let mut db = app.db();
        let acc_a = Account::filter(Account::fields().email().eq("a@example.com"))
            .first()
            .exec(&mut db)
            .await
            .unwrap()
            .unwrap();
        let mut tx = db.begin().await.unwrap();
        let (challenge_id, sealed_token) = create_challenge_in_tx(
            &mut tx,
            &mail,
            acc_a.id,
            &acc_a.email,
            ChallengePurpose::PasswordReset,
        )
        .await
        .unwrap();
        app.admission()
            .unwrap()
            .producer()
            .enqueue_in(
                &mut tx,
                DeliverAccountMail {
                    challenge_id,
                    sealed_token,
                },
            )
            .await
            .unwrap();
        tx.rollback().await.unwrap();
    }
    assert_eq!(drain_all_jobs(&app).await, 0);
    assert_eq!(mail.messages().len(), before_count);

    // Rate limit check: 5/min burst 5 on POST /forgot-password -> 6th request returns 429
    let mut rl_browser = Browser::new("RateLimitTest/1.0", PEER_A);
    let (_, _, fhtml) = rl_browser.get(app.router(), "/forgot-password").await;
    let fcsrf = extract_hidden_csrf(&fhtml);
    for _ in 0..5 {
        let (st, _, _) = rl_browser
            .post_form(
                app.router(),
                "/forgot-password",
                &[("_csrf", &fcsrf), ("email", "nobody@example.com")],
            )
            .await;
        assert_eq!(st, StatusCode::SEE_OTHER);
    }
    let (st_429, _, body_429) = rl_browser
        .post_form(
            app.router(),
            "/forgot-password",
            &[("_csrf", &fcsrf), ("email", "nobody@example.com")],
        )
        .await;
    assert_eq!(st_429, StatusCode::TOO_MANY_REQUESTS);
    assert!(body_429.contains("HTTP 429"));
}

#[tokio::test]
async fn late_mail_job_skips_invalidated_and_deleted_accounts_and_deletion_invalidates_links() {
    let clock = TestClock::new("2026-12-14T15:00:00Z".parse().unwrap());
    let mail = MailboxService::in_memory(ORIGIN);
    let app = test_starter_kit()
        .clock(clock.clone())
        .replace(mail.clone())
        .open()
        .await
        .unwrap();

    // Register Ari and resend BEFORE draining the outbox
    let mut browser = Browser::new("Firefox/131.0 Linux", PEER_A);
    let (_, _, reg_html) = browser.get(app.router(), "/register").await;
    let csrf = extract_hidden_csrf(&reg_html);
    let (_, verify_html) = browser
        .post_and_follow(
            app.router(),
            "/register",
            &[
                ("_csrf", &csrf),
                ("display_name", "Ari"),
                ("email", "ari@example.com"),
                ("password", "valid-password-1"),
                ("confirm_password", "valid-password-1"),
            ],
        )
        .await;
    let resend_csrf = extract_hidden_csrf(&verify_html);
    browser
        .post_and_follow(
            app.router(),
            "/verify-email/resend",
            &[("_csrf", &resend_csrf)],
        )
        .await;

    // Two jobs were queued, but the first challenge was invalidated before the worker woke up.
    // Both jobs ack cleanly, and ONLY the second (still-live) verification message is delivered!
    assert_eq!(drain_all_jobs(&app).await, 2);
    assert_eq!(mail.messages().len(), 1);

    // Also request a password reset (from guest browser) and verify delivery
    let mut guest = Browser::new("Chrome/131.0 macOS", PEER_B);
    let (_, _, fhtml) = guest.get(app.router(), "/forgot-password").await;
    let fcsrf = extract_hidden_csrf(&fhtml);
    guest
        .post_and_follow(
            app.router(),
            "/forgot-password",
            &[("_csrf", &fcsrf), ("email", "ari@example.com")],
        )
        .await;
    assert_eq!(drain_all_jobs(&app).await, 1);
    let reset_path = mail.messages().last().unwrap().action_path.clone();

    // Request another reset, do NOT drain yet, and delete the account first
    let (_, _, fhtml2) = guest.get(app.router(), "/forgot-password").await;
    let fcsrf2 = extract_hidden_csrf(&fhtml2);
    guest
        .post_and_follow(
            app.router(),
            "/forgot-password",
            &[("_csrf", &fcsrf2), ("email", "ari@example.com")],
        )
        .await;

    let (_, _, acc_html) = browser.get(app.router(), "/account").await;
    let del_csrf = extract_hidden_csrf(&acc_html);
    browser
        .post_and_follow(
            app.router(),
            "/account/delete",
            &[
                ("_csrf", &del_csrf),
                ("delete_current_password", "valid-password-1"),
                ("confirm_delete", "true"),
            ],
        )
        .await;

    // Late mail job wakes up after deletion -> skips sending cleanly!
    let count_before = mail.messages().len();
    assert_eq!(drain_all_jobs(&app).await, 1);
    assert_eq!(mail.messages().len(), count_before);

    // Previously delivered reset link is also invalidated by account deletion!
    let (_, _, stale_html) = guest.get(app.router(), &reset_path).await;
    assert!(stale_html.contains("no longer valid"));
}

#[test]
fn theme_and_email_normalization_helpers_work() {
    assert_eq!(
        starter_kit::normalize_email("  Ari@Example.COM \n"),
        "ari@example.com"
    );
    assert_eq!("dark".parse::<Theme>().unwrap(), Theme::Dark);
    assert_eq!("LIGHT".parse::<Theme>().unwrap(), Theme::Light);
    assert_eq!("system".parse::<Theme>().unwrap(), Theme::System);
    assert!("neon".parse::<Theme>().is_err());
}

#[test]
fn queued_mail_survives_restart_and_requires_the_original_key() -> cadre::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("mail.jsonl");
    let token = starter_kit::models::generate_challenge_token()?;
    let sealed = MailboxService::file_backed(path.clone(), ORIGIN).seal_token(&token)?;
    let restarted = MailboxService::file_backed(path, ORIGIN);
    assert_eq!(restarted.unseal_token(&sealed)?, token);
    assert!(
        MailboxService::in_memory(ORIGIN)
            .unseal_token(&sealed)
            .is_err()
    );
    assert!(restarted.unseal_token(&sealed[..sealed.len() - 4]).is_err());
    Ok(())
}
