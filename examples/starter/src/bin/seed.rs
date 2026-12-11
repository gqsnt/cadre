use starter::MainDb;

fn main() -> cadre::Result<()> {
    starter::app()
        .runtime()
        .database::<MainDb>()
        .run(async |rt| {
            rt.require_non_production()?;
            starter::seed_demo(rt.db::<MainDb>()?, rt.clock().now_utc()).await
        })
}
