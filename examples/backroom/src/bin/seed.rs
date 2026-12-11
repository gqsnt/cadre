use cadre::PrimaryDb;

fn main() -> cadre::Result<()> {
    backroom::app()
        .runtime()
        .database::<PrimaryDb>()
        .run(async |rt| {
            rt.require_non_production()?;
            backroom::seed_demo(rt.db::<PrimaryDb>()?, rt.clock().now_utc()).await
        })
}
