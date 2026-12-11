use backroom::MainDb;

fn main() -> cadre::Result<()> {
    backroom::app()
        .runtime()
        .database::<MainDb>()
        .run(async |rt| {
            rt.require_non_production()?;
            backroom::seed_demo(rt.db::<MainDb>()?, rt.clock().now_utc()).await
        })
}
