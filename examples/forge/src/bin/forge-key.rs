fn main() -> cadre::Result<()> {
    let write = match std::env::args().nth(1).as_deref() {
        Some("drafts") => true,
        Some("read") => false,
        _ => return Err(cadre::Error::msg("Usage: forge-key drafts|read")),
    };
    forge::app()
        .runtime()
        .database::<cadre::PrimaryDb>()
        .run(async move |runtime| {
            println!("{}", forge::seed::key(&runtime, write).await?);
            Ok(())
        })
}
