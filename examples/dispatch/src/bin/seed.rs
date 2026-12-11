use cadre::PrimaryDb;
use cadre::{Error, Result};
use dispatch::AnalyticsDb;

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--help" | "-h") => {
            println!("Usage: dispatch-seed");
            return Ok(());
        }
        Some(_) => return Err(Error::msg("usage: dispatch-seed")),
        None => {}
    }
    dispatch::app()
        .runtime()
        .database::<PrimaryDb>()
        .database::<AnalyticsDb>()
        .run(async |runtime| dispatch::seed_demo(&runtime).await)
}
