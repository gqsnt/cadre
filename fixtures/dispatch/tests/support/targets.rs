//! Empty schema targets for tests exercising the migrate command itself.
use cadre::{DatabaseConfig, Driver, Result, connect_database};
use toasty::{ModelSet, sql};

pub async fn with_empty_targets(
    server: &str,
    run: impl AsyncFnOnce(&str, &str) -> Result<()>,
) -> Result<()> {
    let cfg = DatabaseConfig {
        url: Some(server.to_owned().into()),
        ..Default::default()
    };
    let mut admin = connect_database(Driver::Postgres, &cfg, ModelSet::new()).await?;
    let nonce = tempfile::Builder::new()
        .prefix("dispatch")
        .tempdir_in("/tmp")?;
    let name = nonce
        .path()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_ascii_lowercase();
    let main = format!("{name}_main");
    let analytics = format!("{name}_analytics");
    let mut tx = admin.transaction().await?;
    for schema in [&main, &analytics] {
        sql::statement(format!("CREATE SCHEMA {schema}"))
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await?;
    let separator = if server.contains('?') { '&' } else { '?' };
    let url = |schema: &str| format!("{server}{separator}options=-c%20search_path%3D{schema}");
    let result = run(&url(&main), &url(&analytics)).await;
    sql::statement(format!("DROP SCHEMA {main}, {analytics} CASCADE"))
        .exec(&mut admin)
        .await?;
    result
}
