//! A notes app using Cadre's default configuration and layers.

pub mod handlers;
pub mod models;
pub mod routes;

pub use handlers::{CreateNoteForm, api_notes, create_note, home};
pub use models::{Note, NoteId};
pub use routes::AppRoutes;

use cadre::{Db, MigrationFile, MigrationSet, Result, begin_write_raw};
use jiff::Timestamp;

pub const PRIMARY_SCHEMA: cadre::Schema = cadre::Schema {
    models: || toasty::models!(Note),
    migrations: |_| {
        const INITIAL: MigrationFile =
            MigrationFile::new(1, "initial", include_str!("../migrations/0001_initial.sql"));
        MigrationSet::new(&[INITIAL])
    },
};

pub fn app() -> cadre::App {
    cadre::app!()
        .primary(PRIMARY_SCHEMA)
        .routes(|_| Ok(AppRoutes::new()))
}

/// Installs the welcome note once.
pub async fn seed_demo(mut db: Db, now: Timestamp) -> Result<()> {
    const TITLE: &str = "Welcome to Starter";
    const BODY: &str = "Create a note to get started.";

    let mut tx = begin_write_raw(&mut db).await?;
    let existing = Note::filter(Note::fields().title().eq(TITLE))
        .filter(Note::fields().body().eq(BODY))
        .first()
        .exec(&mut tx)
        .await?;
    if existing.is_none() {
        Note::create()
            .title(TITLE)
            .body(BODY)
            .created_at(now)
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}
