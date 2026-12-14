use cadre::PrimaryDb;

fn main() -> cadre::Result<()> {
    starter_kit::app()
        .runtime()
        .database::<PrimaryDb>()
        .run(async |rt| starter_kit::seed_demo(&rt).await)
}
