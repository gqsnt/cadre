use std::path::Path;

use backroom::{MailConfig, MailProvider, build_app_from_config};
use cadre::{Config, Result, shutdown_signal};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<()> {
    let example = Path::new("examples/backroom/cadre.toml");
    let fallback = Path::new("cadre.toml");
    let path = if example.is_file() { example } else { fallback };
    let config = Config::load_files(path, None)?;
    let mail = MailProvider::from_config(config.require::<MailConfig>()?);
    let app = build_app_from_config(config, None, mail).await?;
    let listener = TcpListener::bind(app.bind_addr()).await?;
    eprintln!("Backroom listening on {}", listener.local_addr()?);
    app.serve_until(listener, shutdown_signal()).await?;
    Ok(())
}
