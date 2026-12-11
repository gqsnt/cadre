//! Database layer (`Data`), injected `Clock`, per-request active-transaction escape guard,
//! and guarded `Tx<'a>` handle implementing `toasty::Executor`.

use std::{
    future::Future,
    marker::PhantomData,
    ops::{Deref, DerefMut},
    panic::Location,
    sync::Arc,
};

use async_trait::async_trait;
use cadre_core::{
    AfterCommit, Clock, CommitWitness, Profile, SavepointGuard, SharedClock, SystemClock,
    TxTracker, TxTrackerGuard,
};
use cadre_route::Mountable;
use jiff::Timestamp;
use toasty::{Executor, Transaction};
use toasty_core::{
    Schema,
    driver::{
        Capability, Dialect, ExecResponse,
        operation::{RawSql, TransactionMode},
    },
    stmt,
};
use topcoat::{
    Error, Result,
    context::{ContextMap, Cx, try_context},
    router::{Body, Layer, Next, Path, RouteFuture, RouterBuilder},
};

use crate::{
    database::{Database, DatabaseHandle, DatabaseMap, PrimaryDb},
    models::{MissingFrameworkModelsError, verify_db_models},
};

#[derive(Clone, Copy)]
pub(crate) struct DataLayerMounted;

#[derive(Clone)]
struct DataConfig {
    databases: DatabaseMap,
    clock: Arc<dyn Clock>,
    cursor_key: [u8; 32],
    explicit_cursor_key: bool,
}

/// Per-dispatch request frame installed by [`Data`]'s pathless layer.
///
/// Tracks whether a [`Tx`] is currently open for this request so any accidental
/// `db(cx)` or nested `begin*(cx, ...)` fails fast with a `500` naming both call sites.
#[derive(Clone)]
pub(crate) struct DataFrame {
    config: Arc<DataConfig>,
    tx_tracker: TxTracker,
}

impl DataFrame {
    pub(crate) fn cursor_key(&self) -> &[u8; 32] {
        &self.config.cursor_key
    }

    pub(crate) fn now_utc(&self) -> Timestamp {
        self.config.clock.now_utc()
    }
}

pub(crate) fn data_frame(cx: &Cx) -> Result<&DataFrame> {
    try_context::<DataFrame>(cx).ok_or_else(|| {
        Error::msg("cadre_data::Data layer is not mounted on this Router (call `.mount(&data)`)")
    })
}

/// Database, clock, and cursor-key configuration mounted onto a Topcoat [`RouterBuilder`].
///
/// Mount via `Router::builder().mount(&data)...`. Every dispatched request receives a fresh
/// per-request active-transaction guard, access to the registered database handles, and the
/// injected [`Clock`].
#[derive(Clone)]
pub struct Data {
    config: Arc<DataConfig>,
}

impl std::fmt::Debug for Data {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Data")
            .field("tables", &self.db().schema().db.tables.len())
            .field("cursor_key", &"[REDACTED]")
            .finish()
    }
}

impl Data {
    /// Creates a new [`Data`] handle backed by `db`, [`SystemClock`], and an ephemeral
    /// per-process random cursor HMAC key.
    ///
    /// For `Profile::Production` (multi-instance deployments or cursors that survive restarts),
    /// configure a persistent 32-byte key via [`Data::with_cursor_key`] — [`Data::verify_for_profile`]
    /// and [`CadreApp::build`](crate::CadreApp::build) fail loudly if Production uses an ephemeral key.
    ///
    /// # Panics
    ///
    /// Panics if the OS random generator fails.
    #[must_use]
    pub fn new(db: toasty::Db) -> Self {
        let mut cursor_key = [0u8; 32];
        getrandom::fill(&mut cursor_key).expect("OS CSPRNG failed for cursor key");
        Self {
            config: Arc::new(DataConfig {
                databases: DatabaseMap::new(db),
                clock: Arc::new(SystemClock),
                cursor_key,
                explicit_cursor_key: false,
            }),
        }
    }

    /// Registers or replaces the handle for the database marker `D`.
    #[must_use]
    pub fn with_database<D: Database>(mut self, db: toasty::Db) -> Self {
        let config = Arc::make_mut(&mut self.config);
        config.databases.register::<D>(db);
        self
    }

