use std::path::Path;

use cadre::{Cli, Result};
use dispatch::{DispatchCli, DispatchServices, app_builder_from_config};

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::<DispatchCli>::parse();
    let example = Path::new("examples/dispatch");
    let default_dir = if example.join("cadre.toml").is_file() {
        example
    } else {
        Path::new(".")
    };
    let config = cli.load_config_from(default_dir)?;
    let services = DispatchServices::from_config(&config)?;
    app_builder_from_config(config, services)?.run(cli).await
}
