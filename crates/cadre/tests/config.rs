use std::{fs, path::PathBuf};

use cadre::{
    Secret, SignedUrlConfig, SystemClock,
    auth::{sign_url, verify_signed_request},
    jiff::SignedDuration,
    prelude::{Config, ConfigSection, Profile},
    topcoat::router::Method,
};
use serde::Deserialize;

const MASTER: &str = "0123456789abcdef0123456789abcdef";
const PRODUCTION: &str = r#"
[secrets]
master_key = "${secret:master}"
"#;

fn load(base: &str, secrets: &str) -> Config {
    Config::from_toml_str_with_env(base, secrets, |_| None).unwrap()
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
    let dir = Scratch(PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(hex::encode(random)));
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
    let config = Config::load_from_dir(&dir.0).unwrap();
    assert_eq!(config.profile, Profile::Development);
    assert_eq!(config.server.bind, "127.0.0.1:9090");
    assert_eq!(
        config.server.public_origin.as_deref(),
        Some("http://localhost:8080")
    );
    assert!(config.database.auto_schema);
    assert_eq!(config.database.url.unwrap().expose(), "database-from-file");

    let override_path = dir.0.join("override.toml");
    fs::write(
        &override_path,
        "[connections]\nmain = 'database-from-override'",
    )
    .unwrap();
    let config = Config::load_files(&base, Some(&override_path)).unwrap();
    assert_eq!(
        config.database.url.unwrap().expose(),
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
    let config =
        Config::from_toml_str_with_env(&base, format!("master = '{MASTER}'").as_str(), |name| {
            match name {
                "CADRE_SECRET_DB__MAIN_PASSWORD" => Some("database-from-ci".into()),
                "CADRE_SECRET_MASTER" => panic!("a file value takes precedence"),
                _ => None,
            }
        })
        .unwrap();
    assert_eq!(config.database.url.unwrap().expose(), "database-from-ci");
}

#[test]
fn missing_and_malformed_references_name_the_destination() {
    for (reference, problem) in [
        ("${secret:db.password}", "missing secret"),
        ("${secret:db..password}", "malformed secret reference"),
        ("prefix:${secret:db.password}", "malformed secret reference"),
    ] {
        let config = format!("profile = 'test'\n[database]\nurl = '{reference}'");
        let error = Config::from_toml_str_with_env(&config, None, |_| None).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("database.url"), "{message}");
        assert!(message.contains(problem), "{message}");
    }
}

#[test]
fn production_rejects_literal_built_in_secrets() {
    let error = Config::from_toml_str_with_env(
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
fn unknown_fields_and_production_auto_schema_are_rejected() {
    for source in ["typo = true", "[database]\nauto_shema = true"] {
        let error =
            Config::from_toml_str_with_env(&format!("profile = 'test'\n{source}"), None, |_| None)
                .unwrap_err();
        assert!(error.to_string().contains("unknown field"));
    }

    let error = Config::from_toml_str_with_env(
        &format!("{PRODUCTION}\n[database]\nauto_schema = true"),
        format!("master = '{MASTER}'").as_str(),
        |_| None,
    )
    .unwrap_err();
    assert!(error.to_string().contains("database.auto_schema"));

    let missing = Config::from_toml_str_with_env("", None, |_| None).unwrap_err();
    assert!(missing.to_string().contains("secrets.master_key"));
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
    let keys = rotated.derived_keys;
    assert_ne!(keys.cursor_key.expose(), keys.flash_key.expose());
    assert_eq!(
        keys.cursor_key,
        load(
            &format!("profile = 'test'\n[secrets]\nmaster_key = '{MASTER}'"),
            ""
        )
        .derived_keys
        .cursor_key,
    );
    assert_ne!(
        Config::test().derived_keys.cursor_key,
        Config::test().derived_keys.cursor_key,
    );

    let ttl = SignedDuration::from_secs(30);
    let old = SignedUrlConfig::new("app", old.derived_keys.signed_url_keys, ttl).unwrap();
    let current = SignedUrlConfig::new("app", keys.signed_url_keys, ttl).unwrap();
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
