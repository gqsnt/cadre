//! Repeatable non-production development seed for Starter Kit.
//!
//! Starter works out of the box on a completely empty database with direct registration.
//! Running `starter-kit-seed` in development or test installs one optional verified demo account
//! (`ari@starter.local` / `starter-demo-pass`) idempotently so a developer can explore the signed-in
//! shell immediately without registering first.

use cadre::{PasswordHasher, Result, RuntimeScope, auth::PasswordHasherConfig};

use crate::models::{Account, Theme};

pub const DEMO_EMAIL: &str = "ari@starter.local";
pub const DEMO_DISPLAY_NAME: &str = "Ari Morgan";
pub const DEMO_PASSWORD: &str = "starter-demo-pass";

/// Installs the optional development demo account once. Refuses `Profile::Production`.
pub async fn seed_demo(runtime: &RuntimeScope) -> Result<()> {
    runtime.require_non_production()?;
    let mut db = runtime.db()?;
    let mut tx = db.begin().await?;
    let now = tx.now_utc();

    let existing = Account::filter(Account::fields().email().eq(DEMO_EMAIL))
        .first()
        .exec(&mut tx)
        .await?;
    if existing.is_none() {
        let hasher = PasswordHasher::new(PasswordHasherConfig::default())?;
        // Synthetic credential confined to the non-production seed command.
        let password_hash = hasher.hash_password(DEMO_PASSWORD).await?;
        Account::create()
            .email(DEMO_EMAIL.to_owned())
            .display_name(DEMO_DISPLAY_NAME.to_owned())
            .password_hash(password_hash)
            .verified_at(Some(now))
            .theme(Theme::System)
            .deleted_at(None)
            .created_at(now)
            .updated_at(now)
            .exec(&mut tx)
            .await?;
    }

    tx.commit().await?;
    Ok(())
}
