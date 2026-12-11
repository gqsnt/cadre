use cadre::{
    Action, ActorId, AuthBackend, AuthSessionTx, ConfigDocument, CredentialGrant, Database,
    DatabaseHandle, DbAuth, Decision, PrimaryDb, Result,
    auth::{BearerHash, NewSession, RotateOutcome, authorize_delegated, token_hash_hex},
    verify_framework_migrations_applied, verify_migrations_applied,
};
use dispatch::{
    Account, AnalyticsDb, ApproveRefund, AuditSink, CarrierClient, DispatchAuth, DispatchScopes,
    DispatchSessionMeta, DispatchSessionRow, Invoice, InvoiceStatus, MailerService, Membership,
    PaymentGateway, Role, ShipmentId, Tenant, TrackingStatus, app,
};
use jiff::{SignedDuration, Timestamp};
use topcoat::session::TokenHash;

#[tokio::test]
async fn session_rotation_preserves_device_context_and_is_atomic() -> Result<()> {
    let (mut db, account) = database().await?;
    let auth = DbAuth::new(db.db(), DispatchAuth);
    let now = Timestamp::UNIX_EPOCH;
    let expires_at = now + SignedDuration::from_hours(1);
    let meta = DispatchSessionMeta {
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
    let old = DispatchSessionRow::filter(
        DispatchSessionRow::fields()
            .token_hash()
            .eq(token_hash_hex(&original)),
    )
    .first()
    .exec(&mut db)
    .await?
    .unwrap();
    assert_eq!(old.replaced_by, Some(token_hash_hex(&replacement)));
    let new = DispatchSessionRow::filter(
        DispatchSessionRow::fields()
            .token_hash()
            .eq(token_hash_hex(&replacement)),
    )
    .first()
    .exec(&mut db)
    .await?
    .unwrap();
    assert_eq!(new.device_fingerprint, meta.device_fingerprint);
    assert_eq!(new.user_agent, meta.user_agent);
    assert_eq!(new.reauth_at, Some(now));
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
    let (mut db, account) = database().await?;
    let auth = DbAuth::new(db.db(), DispatchAuth);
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
    let key = DispatchAuth
        .create_api_key(
            &mut db,
            &account,
            "read-only",
            DispatchScopes {
                analytics_read: true,
                ..DispatchScopes::default()
            },
            None,
            now,
        )
        .await?;
    let bearer = auth
        .load_bearer(&BearerHash::from_raw(&key))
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

    toasty::sql::statement("UPDATE memberships SET role = 'viewer' WHERE id = ?1")
        .bind(member.id.get())
        .exec(&mut db)
        .await?;
    assert!(
        authorize_delegated(&auth, &actor, ApproveRefund, &invoice)
            .await
            .is_err()
    );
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

async fn database() -> Result<(DatabaseHandle, Account)> {
    let config =
        ConfigDocument::from_toml_str_with_env(include_str!("../cadre.toml"), None, |_| None)?;
    let app = app().test().config_document(config).open().await?;
    let mut db = app.db_for::<PrimaryDb>()?;
    let account = Account::create()
        .email("test@dispatch.example")
        .name("Test account")
        .password_hash("example-password-hash")
        .exec(&mut db)
        .await?;
    Ok((db, account))
}

#[tokio::test]
async fn development_config_and_both_migrations() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = include_str!("../cadre.toml")
        .replace(
            "dispatch_main.db",
            dir.path().join("main.db").to_str().unwrap(),
        )
        .replace(
            "dispatch_analytics.db",
            dir.path().join("analytics.db").to_str().unwrap(),
        );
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
        runtime.service::<MailerService>()?.config().from,
        "dispatch@dispatch.example"
    );
    assert_eq!(
        runtime.service::<AuditSink>()?.config().environment,
        "development"
    );
    let main = runtime.db()?.db();
    let analytics = runtime.db_for::<AnalyticsDb>()?.db();
    verify_migrations_applied(
        &main,
        &(dispatch::PRIMARY_SCHEMA.migrations)(cadre::DatabaseDriver::Sqlite),
    )
    .await?;
    verify_migrations_applied(
        &analytics,
        &AnalyticsDb::migrations(cadre::DatabaseDriver::Sqlite),
    )
    .await?;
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
    let dir = tempfile::tempdir()?;
    let base = dir.path().join("cadre.toml");
    let overlay = dir.path().join("cadre.production.toml");
    let secrets = dir.path().join("secrets.toml");
    let main = dir.path().join("main.db");
    let analytics = dir.path().join("analytics.db");

    // The production overlay uses PostgreSQL. Exercise the bundled migrations with SQLite.
    std::fs::write(
        &base,
        include_str!("../cadre.toml").replace("profile = 'development'", "profile = 'production'"),
    )?;
    std::fs::write(
        &overlay,
        include_str!("../cadre.production.toml")
            .replace("driver = 'postgres'", "driver = 'sqlite'"),
    )?;
    let analytics_secret = format!(
        "analytics_db_url = 'sqlite://{}'
",
        analytics.display()
    );
    std::fs::write(&secrets, &analytics_secret)?;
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
    assert!(!main.exists());
    assert_eq!(
        String::from_utf8(output)?,
        "analytics: 1 app migrations applied, 0 skipped
"
    );

    std::fs::write(
        &secrets,
        format!(
            "{analytics_secret}main_db_url = 'sqlite://{}'
",
            main.display()
        ),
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

#[test]
fn migrate_uses_the_config_directory_from_different_working_directories() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("cadre.toml");
    std::fs::write(&config, include_str!("../cadre.toml"))?;
    for (cwd, expected) in [
        ("first", "2 app migrations applied"),
        ("second", "0 app migrations applied"),
    ] {
        let cwd = dir.path().join(cwd);
        std::fs::create_dir(&cwd)?;
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_dispatch"))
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
        for file in ["dispatch_main.db", "dispatch_analytics.db"] {
            assert!(dir.path().join(file).is_file());
            assert!(!cwd.join(file).exists());
        }
    }
    Ok(())
}
