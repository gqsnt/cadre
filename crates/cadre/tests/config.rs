use std::{cell::RefCell, fs, path::PathBuf, time::Duration};

use cadre::{
    Access, AuthBackend, BindingFormatExt, BindingPolicyExt, ConfigDocument, ConfigSection, Cx,
    DatabaseConfig, DefaultQueue, Format, Get, Guard, GuestCsrfExt, HstsPolicy, Profile, Queue,
    QueueConfig, ResolvedConfig, Result, RouteUrl, Runtime, Scope, Secret, SignedUrlConfig,
    SystemClock, TestClock, WorkerConfig,
    auth::Auth as StaticAuth,
    auth::{
        BearerHash, BearerRecord, NewSession, RotateOutcome, SessionRecord, sign_url,
        verify_signed_request,
    },
    jiff::{SignedDuration, Timestamp},
    toasty::Db as RawDb,
    topcoat::{
        router::{Body, Method, StatusCode, header, request::Request, response::Response},
        session::TokenHash,
    },
    with_framework_models,
};
use serde::Deserialize;

const MASTER: &str = "0123456789abcdef0123456789abcdef";
const PRODUCTION: &str = r#"
[secrets]
master_key = "${secret:master}"
"#;

fn load(base: &str, secrets: &str) -> ResolvedConfig {
    ResolvedConfig::from_toml_str_with_env(base, secrets, |_| None).unwrap()
}

#[test]
fn three_layers_deep_merge_and_explicit_file_override() {
    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let mut random = [0; 8];
    getrandom::fill(&mut random).unwrap();
    let dir = Scratch(
        std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(hex::encode(random)),
    );
    fs::create_dir_all(&dir.0).unwrap();
    let base = dir.0.join("cadre.toml");
    fs::write(
        &base,
        r#"
profile = "development"
[database]
auto_schema = true
[server]
bind = "127.0.0.1:8080"
public_origin = "http://localhost:8080"
"#,
    )
    .unwrap();
    fs::write(
        dir.0.join("cadre.development.toml"),
        r#"
[server]
bind = "127.0.0.1:9090"
[database]
url = "${secret:connections.main}"
"#,
    )
    .unwrap();
    fs::write(
        dir.0.join("cadre.secrets.toml"),
        "[connections]\nmain = 'database-from-file'",
    )
    .unwrap();
    let config = ResolvedConfig::load_from_dir(&dir.0).unwrap();
    assert_eq!(config.profile(), Profile::Development);
    assert_eq!(config.server().bind, "127.0.0.1:9090");
    assert_eq!(
        config.server().public_origin.as_deref(),
        Some("http://localhost:8080")
    );
    assert!(config.database().auto_schema);
    assert_eq!(
        config.database().url.as_ref().unwrap().expose(),
        "database-from-file"
    );

    let override_path = dir.0.join("override.toml");
    fs::write(
        &override_path,
        "[connections]\nmain = 'database-from-override'",
    )
    .unwrap();
    let config = ResolvedConfig::load_files(&base, Some(&override_path)).unwrap();
    assert_eq!(
        config.database().url.as_ref().unwrap().expose(),
        "database-from-override"
    );
}

#[test]
fn environment_fallback_and_file_precedence() {
    let base = format!(
        r#"{PRODUCTION}
[database]
url = "${{secret:db.main-password}}"
"#
    );
    let config = ResolvedConfig::from_toml_str_with_env(
        &base,
        format!("master = '{MASTER}'").as_str(),
        |name| match name {
            "CADRE_SECRET_DB__MAIN_PASSWORD" => Some("database-from-ci".into()),
            "CADRE_SECRET_MASTER" => panic!("a file value takes precedence"),
            _ => None,
        },
    )
    .unwrap();
    assert_eq!(
        config.database().url.as_ref().unwrap().expose(),
        "database-from-ci"
    );
}

