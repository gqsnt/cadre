//! Database layer (`Data`), injected `Clock`, per-marker transaction guard,
//! and guarded [`Tx`] and [`ReadTx`] handles implementing [`toasty::Executor`].

use std::{future::Future, marker::PhantomData, panic::Location, sync::Arc};

mod read;
pub use read::ReadTx;

use async_trait::async_trait;
use cadre_core::{
    AfterCommit, Clock, CommitWitness, Profile, QueryGuard, SavepointGuard, SharedClock,
    SystemClock, TxTracker, TxTrackerGuard,
};
use cadre_route::Mountable;
use futures_util::TryFutureExt;
use jiff::Timestamp;
use toasty::{Executor, Transaction};
use toasty_core::{
    Schema,
    driver::{
        Capability, Dialect, ExecResponse, Rows,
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
    database::{Database, DatabaseMap, DatabaseScope, Db, PrimaryDb},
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
/// Each database marker has its own tracker. [`db`] uses the primary tracker,
/// while [`db_for`] uses the selected marker's tracker. An active [`Tx`] blocks
/// lookups, queries on other handles and new transactions for that marker only.
#[derive(Clone)]
pub(crate) struct DataFrame {
    config: Arc<DataConfig>,
    scope: DatabaseScope,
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
            scope: DatabaseScope::with_primary(
                self.config.databases.clone(),
                SharedClock(self.config.clock.clone()),
                &tx_tracker,
            ),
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
    tracker.try_enter(caller).map_err(|conflict| match conflict {
        None => Error::msg(format!("cannot begin transaction at {caller} while a query is in flight on this database; finish or drop the query first")),
        Some(started_at) => Error::msg(format!(
            "nested `cadre_data::begin*` at {caller} while transaction started at {started_at} is still active; use `tx.savepoint()` or pass `&mut tx` instead"
        )),
    })
}

/// Returns an owned [`Db`] handle for the primary database.
///
/// Fails fast with `500` naming both call sites if a primary [`Tx`] is currently active on `cx`,
/// preventing helpers from silently escaping an open transaction onto a second connection
/// (or deadlocking against an active SQLite write lock).
#[track_caller]
pub fn db(cx: &Cx) -> Result<Db<PrimaryDb>> {
    db_for::<PrimaryDb>(cx)
}

/// Returns the handle registered for `D`, with the same active-transaction guard as [`db`].
#[track_caller]
pub fn db_for<D: Database>(cx: &Cx) -> Result<Db<D>> {
    database::<D>(cx)
}

impl<D: Database> cadre_route::FromCx for Db<D> {
    type Needs = cadre_core::env::Cons<cadre_core::env::DbKey<D>, cadre_core::env::Nil>;

    fn from_cx(cx: &Cx) -> Result<Self> {
        database(cx)
    }
}

/// Gets a typed handle with the current request's clock and transaction guard.
#[track_caller]
pub fn database<D: Database>(cx: &Cx) -> Result<Db<D>> {
    let caller = Location::caller();
    let frame = data_frame(cx)?;
    let mut handle = frame
        .scope
        .handle::<D>()
        .ok_or_else(|| Error::msg(format!("database `{}` is not registered on Data", D::NAME)))?;
    if let Some(started_at) = handle.tracker.as_ref().and_then(TxTracker::active_location) {
        return Err(Error::msg(format!(
            "cannot call `cadre_data::db(cx)` or `cadre_data::db_for(cx)` at {caller} while transaction started at {started_at} is active; pass `&mut tx` instead"
        )));
    }
    handle.request_bound = true;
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
/// Carries the injected [`Clock`] and the active transaction guard for scoped handles.
///
/// - Implements [`toasty::Executor`], so model queries (`Order::filter(...).exec(&mut tx)`),
///   inserts (`Refund::create()...exec(&mut tx)`), and raw SQL work directly with `&mut tx`.
/// - Does not dereference to a raw Toasty transaction. Use [`Tx::savepoint`] for nested work.
/// - Dropping an uncommitted `Tx` automatically rolls back the inner transaction and releases
///   the scope's active-transaction guard.
/// - Has private fields — application code cannot forge a `Tx` outside a [`Db`].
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
            .field("guarded", &self.tracker.is_some())
            .field("tx_id", &self.tx_id)
            .field("is_savepoint", &self.is_savepoint)
            .finish()
    }
}

impl<'a, D: Database> Tx<'a, D> {
    /// Select this database's tracker only for the duration of a command check.
    /// Keep the original request (and its primary session tracker) for the command.
    #[doc(hidden)]
    pub fn authorization_context(&self, cx: &Cx) -> Result<Cx> {
        let expected = data_frame(cx)?.scope.tracker::<D>();
        match (&self.tracker, expected, self.tx_id) {
            (Some(actual), Some(expected), Some(id))
                if actual.same_slot(expected) && actual.active_tx_id() == Some(id) =>
            {
                Ok(cx.with(actual.clone()))
            }
            _ => Err(Error::msg(
                "authorization requires this request's active database transaction",
            )),
        }
    }

    pub(crate) fn tx_id(&self) -> Option<u64> {
        self.tx_id
    }

    /// Returns the current UTC timestamp from the injected [`Clock`].
    #[must_use]
    pub fn now_utc(&self) -> Timestamp {
        self.clock.now_utc()
    }

    /// Starts a nested savepoint inside this transaction without clearing the outer transaction guard.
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

    /// Commits the transaction and clears the active transaction guard.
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

    /// Explicitly rolls back the transaction and clears the active transaction guard.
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

#[async_trait]
impl<D: Database> Executor for Tx<'_, D> {
    async fn transaction(&mut self) -> toasty::Result<Transaction<'_>> {
        if self.tracker.is_some() {
            return Err(toasty::Error::invalid_statement(
                "tracked transactions require `tx.savepoint()` instead of Executor::transaction",
            ));
        }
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

async fn guarded_query(
    tracker: Option<&TxTracker>,
    query: impl Future<Output = toasty::Result<ExecResponse>> + Send,
) -> toasty::Result<ExecResponse> {
    let Some(tracker) = tracker else {
        return query.await;
    };
    let guard = tracker.enter_query().map_err(|started_at| toasty::Error::invalid_statement(
        format!("cannot query Db while transaction started at {started_at} is active; pass `&mut tx` instead")
    ))?;
    let response = query.await?;
    Ok(guard_stream(response, guard))
}

fn guard_stream(mut response: ExecResponse, guard: QueryGuard) -> ExecResponse {
    if let Rows::Stream(rows) = &mut response.values
        && !rows.is_buffered()
    {
        let stream = futures_util::stream::try_unfold(
            (std::mem::take(rows), guard),
            |(mut rows, guard)| async move {
                Ok(rows
                    .next()
                    .await
                    .transpose()?
                    .map(|value| (value, (rows, guard))))
            },
        );
        *rows = stmt::ValueStream::from_stream(stream);
    }
    response
}

#[async_trait]
impl<D: Database> Executor for Db<D> {
    async fn transaction(&mut self) -> toasty::Result<Transaction<'_>> {
        if self.tracker.is_some() {
            return Err(toasty::Error::invalid_statement(
                "tracked databases require `db.begin()` or `db.begin_read()` instead of Executor::transaction",
            ));
        }
        self.db.transaction().await
    }

    async fn exec_untyped(&mut self, stmt: stmt::Statement) -> toasty::Result<ExecResponse> {
        guarded_query(self.tracker.as_ref(), self.db.exec_untyped(stmt)).await
    }

    async fn exec_raw_sql(&mut self, raw: RawSql) -> toasty::Result<ExecResponse> {
        guarded_query(self.tracker.as_ref(), self.db.exec_raw_sql(raw)).await
    }

    fn capability(&mut self) -> &Capability {
        self.db.capability()
    }

    fn schema(&mut self) -> &Arc<Schema> {
        Executor::schema(&mut self.db)
    }
}

impl<D: Database> Db<D> {
    /// Begins a write transaction, acquiring the SQLite write lock immediately.
    #[track_caller]
    pub fn begin(&mut self) -> impl Future<Output = Result<Tx<'_, D>>> + Send {
        start_transaction(self, Mode::Write, Location::caller())
    }

    /// Begins a [`ReadTx`] for model queries using the database's configured isolation.
    /// Use [`Db::begin`] for mutations and raw SQL.
    #[track_caller]
    pub fn begin_read(&mut self) -> impl Future<Output = Result<ReadTx<'_, D>>> + Send {
        start_transaction(self, Mode::ReadOnly, Location::caller()).map_ok(ReadTx)
    }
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