    /// Replaces the clock used by [`now_utc`], [`Tx::now_utc`], and transactional outbox enqueueing.
    #[must_use]
    pub fn with_clock<C: Clock>(mut self, clock: C) -> Self {
        let cfg = Arc::make_mut(&mut self.config);
        cfg.clock = Arc::new(clock);
        self
    }

    /// Installs an explicit 32-byte secret key for sealing and authenticating pagination cursors
    /// (required in `Profile::Production`).
    #[must_use]
    pub fn with_cursor_key(mut self, key: [u8; 32]) -> Self {
        let cfg = Arc::make_mut(&mut self.config);
        cfg.cursor_key = key;
        cfg.explicit_cursor_key = true;
        self
    }

    /// Returns whether an explicit persistent cursor signing key was configured via
    /// [`Data::with_cursor_key`].
    #[must_use]
    pub fn has_explicit_cursor_key(&self) -> bool {
        self.config.explicit_cursor_key
    }

    /// Returns a clone of the primary database handle.
    #[must_use]
    pub fn db(&self) -> toasty::Db {
        self.config.databases.primary()
    }

    /// Verifies that every `cadre-data` framework model (such as `cadre_outbox` and `cadre_flash`)
    /// is present in the connected `toasty::Db`'s compiled schema.
    pub fn verify_models(&self) -> std::result::Result<(), MissingFrameworkModelsError> {
        verify_db_models(&self.db())
    }

    /// Verifies both registered framework models and that `Profile::Production` has an explicit
    /// cursor signing key configured.
    pub fn verify_for_profile(&self, profile: Profile) -> Result<()> {
        self.verify_models()?;
        if profile == Profile::Production && !self.config.explicit_cursor_key {
            return Err(Error::msg(
                "Profile::Production requires an explicit persistent 32-byte cursor key via `Data::with_cursor_key(...)` (ephemeral random keys break multi-instance deploys and restarts)",
            ));
        }
        Ok(())
    }

    /// Panics at startup if any `cadre-data` framework table is missing from the connected `Db`.
    #[track_caller]
    pub fn assert_models_registered(&self) {
        if let Err(err) = self.verify_models() {
            panic!("{err}");
        }
    }
}

/// Pathless Topcoat layer installed by mounting [`Data`].
struct DataLayer {
    config: Arc<DataConfig>,
}

impl Layer for DataLayer {
    fn path(&self) -> Option<&Path> {
        None
    }

    fn context(&self) -> ContextMap {
        let mut map = ContextMap::new();
        map.insert(DataLayerMounted);
        map
    }

    fn handle<'cx>(&'cx self, cx: &'cx Cx, body: Body, next: Next<'cx>) -> RouteFuture<'cx> {
        let tx_tracker = TxTracker::new();
        let frame = DataFrame {
            config: Arc::clone(&self.config),
            tx_tracker: tx_tracker.clone(),
        };
        Box::pin(async move {
            let scoped = cx.with(frame).with(tx_tracker);
            next.run(&scoped, body).await
        })
    }
}

impl Mountable for Data {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder.layer(DataLayer {
            config: self.config,
        })
    }
}

impl Mountable for &Data {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder.layer(DataLayer {
            config: Arc::clone(&self.config),
        })
    }
}

fn enter_tracker(
    tracker: &TxTracker,
    caller: &'static Location<'static>,
) -> Result<TxTrackerGuard> {
    tracker.enter(caller).map_err(|started_at| Error::msg(format!(
        "nested `cadre_data::begin*` at {caller} while transaction started at {started_at} is still active; use `tx.savepoint()` or pass `&mut tx` instead"
    )))
}

/// Returns an owned [`toasty::Db`] handle for the primary database.
///
/// Fails fast with `500` naming both call sites if a [`Tx`] is currently active on `cx`,
/// preventing helpers from silently escaping an open transaction onto a second connection
/// (or deadlocking against an active SQLite write lock).
#[track_caller]
pub fn db(cx: &Cx) -> Result<toasty::Db> {
    db_for::<PrimaryDb>(cx)
}

/// Returns the handle registered for `D`, with the same active-transaction guard as [`db`].
#[track_caller]
pub fn db_for<D: Database>(cx: &Cx) -> Result<toasty::Db> {
    Ok(database::<D>(cx)?.db)
}

