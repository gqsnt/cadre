use cadre::PrimaryDb;
use cadre::{Error, Result};
use dispatch_next::AnalyticsDb;

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--help" | "-h") => {
            println!("Usage: dispatch-next-seed");
            return Ok(());
        }
        Some(_) => return Err(Error::msg("usage: dispatch-next-seed")),
        None => {}
    }
    dispatch_next::app()
        .runtime()
        .database::<PrimaryDb>()
        .database::<AnalyticsDb>()
        .run(async |runtime| dispatch_next::seed_demo(&runtime).await)
}
