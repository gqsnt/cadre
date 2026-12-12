mod support;
#[path = "support/targets.rs"]
mod targets;
#[path = "support/config.rs"]
mod test_config;
use std::path::{Path, PathBuf};

use cadre::{
    Action, ActorId, AuthBackend, AuthSessionTx, BearerLabel, ConfigDocument, CredentialGrant,
    Decision, PrimaryDb, Result,
    auth::{BearerHash, NewSession, RotateOutcome, authorize_delegated, token_hash_hex},
    data::CadreSession,
    define::Service as _,
    verify_framework_migrations_applied, verify_migrations_applied,
};
use dispatch::{
    Account, AnalyticsDb, ApproveRefund, AuditSink, CarrierClient, DeviceSessionMeta, DispatchAuth,
    DispatchIdentity, DispatchScopes, FraudScorer, Invoice, InvoiceStatus, MailerConfig,
    MailerService, Membership, PaymentGateway, PaymentsConfig, Role, ShipmentId, Tenant,
    TrackingStatus, app,
};
use jiff::{SignedDuration, Timestamp};
use topcoat::session::TokenHash;

#[tokio::test]
async fn session_rotation_preserves_device_context_and_is_atomic() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, account) = database(&pg.url).await?;
    let mut db = app.db();
    let auth = DispatchAuth::new(db.db(), DispatchIdentity);
    let now = Timestamp::UNIX_EPOCH;
    let expires_at = now + SignedDuration::from_hours(1);
    let meta = DeviceSessionMeta {
        device_fingerprint: "browser-1".into(),
        user_agent: "dispatch-test".into(),
    };
    let original = TokenHash::new([1; 32]);
    let replacement = TokenHash::new([2; 32]);
    let make_session = |token_hash| NewSession {
        user: &account,
        token_hash,
        csrf_token: "test-csrf",
        created_at: now,
        expires_at,
        meta: &meta,
    };
    auth.create_session(make_session(&original)).await?;
    assert_eq!(
        auth.rate_limit_user_key(&account),
        Some(account.id.to_string())
    );
    assert!(!format!("{account:?}").contains(&account.password_hash));

    assert!(
        auth.rotate_session(&original, make_session(&original), now)
            .await
            .is_err()
    );
    let session = auth.load_session(&original).await?.unwrap();
    assert_eq!(session.user.id, account.id);
    assert_eq!(session.revoked_at, None);

    let mut tx = db.begin().await?;
    assert!(
        auth.rotate_session_in_tx(&mut tx, &original, make_session(&original), now)
            .await
            .is_err()
    );
    tx.commit().await?;
    assert_eq!(
        auth.load_session(&original).await?.unwrap().revoked_at,
        None
    );

    assert_eq!(
        auth.rotate_session(&original, make_session(&replacement), now)
            .await?,
        RotateOutcome::Rotated
    );
    let old = CadreSession::filter(
        CadreSession::fields()
            .token_hash()
            .eq(token_hash_hex(&original)),
    )
    .first()
    .exec(&mut db)
    .await?
    .unwrap();
    assert_eq!(old.replaced_by, Some(token_hash_hex(&replacement)));
    let new = auth.load_session_meta(&replacement).await?.unwrap();
    assert_eq!(new.device_fingerprint, meta.device_fingerprint);
    assert_eq!(new.user_agent, meta.user_agent);
    assert_eq!(auth.load_reauth_at(&replacement).await?, Some(now));
    let mut tx = db.begin().await?;
    assert_eq!(
        auth.load_session_meta_in_tx(&mut tx, &replacement).await?,
        Some(meta.clone())
    );
    Account::filter(Account::fields().id().eq(account.id))
        .update()
        .disabled_at(Some(now))
        .exec(&mut tx)
        .await?;
    let denied = TokenHash::new([3; 32]);
    assert!(
        auth.create_session_in_tx(&mut tx, make_session(&denied))
            .await
            .is_err()
    );
    assert_eq!(
        auth.rotate_session_in_tx(&mut tx, &replacement, make_session(&denied), now)
            .await?,
        RotateOutcome::StaleOrRevoked
    );
    tx.rollback().await?;
    assert_eq!(
        auth.rotate_session(&original, make_session(&replacement), now)
            .await?,
        RotateOutcome::StaleOrRevoked
    );
    assert!(!auth.revoke_session(&replacement, expires_at).await?);
    assert!(auth.revoke_session(&replacement, now).await?);
    assert!(!auth.revoke_session(&replacement, now).await?);
    Ok(())
}

