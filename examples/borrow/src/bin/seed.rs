use cadre::PrimaryDb;

fn main() -> cadre::Result<()> {
    borrow::app()
        .runtime()
        .database::<PrimaryDb>()
        .run(async |rt| {
            borrow::seed::seed_demo(&rt).await?;
            println!(
                "Seeded Borrow demo data. Accounts: {}, {}, {}, {} (development password in README).",
                borrow::seed::ALICE,
                borrow::seed::BRUNO,
                borrow::seed::EAST_STAFF,
                borrow::seed::WEST_STAFF
            );
            Ok(())
        })
}
