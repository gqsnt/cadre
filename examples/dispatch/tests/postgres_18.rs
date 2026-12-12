mod support;
#[path = "support/targets.rs"]
mod targets;
use std::{path::Path, sync::Arc};

use cadre::{ConfigDocument, DatabaseConfig, Driver, Result, SystemClock, connect_database};
use dispatch::{
    AnalyticsDb, Invoice, InvoiceStatus, Membership, Role, TelemetryEvent, Tenant, app,
};
use toasty::{ModelSet, sql, stmt::Value};

#[tokio::test]
async fn production_overlay_migrates_and_boots_on_postgres_18() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let config = DatabaseConfig {
        url: Some(pg.url.clone().into()),
        ..Default::default()
    };
    let mut admin = connect_database(Driver::Postgres, &config, ModelSet::new()).await?;
    let version = sql::query("SELECT current_setting('server_version_num')::bigint / 10000")
        .exec(&mut admin)
        .await?;
    assert!(matches!(&version[..], [Value::Record(row)] if row[..] == [Value::I64(18)]));

    let dir = tempfile::tempdir()?;
    for (schema, framework) in [
        (dispatch::PRIMARY_SCHEMA, true),
        (dispatch::ANALYTICS_SCHEMA, false),
    ] {
        cadre::verify_schema_matches_migrations(&schema, &config, framework).await?;
    }
    targets::with_empty_targets(&pg.url, async |main, analytics| {
        migrate_and_boot(dir.path(), main, analytics).await
    })
    .await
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
        payments_api_key = 'test'\npayments_webhook_secret = 'testing-payments-webhook-key-32-bytes'\ncarrier_api_key = 'test'\n"
        ),
    )?;
    let document = ConfigDocument::load_files(&base, Some(&secrets))?;
    for name in ["main", "analytics"] {
        let config = document.database(name)?;
        assert!(config.url.is_some());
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
    assert!(app.admission().is_some());
    assert!(app.routine_runner().is_some());
    assert_eq!(app.describe().routines.len(), 5);
    let mut primary = app.db();
    assert_eq!(
        cadre::data::CadreSession::all()
            .count()
            .exec(&mut primary)
            .await?,
        0
    );
    assert_eq!(
        cadre::data::CadreBearerToken::all()
            .count()
            .exec(&mut primary)
            .await?,
        0
    );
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
async fn filtered_update_counts_on_postgres() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let document =
        ConfigDocument::from_toml_str_with_env(include_str!("../cadre.toml"), None, |_| None)?;
    let app = app()
        .test()
        .postgres(&pg.url)
        .config_document(document)
        .open()
        .await?;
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

#[test]
fn all_migration_files_are_embedded() -> Result<()> {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("Cargo manifest directory");
    let root = Path::new(&manifest_dir).join("migrations");
    let schemas = [
        ("main", dispatch::PRIMARY_SCHEMA),
        ("analytics", dispatch::ANALYTICS_SCHEMA),
    ];
    assert_eq!(root.read_dir()?.count(), schemas.len());
    for (name, schema) in schemas {
        let dir = root.join(name);
        let files = schema.migrations();
        assert_eq!(dir.read_dir()?.count(), files.migrations().len(), "{name}");
        for file in files.migrations() {
            let path = dir.join(format!("{:04}_{}.sql", file.id(), file.name()));
            assert_eq!(std::fs::read_to_string(path)?, file.sql());
        }
    }
    Ok(())
}