#[test]
fn missing_and_malformed_references_name_the_destination() {
    for (reference, problem) in [
        ("${secret:db.password}", "missing secret"),
        ("${secret:db..password}", "malformed secret reference"),
        ("prefix:${secret:db.password}", "malformed secret reference"),
    ] {
        let config = format!("profile = 'test'\n[database]\nurl = '{reference}'");
        let error = ResolvedConfig::from_toml_str_with_env(&config, None, |_| None).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("database.url"), "{message}");
        assert!(message.contains(problem), "{message}");
    }
}

#[test]
fn production_rejects_literal_built_in_secrets() {
    let error = ResolvedConfig::from_toml_str_with_env(
        &format!("{PRODUCTION}\n[database]\nurl = 'sensitive-database-url'"),
        format!("master = '{MASTER}'").as_str(),
        |_| None,
    )
    .unwrap_err();
    assert!(error.to_string().contains("database.url"));
    assert!(!format!("{error} {error:?}").contains("sensitive-database-url"));
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mail {
    tokens: Vec<Secret<String>>,
}

impl ConfigSection for Mail {
    const PATH: &'static str = "app.mail";
}

#[test]
fn production_checks_optional_and_required_sections_at_exact_paths() {
    let secrets = format!("master = '{MASTER}'\nmail = 'resolved-token'");
    let config = load(PRODUCTION, &secrets);
    assert!(config.optional::<Mail>().unwrap().is_none());
    assert!(
        config
            .require::<Mail>()
            .unwrap_err()
            .to_string()
            .contains(Mail::PATH)
    );

    let base = format!(
        r#"{PRODUCTION}
[app.mail]
tokens = ["${{secret:mail}}", "literal-token"]
"#
    );
    let config = load(&base, &secrets);
    let error = config.optional::<Mail>().unwrap_err();
    assert!(error.to_string().contains("app.mail.tokens[1]"));
    assert!(!format!("{config:?} {error:?}").contains("literal-token"));
    assert!(!format!("{config:?} {error:?}").contains("resolved-token"));

    let config = load(&base.replace("literal-token", "${secret:mail}"), &secrets);
    let section = config.require::<Mail>().unwrap();
    assert_eq!(section.tokens[1].expose(), "resolved-token");
}

#[test]
fn production_cannot_bypass_checks_through_serde_buffering() {
    #[derive(Debug, Deserialize)]
    #[serde(untagged)]
    enum Buffered {
        Mail(Mail),
    }

    impl ConfigSection for Buffered {
        const PATH: &'static str = Mail::PATH;
    }

    let mail = "[app.mail]\ntokens = ['literal-token']";
    let config = load(
        &format!("{PRODUCTION}\n{mail}"),
        &format!("master = '{MASTER}'"),
    );
    assert!(config.require::<Buffered>().is_err());

    let config = load(&format!("profile = 'test'\n{mail}"), "");
    let Buffered::Mail(section) = config.require::<Buffered>().unwrap();
    assert_eq!(section.tokens[0].expose(), "literal-token");
}

#[test]
fn singular_and_named_database_or_queue_settings_conflict() {
    for (singular, plural) in [
        ("database", "databases.main"),
        ("queue", "jobs.queues.default"),
    ] {
        let source = format!("profile = 'test'\n[{singular}]\n[{plural}]");
        let error = ResolvedConfig::from_toml_str_with_env(&source, None, |_| None)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(singular) && error.contains("cannot be combined"),
            "{error}"
        );
    }
}

#[test]
fn production_sections_deserialize_unit_enums_and_check_secrets() {
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Transport {
        Smtp,
        Http,
    }

    #[derive(Debug, Deserialize)]
    struct MailTransport {
        transport: Transport,
        token: Secret<String>,
    }

    impl ConfigSection for MailTransport {
        const PATH: &'static str = "services.mail";
    }

    let secrets = format!("master = '{MASTER}'\nmail = 'resolved-token'");
    let base =
        format!("{PRODUCTION}\n[services.mail]\ntransport = 'smtp'\ntoken = '${{secret:mail}}'");
    let section = load(&base, &secrets).require::<MailTransport>().unwrap();
    assert_eq!(section.transport, Transport::Smtp);
    assert_eq!(section.token.expose(), "resolved-token");

    let base = base.replace("${secret:mail}", "literal-token");
    let error = load(&base, &secrets)
        .require::<MailTransport>()
        .unwrap_err();
    assert!(error.to_string().contains("services.mail.token"));
    assert!(!format!("{error} {error:?}").contains("literal-token"));
}

