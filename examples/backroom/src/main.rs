use std::path::Path;

use backroom::{BackroomCli, MailConfig, MailProvider};
use cadre::{Cli, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::<BackroomCli>::parse();
    let example = Path::new("examples/backroom");
    let default_dir = if example.join("cadre.toml").is_file() {
        example
    } else {
        Path::new(".")
    };
    let config = cli.load_config_from(default_dir)?;
    let mail = MailProvider::from_config(config.require::<MailConfig>()?);
    backroom::app_builder_from_config(config, None, mail)
        .run(cli)
        .await
}
