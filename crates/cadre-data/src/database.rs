//! Type-level identities for databases registered with Cadre.

use std::{any::TypeId, collections::HashMap, fmt, marker::PhantomData, sync::Arc};

use cadre_core::{SharedClock, TxTracker};
use toasty::{Db, migration::MigrationSet};

/// Database backend selected by the application.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Driver {
    Sqlite,
    Postgres,
}

/// A named database marker.
pub trait Database: Send + Sync + 'static {
    /// Name used for configuration and diagnostics.
    const NAME: &'static str;
}

/// Marker for the default database.
pub struct PrimaryDb;

impl Database for PrimaryDb {
    const NAME: &'static str = "main";
}

/// Models and migrations bound to a single backend.
#[derive(Clone, Copy)]
pub struct Schema {
    driver: Driver,
    models: fn() -> toasty::ModelSet,
    migrations: MigrationSet,
}

impl Schema {
    /// Declares a SQLite schema and its migrations.
    pub const fn sqlite(models: fn() -> toasty::ModelSet, migrations: MigrationSet) -> Self {
        Self {
            driver: Driver::Sqlite,
            models,
            migrations,
        }
    }

    /// Declares a PostgreSQL schema and its migrations.
    pub const fn postgres(models: fn() -> toasty::ModelSet, migrations: MigrationSet) -> Self {
        Self {
            driver: Driver::Postgres,
            models,
            migrations,
        }
    }

    /// Returns the database backend.
    pub const fn driver(&self) -> Driver {
        self.driver
    }

    /// Builds the application model set.
    pub fn models(&self) -> toasty::ModelSet {
        (self.models)()
    }

    /// Returns the application migrations for this schema.
    pub const fn migrations(&self) -> MigrationSet {
        self.migrations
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