#[test]
fn unknown_fields_and_production_auto_schema_are_rejected() {
    for source in ["typo = true", "[database]\nauto_shema = true"] {
        let error = ResolvedConfig::from_toml_str_with_env(
            &format!("profile = 'test'\n{source}"),
            None,
            |_| None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("unknown field"));
    }

    let error = ResolvedConfig::from_toml_str_with_env(
        &format!("{PRODUCTION}\n[database]\nauto_schema = true"),
        format!("master = '{MASTER}'").as_str(),
        |_| None,
    )
    .unwrap_err();
    assert!(error.to_string().contains("database.auto_schema"));

    let missing = ResolvedConfig::from_toml_str_with_env("", None, |_| None).unwrap_err();
    assert!(missing.to_string().contains("secrets.master_key"));
}

#[derive(Debug, Deserialize)]
struct ScopedMailer {
    token: Secret<String>,
}

impl ConfigSection for ScopedMailer {
    const PATH: &'static str = "services.mailer";
}

#[test]
fn production_document_resolves_only_the_requested_secrets() {
    let source = r#"
[databases.main]
url = "${secret:db.main}"
[databases.analytics]
url = "${secret:db.analytics}"
[secrets]
master_key = "${secret:master}"
[services.mailer]
token = "${secret:mail}"
"#;
    let lookups = RefCell::new(Vec::new());
    let document =
        ConfigDocument::from_toml_str_with_env(source, "[db]\nmain = 'main-db-url'", |name| {
            match name {
                "CADRE_PROFILE" => None,
                _ => {
                    lookups.borrow_mut().push(name.to_owned());
                    (name == "CADRE_SECRET_DB__ANALYTICS").then(|| "analytics-db-url".to_owned())
                }
            }
        })
        .unwrap();

    assert_eq!(document.profile(), Profile::Production);
    assert_eq!(document.database_names().unwrap(), ["analytics", "main"]);
    assert!(lookups.borrow().is_empty());
    assert_eq!(
        document.database("main").unwrap().url.unwrap().expose(),
        "main-db-url"
    );
    assert!(lookups.borrow().is_empty());
    let analytics = document.database("analytics").unwrap();
    assert!(analytics.path.is_none());
    assert_eq!(analytics.url.unwrap().expose(), "analytics-db-url");
    assert_eq!(*lookups.borrow(), ["CADRE_SECRET_DB__ANALYTICS"]);

    let error = document.require::<ScopedMailer>().unwrap_err();
    assert!(error.to_string().contains("services.mailer.token"));
    assert!(error.to_string().contains("missing secret"));
    let error = document.derived_keys().unwrap_err();
    assert!(error.to_string().contains("secrets.master_key"));
    assert!(error.to_string().contains("missing secret"));
    assert!(document.into_config().is_err());
    let document =
        ConfigDocument::from_toml_str_with_env(source, "mail = 'resolved-token'", |_| None)
            .unwrap();
    assert_eq!(
        document.require::<ScopedMailer>().unwrap().token.expose(),
        "resolved-token"
    );

    let source = source
        .replace("${secret:master}", "literal-master")
        .replace("${secret:mail}", "literal-token");
    let document = ConfigDocument::from_toml_str_with_env(&source, None, |_| None).unwrap();
    let mail_error = document.require::<ScopedMailer>().unwrap_err();
    let key_error = document.derived_keys().unwrap_err();
    for (error, path) in [
        (mail_error, "services.mailer.token"),
        (key_error, "secrets.master_key"),
    ] {
        assert!(error.to_string().contains(path));
        assert!(error.to_string().contains("must use a secret reference"));
        assert!(!format!("{error} {error:?}").contains("literal-"));
    }
}

