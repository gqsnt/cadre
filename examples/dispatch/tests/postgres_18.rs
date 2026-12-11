use std::{path::Path, sync::Arc};

use cadre::{
    ConfigDocument, DatabaseConfig, DatabaseDriver, Result, SystemClock, connect_database,
};
use dispatch::{
    AnalyticsDb, Invoice, InvoiceStatus, Membership, Role, TelemetryEvent, Tenant, app,
};
use toasty::{ModelSet, sql, stmt::Value};

#[tokio::test]
async fn production_overlay_migrates_and_boots_on_postgres_18() -> Result<()> {
    let Ok(url) = std::env::var("CADRE_TEST_POSTGRES_URL") else {
        assert!(
            std::env::var("CADRE_REQUIRE_POSTGRES").as_deref() != Ok("1"),
            "CADRE_TEST_POSTGRES_URL is required for the Dispatch PostgreSQL suite"
        );
        eprintln!("Skipping live Dispatch test: CADRE_TEST_POSTGRES_URL is unset");
        return Ok(());
    };
    let config = DatabaseConfig {
        driver: DatabaseDriver::Postgres,
        url: Some(url.clone().into()),
        ..Default::default()
    };
    let mut admin = connect_database(&config, ModelSet::new()).await?;
    let version = sql::query("SELECT current_setting('server_version_num')::bigint / 10000")
        .exec(&mut admin)
        .await?;
    assert!(matches!(&version[..], [Value::Record(row)] if row[..] == [Value::I64(18)]));

    let dir = tempfile::tempdir()?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let main = format!("dispatch_main_{nonce}");
    let analytics = format!("dispatch_analytics_{nonce}");
    let mut tx = admin.transaction().await?;
    for schema in [&main, &analytics] {
        sql::statement(format!("CREATE SCHEMA {schema}"))
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await?;
    let separator = if url.contains('?') { '&' } else { '?' };
    let target = |schema: &str| format!("{url}{separator}options=-c%20search_path%3D{schema}");
    let result = migrate_and_boot(dir.path(), &target(&main), &target(&analytics)).await;
    for schema in [&main, &analytics] {
        sql::statement(format!("DROP SCHEMA {schema} CASCADE"))
            .exec(&mut admin)
            .await?;
    }
    result
}

async fn migrate_and_boot(dir: &Path, main: &str, analytics: &str) -> Result<()> {
    let base = dir.join("cadre.toml");
    let secrets = dir.join("cadre.secrets.toml");
    std::fs::write(
        &base,
        include_str!("../cadre.toml").replace("profile = 'development'", "profile = 'production'"),
    )?;
    std::fs::write(
        dir.join("cadre.production.toml"),
        include_str!("../cadre.production.toml"),
    )?;
    std::fs::write(
        &secrets,
        format!(
            "main_db_url = {main:?}\nanalytics_db_url = {analytics:?}\n\
        dispatch_master = '0123456789abcdef0123456789abcdef'\nmailer_api_key = 'test'\n\
        payments_api_key = 'test'\npayments_webhook_secret = 'test'\ncarrier_api_key = 'test'\n"
        ),
    )?;
    let document = ConfigDocument::load_files(&base, Some(&secrets))?;
    for name in ["main", "analytics"] {
        let config = document.database(name)?;
        assert_eq!(config.driver, DatabaseDriver::Postgres);
        assert!(!config.auto_schema);
    }
    app()
        .run_with(
            ["dispatch", "--config", base.to_str().unwrap(), "migrate"],
            Vec::new(),
        )
        .await?;
    let app = app()
        .build_with_document(&document, Default::default(), Arc::new(SystemClock))
        .await?;
    let mut primary = app.db();
    let tenant = Tenant::create()
        .name("Postgres tenant")
        .exec(&mut primary)
        .await?;
    Membership::create()
        .tenant_id(tenant.id)
        .account_id(dispatch::AccountId::new(1).unwrap())
        .role(Role::Owner)
        .exec(&mut primary)
        .await?;
    check_filtered_update(&app, tenant.id).await?;
    let mut secondary = app.db_for::<AnalyticsDb>()?;
    TelemetryEvent::create()
        .tenant_id(tenant.id)
        .name("boot")
        .payload_json("{}")
        .occurred_at(jiff::Timestamp::UNIX_EPOCH)
        .exec(&mut secondary)
        .await?;
    Ok(())
}

#[tokio::test]
async fn filtered_update_counts_on_sqlite() -> Result<()> {
    let document =
        ConfigDocument::from_toml_str_with_env(include_str!("../cadre.toml"), None, |_| None)?;
    let app = app().test().config_document(document).open().await?;
    let tenant = Tenant::create().name("test").exec(&mut app.db()).await?;
    check_filtered_update(&app, tenant.id).await
}

async fn check_filtered_update(app: &cadre::Runtime, tenant: dispatch::TenantId) -> Result<()> {
    let mut db = app.db();
    let mut tx = db.begin().await?;
    let invoice = Invoice::create()
        .tenant_id(tenant)
        .reference("refund")
        .status(InvoiceStatus::Paid)
        .total_cents(100)
        .created_at(tx.now_utc())
        .exec(&mut tx)
        .await?;
    let fields = Invoice::fields();
    let update = || {
        Invoice::filter(fields.tenant_id().eq(tenant))
            .filter(fields.id().eq(invoice.id))
            .filter(fields.status().eq(InvoiceStatus::Paid))
            .filter(fields.version().eq(invoice.version))
            .update()
            .status(InvoiceStatus::Refunded)
            .version(invoice.version + 1)
    };
    assert!(cadre::update_one(&mut tx, update()).await?);
    assert!(!cadre::update_one(&mut tx, update()).await?);
    tx.commit().await?;
    let saved = Invoice::get_by_id(&mut db, invoice.id).await?;
    assert_eq!(saved.version, invoice.version + 1);
    assert_eq!(saved.status, InvoiceStatus::Refunded);
    Ok(())
}
