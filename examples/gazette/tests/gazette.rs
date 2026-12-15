//! End-to-end integration tests for Gazette covering migrations, CLI, HTTP journeys,
//! revision visibility across clock boundaries, competing editors, XML escaping,
//! role refusals, comment retract/moderation, newsletter delivery/idempotency, and restart persistence.

use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    process::Command,
};

use cadre::{CancellationToken, PrimaryDb, Profile, Runtime, TestClock, jobs::ProcessOutcome};
use gazette::{
    DeliverStoryEmail, EditorialService, SESSION_COOKIE_BASE,
    models::{
        Comment, MailKind, OutboxMail, PreviewLink, ReviewAction, ReviewEvent, RevisionStatus,
        Story, StoryRevision, Subscriber, SubscriberStatus, User, UserRole,
    },
    ops::{
        DEMO_PASSWORD, DEMO_SUBSCRIBER_EMAIL, EDITOR_MAREN_EMAIL, READER_SAMIRA_EMAIL,
        WRITER_CLARA_EMAIL, seed_demo_with_db,
    },
};
use http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use topcoat::router::{Body, RemoteAddr, response::Response};

const ORIGIN: &str = "https://gazette.test";
const PEER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 41020);

fn test_gazette(clock: TestClock) -> cadre::TestLoader<'static> {
    gazette::app()
        .test()
        .clock(clock)
        .replace(EditorialService::with_origin(ORIGIN))
        .config(|config| {
            config.set_app_name("gazette".into());
            config.set_public_origin(Some(ORIGIN.into()));
            config.auth_mut().cookie_base = Some(SESSION_COOKIE_BASE.into());
            config.jobs_mut().lease_duration_secs = Some(60);
        })
}

/// Simple in-process cookie jar for genuine HTTP browser journeys.
#[derive(Default, Clone)]
struct CookieJar {
    cookies: BTreeMap<String, String>,
}

impl CookieJar {
    fn absorb(&mut self, response: &Response) {
        for value in response.headers().get_all(header::SET_COOKIE) {
            let Ok(raw) = value.to_str() else {
                continue;
            };
            let mut parts = raw.split(';');
            let Some(kv) = parts.next() else {
                continue;
            };
            let Some((name, val)) = kv.split_once('=') else {
                continue;
            };
            let name = name.trim().to_owned();
            let val = val.trim().to_owned();
            let expired = parts.any(|p| {
                let p = p.trim().to_ascii_lowercase();
                p == "max-age=0" || p.starts_with("max-age=-")
            });
            if expired || val.is_empty() {
                self.cookies.remove(&name);
            } else {
                self.cookies.insert(name, val);
            }
        }
    }