#[test]
fn scoped_database_checks_production_rules_and_supports_the_legacy_name() {
    let source = "[database]\nauto_schema = true";
    let document = ConfigDocument::from_toml_str_with_env(source, None, |_| None).unwrap();
    assert_eq!(document.database_names().unwrap(), ["main"]);
    assert!(document.optional::<ScopedMailer>().unwrap().is_none());
    assert!(
        document
            .derived_keys()
            .unwrap_err()
            .to_string()
            .contains("secrets.master_key")
    );
    let error = document.database("main").unwrap_err().to_string();
    assert!(error.contains("database.auto_schema") && error.contains("Production"));

    let source = r#"
[databases.main]
memory = true
[databases.analytics]
url = "literal-url"
"#;
    let document = ConfigDocument::from_toml_str_with_env(source, None, |_| None).unwrap();
    assert!(document.database("main").unwrap().memory);
    let error = document.database("analytics").unwrap_err();
    assert!(error.to_string().contains("databases.analytics.url"));
    assert!(!format!("{error} {error:?}").contains("literal-url"));
}

#[test]
fn unknown_field_diagnostics_include_the_path_without_the_value() {
    let error = ResolvedConfig::from_toml_str_with_env(
        "profile = 'test'\n[databases.analytics]\nauto_shema = 'private-value'",
        None,
        |_| None,
    )
    .unwrap_err();
    assert!(error.to_string().contains("databases.analytics.auto_shema"));
    assert!(!format!("{error} {error:?}").contains("private-value"));
}

#[test]
fn queue_backoff_applies_overrides_and_validates_effective_durations() {
    let config = load(
        r#"
profile = "test"
[jobs.queues.mail]
backoff_base_secs = 2
backoff_max_secs = 12
[jobs.queues.default]
backoff_max_secs = 15
"#,
        "",
    );
    let mail = &config.jobs().queues["mail"];
    assert_eq!(mail.backoff_base_secs, Some(2));
    assert_eq!(mail.backoff_max_secs, Some(12));
    let backoff = mail.to_worker_config("mail").unwrap().backoff;
    assert_eq!(backoff.base, SignedDuration::from_secs(2));
    assert_eq!(backoff.max, SignedDuration::from_secs(12));
    let backoff = config.jobs().queues["default"]
        .to_worker_config("default")
        .unwrap()
        .backoff;
    assert_eq!(backoff.base, WorkerConfig::default().backoff.base);
    assert_eq!(backoff.max, SignedDuration::from_secs(15));

    for (base, max, field) in [
        (Some(0), None, "backoff_base_secs"),
        (None, Some(0), "backoff_max_secs"),
        (Some(u64::MAX), None, "backoff_base_secs"),
        (Some(13), Some(12), "backoff_base_secs"),
        (Some(301), None, "backoff_base_secs"),
    ] {
        let config = QueueConfig {
            backoff_base_secs: base,
            backoff_max_secs: max,
            ..QueueConfig::default()
        };
        let error = config.to_worker_config("mail").unwrap_err().to_string();
        assert!(
            error.contains(&format!("jobs.queues.mail.{field}")),
            "{error}"
        );
    }
}

#[test]
fn hkdf_key_separation_and_signed_url_rotation() {
    let previous_master = hex::encode([42; 32]);
    let old = load(
        &format!("profile = 'test'\n[secrets]\nkey_id = 'old'\nmaster_key = '{previous_master}'"),
        "",
    );
    let rotated = load(
        &format!(
            "profile = 'test'\n[secrets]\nkey_id = 'new'\nmaster_key = '{MASTER}'\n\
             [secrets.previous_keys]\nold = '{previous_master}'"
        ),
        "",
    );
    let keys = rotated.derived_keys();
    assert_ne!(keys.cursor_key.expose(), keys.flash_key.expose());
    assert_eq!(
        keys.cursor_key,
        load(
            &format!("profile = 'test'\n[secrets]\nmaster_key = '{MASTER}'"),
            ""
        )
        .derived_keys()
        .cursor_key,
    );
    assert_ne!(
        ResolvedConfig::test().derived_keys().cursor_key,
        ResolvedConfig::test().derived_keys().cursor_key,
    );

    let ttl = SignedDuration::from_secs(30);
    let old = SignedUrlConfig::new("app", old.derived_keys().signed_url_keys.clone(), ttl).unwrap();
    let current = SignedUrlConfig::new("app", keys.signed_url_keys.clone(), ttl).unwrap();
    let old_link = sign_url(&old, &SystemClock, Method::GET, "leaf", "/files", ttl).unwrap();
    let new_link = sign_url(&current, &SystemClock, Method::GET, "leaf", "/files", ttl).unwrap();

    assert!(old_link.to_string().contains("kid=old"));
    assert!(new_link.to_string().contains("kid=new"));
    verify_signed_request(
        &current,
        &SystemClock,
        Method::GET,
        "leaf",
        old_link.to_string().as_str(),
    )
    .unwrap();
    assert!(
        verify_signed_request(
            &old,
            &SystemClock,
            Method::GET,
            "leaf",
            new_link.to_string().as_str()
        )
        .is_err()
    );
}

