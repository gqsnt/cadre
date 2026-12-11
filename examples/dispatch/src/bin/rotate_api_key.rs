use cadre::PrimaryDb;
mod common;

use std::io::{self, Write};

use cadre::Result;
use dispatch::TenantId;

fn main() -> Result<()> {
    let Some(options) = common::options(
        "dispatch-rotate-api-key --tenant-id ID --label LABEL",
        &["--tenant-id", "--label"],
    )?
    else {
        return Ok(());
    };
    let tenant_id: TenantId = common::value(&options, "--tenant-id", None)?;
    let label = common::value::<cadre::BearerLabel>(&options, "--label", None)?;
    dispatch::app()
        .runtime()
        .database::<PrimaryDb>()
        .run(async move |runtime| {
            let raw = dispatch::rotate_api_key(&runtime, tenant_id, label).await?;
            writeln!(io::stdout().lock(), "{raw}")?;
            Ok(())
        })
}
