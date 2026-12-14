//! `atelier-seed`: installs the demo studio once (refuses to run in production).

use cadre::PrimaryDb;

fn main() -> cadre::Result<()> {
    atelier::app()
        .runtime()
        .database::<PrimaryDb>()
        .run(async |rt| {
            if atelier::seed_demo(&rt).await? {
                println!(
                    "Seeded Atelier demo. Sign in as {} / {} / {} or {} with the development password from the README.",
                    atelier::seed::MANAGER_EMAIL,
                    atelier::seed::MINA_EMAIL,
                    atelier::seed::JULES_EMAIL,
                    atelier::seed::MEMBER_EMAILS[0]
                );
            } else {
                println!("Atelier demo already present; nothing changed.");
            }
            Ok(())
        })
}