#[test]
fn plain_toml_secret_deserialization_remains_transparent() {
    #[derive(Deserialize)]
    struct Plain {
        value: Secret<String>,
    }
    let plain: Plain = toml::from_str("value = 'plain-value'").unwrap();
    assert_eq!(plain.value.expose(), "plain-value");
}

#[test]
fn named_databases_and_queues_load_with_typed_settings() {
    let base = r#"
[app]
name = "reports"
profile = "development"
public_origin = "https://reports.test"
[server]
public_origin = "https://legacy.test"
hsts_max_age_secs = 86400
hsts_include_subdomains = true
[databases.main]
memory = true
[databases.analytics]
path = "analytics.db"
max_pool_size = 8
table_name_prefix = "stats_"
auto_schema = true
[jobs.queues.default]
[jobs.queues.mail]
concurrency = 2
lease_duration_secs = 60
renew_interval_secs = 15
poll_interval_ms = 80
"#;
    let config = load(base, "");
    assert_eq!(config.app().name, "reports");
    assert_eq!(config.profile(), Profile::Development);
    assert_eq!(config.public_origin(), Some("https://reports.test"));
    assert_eq!(config.server().drain_timeout_secs, 25);
    assert_eq!(config.server().readiness_grace_secs, 0);
    assert_eq!(
        config.server().hsts_policy(),
        HstsPolicy::Enabled {
            max_age_secs: 86400,
            include_subdomains: true,
        }
    );
    assert_eq!(config.databases().len(), 2);
    assert!(config.databases()["main"].memory);
    assert!(config.databases()["main"].url.is_none());
    let analytics = &config.databases()["analytics"];
    assert_eq!(analytics.path, Some(PathBuf::from("analytics.db")));
    assert_eq!(analytics.max_pool_size, Some(8));
    assert_eq!(analytics.table_name_prefix.as_deref(), Some("stats_"));
    assert_eq!(config.jobs().queues.len(), 2);
    assert_eq!(
        config.jobs().queues["default"].concurrency,
        QueueConfig::default().concurrency
    );
    let mail = config.jobs().queues["mail"]
        .to_worker_config("mail")
        .unwrap();
    assert_eq!(mail.queue, "mail");
    assert_eq!(mail.concurrency, 2);
    assert_eq!(mail.lease_duration, SignedDuration::from_secs(60));
    assert_eq!(mail.renew_interval, Duration::from_secs(15));
    assert_eq!(mail.poll_interval, Duration::from_millis(80));

    let error = ResolvedConfig::from_toml_str_with_env(
        &format!("{base}\n{PRODUCTION}"),
        format!("master = '{MASTER}'").as_str(),
        |name| (name == "CADRE_PROFILE").then(|| "production".into()),
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("databases.analytics.auto_schema")
    );

    let config = ResolvedConfig::from_toml_str_with_env("[app]\nname = 'reports'", None, |name| {
        (name == "CADRE_PROFILE").then(|| "test".into())
    })
    .unwrap();
    assert_eq!(config.profile(), Profile::Test);
    assert_eq!(config.app().profile, Some(Profile::Test));

    let config = ResolvedConfig::test().with_database("analytics", DatabaseConfig::default());
    assert_eq!(config.profile(), Profile::Test);
    assert_eq!(config.app().name, "test");
    assert_eq!(config.public_origin(), Some("https://app.test"));
    assert!(config.databases()["main"].memory);
    assert!(config.databases().contains_key("analytics"));
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MailService {
    token: Secret<String>,
}

impl ConfigSection for MailService {
    const PATH: &'static str = "services.mail";
}

#[test]
fn services_enforce_production_secret_provenance_and_section_schema() {
    let secrets = format!("master = '{MASTER}'\nmail = 'resolved-token'");
    let base = format!("{PRODUCTION}\n[services.mail]\ntoken = 'literal-token'");
    let error = load(&base, &secrets).require::<MailService>().unwrap_err();
    assert!(error.to_string().contains("services.mail.token"));
    assert!(!format!("{error} {error:?}").contains("literal-token"));

    let base = base.replace("literal-token", "${secret:mail}");
    let config = load(&base, &secrets);
    assert_eq!(
        config.require::<MailService>().unwrap().token.expose(),
        "resolved-token"
    );
    let error = load(&format!("{base}\ntypo = true"), &secrets)
        .require::<MailService>()
        .unwrap_err();
    assert!(error.to_string().contains("unknown field"));
}

struct MailQueue;

impl Queue for MailQueue {
    type Db = cadre::PrimaryDb;

    const NAME: &'static str = "mail";
}

async fn test_db() -> RawDb {
    RawDb::builder()
        .models(with_framework_models(cadre::toasty::models!()).unwrap())
        .connect("sqlite::memory:")
        .await
        .unwrap()
}

#[tokio::test]
async fn queue_mirror_requires_declarations_in_both_config_and_rust() {
    let db = test_db().await;
    let config = load(
        "[app]\nprofile = 'test'\n[jobs.queues.default]\n[jobs.queues.mail]",
        "",
    );
    let error = Runtime::from_config_with_db(config, db.clone())
        .queue::<DefaultQueue>()
        .build()
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("queue `mail` in jobs.queues has no matching Rust declaration")
    );

    let error = Runtime::from_config_with_db(ResolvedConfig::test(), db)
        .queue::<DefaultQueue>()
        .queue_with::<MailQueue>(WorkerConfig::default())
        .build()
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("queue `mail` declared in Rust is missing from jobs.queues")
    );
}