    fn header_value(&self) -> Option<String> {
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
}

async fn body_string(response: Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

async fn get(
    app: &Runtime,
    jar: &mut CookieJar,
    path: &str,
) -> (StatusCode, http::HeaderMap, String) {
    let mut builder = Request::get(format!("{ORIGIN}{path}")).extension(RemoteAddr(PEER));
    if let Some(cookie) = jar.header_value() {
        builder = builder.header(header::COOKIE, cookie);
    }
    let response = app
        .router()
        .handle(builder.body(Body::empty()).unwrap())
        .await;
    jar.absorb(&response);
    let status = response.status();
    let headers = response.headers().clone();
    let body = body_string(response).await;
    (status, headers, body)
}

async fn post_form(
    app: &Runtime,
    jar: &mut CookieJar,
    path: &str,
    fields: &[(&str, &str)],
) -> (StatusCode, http::HeaderMap, String) {
    let encoded = serde_urlencoded::to_string(fields).unwrap();
    let mut builder = Request::post(format!("{ORIGIN}{path}"))
        .extension(RemoteAddr(PEER))
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    if let Some(cookie) = jar.header_value() {
        builder = builder.header(header::COOKIE, cookie);
    }
    let response = app
        .router()
        .handle(builder.body(Body::from(encoded)).unwrap())
        .await;
    jar.absorb(&response);
    let status = response.status();
    let headers = response.headers().clone();
    let body = body_string(response).await;
    (status, headers, body)
}

fn extract_hidden_value(html: &str, input_name: &str) -> String {
    let needle = format!("name=\"{input_name}\"");
    let pos = html
        .find(&needle)
        .unwrap_or_else(|| panic!("hidden input `{input_name}` not found in HTML"));
    let slice = &html[pos..];
    let val_marker = "value=\"";
    let vpos = slice.find(val_marker).expect("value attr missing") + val_marker.len();
    let rest = &slice[vpos..];
    let end = rest.find('"').expect("closing quote missing");
    rest[..end].to_owned()
}

fn extract_flash_message(html: &str) -> String {
    let marker = "data-flash=\"message\"";
    let pos = html.find(marker).expect("flash message not found in HTML");
    let after = &html[pos..];
    let open = after.find('>').unwrap() + 1;
    let rest = &after[open..];
    let close = rest.find("</div>").unwrap();
    rest[..close].trim().to_owned()
}

async fn login_as(app: &Runtime, email: &str, password: &str) -> CookieJar {
    let mut jar = CookieJar::default();
    let (status, _, html) = get(app, &mut jar, "/login").await;
    assert_eq!(status, StatusCode::OK);
    let csrf = extract_hidden_value(&html, "_csrf");
    let (status, _, _) = post_form(
        app,
        &mut jar,
        "/login",
        &[("_csrf", &csrf), ("email", email), ("password", password)],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "login failed for {email}");
    jar
}

async fn session_csrf(app: &Runtime, jar: &mut CookieJar, page: &str) -> String {
    let (status, _, html) = get(app, jar, page).await;
    assert_eq!(status, StatusCode::OK, "failed to load {page}");
    extract_hidden_value(&html, "_csrf")
}

async fn drain_jobs(app: &Runtime) -> usize {
    let mut processed = 0;
    loop {
        let mut did_work = false;
        for arbiter in app.admissions() {
            match arbiter.process_one(CancellationToken::new()).await.unwrap() {
                ProcessOutcome::Idle => {}
                _ => {
                    processed += 1;
                    did_work = true;
                }
            }
        }
        if !did_work {
            break;
        }
    }
    processed
}

async fn tick_all_routines(app: &Runtime) -> usize {
    let mut total = 0;
    for runner in app.routine_runners() {
        total += runner.tick_once().await.unwrap();
    }
    total
}

#[path = "../../support/binary.rs"]
mod binary;
use binary::example_bin;

fn gazette_command<const N: usize>(dir: &Path, args: [&str; N]) -> String {
    let output = Command::new(example_bin("gazette"))
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run gazette CLI");
    assert!(
        output.status.success(),
        "{args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test]
async fn model_schema_matches_migrations() -> cadre::Result<()> {
    cadre::verify_schema_matches_migrations(&gazette::PRIMARY_SCHEMA, &Default::default(), true)
        .await
}

#[test]
fn all_migration_files_are_embedded() -> cadre::Result<()> {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("Cargo manifest directory");
    let dir = Path::new(&manifest_dir).join("migrations");
    let files = gazette::PRIMARY_SCHEMA.migrations();
    assert_eq!(dir.read_dir()?.count(), files.migrations().len());
    for file in files.migrations() {
        let path = dir.join(format!("{:04}_{}.sql", file.id(), file.name()));
        assert_eq!(std::fs::read_to_string(path)?, file.sql());
    }
    Ok(())
}

#[tokio::test]
async fn cli_migrate_check_describe_and_repeatable_seed() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let config_path = cwd.join("gazette.toml");
    std::fs::write(&config_path, include_str!("../cadre.toml")).unwrap();

    let migrate_out = gazette_command(cwd, ["--config", "gazette.toml", "migrate"]);
    assert!(migrate_out.contains("1 app migrations applied"));

    let check_out = gazette_command(cwd, ["--config", "gazette.toml", "check"]);
    assert_eq!(check_out, "OK\n");

    let desc_raw = gazette_command(cwd, ["--config", "gazette.toml", "describe", "--json"]);
    let desc: Value = serde_json::from_str(&desc_raw).unwrap();
    assert_eq!(desc["databases"], serde_json::json!(["main"]));
    let routes = desc["routes"].as_array().unwrap();
    for (method, path) in [
        ("GET", "/"),
        ("GET", "/assets/app.css"),
        ("GET", "/stories/{slug}"),
        ("GET", "/topics/{slug}"),
        ("GET", "/authors/{slug}"),
        ("GET", "/collections/{slug}"),
        ("GET", "/search"),
        ("GET", "/feed.xml"),
        ("GET", "/preview/{token}"),
        ("GET", "/desk"),
        ("GET", "/saved"),
        ("GET", "/livez"),
        ("GET", "/readyz"),
    ] {
        assert!(
            routes
                .iter()
                .any(|r| r["method"] == method && r["path"] == path),
            "missing {method} {path} in describe --json"
        );
    }

    // Run gazette-seed twice to confirm idempotency.
    for _ in 0..2 {
        let out = Command::new(example_bin("gazette-seed"))
            .current_dir(cwd)
            .env("CADRE_CONFIG", &config_path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "gazette-seed failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Confirm production refuses demo seeding.
    let prod_cfg = cwd.join("prod.toml");
    std::fs::write(
        &prod_cfg,
        r#"
[app]
name = "gazette"
profile = "production"
public_origin = "https://gazette.example"
[databases.main]
path = "gazette.db"
auto_schema = false
[secrets]
master_key = "${secret:master}"
"#,
    )
    .unwrap();
    std::fs::write(
        cwd.join("cadre.secrets.toml"),
        r#"master = "production-test-key-at-least-32-bytes""#,
    )
    .unwrap();
    let prod_seed = Command::new(example_bin("gazette-seed"))
        .current_dir(cwd)
        .env("CADRE_CONFIG", &prod_cfg)
        .output()
        .unwrap();
    assert!(!prod_seed.status.success());
    assert!(String::from_utf8_lossy(&prod_seed.stderr).contains("disabled in Production"));
}

#[tokio::test]
async fn stylesheet_http_response_and_health_endpoints() {
    let clock = TestClock::new("2026-12-14T12:00:00Z".parse().unwrap());
    let app = test_gazette(clock).open().await.unwrap();
    seed_demo_with_db(app.db(), Profile::Test).await.unwrap();

    let mut guest = CookieJar::default();
    for path in ["/livez", "/readyz"] {
        let (status, _, _) = get(&app, &mut guest, path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
    }

    let (status, headers, css) = get(&app, &mut guest, "/assets/app.css").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/css")
    );
    assert!(css.contains("masthead-title"));
    assert!(css.contains("editorial-pullquote"));

    let (status, _, home_html) = get(&app, &mut guest, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(home_html.contains("href=\"/assets/app.css\""));
    assert!(home_html.contains("The Quiet Infrastructure of Night Ferries"));
}

#[tokio::test]
async fn scheduled_publication_keeps_the_decision_after_the_editor_steps_down() {
    let clock = TestClock::new("2026-12-14T12:00:00Z".parse().unwrap());
    let app = test_gazette(clock.clone()).open().await.unwrap();
    seed_demo_with_db(app.db(), Profile::Test).await.unwrap();
    let mut db = app.db();
    let scheduled = ReviewEvent::filter(ReviewEvent::fields().action().eq(ReviewAction::Scheduled))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    User::filter(User::fields().id().eq(scheduled.actor_id))
        .update()
        .role(UserRole::Reader)
        .exec(&mut db)
        .await
        .unwrap();

    clock.set("2026-12-14T14:05:00Z".parse().unwrap());
    tick_all_routines(&app).await;
    clock.set("2026-12-14T14:10:00Z".parse().unwrap());
    tick_all_routines(&app).await;
    let published = ReviewEvent::filter(
        ReviewEvent::fields()
            .action()
            .eq(ReviewAction::PublishedBySchedule),
    )
    .exec(&mut db)
    .await
    .unwrap();
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].actor_id, scheduled.actor_id);
    assert_eq!(published[0].story_id, scheduled.story_id);
    assert_eq!(published[0].revision_id, scheduled.revision_id);
}

#[tokio::test]
async fn full_walkthrough_revision_visibility_across_clock_boundary() {
    let start: Timestamp = "2026-12-14T12:00:00Z".parse().unwrap();
    let clock = TestClock::new(start);
    let app = test_gazette(clock.clone()).open().await.unwrap();
    seed_demo_with_db(app.db(), Profile::Test).await.unwrap();

    // 1. Public reading works without an account and leaks zero drafts/scheduled editions.
    let mut guest = CookieJar::default();
    let (status, _, home) = get(&app, &mut guest, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(home.contains("The Quiet Infrastructure of Night Ferries"));
    assert!(home.contains("Field Notes on Public Works"));
    assert!(!home.contains("UNPUBLISHED_DRAFT_SENTINEL"));
    assert!(!home.contains("SCHEDULED_EDITION_SENTINEL"));
    assert!(!home.contains("A Primer on Municipal Bell Towers"));
    assert!(!home.contains("The Cartography of Tidal Footpaths"));

    let (status, _, story_html) = get(&app, &mut guest, "/stories/night-ferries").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        story_html.contains(
            "<link rel=\"canonical\" href=\"https://gazette.test/stories/night-ferries\""
        )
    );
    assert!(story_html.contains("The 00:15 Crossing"));
    assert!(story_html.contains("editorial-pullquote"));

    // Draft & scheduled stories return 404 publicly.
    assert_eq!(
        get(&app, &mut guest, "/stories/municipal-bell-towers")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(&app, &mut guest, "/stories/tidal-footpaths").await.0,
        StatusCode::NOT_FOUND
    );

    // Author counts reflect published revisions only (Clara=2, Tomas=2).
    let (status, _, clara_author) = get(&app, &mut guest, "/authors/clara-vance").await;
    assert_eq!(status, StatusCode::OK);
    assert!(clara_author.contains("data-author-published-count=\"2\""));
    assert!(!clara_author.contains("Municipal Bell Towers"));

    let (status, _, tomas_author) = get(&app, &mut guest, "/authors/tomas-lind").await;
    assert_eq!(status, StatusCode::OK);
    assert!(tomas_author.contains("data-author-published-count=\"2\""));
    assert!(!tomas_author.contains("Tidal Footpaths"));

    // Search and RSS never leak unpublished draft or scheduled text.
    let (_, _, search_draft) = get(&app, &mut guest, "/search?q=UNPUBLISHED_DRAFT_SENTINEL").await;
    assert!(!search_draft.contains("Municipal Bell Towers"));
    let (_, _, search_sched) = get(&app, &mut guest, "/search?q=SCHEDULED_EDITION_SENTINEL").await;
    assert!(!search_sched.contains("Tidal Footpaths"));
    let (status, headers, rss_before) = get(&app, &mut guest, "/feed.xml").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "application/rss+xml; charset=utf-8"
    );
    assert!(rss_before.contains("The Quiet Infrastructure of Night Ferries"));
    assert!(!rss_before.contains("Municipal Bell Towers"));
    assert!(!rss_before.contains("Tidal Footpaths"));

    // 2. Reader signs up, saves the cover story, posts a comment, and logs out.
    let mut reader_jar = CookieJar::default();
    let (_, _, signup_html) = get(&app, &mut reader_jar, "/signup").await;
    let guest_csrf = extract_hidden_value(&signup_html, "_csrf");
    let (status, _, _) = post_form(
        &app,
        &mut reader_jar,
        "/signup",
        &[
            ("_csrf", &guest_csrf),
            ("name", "Nadia Patel"),
            ("email", "nadia@gazette.test"),
            ("password", "reader-password-123"),
            ("bio", "Avid ferry reader"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    let csrf = session_csrf(&app, &mut reader_jar, "/stories/night-ferries").await;
    let (status, _, _) = post_form(
        &app,
        &mut reader_jar,
        "/stories/night-ferries/save",
        &[("_csrf", &csrf)],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    let (status, _, saved_html) = get(&app, &mut reader_jar, "/saved").await;
    assert_eq!(status, StatusCode::OK);
    assert!(saved_html.contains("The Quiet Infrastructure of Night Ferries"));

    let (status, _, _) = post_form(
        &app,
        &mut reader_jar,
        "/stories/night-ferries/comments",
        &[
            ("_csrf", &csrf),
            ("body", "Wonderful detail on the timber pilings."),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, _, story_after_comment) = get(&app, &mut reader_jar, "/stories/night-ferries").await;
    assert!(story_after_comment.contains("Wonderful detail on the timber pilings."));

    let (status, _, _) = post_form(&app, &mut reader_jar, "/logout", &[("_csrf", &csrf)]).await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    // 3. Writer Clara prepares a correction (Rev #2), creates a 24h private preview, and submits it.
    let mut clara = login_as(&app, WRITER_CLARA_EMAIL, DEMO_PASSWORD).await;
    let (status, _, edit_html) = get(&app, &mut clara, "/desk/stories/night-ferries/edit").await;
    assert_eq!(status, StatusCode::OK);
    let clara_csrf = extract_hidden_value(&edit_html, "_csrf");
    let v_before_rev2 = extract_hidden_value(&edit_html, "expected_version");

    let (status, _, _) = post_form(
        &app,
        &mut clara,
        "/desk/stories/night-ferries/edit",
        &[
            ("_csrf", &clara_csrf),
            ("expected_version", &v_before_rev2),
            (
                "title",
                "The Quiet Infrastructure of Night Ferries (Corrected Draft)",
            ),
            (
                "summary",
                "CORRECTION_REV2_DRAFT_SUMMARY updated schedules for winter crossings.",
            ),
            ("topics_csv", "cities, climate, technology"),
            ("cover_motif", "archipelago"),
            (
                "sections_text",
                "## The 00:15 Crossing\nCORRECTION_REV2_DRAFT_BODY with updated 1986 hull date.",
            ),
            ("edit_note", "Corrected hull year from 1984 to 1986"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    // Look up Rev #2 ID & version from edit page.
    let (_, _, edit_html2) = get(&app, &mut clara, "/desk/stories/night-ferries/edit").await;
    let rev2_id = extract_hidden_value(&edit_html2, "revision_id");
    let v_rev2 = extract_hidden_value(&edit_html2, "expected_version");

    // Create private preview link for Rev #2.
    let (status, loc_headers, _) = post_form(
        &app,
        &mut clara,
        "/desk/stories/night-ferries/previews",
        &[("_csrf", &clara_csrf), ("revision_id", &rev2_id)],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, _, after_preview_html) = get(
        &app,
        &mut clara,
        loc_headers[header::LOCATION].to_str().unwrap(),
    )
    .await;
    let flash_msg = extract_flash_message(&after_preview_html);
    let preview_path = flash_msg
        .split_whitespace()
        .find(|w| w.starts_with("/preview/"))
        .expect("preview path in flash")
        .to_owned();

    // Private preview shows Rev #2 AND sets X-Robots-Tag: noindex, nofollow, noarchive.
    let (p_status, p_headers, p_html) = get(&app, &mut guest, &preview_path).await;
    assert_eq!(p_status, StatusCode::OK);
    assert!(
        p_headers["x-robots-tag"]
            .to_str()
            .unwrap()
            .contains("noindex")
    );
    assert!(p_html.contains("CORRECTION_REV2_DRAFT_BODY"));

    // Public pages STILL project Rev #1 ONLY (zero leakage of Rev #2 text or new topic "technology"!).
    for path in [
        "/",
        "/stories/night-ferries",
        "/topics/cities",
        "/topics/technology",
        "/authors/clara-vance",
        "/collections/public-works",
        "/feed.xml",
    ] {
        let (_, _, body) = get(&app, &mut guest, path).await;
        assert!(
            !body.contains("CORRECTION_REV2_DRAFT_BODY"),
            "leaked draft in {path}"
        );
        assert!(
            !body.contains("CORRECTION_REV2_DRAFT_SUMMARY"),
            "leaked summary in {path}"
        );
    }
    let (_, _, search_rev2) = get(&app, &mut guest, "/search?q=CORRECTION_REV2_DRAFT_BODY").await;
    assert!(search_rev2.contains("0 matching published stories"));
    assert!(!search_rev2.contains("Corrected Draft"));
    assert!(!search_rev2.contains("1986 hull date"));

    // Submit Rev #2, then edit again AFTER submission -> Rev #2 becomes Superseded and needs new review!
    let (status, _, _) = post_form(
        &app,
        &mut clara,
        "/desk/stories/night-ferries/submit",
        &[
            ("_csrf", &clara_csrf),
            ("expected_version", &v_rev2),
            ("revision_id", &rev2_id),
            ("note", "Ready for editor review"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    let (_, _, edit_after_sub) = get(&app, &mut clara, "/desk/stories/night-ferries/edit").await;
    let v_after_sub = extract_hidden_value(&edit_after_sub, "expected_version");
    let (status, _, _) = post_form(
        &app,
        &mut clara,
        "/desk/stories/night-ferries/edit",
        &[
            ("_csrf", &clara_csrf),
            ("expected_version", &v_after_sub),
            ("title", "The Quiet Infrastructure of Night Ferries (Rev 3)"),
            ("summary", "Rev 3 summary after post-submission edit."),
            ("topics_csv", "cities, climate"),
            ("cover_motif", "archipelago"),
            (
                "sections_text",
                "## The 00:15 Crossing\nRev 3 text needing fresh review.",
            ),
            ("edit_note", "Post-submission edit"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    // Editor Maren tries to approve superseded Rev #2 -> 409 Conflict!
    let mut editor = login_as(&app, EDITOR_MAREN_EMAIL, DEMO_PASSWORD).await;
    let (_, _, ed_html) = get(&app, &mut editor, "/desk/stories/night-ferries/edit").await;
    let ed_csrf = extract_hidden_value(&ed_html, "_csrf");
    let v_rev3 = extract_hidden_value(&ed_html, "expected_version");
    let rev3_id = extract_hidden_value(&ed_html, "revision_id");
    let (status, _, _) = post_form(
        &app,
        &mut editor,
        "/desk/stories/night-ferries/approve",
        &[
            ("_csrf", &ed_csrf),
            ("expected_version", &v_rev3),
            ("revision_id", &rev2_id),
            ("note", "Attempting to approve superseded rev"),
        ],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "superseded rev #2 must not be approvable"
    );

    // An editor has access to both stories. The revision still has to belong
    // to the specific story selected by the command's key.
    let (_, _, other) = get(
        &app,
        &mut editor,
        "/desk/stories/municipal-bell-towers/edit",
    )
    .await;
    let other_id = extract_hidden_value(&other, "revision_id");
    assert_ne!(other_id, rev3_id);
    let (status, _, _) = post_form(
        &app,
        &mut editor,
        "/desk/stories/night-ferries/approve",
        &[
            ("_csrf", &ed_csrf),
            ("expected_version", &v_rev3),
            ("revision_id", &other_id),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Clara submits Rev #3 -> Editor Maren requests changes -> Clara saves Rev #4 and submits!
    let (status, _, _) = post_form(
        &app,
        &mut clara,
        "/desk/stories/night-ferries/submit",
        &[
            ("_csrf", &clara_csrf),
            ("expected_version", &v_rev3),
            ("revision_id", &rev3_id),
            ("note", "Submitting rev 3"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    let (_, _, ed_html3) = get(&app, &mut editor, "/desk/stories/night-ferries/edit").await;
    let v_sub3 = extract_hidden_value(&ed_html3, "expected_version");
    let (status, _, _) = post_form(
        &app,
        &mut editor,
        "/desk/stories/night-ferries/request-changes",
        &[
            ("_csrf", &ed_csrf),
            ("expected_version", &v_sub3),
            ("revision_id", &rev3_id),
            (
                "feedback",
                "Please add the dry-dock citation before we schedule.",
            ),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    let (_, _, clara_fb_html) = get(&app, &mut clara, "/desk/stories/night-ferries/edit").await;
    assert!(clara_fb_html.contains("Please add the dry-dock citation before we schedule."));
    let v_fb = extract_hidden_value(&clara_fb_html, "expected_version");

    // Clara saves Rev #4 with final corrected edition copy and submits it.
    let (status, _, _) = post_form(
        &app,
        &mut clara,
        "/desk/stories/night-ferries/edit",
        &[
            ("_csrf", &clara_csrf),
            ("expected_version", &v_fb),
            ("title", "The Quiet Infrastructure of Night Ferries: Winter Edition"),
            ("summary", "CORRECTION_REV4_FINAL_SUMMARY verified dry-dock records and winter schedules."),
            ("topics_csv", "cities, climate, technology"),
            ("cover_motif", "archipelago"),
            (
                "sections_text",
                "## The 00:15 Crossing\nCORRECTION_REV4_FINAL_BODY citing the 1986 municipal dry-dock ledger.\n\n> Night vessels keep the harbor stitched together.",
            ),
            ("edit_note", "Added dry-dock citation per editor request"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    let (_, _, clara_rev4_html) = get(&app, &mut clara, "/desk/stories/night-ferries/edit").await;
    let v_rev4 = extract_hidden_value(&clara_rev4_html, "expected_version");
    let rev4_id = extract_hidden_value(&clara_rev4_html, "revision_id");
    let (status, _, _) = post_form(
        &app,
        &mut clara,
        "/desk/stories/night-ferries/submit",
        &[
            ("_csrf", &clara_csrf),
            ("expected_version", &v_rev4),
            ("revision_id", &rev4_id),
            ("note", "Rev 4 ready"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    // Editor Maren approves Rev #4 and schedules it for 2026-12-14T14:00 UTC.
    let (_, _, ed_rev4_html) = get(&app, &mut editor, "/desk/stories/night-ferries/edit").await;
    let v_sub4 = extract_hidden_value(&ed_rev4_html, "expected_version");
    let (status, _, _) = post_form(
        &app,
        &mut editor,
        "/desk/stories/night-ferries/approve",
        &[
            ("_csrf", &ed_csrf),
            ("expected_version", &v_sub4),
            ("revision_id", &rev4_id),
            ("note", "Approved Rev #4"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    let (_, _, ed_app4_html) = get(&app, &mut editor, "/desk/stories/night-ferries/edit").await;
    let v_app4 = extract_hidden_value(&ed_app4_html, "expected_version");
    let (status, _, _) = post_form(
        &app,
        &mut editor,
        "/desk/stories/night-ferries/schedule",
        &[
            ("_csrf", &ed_csrf),
            ("expected_version", &v_app4),
            ("revision_id", &rev4_id),
            ("scheduled_local", "2026-12-14T14:00"),
            ("timezone", "UTC"),
            ("note", "Afternoon release"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    // 4. BEFORE clock boundary (13:59 UTC): old Rev #1 stays public everywhere!
    clock.set("2026-12-14T13:59:00Z".parse().unwrap());
    tick_all_routines(&app).await;
    drain_jobs(&app).await;

    let (_, _, story_pre) = get(&app, &mut guest, "/stories/night-ferries").await;
    assert!(story_pre.contains("built in 1984"));
    assert!(!story_pre.contains("CORRECTION_REV4_FINAL_BODY"));
    assert_eq!(
        get(&app, &mut guest, "/stories/tidal-footpaths").await.0,
        StatusCode::NOT_FOUND
    );
    let mut db = app.db();
    assert!(OutboxMail::all().exec(&mut db).await.unwrap().is_empty());

    // 5. AFTER clock boundary (14:05 UTC): routine atomically promotes BOTH scheduled editions!
    clock.set("2026-12-14T14:05:00Z".parse().unwrap());
    let ticks = tick_all_routines(&app).await;
    assert!(ticks >= 1);
    drain_jobs(&app).await;

    // Both a seeded schedule and a correction scheduled through HTTP retain
    // Maren's decision. Neither writer is the editor who scheduled publication.
    {
        let mut db = app.db();
        let editor = User::filter(User::fields().email().eq(EDITOR_MAREN_EMAIL))
            .first()
            .exec(&mut db)
            .await
            .unwrap()
            .unwrap();
        let events = ReviewEvent::filter(
            ReviewEvent::fields()
                .action()
                .eq(ReviewAction::PublishedBySchedule),
        )
        .exec(&mut db)
        .await
        .unwrap();
        assert_eq!(events.len(), 2);
        for event in events {
            let story = Story::filter(Story::fields().id().eq(event.story_id))
                .first()
                .exec(&mut db)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(event.actor_id, editor.id);
            assert_ne!(event.actor_id, story.author_id);
            assert_eq!(story.live_revision_id, Some(event.revision_id));
            assert!(story.scheduled_revision_id.is_none());
        }
    }

    // Verify Rev #4 is now live across ALL 7 public surfaces!
    for (path, needle) in [
        (
            "/",
            "The Quiet Infrastructure of Night Ferries: Winter Edition",
        ),
        ("/stories/night-ferries", "CORRECTION_REV4_FINAL_BODY"),
        (
            "/topics/technology",
            "The Quiet Infrastructure of Night Ferries: Winter Edition",
        ),
        (
            "/authors/clara-vance",
            "The Quiet Infrastructure of Night Ferries: Winter Edition",
        ),
        (
            "/collections/public-works",
            "The Quiet Infrastructure of Night Ferries: Winter Edition",
        ),
        ("/search?q=CORRECTION_REV4_FINAL_BODY", "Winter Edition"),
        (
            "/feed.xml",
            "The Quiet Infrastructure of Night Ferries: Winter Edition",
        ),
    ] {
        let (st, _, body) = get(&app, &mut guest, path).await;
        assert_eq!(st, StatusCode::OK, "GET {path}");
        assert!(body.contains(needle), "expected `{needle}` in {path}");
    }

    // Verify seeded scheduled piece `tidal-footpaths` is now live everywhere & Tomas's count rose 2 -> 3!
    let (st, _, tidal_html) = get(&app, &mut guest, "/stories/tidal-footpaths").await;
    assert_eq!(st, StatusCode::OK);
    assert!(tidal_html.contains("The Cartography of Tidal Footpaths"));
    let (_, _, tomas_after) = get(&app, &mut guest, "/authors/tomas-lind").await;
    assert!(tomas_after.contains("data-author-published-count=\"3\""));
    let (_, _, rss_after) = get(&app, &mut guest, "/feed.xml").await;
    assert!(rss_after.contains("The Cartography of Tidal Footpaths"));

    // Verify newsletter outbox: ONE email for `tidal-footpaths` (new story), ZERO for `night-ferries` (correction skipped!).
    let mails = OutboxMail::all().exec(&mut db).await.unwrap();
    assert_eq!(
        mails.len(),
        1,
        "expected exactly 1 issue mail (correction skipped), got {mails:?}"
    );
    assert_eq!(mails[0].kind, MailKind::StoryIssue);
    assert_eq!(mails[0].recipient_email, DEMO_SUBSCRIBER_EMAIL);
    assert!(
        mails[0]
            .subject
            .contains("The Cartography of Tidal Footpaths")
    );
}

#[tokio::test]
async fn expired_and_revoked_preview_links_fail_closed() {
    let start: Timestamp = "2026-12-14T12:00:00Z".parse().unwrap();
    let clock = TestClock::new(start);
    let app = test_gazette(clock.clone()).open().await.unwrap();
    seed_demo_with_db(app.db(), Profile::Test).await.unwrap();

    let mut clara = login_as(&app, WRITER_CLARA_EMAIL, DEMO_PASSWORD).await;
    let (_, _, edit_html) = get(&app, &mut clara, "/desk/stories/municipal-bell-towers/edit").await;
    let csrf = extract_hidden_value(&edit_html, "_csrf");
    let rev_id = extract_hidden_value(&edit_html, "revision_id");

    // Create two preview links for the draft.
    let mut links = Vec::new();
    for _ in 0..2 {
        let (st, headers, _) = post_form(
            &app,
            &mut clara,
            "/desk/stories/municipal-bell-towers/previews",
            &[("_csrf", &csrf), ("revision_id", &rev_id)],
        )
        .await;
        assert_eq!(st, StatusCode::SEE_OTHER);
        let (_, _, html) = get(
            &app,
            &mut clara,
            headers[header::LOCATION].to_str().unwrap(),
        )
        .await;
        let msg = extract_flash_message(&html);
        let path = msg
            .split_whitespace()
            .find(|w| w.starts_with("/preview/"))
            .unwrap()
            .to_owned();
        links.push(path);
    }

    let mut guest = CookieJar::default();
    // Both work initially.
    for path in &links {
        let (st, hdrs, html) = get(&app, &mut guest, path).await;
        assert_eq!(st, StatusCode::OK);
        assert!(hdrs["x-robots-tag"].to_str().unwrap().contains("noindex"));
        assert!(html.contains("A Primer on Municipal Bell Towers"));
    }

    // Revoke link 0 immediately.
    let mut db = app.db();
    let mut previews = PreviewLink::all().exec(&mut db).await.unwrap();
    previews.sort_by_key(|p| p.id);
    let first_id = previews[0].id;
    let (st, _, _) = post_form(
        &app,
        &mut clara,
        &format!("/desk/previews/{first_id}/revoke"),
        &[("_csrf", &csrf)],
    )
    .await;
    assert_eq!(st, StatusCode::SEE_OTHER);

    // Link 0 is immediately refused (410 Gone); Link 1 still works at +23h59m.
    assert_eq!(get(&app, &mut guest, &links[0]).await.0, StatusCode::GONE);
    clock.advance(SignedDuration::from_hours(23) + SignedDuration::from_mins(59));
    assert_eq!(get(&app, &mut guest, &links[1]).await.0, StatusCode::OK);

    // Advance past 24h (with NO background cleanup worker!) -> Link 1 immediately fails closed (410 Gone).
    clock.advance(SignedDuration::from_mins(2));
    assert_eq!(get(&app, &mut guest, &links[1]).await.0, StatusCode::GONE);
}

#[tokio::test]
async fn competing_editors_conflict_and_pinned_schedule_protected_from_writer_edits() {
    let start: Timestamp = "2026-12-14T12:00:00Z".parse().unwrap();
    let clock = TestClock::new(start);
    let app = test_gazette(clock.clone()).open().await.unwrap();
    seed_demo_with_db(app.db(), Profile::Test).await.unwrap();

    // Add a second Editor account in the DB.
    {
        let mut db = app.db();
        let hasher =
            cadre::PasswordHasher::new(cadre::auth::PasswordHasherConfig::fast_for_test()).unwrap();
        let pw_hash = hasher.hash_password(DEMO_PASSWORD).await.unwrap();
        let mut tx = db.begin().await.unwrap();
        User::create()
            .email("editor2@gazette.test")
            .slug("devon-cho")
            .name("Devon Cho")
            .bio("Deputy editor")
            .role(UserRole::Editor)
            .password_hash(pw_hash)
            .last_login_at(None)
            .created_at(start)
            .exec(&mut tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    // Clara submits her draft `municipal-bell-towers`.
    let mut clara = login_as(&app, WRITER_CLARA_EMAIL, DEMO_PASSWORD).await;
    let (_, _, html) = get(&app, &mut clara, "/desk/stories/municipal-bell-towers/edit").await;
    let clara_csrf = extract_hidden_value(&html, "_csrf");
    let v1 = extract_hidden_value(&html, "expected_version");
    let rev1_id = extract_hidden_value(&html, "revision_id");
    assert_eq!(
        post_form(
            &app,
            &mut clara,
            "/desk/stories/municipal-bell-towers/submit",
            &[
                ("_csrf", &clara_csrf),
                ("expected_version", &v1),
                ("revision_id", &rev1_id)
            ],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );

    // Both editors load the submitted story at the SAME version.
    let mut ed1 = login_as(&app, EDITOR_MAREN_EMAIL, DEMO_PASSWORD).await;
    let mut ed2 = login_as(&app, "editor2@gazette.test", DEMO_PASSWORD).await;
    let (_, _, ed1_html) = get(&app, &mut ed1, "/desk/stories/municipal-bell-towers/edit").await;
    let (_, _, ed2_html) = get(&app, &mut ed2, "/desk/stories/municipal-bell-towers/edit").await;
    let ed1_csrf = extract_hidden_value(&ed1_html, "_csrf");
    let ed2_csrf = extract_hidden_value(&ed2_html, "_csrf");
    let shared_version = extract_hidden_value(&ed1_html, "expected_version");
    assert_eq!(
        shared_version,
        extract_hidden_value(&ed2_html, "expected_version")
    );

    // Editor 1 approves first -> succeeds.
    assert_eq!(
        post_form(
            &app,
            &mut ed1,
            "/desk/stories/municipal-bell-towers/approve",
            &[
                ("_csrf", &ed1_csrf),
                ("expected_version", &shared_version),
                ("revision_id", &rev1_id),
            ],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );

    // Editor 2 attempts to request changes or publish using stale `shared_version` -> 409 Conflict!
    let (st_conflict, _, body_conflict) = post_form(
        &app,
        &mut ed2,
        "/desk/stories/municipal-bell-towers/request-changes",
        &[
            ("_csrf", &ed2_csrf),
            ("expected_version", &shared_version),
            ("revision_id", &rev1_id),
            ("feedback", "Competing editor feedback"),
        ],
    )
    .await;
    assert_eq!(st_conflict, StatusCode::CONFLICT);
    assert!(body_conflict.contains("Another writer or editor changed this story"));

    // Editor 1 schedules Rev #1 for +1 hour.
    let (_, _, ed1_app) = get(&app, &mut ed1, "/desk/stories/municipal-bell-towers/edit").await;
    let v_after_app = extract_hidden_value(&ed1_app, "expected_version");
    assert_eq!(
        post_form(
            &app,
            &mut ed1,
            "/desk/stories/municipal-bell-towers/schedule",
            &[
                ("_csrf", &ed1_csrf),
                ("expected_version", &v_after_app),
                ("revision_id", &rev1_id),
                ("scheduled_local", "2026-12-14T13:00"),
                ("timezone", "UTC"),
            ],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );

    // Writer Clara now saves a new Draft Rev #2 -> pinned schedule MUST still point to Rev #1!
    let (_, _, clara_sched) =
        get(&app, &mut clara, "/desk/stories/municipal-bell-towers/edit").await;
    let v_sched = extract_hidden_value(&clara_sched, "expected_version");
    assert_eq!(
        post_form(
            &app,
            &mut clara,
            "/desk/stories/municipal-bell-towers/edit",
            &[
                ("_csrf", &clara_csrf),
                ("expected_version", &v_sched),
                ("title", "Draft Rev 2 That Must Not Supersede Schedule"),
                (
                    "summary",
                    "Later draft edits stay separate from the pinned scheduled revision."
                ),
                ("topics_csv", "craft"),
                ("cover_motif", "meridian"),
                (
                    "sections_text",
                    "## Draft 2\nUnreviewed draft text that must stay off-air."
                ),
            ],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );

    let mut db = app.db();
    let story = Story::filter(Story::fields().slug().eq("municipal-bell-towers"))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        story.scheduled_revision_id.unwrap().to_string(),
        rev1_id,
        "writer edit must not supersede pinned scheduled revision"
    );
    assert_ne!(story.latest_revision_id, story.scheduled_revision_id);
}

#[tokio::test]
async fn rss_xml_escapes_special_characters_strictly() {
    let start: Timestamp = "2026-12-14T12:00:00Z".parse().unwrap();
    let clock = TestClock::new(start);
    let app = test_gazette(clock).open().await.unwrap();
    seed_demo_with_db(app.db(), Profile::Test).await.unwrap();

    let mut editor = login_as(&app, EDITOR_MAREN_EMAIL, DEMO_PASSWORD).await;
    let csrf = session_csrf(&app, &mut editor, "/desk/stories/new").await;
    assert_eq!(
        post_form(
            &app,
            &mut editor,
            "/desk/stories",
            &[
                ("_csrf", &csrf),
                (
                    "title",
                    "Salt & Iron: <script>alert(\"x\")</script> 'Notes'"
                ),
                ("slug", "xml-escape-story"),
                (
                    "summary",
                    "Checks & balances for <tags> & \"quotes\" & 'apostrophes'."
                ),
                ("topics_csv", "R&D, Cities"),
                ("cover_motif", "foundry"),
                (
                    "sections_text",
                    "## Section <1>\nPlain text with & and <script>bad()</script>."
                ),
            ],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );

    let (_, _, ed_html) = get(&app, &mut editor, "/desk/stories/xml-escape-story/edit").await;
    let v1 = extract_hidden_value(&ed_html, "expected_version");
    let rev1 = extract_hidden_value(&ed_html, "revision_id");
    assert_eq!(
        post_form(
            &app,
            &mut editor,
            "/desk/stories/xml-escape-story/submit",
            &[
                ("_csrf", &csrf),
                ("expected_version", &v1),
                ("revision_id", &rev1)
            ],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    let (_, _, ed_sub) = get(&app, &mut editor, "/desk/stories/xml-escape-story/edit").await;
    let v2 = extract_hidden_value(&ed_sub, "expected_version");
    assert_eq!(
        post_form(
            &app,
            &mut editor,
            "/desk/stories/xml-escape-story/publish",
            &[
                ("_csrf", &csrf),
                ("expected_version", &v2),
                ("revision_id", &rev1)
            ],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );

    let mut guest = CookieJar::default();
    let (st, headers, xml) = get(&app, &mut guest, "/feed.xml").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "application/rss+xml; charset=utf-8"
    );
    assert!(!xml.contains("<script>"));
    assert!(xml.contains(
        "Salt &amp; Iron: &lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &apos;Notes&apos;"
    ));
    assert!(xml.contains("Checks &amp; balances for &lt;tags&gt; &amp; &quot;quotes&quot; &amp; &apos;apostrophes&apos;."));

    // Story page HTML also escapes raw <script> in text nodes automatically via Topcoat.
    let (st, _, html) = get(&app, &mut guest, "/stories/xml-escape-story").await;
    assert_eq!(st, StatusCode::OK);
    assert!(html.contains("&lt;script&gt;alert(\"x\")&lt;/script&gt;"));
    assert!(!html.contains("<script>bad()"));
    assert!(html.contains("&lt;script&gt;bad()&lt;/script&gt;"));
}

#[tokio::test]
async fn writer_and_reader_refusals_and_comment_retract_vs_moderate() {
    let start: Timestamp = "2026-12-14T12:00:00Z".parse().unwrap();
    let clock = TestClock::new(start);
    let app = test_gazette(clock).open().await.unwrap();
    seed_demo_with_db(app.db(), Profile::Test).await.unwrap();

    // 1. Reader refused from /desk and /desk/stories.
    let mut reader = login_as(&app, READER_SAMIRA_EMAIL, DEMO_PASSWORD).await;
    let reader_csrf = session_csrf(&app, &mut reader, "/stories/night-ferries").await;
    assert_eq!(
        get(&app, &mut reader, "/desk").await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get(&app, &mut reader, "/desk/stories/new").await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post_form(
            &app,
            &mut reader,
            "/desk/stories",
            &[
                ("_csrf", &reader_csrf),
                ("title", "Unauthorized Draft"),
                ("slug", "unauthorized"),
                ("summary", "Should never be created by a reader."),
                ("topics_csv", "cities"),
                ("cover_motif", "meridian"),
                ("sections_text", "## Body\nReader cannot author stories."),
            ],
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    // 2. Writer Clara refused from editor-only routes & Tomas's story!
    let mut clara = login_as(&app, WRITER_CLARA_EMAIL, DEMO_PASSWORD).await;
    let (_, _, clara_edit) =
        get(&app, &mut clara, "/desk/stories/municipal-bell-towers/edit").await;
    let clara_csrf = extract_hidden_value(&clara_edit, "_csrf");
    let v1 = extract_hidden_value(&clara_edit, "expected_version");
    let rev1 = extract_hidden_value(&clara_edit, "revision_id");

    // Clara cannot open or edit Tomas's story.
    assert_eq!(
        get(&app, &mut clara, "/desk/stories/small-foundries/edit")
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    // Clara cannot open editor-only collections or outbox.
    assert_eq!(
        get(&app, &mut clara, "/desk/collections").await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get(&app, &mut clara, "/desk/outbox").await.0,
        StatusCode::FORBIDDEN
    );
    // Clara cannot approve, schedule, publish, withdraw, or feature even her own story!
    for (endpoint, extra) in [
        (
            "/desk/stories/municipal-bell-towers/approve",
            vec![
                ("expected_version", v1.as_str()),
                ("revision_id", rev1.as_str()),
            ],
        ),
        (
            "/desk/stories/municipal-bell-towers/publish",
            vec![
                ("expected_version", v1.as_str()),
                ("revision_id", rev1.as_str()),
            ],
        ),
        (
            "/desk/stories/night-ferries/withdraw",
            vec![("expected_version", "2")],
        ),
        (
            "/desk/stories/night-ferries/feature",
            vec![("expected_version", "2")],
        ),
    ] {
        let mut fields = vec![("_csrf", clara_csrf.as_str())];
        fields.extend(extra);
        assert_eq!(
            post_form(&app, &mut clara, endpoint, &fields).await.0,
            StatusCode::FORBIDDEN,
            "writer should be refused on {endpoint}"
        );
    }

    // 3. Comment retract (author-only!) vs moderate (editor-only!).
    let mut db = app.db();
    let seeded_comment = Comment::all()
        .exec(&mut db)
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    let comment_id = seeded_comment.id;

    // Writer Clara tries to retract Samira's comment -> 403 Forbidden.
    assert_eq!(
        post_form(
            &app,
            &mut clara,
            &format!("/comments/{comment_id}/retract"),
            &[("_csrf", &clara_csrf)]
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    // Editor Maren ALSO cannot retract Samira's comment (only authors can retract) -> 403 Forbidden!
    let mut editor = login_as(&app, EDITOR_MAREN_EMAIL, DEMO_PASSWORD).await;
    let ed_csrf = session_csrf(&app, &mut editor, "/stories/night-ferries").await;
    assert_eq!(
        post_form(
            &app,
            &mut editor,
            &format!("/comments/{comment_id}/retract"),
            &[("_csrf", &ed_csrf)]
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    // Samira CAN retract her own comment -> 303 See Other.
    assert_eq!(
        post_form(
            &app,
            &mut reader,
            &format!("/comments/{comment_id}/retract"),
            &[("_csrf", &reader_csrf)]
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    let (_, _, story_after_retract) = get(&app, &mut reader, "/stories/night-ferries").await;
    assert!(story_after_retract.contains("[Comment retracted by its author.]"));

    // Clara posts a new comment; Samira reports it; Clara cannot moderate it; Editor Maren hides it!
    assert_eq!(
        post_form(
            &app,
            &mut clara,
            "/stories/night-ferries/comments",
            &[
                ("_csrf", &clara_csrf),
                ("body", "Off-topic spam link test.")
            ],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    let all_comments = Comment::all().exec(&mut db).await.unwrap();
    let second_comment = all_comments.iter().find(|c| c.id != comment_id).unwrap();
    let second_id = second_comment.id;

    assert_eq!(
        post_form(
            &app,
            &mut reader,
            &format!("/comments/{second_id}/report"),
            &[("_csrf", &reader_csrf), ("reason", "Off-topic spam")],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    // Writer cannot moderate.
    assert_eq!(
        post_form(
            &app,
            &mut clara,
            &format!("/comments/{second_id}/moderate"),
            &[
                ("_csrf", &clara_csrf),
                ("decision", "hide"),
                ("note", "nope")
            ],
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    // Editor sees reported comment on /desk and hides it.
    let (_, _, desk_html) = get(&app, &mut editor, "/desk").await;
    assert!(desk_html.contains("Off-topic spam"));
    assert_eq!(
        post_form(
            &app,
            &mut editor,
            &format!("/comments/{second_id}/moderate"),
            &[
                ("_csrf", &ed_csrf),
                ("decision", "hide"),
                ("note", "Violates guidelines")
            ],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    let (_, _, story_after_mod) = get(&app, &mut reader, "/stories/night-ferries").await;
    assert!(
        story_after_mod.contains("[Comment hidden by editorial moderation: Violates guidelines.]")
    );
    assert!(!story_after_mod.contains("Off-topic spam link test."));
}

#[tokio::test]
async fn newsletter_opt_in_unsubscribe_recheck_and_duplicate_delivery_idempotency() {
    let start: Timestamp = "2026-12-14T12:00:00Z".parse().unwrap();
    let clock = TestClock::new(start);
    let app = test_gazette(clock.clone()).open().await.unwrap();
    seed_demo_with_db(app.db(), Profile::Test).await.unwrap();

    // 1. Guest subscribes `newsub@gazette.test` via newsletter form.
    let mut guest = CookieJar::default();
    let (_, _, nl_html) = get(&app, &mut guest, "/newsletter").await;
    let g_csrf = extract_hidden_value(&nl_html, "_csrf");
    assert_eq!(
        post_form(
            &app,
            &mut guest,
            "/newsletter/subscribe",
            &[("_csrf", &g_csrf), ("email", "newsub@gazette.test")],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    drain_jobs(&app).await;

    // Inspect local mail_outbox for confirmation link.
    let mut db = app.db();
    let confirm_mail = OutboxMail::filter(
        OutboxMail::fields()
            .recipient_email()
            .eq("newsub@gazette.test"),
    )
    .first()
    .exec(&mut db)
    .await
    .unwrap()
    .expect("confirmation email must exist in mail_outbox");
    assert_eq!(confirm_mail.kind, MailKind::Confirmation);
    let confirm_path = confirm_mail
        .body_text
        .lines()
        .find(|l| l.contains("/newsletter/confirm/"))
        .unwrap()
        .trim()
        .strip_prefix(ORIGIN)
        .unwrap()
        .to_owned();

    // GET confirmation page is safe (does NOT confirm subscriber yet).
    let (st, _, conf_page) = get(&app, &mut guest, &confirm_path).await;
    assert_eq!(st, StatusCode::OK);
    let sub_before = Subscriber::filter(Subscriber::fields().email().eq("newsub@gazette.test"))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sub_before.status, SubscriberStatus::Pending);

    // POST confirmation form confirms subscriber.
    let conf_csrf = extract_hidden_value(&conf_page, "_csrf");
    assert_eq!(
        post_form(&app, &mut guest, &confirm_path, &[("_csrf", &conf_csrf)])
            .await
            .0,
        StatusCode::SEE_OTHER
    );
    let sub_after = Subscriber::filter(Subscriber::fields().email().eq("newsub@gazette.test"))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sub_after.status, SubscriberStatus::Confirmed);

    // 2. Editor publishes a brand-new story immediately -> drains jobs -> both confirmed subscribers get 1 mail each!
    let mut editor = login_as(&app, EDITOR_MAREN_EMAIL, DEMO_PASSWORD).await;
    let ed_csrf = session_csrf(&app, &mut editor, "/desk/stories/new").await;
    assert_eq!(
        post_form(
            &app,
            &mut editor,
            "/desk/stories",
            &[
                ("_csrf", &ed_csrf),
                ("title", "Bridge Signals at Dusk"),
                ("slug", "bridge-signals"),
                ("summary", "Semaphore lights along the river freight span."),
                ("topics_csv", "cities"),
                ("cover_motif", "archipelago"),
                (
                    "sections_text",
                    "## Signals\nEach lock keeper logs every towboat horn."
                ),
            ],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    let (_, _, ed_html) = get(&app, &mut editor, "/desk/stories/bridge-signals/edit").await;
    let v1 = extract_hidden_value(&ed_html, "expected_version");
    let rev1 = extract_hidden_value(&ed_html, "revision_id");
    assert_eq!(
        post_form(
            &app,
            &mut editor,
            "/desk/stories/bridge-signals/submit",
            &[
                ("_csrf", &ed_csrf),
                ("expected_version", &v1),
                ("revision_id", &rev1)
            ]
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    let (_, _, ed_sub) = get(&app, &mut editor, "/desk/stories/bridge-signals/edit").await;
    let v2 = extract_hidden_value(&ed_sub, "expected_version");
    assert_eq!(
        post_form(
            &app,
            &mut editor,
            "/desk/stories/bridge-signals/publish",
            &[
                ("_csrf", &ed_csrf),
                ("expected_version", &v2),
                ("revision_id", &rev1)
            ]
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    drain_jobs(&app).await;

    let story = Story::filter(Story::fields().slug().eq("bridge-signals"))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    let issue_mails: Vec<_> = OutboxMail::all()
        .exec(&mut db)
        .await
        .unwrap()
        .into_iter()
        .filter(|m| m.kind == MailKind::StoryIssue && m.story_id == Some(story.id))
        .collect();
    assert_eq!(
        issue_mails.len(),
        2,
        "both confirmed subscribers get 1 email"
    );

    // 3. Duplicate delivery idempotency: enqueue a duplicate DeliverStoryEmail and run worker again.
    {
        let producer = cadre::JobProducer::new(app.jobs().clone());
        let mut tx = db.begin().await.unwrap();
        producer
            .enqueue_in(
                &mut tx,
                DeliverStoryEmail {
                    story_id: story.id,
                    revision_id: story.live_revision_id.unwrap(),
                    subscriber_id: sub_after.id,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    drain_jobs(&app).await;
    let issue_mails_after_dup: Vec<_> = OutboxMail::all()
        .exec(&mut db)
        .await
        .unwrap()
        .into_iter()
        .filter(|m| m.kind == MailKind::StoryIssue && m.story_id == Some(story.id))
        .collect();
    assert_eq!(
        issue_mails_after_dup.len(),
        2,
        "duplicate job delivery must NOT create a duplicate email"
    );

    // 4. Unsubscribe via the revocable link + confirm form in the delivered issue email!
    let newsub_mail = issue_mails_after_dup
        .iter()
        .find(|m| m.recipient_email == "newsub@gazette.test")
        .unwrap();
    let unsub_path = newsub_mail
        .body_text
        .lines()
        .find(|l| l.contains("/newsletter/unsubscribe/"))
        .unwrap()
        .split("Unsubscribe: ")
        .nth(1)
        .unwrap()
        .trim()
        .strip_prefix(ORIGIN)
        .unwrap()
        .to_owned();

    // GET unsubscribe confirm form is safe (does not mutate yet).
    let (st, _, unsub_html) = get(&app, &mut guest, &unsub_path).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        Subscriber::filter(Subscriber::fields().id().eq(sub_after.id))
            .first()
            .exec(&mut db)
            .await
            .unwrap()
            .unwrap()
            .status,
        SubscriberStatus::Confirmed
    );

    // POST confirm unsubscribe -> unsubscribes AND revokes link.
    let unsub_csrf = extract_hidden_value(&unsub_html, "_csrf");
    assert_eq!(
        post_form(&app, &mut guest, &unsub_path, &[("_csrf", &unsub_csrf)])
            .await
            .0,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        Subscriber::filter(Subscriber::fields().id().eq(sub_after.id))
            .first()
            .exec(&mut db)
            .await
            .unwrap()
            .unwrap()
            .status,
        SubscriberStatus::Unsubscribed
    );
    // Reusing the revoked unsubscribe link returns 410 Gone.
    assert_eq!(get(&app, &mut guest, &unsub_path).await.0, StatusCode::GONE);

    // 5. Recheck unsubscribe on queued delivery: enqueue DeliverStoryEmail for an unsubscribed reader -> 0 new emails!
    let other_story = Story::filter(Story::fields().slug().eq("small-foundries"))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    {
        let producer = cadre::JobProducer::new(app.jobs().clone());
        let mut tx = db.begin().await.unwrap();
        producer
            .enqueue_in(
                &mut tx,
                DeliverStoryEmail {
                    story_id: other_story.id,
                    revision_id: other_story.live_revision_id.unwrap(),
                    subscriber_id: sub_after.id,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    drain_jobs(&app).await;
    let mails_for_other: Vec<_> = OutboxMail::all()
        .exec(&mut db)
        .await
        .unwrap()
        .into_iter()
        .filter(|m| m.story_id == Some(other_story.id))
        .collect();
    assert!(
        mails_for_other.is_empty(),
        "unsubscribed reader must be skipped at delivery time"
    );

    // Editor can inspect the local outbox page.
    let (st, _, outbox_html) = get(&app, &mut editor, "/desk/outbox").await;
    assert_eq!(st, StatusCode::OK);
    assert!(outbox_html.contains("Bridge Signals at Dusk"));
}

#[tokio::test]
async fn ambiguous_dst_schedule_rejected_and_withdraw_hides_everywhere() {
    let start: Timestamp = "2026-01-15T12:00:00Z".parse().unwrap();
    let clock = TestClock::new(start);
    let app = test_gazette(clock).open().await.unwrap();
    seed_demo_with_db(app.db(), Profile::Test).await.unwrap();

    let mut editor = login_as(&app, EDITOR_MAREN_EMAIL, DEMO_PASSWORD).await;
    let (_, _, ed_html) = get(
        &app,
        &mut editor,
        "/desk/stories/municipal-bell-towers/edit",
    )
    .await;
    let csrf = extract_hidden_value(&ed_html, "_csrf");
    let v1 = extract_hidden_value(&ed_html, "expected_version");
    let rev1 = extract_hidden_value(&ed_html, "revision_id");

    // Submit & approve draft so we can test schedule validation.
    assert_eq!(
        post_form(
            &app,
            &mut editor,
            "/desk/stories/municipal-bell-towers/submit",
            &[
                ("_csrf", &csrf),
                ("expected_version", &v1),
                ("revision_id", &rev1)
            ]
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    let (_, _, h2) = get(
        &app,
        &mut editor,
        "/desk/stories/municipal-bell-towers/edit",
    )
    .await;
    let v2 = extract_hidden_value(&h2, "expected_version");
    assert_eq!(
        post_form(
            &app,
            &mut editor,
            "/desk/stories/municipal-bell-towers/approve",
            &[
                ("_csrf", &csrf),
                ("expected_version", &v2),
                ("revision_id", &rev1)
            ]
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    let (_, _, h3) = get(
        &app,
        &mut editor,
        "/desk/stories/municipal-bell-towers/edit",
    )
    .await;
    let v3 = extract_hidden_value(&h3, "expected_version");

    // Spring-forward nonexistent time (2026-03-08 02:30 America/New_York) -> 422.
    let (st_gap, _, body_gap) = post_form(
        &app,
        &mut editor,
        "/desk/stories/municipal-bell-towers/schedule",
        &[
            ("_csrf", &csrf),
            ("expected_version", &v3),
            ("revision_id", &rev1),
            ("scheduled_local", "2026-03-08T02:30"),
            ("timezone", "America/New_York"),
        ],
    )
    .await;
    assert_eq!(st_gap, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body_gap.contains("daylight saving"));

    // Fall-back ambiguous time (2026-11-01 01:30 America/New_York) -> 422.
    let (st_fold, _, body_fold) = post_form(
        &app,
        &mut editor,
        "/desk/stories/municipal-bell-towers/schedule",
        &[
            ("_csrf", &csrf),
            ("expected_version", &v3),
            ("revision_id", &rev1),
            ("scheduled_local", "2026-11-01T01:30"),
            ("timezone", "America/New_York"),
        ],
    )
    .await;
    assert_eq!(st_fold, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body_fold.contains("daylight saving"));

    // Withdraw a live story (`small-foundries`) -> immediately gone everywhere!
    let (_, _, sf_html) = get(&app, &mut editor, "/desk/stories/small-foundries/edit").await;
    let sf_v = extract_hidden_value(&sf_html, "expected_version");
    assert_eq!(
        post_form(
            &app,
            &mut editor,
            "/desk/stories/small-foundries/withdraw",
            &[
                ("_csrf", &csrf),
                ("expected_version", &sf_v),
                ("note", "Editorial withdrawal")
            ],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );

    let mut guest = CookieJar::default();
    assert_eq!(
        get(&app, &mut guest, "/stories/small-foundries").await.0,
        StatusCode::NOT_FOUND
    );
    for path in [
        "/",
        "/topics/craft",
        "/authors/tomas-lind",
        "/collections/public-works",
        "/search?q=Cast+Iron",
        "/feed.xml",
    ] {
        let (_, _, body) = get(&app, &mut guest, path).await;
        assert!(
            !body.contains("Small Foundries and the Second Life of Cast Iron"),
            "withdrawn story leaked in {path}"
        );
    }
}

#[tokio::test]
async fn editorial_state_persists_across_process_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("gazette_restart.db");
    let start: Timestamp = "2026-12-14T12:00:00Z".parse().unwrap();

    // First process lifecycle: seed and publish a new story.
    {
        let app = test_gazette(TestClock::new(start))
            .database_at::<PrimaryDb>(&db_path)
            .open()
            .await
            .unwrap();
        seed_demo_with_db(app.db(), Profile::Test).await.unwrap();

        let mut editor = login_as(&app, EDITOR_MAREN_EMAIL, DEMO_PASSWORD).await;
        let csrf = session_csrf(&app, &mut editor, "/desk/stories/new").await;
        assert_eq!(
            post_form(
                &app,
                &mut editor,
                "/desk/stories",
                &[
                    ("_csrf", &csrf),
                    ("title", "Persisted Print Edition"),
                    ("slug", "persisted-edition"),
                    ("summary", "Must survive full runtime shutdown and restart."),
                    ("topics_csv", "culture"),
                    ("cover_motif", "ledger"),
                    ("sections_text", "## Durability\nStored strictly in SQLite."),
                ],
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        let (_, _, ed_html) = get(&app, &mut editor, "/desk/stories/persisted-edition/edit").await;
        let v1 = extract_hidden_value(&ed_html, "expected_version");
        let rev1 = extract_hidden_value(&ed_html, "revision_id");
        assert_eq!(
            post_form(
                &app,
                &mut editor,
                "/desk/stories/persisted-edition/submit",
                &[
                    ("_csrf", &csrf),
                    ("expected_version", &v1),
                    ("revision_id", &rev1)
                ]
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        let (_, _, ed_sub) = get(&app, &mut editor, "/desk/stories/persisted-edition/edit").await;
        let v2 = extract_hidden_value(&ed_sub, "expected_version");
        assert_eq!(
            post_form(
                &app,
                &mut editor,
                "/desk/stories/persisted-edition/publish",
                &[
                    ("_csrf", &csrf),
                    ("expected_version", &v2),
                    ("revision_id", &rev1)
                ]
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
    }

    // Second process lifecycle: reopen same SQLite file cleanly.
    {
        let app = test_gazette(TestClock::new(start))
            .database_at::<PrimaryDb>(&db_path)
            .open()
            .await
            .unwrap();
        let mut guest = CookieJar::default();
        let (st, _, html) = get(&app, &mut guest, "/stories/persisted-edition").await;
        assert_eq!(st, StatusCode::OK);
        assert!(html.contains("Persisted Print Edition"));
        let mut db = app.db();
        let revs = StoryRevision::all().exec(&mut db).await.unwrap();
        assert!(
            revs.iter()
                .any(|r| r.title == "Persisted Print Edition"
                    && r.status == RevisionStatus::Published)
        );
    }
}

#[tokio::test]
async fn collections_featured_toggle_paginated_search_and_routes_verified() {
    let start: Timestamp = "2026-12-14T12:00:00Z".parse().unwrap();
    let clock = TestClock::new(start);
    let app = test_gazette(clock).open().await.unwrap();
    seed_demo_with_db(app.db(), Profile::Test).await.unwrap();

    // RouteSet::new(&r.root) automatically verifies every endpoint on the AppRoutes instance
    // built by bind_routes; confirm the router holds all 51 declared routes.
    assert_eq!(app.router().routes().count(), 51);

    let mut editor = login_as(&app, EDITOR_MAREN_EMAIL, DEMO_PASSWORD).await;
    let csrf = session_csrf(&app, &mut editor, "/desk/collections").await;

    // Create a new collection and attach a published story to it.
    assert_eq!(
        post_form(
            &app,
            &mut editor,
            "/desk/collections",
            &[
                ("_csrf", &csrf),
                ("title", "Winter Harbors"),
                ("slug", "winter-harbors"),
                (
                    "description",
                    "Dispatches from cold-water docks and coastal stations."
                ),
                ("is_featured", "true"),
            ],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );

    let mut db = app.db();
    let obs = Story::filter(Story::fields().slug().eq("vanishing-observatories"))
        .first()
        .exec(&mut db)
        .await
        .unwrap()
        .unwrap();
    let obs_id = obs.id.to_string();
    assert_eq!(
        post_form(
            &app,
            &mut editor,
            "/desk/collections/winter-harbors/items",
            &[("_csrf", &csrf), ("story_id", &obs_id), ("position", "1")],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );

    let mut guest = CookieJar::default();
    let (st, _, col_html) = get(&app, &mut guest, "/collections/winter-harbors").await;
    assert_eq!(st, StatusCode::OK);
    assert!(col_html.contains("Mapping the Vanishing Coastal Observatories"));

    // Toggle featured cover story to `vanishing-observatories`.
    let (_, _, ed_obs) = get(
        &app,
        &mut editor,
        "/desk/stories/vanishing-observatories/edit",
    )
    .await;
    let v_obs = extract_hidden_value(&ed_obs, "expected_version");
    assert_eq!(
        post_form(
            &app,
            &mut editor,
            "/desk/stories/vanishing-observatories/feature",
            &[("_csrf", &csrf), ("expected_version", &v_obs)],
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    let (_, _, home_html) = get(&app, &mut guest, "/").await;
    // Cover story heading is now `vanishing-observatories`.
    let cover_idx = home_html.find("id=\"cover-story-heading\"").unwrap();
    let cover_slice = &home_html[cover_idx..cover_idx + 260];
    assert!(cover_slice.contains("Mapping the Vanishing Coastal Observatories"));

    // Publish 3 additional stories so total published > 6 and search paginates across 2 pages.
    for i in 1..=3 {
        let slug = format!("archive-piece-{i}");
        let title = format!("Archive Piece Number {i}");
        assert_eq!(
            post_form(
                &app,
                &mut editor,
                "/desk/stories",
                &[
                    ("_csrf", &csrf),
                    ("title", &title),
                    ("slug", &slug),
                    (
                        "summary",
                        "Additional published piece to verify search pagination."
                    ),
                    ("topics_csv", "culture"),
                    ("cover_motif", "ledger"),
                    (
                        "sections_text",
                        "## Notes\nPagination body text for published archive."
                    ),
                ],
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        let (_, _, h) = get(&app, &mut editor, &format!("/desk/stories/{slug}/edit")).await;
        let v = extract_hidden_value(&h, "expected_version");
        let rid = extract_hidden_value(&h, "revision_id");
        assert_eq!(
            post_form(
                &app,
                &mut editor,
                &format!("/desk/stories/{slug}/submit"),
                &[
                    ("_csrf", &csrf),
                    ("expected_version", &v),
                    ("revision_id", &rid)
                ]
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        let (_, _, h2) = get(&app, &mut editor, &format!("/desk/stories/{slug}/edit")).await;
        let v2 = extract_hidden_value(&h2, "expected_version");
        assert_eq!(
            post_form(
                &app,
                &mut editor,
                &format!("/desk/stories/{slug}/publish"),
                &[
                    ("_csrf", &csrf),
                    ("expected_version", &v2),
                    ("revision_id", &rid)
                ]
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
    }

    let (st1, _, page1) = get(&app, &mut guest, "/search?page=1").await;
    assert_eq!(st1, StatusCode::OK);
    assert!(page1.contains("Page 1 of 2"));
    assert!(page1.contains("rel=\"next\""));
    let (st2, _, page2) = get(&app, &mut guest, "/search?page=2").await;
    assert_eq!(st2, StatusCode::OK);
    assert!(page2.contains("Page 2 of 2"));
    assert!(page2.contains("rel=\"prev\""));
}

#[tokio::test]
async fn signup_validation_restores_safe_fields_once_without_the_password() {
    let clock = TestClock::new("2026-12-14T12:00:00Z".parse().unwrap());
    let app = test_gazette(clock).open().await.unwrap();
    let mut guest = CookieJar::default();
    let csrf = session_csrf(&app, &mut guest, "/signup").await;
    let (status, headers, _) = post_form(
        &app,
        &mut guest,
        "/signup",
        &[
            ("_csrf", &csrf),
            ("name", "Luca"),
            ("email", "luca@gazette.test"),
            ("password", "short7"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/signup");
    let (_, _, page) = get(&app, &mut guest, "/signup").await;
    assert!(page.contains("luca@gazette.test") && page.contains("Luca"));
    assert!(!page.contains("short7"));
    let (_, _, fresh) = get(&app, &mut guest, "/signup").await;
    assert!(!fresh.contains("luca@gazette.test"));
}