#[tokio::test]
async fn bearer_and_delegated_refunds_use_current_tenant_membership() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (app, account) = database(&pg.url).await?;
    let mut db = app.db();
    let auth = DispatchAuth::new(db.db(), DispatchIdentity);
    let now = Timestamp::UNIX_EPOCH;
    let tenant = Tenant::create().name("Test tenant").exec(&mut db).await?;
    let member = Membership::create()
        .account_id(account.id)
        .tenant_id(tenant.id)
        .role(Role::Owner)
        .exec(&mut db)
        .await?;
    let invoice = Invoice::create()
        .tenant_id(tenant.id)
        .reference("INV-1")
        .status(InvoiceStatus::Paid)
        .total_cents(1_200)
        .created_at(now)
        .exec(&mut db)
        .await?;
    let other = Tenant::create()
        .name("Non-member tenant")
        .exec(&mut db)
        .await?;
    assert!(
        auth.issue_api_key(
            &account,
            &DispatchScopes::default(),
            BearerLabel::new("denied")?,
            Some(other.id),
            None,
            now
        )
        .await
        .is_err()
    );
    let key = auth
        .issue_api_key(
            &account,
            &DispatchScopes {
                analytics_read: true,
                ..DispatchScopes::default()
            },
            BearerLabel::new("read-only")?,
            Some(tenant.id),
            None,
            now,
        )
        .await?;
    let bearer = auth
        .load_bearer(&BearerHash::from_raw(&key.token))
        .await?
        .unwrap();
    assert_eq!(bearer.user.id, account.id);
    assert_eq!(
        ApproveRefund.decide(
            &account,
            Some(&member),
            CredentialGrant::Bearer(&bearer.grant),
            &invoice
        ),
        Decision::Deny
    );
    let actor = ActorId::from_display(account.id);
    assert!(
        authorize_delegated(&auth, &actor, ApproveRefund, &invoice)
            .await
            .is_ok()
    );

    toasty::sql::statement("UPDATE memberships SET role = 'viewer' WHERE id = $1")
        .bind(member.id.get())
        .exec(&mut db)
        .await?;
    assert!(
        authorize_delegated(&auth, &actor, ApproveRefund, &invoice)
            .await
            .is_err()
    );
    Account::filter(Account::fields().id().eq(account.id))
        .update()
        .disabled_at(Some(now))
        .exec(&mut db)
        .await?;
    assert!(
        auth.issue_api_key(
            &account,
            &DispatchScopes::default(),
            BearerLabel::new("disabled")?,
            None,
            None,
            now
        )
        .await
        .is_err()
    );
    assert!(
        auth.load_bearer(&BearerHash::from_raw(&key.token))
            .await?
            .is_none()
    );
    assert!(
        cadre::DelegatedAuthBackend::load_delegated_actor(&auth, &actor)
            .await?
            .is_none()
    );
    Ok(())
}

#[test]
fn providers_boot_from_typed_settings() -> Result<()> {
    let config =
        ConfigDocument::from_toml_str_with_env(include_str!("../cadre.toml"), None, |_| None)?;
    let mail = config.require::<MailerConfig>()?;
    assert_eq!(mail.api_key.expose(), "dev-mailer-key");
    assert_eq!(
        MailerService::boot(cadre::Config(mail))?.sender(),
        "dispatch@dispatch.example"
    );

    let audit = AuditSink::boot(cadre::Config(config.require()?))?;
    assert_eq!(audit.retention_days(), 30);
    assert_eq!(audit.environment(), "development");

    let fraud = FraudScorer::boot(cadre::Config(config.require()?))?;
    assert!(fraud.allows(None));
    assert!(fraud.allows(Some(70)));
    assert!(!fraud.allows(Some(71)));

    let mut payments = config.require::<PaymentsConfig>()?;
    payments.webhook_secret = String::from("short").into();
    assert!(PaymentGateway::boot(cadre::Config(payments)).is_err());
    Ok(())
}