enum Mode {
    ReadOnly,
    Write,
}

async fn start_transaction<'a, D: Database>(
    handle: &'a mut Db<D>,
    mode: Mode,
    caller: &'static Location<'static>,
) -> Result<Tx<'a, D>> {
    let guard = handle
        .tracker
        .as_ref()
        .map(|t| enter_tracker(t, caller))
        .transpose()?;
    let db = &mut handle.db;
    let inner = match mode {
        Mode::ReadOnly => db.transaction_builder().read_only(true).begin().await?,
        Mode::Write => begin_write_raw(db).await?,
    };
    Ok(Tx {
        database: PhantomData,
        inner,
        clock: handle.clock.0.clone(),
        // Background operations share the exclusion guard, but delegated
        // proofs still require a transaction detached from HTTP authority.
        tx_id: guard
            .as_ref()
            .filter(|_| handle.request_bound)
            .map(TxTrackerGuard::tx_id),
        is_savepoint: false,
        tracker: handle.tracker.clone(),
        _guard: guard,
        _savepoint_guard: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn independent_scopes_on_the_same_pool_do_not_lock_each_other() -> Result<()> {
        let pool = toasty::Db::builder().connect("sqlite::memory:").await?;
        let databases = DatabaseMap::new(pool);
        let clock = SharedClock(Arc::new(cadre_core::TestClock::new(Timestamp::UNIX_EPOCH)));
        let first = DatabaseScope::new(databases.clone(), clock.clone());
        let second = DatabaseScope::new(databases, clock);
        let mut db = first.primary();
        let read = db.begin_read().await?;
        // Check admission directly, independent of SQLite's pool capacity.
        let peer = first.clone().primary();
        let other = second.primary();
        assert!(peer.tracker.as_ref().unwrap().enter_query().is_err());
        assert!(other.tracker.as_ref().unwrap().enter_query().is_ok());
        read.rollback().await?;
        assert!(peer.tracker.as_ref().unwrap().enter_query().is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn live_stream_blocks_transactions_until_eof_error_or_drop() {
        let tracker = TxTracker::new();
        let live = || {
            let rows = stmt::ValueStream::from_iter([Ok(1_i64)].into_iter());
            let mut response = ExecResponse::value_stream(rows);
            response.next_cursor = Some(Box::new(1_i64.into()));
            let response = guard_stream(response, tracker.enter_query().unwrap());
            assert!(response.next_cursor.is_some());
            let Rows::Stream(rows) = response.values else {
                panic!("expected stream")
            };
            rows
        };
        let mut rows = live();
        assert_eq!(
            rows.next().await.unwrap().unwrap(),
            stmt::Value::from(1_i64)
        );
        assert!(tracker.enter(Location::caller()).is_err());
        assert!(rows.next().await.is_none());
        assert!(tracker.enter(Location::caller()).is_ok());

        let rows = live();
        assert!(tracker.enter(Location::caller()).is_err());
        drop(rows);
        assert!(tracker.enter(Location::caller()).is_ok());

        let error = Err::<i64, _>(toasty::Error::invalid_statement("stream failed"));
        let response =
            ExecResponse::value_stream(stmt::ValueStream::from_iter(std::iter::once(error)));
        let Rows::Stream(mut rows) = guard_stream(response, tracker.enter_query().unwrap()).values
        else {
            panic!("expected stream")
        };
        assert!(rows.next().await.unwrap().is_err());
        assert!(tracker.enter(Location::caller()).is_ok());

        let response = ExecResponse::value_stream(stmt::ValueStream::from_value(1_i64));
        let Rows::Stream(rows) = guard_stream(response, tracker.enter_query().unwrap()).values
        else {
            panic!("expected stream")
        };
        assert!(rows.is_buffered());
        assert!(tracker.enter(Location::caller()).is_ok());
    }
}
