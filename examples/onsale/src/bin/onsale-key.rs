fn main() -> cadre::Result<()> {
    onsale::app()
        .runtime()
        .database::<cadre::PrimaryDb>()
        .run(async |runtime| {
            println!("{}", onsale::partner_key(&runtime).await?);
            Ok(())
        })
}
