use cadre::PrimaryDb;
mod common;

use cadre::Result;
use dispatch_next::{AnalyticsDb, TenantId};

fn main() -> Result<()> {
    let Some(options) = common::options(
        "dispatch-next-backfill-metrics --tenant-id ID [--days N]",
        &["--tenant-id", "--days"],
    )?
    else {
        return Ok(());
    };
    let tenant_id: TenantId = common::value(&options, "--tenant-id", None)?;
    let days = common::value(&options, "--days", Some(7))?;
    dispatch_next::app()
        .runtime()
        .database::<PrimaryDb>()
        .database::<AnalyticsDb>()
        .run(async move |runtime| dispatch_next::backfill_metrics(&runtime, tenant_id, days).await)
}
