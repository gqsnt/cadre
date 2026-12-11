//! Type-level identities for databases registered with Cadre.

use std::{any::TypeId, collections::HashMap, fmt, marker::PhantomData, sync::Arc};

use cadre_core::{SharedClock, TxTracker};
use serde::Deserialize;
use toasty::{Db, migration::MigrationSet};

/// Database backend selected by the application.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub enum DatabaseDriver {
    #[default]
    Sqlite,
    Postgres,
    Mysql,
}

impl TryFrom<String> for DatabaseDriver {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "sqlite" => Ok(Self::Sqlite),
            "postgres" => Ok(Self::Postgres),
            "mysql" => Ok(Self::Mysql),
            _ => Err("invalid database driver"),
        }
    }
}

/// Identifies a database and its application schema.
pub trait Database: Send + Sync + 'static {
    /// Name used to identify this database in diagnostics.
    const NAME: &'static str;

    /// Application models for this database.
    fn models() -> toasty::ModelSet;

    /// Embedded migrations for the selected backend.
    fn migrations(_driver: DatabaseDriver) -> MigrationSet {
        MigrationSet::default()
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

/// An opened database associated with its registered marker.
pub struct DatabaseHandle<D: Database = PrimaryDb> {
    pub(crate) db: Db,
    pub(crate) clock: SharedClock,
    pub(crate) tracker: Option<TxTracker>,
    marker: PhantomData<fn() -> D>,
}

impl<D: Database> fmt::Debug for DatabaseHandle<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatabaseHandle")
            .field("name", &D::NAME)
            .finish_non_exhaustive()
    }
}

impl<D: Database> DatabaseHandle<D> {
    /// Wraps an opened database with its transaction clock.
    pub fn new(db: Db, clock: SharedClock) -> Self {
        Self {
            db,
            clock,
            tracker: None,
            marker: PhantomData,
        }
    }

    /// Returns another handle to this database.
    #[must_use]
    pub fn db(&self) -> Db {
        self.db.clone()
    }
}

/// Open databases indexed by marker, including the primary database as [`PrimaryDb`].
#[derive(Clone)]
pub struct DatabaseMap {
    databases: Arc<HashMap<TypeId, Db>>,
}

impl DatabaseMap {
    /// Creates a map containing the primary database.
    #[must_use]
    pub fn new(primary: Db) -> Self {
        Self {
            databases: Arc::new(HashMap::from([(TypeId::of::<PrimaryDb>(), primary)])),
        }
    }

    /// Registers or replaces the database for marker `D`.
    #[must_use]
    pub fn with_database<D: Database>(mut self, db: Db) -> Self {
        self.register::<D>(db);
        self
    }

    pub(crate) fn register<D: Database>(&mut self, db: Db) {
        Arc::make_mut(&mut self.databases).insert(TypeId::of::<D>(), db);
    }

    /// Returns a handle to the primary database.
    #[must_use]
    pub fn primary(&self) -> Db {
        self.databases[&TypeId::of::<PrimaryDb>()].clone()
    }

    /// Returns the database registered for marker `D`, if present.
    #[must_use]
    pub fn db_for<D: Database>(&self) -> Option<Db> {
        self.databases.get(&TypeId::of::<D>()).cloned()
    }

    /// Returns a typed handle using the supplied transaction clock.
    pub fn handle<D: Database>(&self, clock: SharedClock) -> Option<DatabaseHandle<D>> {
        self.db_for::<D>().map(|db| DatabaseHandle::new(db, clock))
    }
}