/// Gets a typed handle with the current request's clock and transaction guard.
#[track_caller]
pub fn database<D: Database>(cx: &Cx) -> Result<DatabaseHandle<D>> {
    let caller = Location::caller();
    let frame = data_frame(cx)?;
    if let Some(started_at) = frame.tx_tracker.active_location() {
        return Err(Error::msg(format!(
            "cannot call `cadre_data::db(cx)` or `cadre_data::db_for(cx)` at {caller} while transaction started at {started_at} is active; pass `&mut tx` instead"
        )));
    }
    let mut handle = frame
        .config
        .databases
        .handle::<D>(SharedClock(frame.config.clock.clone()))
        .ok_or_else(|| Error::msg(format!("database `{}` is not registered on Data", D::NAME)))?;
    handle.tracker = Some(frame.tx_tracker.clone());
    Ok(handle)
}

/// Returns the current UTC timestamp from the [`Clock`] installed on [`Data`].
///
/// Always prefer this (or [`Tx::now_utc`]) over `jiff::Timestamp::now()` so tests using
/// [`cadre_core::TestClock`] remain deterministic.
pub fn now_utc(cx: &Cx) -> Result<Timestamp> {
    Ok(data_frame(cx)?.now_utc())
}

/// Guarded transaction for database marker `D`, defaulting to [`PrimaryDb`].
///
/// Carries the injected [`Clock`] and, for HTTP requests, the active-transaction frame guard.
///
/// - Implements [`toasty::Executor`], so model queries (`Order::filter(...).exec(&mut tx)`),
///   inserts (`Refund::create()...exec(&mut tx)`), and raw SQL work directly with `&mut tx`.
/// - Implements `Deref`/`DerefMut<Target = toasty::Transaction<'a>>` for explicit access
///   to the underlying Toasty transaction.
/// - Dropping an uncommitted `Tx` automatically rolls back the inner transaction and releases
///   the request frame's active-transaction guard.
/// - Has private fields — application code cannot forge a `Tx` outside `begin` / `begin_immediate`.
pub struct Tx<'a, D: Database = PrimaryDb> {
    database: PhantomData<fn() -> D>,
    inner: Transaction<'a>,
    clock: Arc<dyn Clock>,
    tx_id: Option<u64>,
    is_savepoint: bool,
    tracker: Option<TxTracker>,
    _guard: Option<TxTrackerGuard>,
    _savepoint_guard: Option<SavepointGuard>,
}

impl<D: Database> std::fmt::Debug for Tx<'_, D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tx")
            .field("request_guarded", &self.tx_id.is_some())
            .field("tx_id", &self.tx_id)
            .field("is_savepoint", &self.is_savepoint)
            .finish()
    }
}

impl<'a> Tx<'a> {
    /// Begins a deferred transaction outside an HTTP request (for background workers and tests).
    pub async fn begin_detached<C: Clock>(
        db: &'a mut toasty::Db,
        clock: C,
    ) -> toasty::Result<Self> {
        let inner = db.transaction().await?;
        Ok(Self {
            database: PhantomData,
            inner,
            clock: Arc::new(clock),
            tx_id: None,
            is_savepoint: false,
            tracker: None,
            _guard: None,
            _savepoint_guard: None,
        })
    }

    /// Begins a primary database write transaction outside an HTTP request.
    ///
    /// Uses SQLite's immediate mode when available.
    pub async fn begin_immediate_detached<C: Clock>(
        db: &'a mut toasty::Db,
        clock: C,
    ) -> toasty::Result<Self> {
        Self::begin_write_detached(db, clock).await
    }
}

impl<'a, D: Database> Tx<'a, D> {
    pub(crate) fn tx_id(&self) -> Option<u64> {
        self.tx_id
    }

    /// Begins a write transaction on the supplied handle for `D` outside an HTTP request.
    pub async fn begin_write_detached<C: Clock>(
        db: &'a mut toasty::Db,
        clock: C,
    ) -> toasty::Result<Self> {
        let inner = begin_write_raw(db).await?;
        Ok(Self {
            database: PhantomData,
            inner,
            clock: Arc::new(clock),
            tx_id: None,
            is_savepoint: false,
            tracker: None,
            _guard: None,
            _savepoint_guard: None,
        })
    }

    /// Returns the current UTC timestamp from the injected [`Clock`].
    #[must_use]
    pub fn now_utc(&self) -> Timestamp {
        self.clock.now_utc()
    }

