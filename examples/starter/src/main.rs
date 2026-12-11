use std::path::Path;

use cadre::{Cli, NoCliCommands, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::<NoCliCommands>::parse();
    let example = Path::new("examples/starter");
    let default_dir = if example.join("cadre.toml").is_file() {
        example
    } else {
        Path::new(".")
    };
    let config = cli.load_config_from(default_dir)?;
    starter::app_from_config(config).run(cli).await
}