#[tokio::test]
async fn payment_and_carrier_retries_reuse_provider_results() -> Result<()> {
    let runtime = app()
        .runtime()
        .config_document(ConfigDocument::from_toml_str_with_env(
            include_str!("../cadre.toml"),
            None,
            |_| None,
        )?)
        .service::<PaymentGateway>()
        .service::<CarrierClient>()
        .open()
        .await?;
    let payments = runtime.service::<PaymentGateway>()?;
    let carrier = runtime.service::<CarrierClient>()?;
    assert!(runtime.primary_db().is_err());
    assert!(runtime.jobs().is_err());
    assert!(runtime.service::<AuditSink>().is_err());
    let payment =
        payments.charge_idempotent("charge", dispatch::InvoiceId::new(1).unwrap(), 500)?;
    assert_eq!(
        payment,
        payments
            .clone()
            .charge_idempotent("charge", payment.invoice_id, 500)?
    );
    assert!(
        payments
            .charge_idempotent("charge", payment.invoice_id, 600)
            .is_err()
    );
    assert_eq!(payments.receipts().len(), 1);
    let verifier = payments.webhook_verifier();
    let signature = verifier.sign(0, b"event");
    assert!(
        verifier
            .verify("0", &signature, b"event", Timestamp::UNIX_EPOCH)
            .is_ok()
    );

    let label = carrier.create_label_idempotent("label", ShipmentId::new(1).unwrap())?;
    assert_eq!(
        label,
        carrier.create_label_idempotent("label", ShipmentId::new(1).unwrap())?
    );
    carrier.set_tracking_status(&label.tracking_number, TrackingStatus::InTransit)?;
    assert_eq!(
        carrier.sync_tracking(&label.tracking_number),
        Some(TrackingStatus::InTransit)
    );
    Ok(())
}

async fn database(url: &str) -> Result<(cadre::Runtime, Account)> {
    let config =
        ConfigDocument::from_toml_str_with_env(include_str!("../cadre.toml"), None, |_| None)?;
    let app = app()
        .test()
        .postgres(url)
        .config_document(config)
        .open()
        .await?;
    let mut db = app.db_for::<PrimaryDb>()?;
    let account = Account::create()
        .email("test@dispatch.example")
        .name("Test account")
        .password_hash("example-password-hash")
        .exec(&mut db)
        .await?;
    Ok((app, account))
}

#[tokio::test]
async fn development_config_and_both_migrations() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let (owner, _) = database(&pg.url).await?;
    let source = test_config::for_runtime(&owner);
    let runtime = app()
        .runtime()
        .config_document(ConfigDocument::from_toml_str_with_env(
            &source,
            None,
            |_| None,
        )?)
        .all_databases()
        .service::<MailerService>()
        .service::<AuditSink>()
        .open()
        .await?;
    assert_eq!(
        runtime.service::<MailerService>()?.sender(),
        "dispatch@dispatch.example"
    );
    assert_eq!(runtime.service::<AuditSink>()?.environment(), "development");
    let main = runtime.db()?.db();
    let analytics = runtime.db_for::<AnalyticsDb>()?.db();
    verify_migrations_applied(&main, &dispatch::PRIMARY_SCHEMA.migrations()).await?;
    verify_migrations_applied(&analytics, &dispatch::ANALYTICS_SCHEMA.migrations()).await?;
    verify_framework_migrations_applied(&main).await?;
    assert!(
        verify_framework_migrations_applied(&analytics)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn production_migrate_only_resolves_database_secrets() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    targets::with_empty_targets(&pg.url, production_migrate).await
}

