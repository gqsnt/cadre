use cadre::PrimaryDb;

fn main() -> cadre::Result<()> {
    starter::app()
        .runtime()
        .database::<PrimaryDb>()
        .run(async |rt| {
            rt.require_non_production()?;
            starter::seed_demo(rt.db::<PrimaryDb>()?, rt.clock().now_utc()).await
        })
}
