use cadre::PrimaryDb;

fn main() -> cadre::Result<()> {
    gazette::app()
        .runtime()
        .database::<PrimaryDb>()
        .run(async |rt| gazette::seed_demo(&rt).await)
}