    /// Starts a nested savepoint inside this transaction without clearing the outer request guard.
    pub async fn savepoint(&mut self) -> toasty::Result<Tx<'_, D>> {
        let sp_guard = self.tracker.as_ref().map(TxTracker::enter_savepoint);
        let inner = self.inner.transaction().await?;
        Ok(Tx {
            database: PhantomData,
            inner,
            clock: Arc::clone(&self.clock),
            tx_id: self.tx_id,
            is_savepoint: true,
            tracker: self.tracker.clone(),
            _guard: None,
            _savepoint_guard: sp_guard,
        })
    }

    /// Commits the transaction and clears the active-transaction request guard.
    pub async fn commit(self) -> toasty::Result<()> {
        let Self {
            inner,
            _guard,
            _savepoint_guard,
            ..
        } = self;
        let res = inner.commit().await;
        drop(_savepoint_guard);
        drop(_guard);
        res
    }

    /// Commits the outer transaction and, **ONLY** if `commit()` succeeds, runs the post-commit
    /// effect `after` (such as a `cadre_auth::SessionCookie`, `Option<SessionCookie>`, or tuple of
    /// post-commit effects).
    ///
    /// - If `commit()` fails, `after` is dropped untouched (zero cookies staged).
    /// - Refuses to run on nested savepoints (`tx.savepoint()`), since savepoint release does not
    ///   guarantee outer commit.
    pub async fn commit_and<A: AfterCommit>(self, after: A) -> Result<()> {
        if self.is_savepoint {
            return Err(Error::msg(
                "cannot call `Tx::commit_and` on a nested savepoint; commit post-commit effects on the outer `Tx` instead",
            ));
        }
        let Self {
            inner,
            tx_id,
            _guard,
            _savepoint_guard,
            ..
        } = self;
        let res = inner.commit().await;
        drop(_savepoint_guard);
        drop(_guard);
        res?;
        let witness = match tx_id {
            Some(id) => CommitWitness::for_tracked_tx(id),
            None => CommitWitness::for_external_commit(),
        };
        after.run_after_commit(witness).map_err(Into::into)
    }

    /// Explicitly rolls back the transaction and clears the active-transaction request guard.
    pub async fn rollback(self) -> toasty::Result<()> {
        let Self {
            inner,
            _guard,
            _savepoint_guard,
            ..
        } = self;
        let res = inner.rollback().await;
        drop(_savepoint_guard);
        drop(_guard);
        res
    }
}

impl<'a, D: Database> Deref for Tx<'a, D> {
    type Target = Transaction<'a>;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl<D: Database> DerefMut for Tx<'_, D> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

#[async_trait]
impl<D: Database> Executor for Tx<'_, D> {
    async fn transaction(&mut self) -> toasty::Result<Transaction<'_>> {
        self.inner.transaction().await
    }

    async fn exec_untyped(&mut self, stmt: stmt::Statement) -> toasty::Result<ExecResponse> {
        self.inner.exec_untyped(stmt).await
    }

    async fn exec_raw_sql(&mut self, raw: RawSql) -> toasty::Result<ExecResponse> {
        self.inner.exec_raw_sql(raw).await
    }

    fn capability(&mut self) -> &Capability {
        self.inner.capability()
    }

    fn schema(&mut self) -> &Arc<Schema> {
        self.inner.schema()
    }
}

#[async_trait]
impl<D: Database> Executor for DatabaseHandle<D> {
    async fn transaction(&mut self) -> toasty::Result<Transaction<'_>> {
        self.db.transaction().await
    }

    async fn exec_untyped(&mut self, stmt: stmt::Statement) -> toasty::Result<ExecResponse> {
        self.db.exec_untyped(stmt).await
    }

    async fn exec_raw_sql(&mut self, raw: RawSql) -> toasty::Result<ExecResponse> {
        self.db.exec_raw_sql(raw).await
    }

    fn capability(&mut self) -> &Capability {
        self.db.capability()
    }

    fn schema(&mut self) -> &Arc<Schema> {
        Executor::schema(&mut self.db)
    }
}

