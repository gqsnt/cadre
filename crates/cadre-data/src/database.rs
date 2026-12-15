//! Type-level identities for databases registered with Cadre.

use std::{any::TypeId, collections::HashMap, fmt, marker::PhantomData, sync::Arc};

use cadre_core::{SharedClock, TxTracker};
use toasty::{Db as RawDb, migration::MigrationSet};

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
///
/// The marker defaults to [`PrimaryDb`]. Use [`Db::begin`] for a write
/// transaction or [`Db::begin_read`] for a read-only transaction.
pub struct Db<D: Database = PrimaryDb> {
    pub(crate) db: RawDb,
    pub(crate) clock: SharedClock,
    pub(crate) tracker: Option<TxTracker>,
    // Only the HTTP layer binds auth proofs and session effects to tracker IDs.
    pub(crate) request_bound: bool,
    marker: PhantomData<fn() -> D>,
}

impl<D: Database> fmt::Debug for Db<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Db")
            .field("name", &D::NAME)
            .finish_non_exhaustive()
    }
}

impl<D: Database> Db<D> {
    /// Wraps an opened database with its transaction clock.
    pub fn new(db: RawDb, clock: SharedClock) -> Self {
        Self {
            db,
            clock,
            tracker: None,
            request_bound: false,
            marker: PhantomData,
        }
    }

    /// Clones the raw Toasty pool for untracked runtime, script and test code.
    ///
    /// Scoped handles always reject raw access because a clone could bypass a later
    /// transaction guard. Run queries directly on this handle or its transaction.
    pub fn raw(&self) -> topcoat::Result<RawDb> {
        if self.tracker.is_some() {
            let scope = if self.request_bound {
                "request-scoped"
            } else {
                "job or routine"
            };
            return Err(topcoat::Error::msg(format!(
                "cannot call Db::raw() on a {scope} handle for database `{}`. Use .exec(&mut db) or .exec(&mut tx)",
                D::NAME
            )));
        }
        Ok(self.db.clone())
    }
}

/// Open databases indexed by marker, including the primary database as [`PrimaryDb`].
#[derive(Clone)]
pub struct DatabaseMap {
    databases: Arc<HashMap<TypeId, RawDb>>,
}

impl DatabaseMap {
    /// Creates a map containing the primary database.
    #[must_use]
    pub fn new(primary: RawDb) -> Self {
        Self {
            databases: Arc::new(HashMap::from([(TypeId::of::<PrimaryDb>(), primary)])),
        }
    }

    /// Registers or replaces the database for marker `D`.
    #[must_use]
    pub fn with_database<D: Database>(mut self, db: RawDb) -> Self {
        self.register::<D>(db);
        self
    }

    pub(crate) fn register<D: Database>(&mut self, db: RawDb) {
        Arc::make_mut(&mut self.databases).insert(TypeId::of::<D>(), db);
    }

    fn trackers(&self, primary: &TxTracker) -> HashMap<TypeId, TxTracker> {
        self.databases
            .keys()
            .map(|&id| {
                let tracker = if id == TypeId::of::<PrimaryDb>() {
                    primary.clone()
                } else {
                    primary.sibling()
                };
                (id, tracker)
            })
            .collect()
    }

    /// Returns a handle to the primary database.
    #[must_use]
    pub fn primary(&self) -> RawDb {
        self.databases[&TypeId::of::<PrimaryDb>()].clone()
    }

    /// Returns the database registered for marker `D`, if present.
    #[must_use]
    pub fn db_for<D: Database>(&self) -> Option<RawDb> {
        self.databases.get(&TypeId::of::<D>()).cloned()
    }

    /// Returns a typed handle using the supplied transaction clock.
    pub fn handle<D: Database>(&self, clock: SharedClock) -> Option<Db<D>> {
        self.db_for::<D>().map(|db| Db::new(db, clock))
    }
}

/// Internal resolution scope shared by all handles for an operation.
/// Clones share transaction slots. A new scope always gets fresh slots.
#[doc(hidden)]
#[derive(Clone)]
pub struct DatabaseScope {
    databases: DatabaseMap,
    clock: SharedClock,
    trackers: Arc<HashMap<TypeId, TxTracker>>,
}

impl DatabaseScope {
    pub fn new(databases: DatabaseMap, clock: SharedClock) -> Self {
        Self::with_primary(databases, clock, &TxTracker::new())
    }

    pub(crate) fn with_primary(
        databases: DatabaseMap,
        clock: SharedClock,
        primary: &TxTracker,
    ) -> Self {
        Self {
            trackers: Arc::new(databases.trackers(primary)),
            databases,
            clock,
        }
    }

    pub(crate) fn tracker<D: Database>(&self) -> Option<&TxTracker> {
        self.trackers.get(&TypeId::of::<D>())
    }

    pub fn handle<D: Database>(&self) -> Option<Db<D>> {
        let mut db = self.databases.handle::<D>(self.clock.clone())?;
        db.tracker = Some(self.trackers[&TypeId::of::<D>()].clone());
        Some(db)
    }

    pub fn primary(&self) -> Db {
        self.handle()
            .expect("DatabaseMap always contains PrimaryDb")
    }
}