#[tokio::test]
async fn queue_uses_config_unless_overridden_in_rust() {
    let db = test_db().await;
    let config = ResolvedConfig::test().with_queue(
        "mail",
        QueueConfig {
            renew_interval_secs: 40,
            ..QueueConfig::default()
        },
    );
    let error = Runtime::from_config_with_db(config.clone(), db.clone())
        .queue::<DefaultQueue>()
        .queue::<MailQueue>()
        .build()
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("queue `mail`: WorkerConfig::renew_interval")
    );

    let app = Runtime::from_config_with_db(config, db)
        .queue::<DefaultQueue>()
        .queue_with::<MailQueue>(WorkerConfig::default())
        .build()
        .unwrap();
    assert_eq!(app.queue_names(), ["default", "mail"]);
}

struct TestBackend;

impl AuthBackend for TestBackend {
    type User = ();
    type TenantId = ();
    type Membership = ();
    type BearerGrant = ();
    type SessionMeta = ();

    async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<()>>> {
        Ok(None)
    }

    async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<(), ()>>> {
        Ok(None)
    }

    async fn load_membership(&self, _: &(), _: &()) -> Result<Option<()>> {
        Ok(None)
    }

    async fn create_session(&self, session: NewSession<'_, ()>) -> Result<()> {
        assert_eq!(
            session.created_at.until(session.expires_at)?.get_seconds(),
            42
        );
        Ok(())
    }

    async fn rotate_session(
        &self,
        _: &TokenHash,
        _: NewSession<'_, ()>,
        _: Timestamp,
    ) -> Result<RotateOutcome> {
        Ok(RotateOutcome::StaleOrRevoked)
    }

    async fn revoke_session(&self, _: &TokenHash, _: Timestamp) -> Result<bool> {
        Ok(false)
    }
}

