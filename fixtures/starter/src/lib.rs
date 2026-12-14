//! A notes app using Cadre's default configuration and layers.

pub mod handlers;
pub mod models;
pub mod routes;

pub use handlers::{CreateNoteForm, api_notes, create_note, home};
pub use models::{Note, NoteId};
pub use routes::AppRoutes;

use cadre::{
    BindingFormatExt, Format, MigrationFile, MigrationSet, Result, RouteSet, begin_write_raw,
    toasty::Db as RawDb,
};
use jiff::Timestamp;

pub const PRIMARY_SCHEMA: cadre::Schema = cadre::Schema::sqlite(|| toasty::models!(Note), {
    const INITIAL: MigrationFile =
        MigrationFile::new(1, "initial", include_str!("../migrations/0001_initial.sql"));
    MigrationSet::new(&[INITIAL])
});

pub fn app() -> cadre::App {
    cadre::app!()
        .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
        .bind_routes(|r: AppRoutes| {
            RouteSet::new(&r.root)
                .mount(
                    r.home
                        .page_with_deps(r.clone(), handlers::home)
                        .format(Format::Html),
                )
                .mount(
                    r.create_note
                        .route_with_deps(r.clone(), handlers::create_note)
                        .format(Format::Html),
                )
                .mount(
                    r.api_notes
                        .route_deps(handlers::api_notes)
                        .format(Format::Json),
                )
                .mount(r.health)
        })
}

/// Installs the welcome note once.
pub async fn seed_demo(mut db: RawDb, now: Timestamp) -> Result<()> {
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
