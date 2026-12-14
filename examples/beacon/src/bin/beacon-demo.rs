fn main() -> cadre::Result<()> {
    let command = std::env::args().nth(1).unwrap_or_default();
    beacon::app()
        .runtime()
        .database::<cadre::PrimaryDb>()
        .run(async move |runtime| {
            match command.as_str() {
                "seed" => beacon::seed::seed(&runtime).await?,
                "inbox" => {
                    beacon::seed::inbox(
                        &runtime,
                        &std::env::args().nth(2).ok_or_else(|| {
                            cadre::Error::msg("Provide a demo subscriber address")
                        })?,
                    )
                    .await?
                }
                "key" | "observer" => println!(
                    "{}",
                    beacon::seed::key(&runtime, command == "observer").await?
                ),
                _ => {
                    return Err(cadre::Error::msg(
                        "usage: beacon-demo seed|key|observer|inbox EMAIL",
                    ));
                }
            }
            Ok(())
        })
}