async fn production_migrate(main: &str, analytics: &str) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let base = dir.path().join("cadre.toml");
    let overlay = dir.path().join("cadre.production.toml");
    let secrets = dir.path().join("secrets.toml");
    std::fs::write(
        &base,
        include_str!("../cadre.toml").replace("profile = 'development'", "profile = 'production'"),
    )?;
    std::fs::write(&overlay, include_str!("../cadre.production.toml"))?;
    std::fs::write(&secrets, format!("analytics_db_url = {analytics:?}"))?;
    let args = [
        "dispatch",
        "--config",
        base.to_str().unwrap(),
        "--secrets",
        secrets.to_str().unwrap(),
    ];
    let mut output = Vec::new();
    app()
        .run_with(
            args.into_iter()
                .chain(["migrate", "--database", "analytics"]),
            &mut output,
        )
        .await?;
    assert!(schema_tables(main).await?.is_empty());
    assert_eq!(
        String::from_utf8(output)?,
        "analytics: 1 app migrations applied, 0 skipped
"
    );

    std::fs::write(
        &secrets,
        format!("main_db_url = {main:?}\nanalytics_db_url = {analytics:?}"),
    )?;
    let mut output = Vec::new();
    app()
        .run_with(args.into_iter().chain(["migrate"]), &mut output)
        .await?;
    let output = String::from_utf8(output)?;
    assert!(
        output.contains(
            "main: 2 app migrations applied, 0 skipped (framework migrations up to date)"
        )
    );
    assert!(output.contains("analytics: 0 app migrations applied, 1 skipped"));

    let runtime = app()
        .runtime()
        .config_path(base)
        .secrets_path(secrets)
        .all_databases()
        .open()
        .await?;
    assert_eq!(runtime.profile(), cadre::Profile::Production);
    assert!(runtime.require_non_production().is_err());
    assert!(runtime.service::<PaymentGateway>().is_err());
    verify_framework_migrations_applied(&runtime.db()?.db()).await?;
    Ok(())
}

fn example_bin() -> PathBuf {
    if let Some(runtime) = std::env::var_os("CARGO_BIN_EXE_dispatch").map(PathBuf::from)
        && runtime.is_file()
    {
        return runtime;
    }

    let compiled = PathBuf::from(env!("CARGO_BIN_EXE_dispatch"));
    if compiled.is_file() {
        return compiled;
    }

    // A cached test binary may still point to a deleted worktree.
    let test_exe = std::env::current_exe().expect("Dispatch test executable path");
    let fallback = test_exe
        .ancestors()
        .find(|path| {
            matches!(
                path.file_name().and_then(|name| name.to_str()),
                Some("build" | "deps")
            )
        })
        .and_then(Path::parent)
        .expect("Cargo profile directory")
        .join(compiled.file_name().expect("Dispatch executable name"));
    assert!(
        fallback.is_file(),
        "Dispatch executable missing at {} and {}",
        compiled.display(),
        fallback.display()
    );
    fallback
}

async fn schema_tables(url: &str) -> Result<Vec<toasty::stmt::Value>> {
    let cfg = cadre::DatabaseConfig {
        url: Some(url.to_owned().into()),
        ..Default::default()
    };
    let mut db =
        cadre::connect_database(cadre::Driver::Postgres, &cfg, toasty::ModelSet::new()).await?;
    Ok(toasty::sql::query(
        "SELECT tablename::text FROM pg_tables WHERE schemaname = current_schema()",
    )
    .exec(&mut db)
    .await?)
}

#[tokio::test]
async fn migrate_uses_the_config_directory_from_different_working_directories() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    targets::with_empty_targets(&pg.url, migrate_from_directories).await
}

async fn migrate_from_directories(main: &str, analytics: &str) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("cadre.toml");
    std::fs::write(&config, test_config::with_targets(main, analytics))?;
    for (cwd, expected) in [
        ("first", "2 app migrations applied"),
        ("second", "0 app migrations applied"),
    ] {
        let cwd = dir.path().join(cwd);
        std::fs::create_dir(&cwd)?;
        let output = std::process::Command::new(example_bin())
            .current_dir(&cwd)
            .env("CADRE_PROFILE", "development")
            .args(["--config", "../cadre.toml", "migrate"])
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8(output.stdout)?.contains(&format!("main: {expected}")));
        for target in [main, analytics] {
            assert!(!schema_tables(target).await?.is_empty());
        }
        for file in ["dispatch_main.db", "dispatch_analytics.db"] {
            assert!(!dir.path().join(file).exists());
            assert!(!cwd.join(file).exists());
        }
    }
    Ok(())
}

#[test]
fn dispatch_auth_uses_managed_storage() {
    let source = include_str!("../src/auth.rs");
    for plumbing in [
        "dispatch_sessions",
        "dispatch_api_keys",
        "cadre_sessions",
        "cadre_bearer_tokens",
        "constant_time_eq",
        "token_hash_hex",
        "timestamp_bind_value",
        "exec_sql_with_placeholders",
        "generate_token",
        "Sha256",
        "bearer_tenant_mismatch",
        "sql::",
    ] {
        assert!(
            !source.contains(plumbing),
            "unexpected auth plumbing: {plumbing}"
        );
    }
}
