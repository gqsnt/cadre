fn main() -> cadre::Result<()> {
    onsale::app()
        .runtime()
        .database::<cadre::PrimaryDb>()
        .run(async |runtime| onsale::seed_demo(&runtime).await)
}
