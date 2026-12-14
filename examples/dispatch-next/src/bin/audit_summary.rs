use cadre::PrimaryDb;
mod common;

use cadre::Result;
use dispatch_next::AnalyticsDb;

fn main() -> Result<()> {
    let Some(options) = common::options("dispatch-next-audit-summary [--limit N]", &["--limit"])?
    else {
        return Ok(());
    };
    let limit = common::value(&options, "--limit", Some(20))?;
    dispatch_next::app()
        .runtime()
        .database::<PrimaryDb>()
        .database::<AnalyticsDb>()
        .run(async move |runtime| {
            dispatch_next::audit_summary(&runtime, limit, std::io::stdout()).await
        })
}
