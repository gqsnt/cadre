//! `commons-seed`: installs the demo neighbourhood into the configured development database.

use cadre::PrimaryDb;

fn main() -> cadre::Result<()> {
    commons::app()
        .runtime()
        .database::<PrimaryDb>()
        .run(async |rt| {
            rt.require_non_production()?;
            let installed = commons::seed_demo(rt.db()?.raw()?, rt.clock().now_utc()).await?;
            if installed {
                println!(
                    "Commons demo installed. Sign in with any demo account, password: {}",
                    commons::DEMO_PASSWORD
                );
            } else {
                println!("Commons demo already present; nothing changed.");
            }
            Ok(())
        })
}
