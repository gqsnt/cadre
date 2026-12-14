use cadre::PrimaryDb;
mod common;

use cadre::Result;
use dispatch::AnalyticsDb;

fn main() -> Result<()> {
    let Some(options) = common::options("dispatch-audit-summary [--limit N]", &["--limit"])? else {
        return Ok(());
    };
    let limit = common::value(&options, "--limit", Some(20))?;
    dispatch::app()
        .runtime()
        .database::<PrimaryDb>()
        .database::<AnalyticsDb>()
        .run(async move |runtime| dispatch::audit_summary(&runtime, limit, std::io::stdout()).await)
}