impl<D: Database> DatabaseHandle<D> {
    /// Begins a write transaction, acquiring the SQLite write lock immediately.
    #[track_caller]
    pub fn begin(&mut self) -> impl Future<Output = Result<Tx<'_, D>>> + Send {
        start_transaction(
            &mut self.db,
            self.clock.0.clone(),
            self.tracker.clone(),
            Mode::Write,
            Location::caller(),
        )
    }

    /// Begins a read-only transaction on this database.
    #[track_caller]
    pub fn begin_read(&mut self) -> impl Future<Output = Result<Tx<'_, D>>> + Send {
        start_transaction(
            &mut self.db,
            self.clock.0.clone(),
            self.tracker.clone(),
            Mode::ReadOnly,
            Location::caller(),
        )
    }
}

/// Begins a standard transaction on the primary database, guarded by the request frame.
///
/// Use [`begin_write`] for SQLite read-then-write flows that need the write lock up front.
#[track_caller]
pub fn begin<'a>(
    cx: &'a Cx,
    db: &'a mut toasty::Db,
) -> impl Future<Output = Result<Tx<'a>>> + Send + 'a {
    begin_for::<PrimaryDb>(cx, db)
}

/// Begins a standard transaction on the supplied handle for `D`, guarded by the request frame.
///
/// Obtain the handle with [`db_for::<D>`](db_for).
#[track_caller]
pub fn begin_for<'a, D: Database>(
    cx: &'a Cx,
    db: &'a mut toasty::Db,
) -> impl Future<Output = Result<Tx<'a, D>>> + Send + 'a {
    begin_guarded(cx, db, false, Location::caller())
}

/// Begins a write transaction on the primary database, guarded by the request frame.
#[track_caller]
pub fn begin_write<'a>(
    cx: &'a Cx,
    db: &'a mut toasty::Db,
) -> impl Future<Output = Result<Tx<'a>>> + Send + 'a {
    begin_write_for::<PrimaryDb>(cx, db)
}

/// Begins a write transaction on the supplied handle for `D`, guarded by the request frame.
///
/// Obtain the handle with [`db_for::<D>`](db_for). SQLite acquires its write lock at
/// `BEGIN IMMEDIATE`. PostgreSQL uses a standard transaction.
#[track_caller]
pub fn begin_write_for<'a, D: Database>(
    cx: &'a Cx,
    db: &'a mut toasty::Db,
) -> impl Future<Output = Result<Tx<'a, D>>> + Send + 'a {
    begin_guarded(cx, db, true, Location::caller())
}

/// Begins a primary database write transaction. Delegates to [`begin_write`].
#[track_caller]
pub fn begin_immediate<'a>(
    cx: &'a Cx,
    db: &'a mut toasty::Db,
) -> impl Future<Output = Result<Tx<'a>>> + Send + 'a {
    begin_write(cx, db)
}

/// Begins a raw write transaction using immediate mode on SQLite and standard mode elsewhere.
pub async fn begin_write_raw(db: &mut toasty::Db) -> toasty::Result<Transaction<'_>> {
    if matches!(db.capability().sql, Some(Dialect::Sqlite)) {
        db.transaction_builder()
            .mode(TransactionMode::Immediate)
            .begin()
            .await
    } else {
        db.transaction().await
    }
}

async fn begin_guarded<'a, D: Database>(
    cx: &Cx,
    db: &'a mut toasty::Db,
    write: bool,
    caller: &'static Location<'static>,
) -> Result<Tx<'a, D>> {
    let frame = data_frame(cx)?;
    start_transaction(
        db,
        frame.config.clock.clone(),
        Some(frame.tx_tracker.clone()),
        if write { Mode::Write } else { Mode::Standard },
        caller,
    )
    .await
}

enum Mode {
    Standard,
    ReadOnly,
    Write,
}

async fn start_transaction<'a, D: Database>(
    db: &'a mut toasty::Db,
    clock: Arc<dyn Clock>,
    tracker: Option<TxTracker>,
    mode: Mode,
    caller: &'static Location<'static>,
) -> Result<Tx<'a, D>> {
    let guard = tracker
        .as_ref()
        .map(|t| enter_tracker(t, caller))
        .transpose()?;
    let inner = match mode {
        Mode::Standard => db.transaction().await?,
        Mode::ReadOnly => db.transaction_builder().read_only(true).begin().await?,
        Mode::Write => begin_write_raw(db).await?,
    };
    Ok(Tx {
        database: PhantomData,
        inner,
        clock,
        tx_id: guard.as_ref().map(TxTrackerGuard::tx_id),
        is_savepoint: false,
        tracker,
        _guard: guard,
        _savepoint_guard: None,
    })
}
