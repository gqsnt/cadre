//! Type-level identities for databases registered with Cadre.

/// Identifies a database and its application schema.
pub trait Database: Send + Sync + 'static {
    /// Name used to identify this database in diagnostics.
    const NAME: &'static str;

    /// Application models for this database.
    fn models() -> toasty::ModelSet;

    /// Embedded migrations for this database.
    fn migrations() -> toasty::migration::MigrationSet {
        toasty::migration::MigrationSet::default()
    }
}

/// Marker for the default database.
pub struct PrimaryDb;

impl Database for PrimaryDb {
    const NAME: &'static str = "main";

    fn models() -> toasty::ModelSet {
        toasty::ModelSet::new()
    }
}
