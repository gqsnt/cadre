use cadre::PrimaryDb;

fn main() -> cadre::Result<()> {
    backroom::app()
        .runtime()
        .database::<PrimaryDb>()
        .run(async |rt| backroom::seed_demo(&rt).await)
}
