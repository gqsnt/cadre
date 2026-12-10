use std::{io, path::Path};

use backroom::{MailConfig, MailProvider, build_app_from_config, connect_file_with_auto_schema};
use cadre::{Config, Result, shutdown_signal};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<()> {
    let example = Path::new("examples/backroom/cadre.toml");
    let fallback = Path::new("cadre.toml");
    let path = if example.is_file() { example } else { fallback };
    let config = Config::load_files(path, None)?;
    let mail = MailProvider::from_config(config.require::<MailConfig>()?);
    let (path, auto_schema) = config
        .databases
        .get("main")
        .and_then(|db| Some((db.path.as_deref()?, db.auto_schema)))
        .ok_or_else(|| io::Error::other("missing databases.main.path"))?;
    let db = connect_file_with_auto_schema(path, auto_schema).await?;
    let app = build_app_from_config(db, config, None, mail)?;
    let listener = TcpListener::bind(app.bind_addr()).await?;
    eprintln!("Backroom listening on {}", listener.local_addr()?);
    app.serve_until(listener, shutdown_signal()).await?;
    Ok(())
}
