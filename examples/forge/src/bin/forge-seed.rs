fn main() -> cadre::Result<()> {
    forge::app()
        .runtime()
        .database::<cadre::PrimaryDb>()
        .run(async |runtime| forge::seed::seed(&runtime).await)
}
