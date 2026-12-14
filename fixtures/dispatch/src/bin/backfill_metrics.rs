use cadre::PrimaryDb;
mod common;

use cadre::Result;
use dispatch::{AnalyticsDb, TenantId};

fn main() -> Result<()> {
    let Some(options) = common::options(
        "dispatch-backfill-metrics --tenant-id ID [--days N]",
        &["--tenant-id", "--days"],
    )?
    else {
        return Ok(());
    };
    let tenant_id: TenantId = common::value(&options, "--tenant-id", None)?;
    let days = common::value(&options, "--days", Some(7))?;
    dispatch::app()
        .runtime()
        .database::<PrimaryDb>()
        .database::<AnalyticsDb>()
        .run(async move |runtime| dispatch::backfill_metrics(&runtime, tenant_id, days).await)
}