async fn mint(cx: &Cx, download: RouteUrl<Get>) -> Result<Response> {
    StaticAuth::<TestBackend>::login(cx, &()).await?;
    let href = StaticAuth::<TestBackend>::sign_url(
        cx,
        &download,
        "download",
        SignedDuration::from_secs(30),
    )?;
    Ok(Response::builder()
        .header(header::LOCATION, href.as_ref())
        .body(Body::empty())?)
}

async fn download_file(_: &Cx) -> Result<&'static str> {
    Ok("download")
}

#[tokio::test]
async fn config_backed_apps_verify_hkdf_signed_urls_across_key_rotation() {
    let previous_master = hex::encode([42; 32]);
    let base = r#"
[app]
name = "downloads"
profile = "test"
public_origin = "https://app.test"
[auth]
session_ttl_secs = 42
[server]
bind = "127.0.0.1:8080"
[flash]
enabled = false
"#;
    let old = load(
        &format!("{base}\n[secrets]\nkey_id = 'old'\nmaster_key = '{previous_master}'"),
        "",
    );
    let current = load(
        &format!(
            "{}\n[secrets]\nkey_id = 'new'\nmaster_key = '{MASTER}'\n\
             [secrets.previous_keys]\nold = '{previous_master}'",
            base.replace(
                "session_ttl_secs = 42",
                "session_ttl_secs = 42\ncookie_base = 'downloads_auth'"
            )
        ),
        "",
    );
    let db = test_db().await;
    let clock = TestClock::new("2026-01-01T00:00:00Z".parse().unwrap());
    let build = |config| {
        let download = Scope::root().lit("download").get();
        let download_url = download.url_static();
        Runtime::from_config_with_db(config, db.clone())
            .clock(clock.clone())
            .auth_from_config(|_| TestBackend)
            .mount(
                download
                    .route(download_file)
                    .protected(Guard::None, Access::signed_url("download"))
                    .format(Format::Html),
            )
            .mount(
                Scope::root()
                    .lit("mint")
                    .post()
                    .route_with(download_url, mint)
                    .csrf_exempt()
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html),
            )
            .build_or_panic()
    };
    let old_app = build(old);
    let current_app = build(current);
    assert_eq!(current_app.config().unwrap().app().name, "downloads");
    assert_eq!(current_app.bind_addr(), "127.0.0.1:8080");
    assert_eq!(current_app.profile(), Profile::Test);
    let signing = SignedUrlConfig::new(
        "downloads",
        current_app
            .config()
            .unwrap()
            .derived_keys()
            .signed_url_keys
            .clone(),
        SignedDuration::from_hours(1),
    )
    .unwrap();

    for (app, kid, cookie_base, other, other_status) in [
        (
            &old_app,
            "old",
            "downloads_session",
            &current_app,
            StatusCode::OK,
        ),
        (
            &current_app,
            "new",
            "downloads_auth",
            &old_app,
            StatusCode::FORBIDDEN,
        ),
    ] {
        let response = app
            .router()
            .handle(
                Request::post("https://app.test/mint")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie.starts_with(&format!("__Host-{cookie_base}=")));
        let href = response.headers()[header::LOCATION].to_str().unwrap();
        assert!(href.contains(&format!("kid={kid}")));
        verify_signed_request(&signing, &clock, Method::GET, "download", href).unwrap();
        let response = other
            .router()
            .handle(
                Request::get(format!("https://app.test{href}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), other_status);
    }
}

#[test]
fn profile_and_parse_diagnostics_are_structured_and_redacted() {
    for profile in ["", " ", "unknown-profile"] {
        let error = ResolvedConfig::from_toml_str_with_env("profile = 'test'", None, |name| {
            (name == "CADRE_PROFILE").then(|| profile.into())
        })
        .unwrap_err();
        assert_eq!(error.kind(), cadre::ConfigErrorKind::InvalidProfile);
        assert_eq!(error.path(), "CADRE_PROFILE");
    }
    let error =
        ResolvedConfig::from_toml_str_with_env("# settings\nkey = sensitive-value", None, |_| None)
            .unwrap_err();
    assert_eq!(error.kind(), cadre::ConfigErrorKind::InvalidToml);
    let location = error.source_location().unwrap();
    assert_eq!(location.origin, "base configuration");
    assert_eq!(location.line, Some(2));
    assert_eq!(location.column, Some(7));
    assert!(!format!("{error:?}").contains("sensitive-value"));
}

#[test]
fn secret_slots_only_decode_through_secret_fields() {
    #[derive(Debug, Deserialize)]
    enum Label {
        Private,
    }
    #[derive(Debug, Deserialize)]
    struct Slot<T> {
        token: T,
    }
    impl<T: serde::de::DeserializeOwned + Send + Sync + 'static> ConfigSection for Slot<T> {
        const PATH: &'static str = "services.slot";
    }
    for profile in ["test", "development", "production"] {
        let base = format!(
            "profile = '{profile}'\n{PRODUCTION}\n[services.slot]\ntoken = '${{secret:token}}'"
        );
        let secrets = format!("master = '{MASTER}'\ntoken = 'Private'");
        let config = load(&base, &secrets);
        assert_eq!(
            config
                .require::<Slot<Secret<String>>>()
                .unwrap()
                .token
                .expose(),
            "Private"
        );
        for error in [
            config.require::<Slot<String>>().unwrap_err(),
            config.require::<Slot<toml::Value>>().unwrap_err(),
            config.require::<Slot<Label>>().unwrap_err(),
        ] {
            assert_eq!(error.path(), "services.slot.token");
            assert!(!format!("{error:?}").contains("Private"));
        }
        let blank = secrets.replace("Private", "   ");
        let error =
            ResolvedConfig::from_toml_str_with_env(&base, blank.as_str(), |_| None).unwrap_err();
        assert_eq!(error.path(), "services.slot.token");
    }
}

#[test]
fn enum_payloads_preserve_nested_secret_provenance() {
    #[derive(Debug, Deserialize)]
    enum Channel {
        Mail { token: Secret<String> },
    }
    impl ConfigSection for Channel {
        const PATH: &'static str = "services.channel";
    }
    let source = format!("{PRODUCTION}\n[services.channel.Mail]\ntoken = '${{secret:token}}'");
    let secrets = format!("master = '{MASTER}'\ntoken = 'resolved'");
    let Channel::Mail { token } = load(&source, &secrets).require::<Channel>().unwrap();
    assert_eq!(token.expose(), "resolved");
    let error = load(&source.replace("${secret:token}", "literal"), &secrets)
        .require::<Channel>()
        .unwrap_err();
    assert_eq!(error.path(), "services.channel.Mail.token");
}

#[test]
fn zero_poll_interval_is_rejected_by_config_loader() {
    for section in ["cron", "jobs.queues.default"] {
        let input = format!("profile = 'test'\n[{section}]\npoll_interval_ms = 0");
        assert!(ResolvedConfig::from_toml_str_with_env(&input, "", |_| None).is_err());
        assert!(
            ResolvedConfig::from_toml_str_with_env(&input.replace("= 0", "= 1"), "", |_| None)
                .is_ok()
        );
    }
}

#[tokio::test]
async fn unsafe_guest_html_route_requires_a_csrf_declaration_at_boot() {
    let error = Runtime::builder(test_db().await, Profile::Test)
        .auth(|_| TestBackend, "auth")
        .mount(
            Scope::root()
                .lit("guest")
                .post()
                .route(async |_: &Cx| -> Result<()> { Ok(()) })
                .protected(Guard::None, Access::Public)
                .format(Format::Html),
        )
        .build()
        .expect_err("unprotected guest route must fail boot");
    assert!(
        error
            .to_string()
            .contains("unsafe guest HTML route `/guest`")
    );
}

#[test]
fn rejects_driver_keys_in_named_and_legacy_database_tables() {
    for table in ["database", "databases.analytics"] {
        let source = format!("profile = 'test'\n[{table}]\ndriver = 'sqlite'");
        let err = ResolvedConfig::from_toml_str_with_env(&source, None, |_| None)
            .unwrap_err()
            .to_string();
        for detail in [
            &format!("{table}.driver"),
            "Schema::sqlite",
            "Schema::postgres",
        ] {
            assert!(err.contains(detail), "{err}");
        }
    }
}
