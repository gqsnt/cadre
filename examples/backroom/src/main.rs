use std::{env, io, path::PathBuf};

use backroom::{
    ProductionKeys, build_app_with, build_production_app, connect_file, jobs::MailProvider,
};
use cadre::{Profile, PublicOrigin, Result, Secret, shutdown_signal};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<()> {
    let bind_addr = env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:3000".to_owned());
    let database_path =
        env::var_os("DATABASE_PATH").map_or_else(|| PathBuf::from("backroom.db"), PathBuf::from);
    let profile = match env::var("BACKROOM_PROFILE")
        .or_else(|_| env::var("PROFILE"))
        .as_deref()
    {
        Ok("dev") => Profile::Development,
        Ok("test") => Profile::Test,
        _ => Profile::Production,
    };
    let keys = (profile == Profile::Production)
        .then(|| -> io::Result<_> {
            Ok(ProductionKeys {
                cursor_key: signing_key("BACKROOM_CURSOR_KEY")?,
                flash_key: signing_key("BACKROOM_FLASH_KEY")?,
                signed_url_key: signing_key("BACKROOM_SIGNED_URL_KEY")?,
                public_origin: production_origin()?,
            })
        })
        .transpose()?;

    let db = connect_file(&database_path).await?;
    let mail = MailProvider::new();
    let app = match keys {
        Some(keys) => build_production_app(db, keys, None, mail),
        None => build_app_with(db, profile, None, mail),
    };

    let listener = TcpListener::bind(&bind_addr).await?;
    eprintln!("Backroom listening on {}", listener.local_addr()?);
    app.serve_until(listener, shutdown_signal()).await?;
    Ok(())
}

fn production_origin() -> io::Result<PublicOrigin> {
    let origin = env::var("BACKROOM_PUBLIC_ORIGIN").map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "BACKROOM_PUBLIC_ORIGIN must be set",
        )
    })?;
    let origin = PublicOrigin::parse(&origin).and_then(|origin| {
        origin.validate_for_profile(Profile::Production)?;
        Ok(origin)
    });
    origin.map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid BACKROOM_PUBLIC_ORIGIN: {error}"),
        )
    })
}

fn signing_key(name: &str) -> io::Result<Secret<[u8; 32]>> {
    let encoded = env::var(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("{name} must be set")))?;
    let mut key = [0; 32];
    hex::decode_to_slice(encoded, &mut key).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} must contain exactly 32 hex-encoded bytes"),
        )
    })?;
    Ok(Secret::new(key))
}
