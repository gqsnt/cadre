//! Scoped active-transaction tracker and commit-coupled post-commit hook primitives
//! shared across Cadre crates without ORM coupling.
//!
//! - [`TxTracker`] tracks the active guarded database transaction (`tx_id` + call site) and
//!   active savepoint depth for one database in an HTTP request, job attempt or routine instance.
//! - [`CommitWitness`] and [`AfterCommit`] let transaction adapters (such as `cadre-data`'s
//!   `Tx::commit_and`) execute post-commit side effects (such as staging a `cadre-auth`
//!   `SessionCookie`) **only** after the outer database transaction commits successfully.

use std::{
    fmt,
    panic::Location,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Default)]
struct TxTrackerState {
    queries: usize,
    active: Option<(u64, &'static Location<'static>)>,
    savepoint_depth: usize,
}

/// Shared per-marker slot recording the active guarded database transaction (`tx_id` + source
/// location) and savepoint depth.
#[derive(Clone, Default)]
pub struct TxTracker {
    next_tx_id: Arc<AtomicU64>,
    state: Arc<Mutex<TxTrackerState>>,
}

impl fmt::Debug for TxTracker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("TxTracker")
            .field("active_tx_id", &guard.active.map(|(id, _)| id))
            .field("active_at", &guard.active.map(|(_, loc)| loc))
            .field("savepoint_depth", &guard.savepoint_depth)
            .finish()
    }
}

/// RAII guard clearing [`TxTracker`]'s active transaction slot when dropped (on `commit`,
/// `rollback`, or early `?` drop).
#[must_use = "dropping TxTrackerGuard immediately clears the active transaction guard"]
pub struct TxTrackerGuard {
    tx_id: u64,
    state: Arc<Mutex<TxTrackerState>>,
}

impl TxTrackerGuard {
    /// Returns the scope-unique monotonic transaction ID assigned when this transaction began.
    #[must_use]
    pub const fn tx_id(&self) -> u64 {
        self.tx_id
    }
}

impl Drop for TxTrackerGuard {
    fn drop(&mut self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.active.is_some_and(|(id, _)| id == self.tx_id) {
            guard.active = None;
            guard.savepoint_depth = 0;
        }
    }
}

/// Keeps the marker unavailable to transactions while a standalone query is running.
#[must_use]
pub struct QueryGuard {
    state: Arc<Mutex<TxTrackerState>>,
}

impl Drop for QueryGuard {
    fn drop(&mut self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .queries -= 1;
    }
}

/// RAII guard tracking an active nested savepoint inside the outer transaction.
#[must_use = "dropping SavepointGuard immediately decrements the active savepoint depth"]
pub struct SavepointGuard {
    tx_id: Option<u64>,
    state: Arc<Mutex<TxTrackerState>>,
}

impl Drop for SavepointGuard {
    fn drop(&mut self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.active.map(|(id, _)| id) == self.tx_id {
            guard.savepoint_depth = guard.savepoint_depth.saturating_sub(1);
        }
    }
}

impl TxTracker {
    /// Creates an inactive tracker for a new execution scope.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// True only for handles to the same database slot in the same request.
    /// Two requests can independently allocate the same numeric transaction ID.
    #[must_use]
    pub fn same_slot(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }

    /// Creates an independent database slot sharing this scope's commit ID sequence.
    #[must_use]
    pub fn sibling(&self) -> Self {
        Self {
            next_tx_id: self.next_tx_id.clone(),
            state: Arc::default(),
        }
    }

    /// Admits concurrent standalone queries unless a transaction owns this marker.
    pub fn enter_query(&self) -> Result<QueryGuard, &'static Location<'static>> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, location)) = state.active {
            return Err(location);
        }
        state.queries += 1;
        Ok(QueryGuard {
            state: self.state.clone(),
        })
    }

    /// Returns the source location where the active transaction began, if one is currently open.
    #[must_use]
    pub fn active_location(&self) -> Option<&'static Location<'static>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active
            .map(|(_, loc)| loc)
    }

    /// Returns the monotonic scope-local ID of the currently active transaction, if any.
    #[must_use]
    pub fn active_tx_id(&self) -> Option<u64> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active
            .map(|(id, _)| id)
    }

    /// Returns `true` if execution is currently inside an uncommitted nested savepoint.
    #[must_use]
    pub fn in_savepoint(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .savepoint_depth
            > 0
    }

    /// Marks a transaction active at `caller`, returning an RAII guard carrying its unique
    /// `tx_id`, or the conflicting transaction location. A standalone query conflict returns
    /// the attempted entry location. Use [`Self::try_enter`] to distinguish conflicts.
    pub fn enter(
        &self,
        caller: &'static Location<'static>,
    ) -> Result<TxTrackerGuard, &'static Location<'static>> {
        self.try_enter(caller)
            .map_err(|existing| existing.unwrap_or(caller))
    }

    /// Atomically reserves the marker before opening a transaction. A conflict reports
    /// the active transaction's location, or `None` for in-flight standalone queries.
    pub fn try_enter(
        &self,
        caller: &'static Location<'static>,
    ) -> Result<TxTrackerGuard, Option<&'static Location<'static>>> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, existing)) = guard.active {
            return Err(Some(existing));
        }
        if guard.queries != 0 {
            return Err(None);
        }
        let tx_id = self.next_tx_id.fetch_add(1, Ordering::Relaxed) + 1;
        guard.active = Some((tx_id, caller));
        guard.savepoint_depth = 0;
        Ok(TxTrackerGuard {
            tx_id,
            state: Arc::clone(&self.state),
        })
    }

    /// Increments the savepoint depth and returns an RAII guard that decrements it on drop
    /// while the transaction owner remains the same.
    pub fn enter_savepoint(&self) -> SavepointGuard {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.savepoint_depth += 1;
        SavepointGuard {
            tx_id: guard.active.map(|(id, _)| id),
            state: Arc::clone(&self.state),
        }
    }
}

/// Witness proving that a database transaction has committed successfully.
///
/// - `cadre-data`'s `Tx::commit_and` constructs [`CommitWitness::for_tracked_tx`] with the
///   committed transaction's exact `tx_id` **only** after `commit().await` returns `Ok(())`.
/// - Custom non-`cadre-data` transaction adapters may construct
///   [`CommitWitness::for_external_commit`] immediately after their own commit succeeds; effects
///   minted inside a tracked `cadre-data` transaction reject external witnesses so callers cannot
///   bypass `Tx::commit_and`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitWitness {
    tx_id: Option<u64>,
}

impl CommitWitness {
    /// Creates a witness for a committed `TxTracker`-tracked transaction with ID `tx_id`.
    #[must_use]
    pub const fn for_tracked_tx(tx_id: u64) -> Self {
        Self { tx_id: Some(tx_id) }
    }

    /// Creates a witness for a committed custom/external transaction outside `cadre-data`.
    #[must_use]
    pub const fn for_external_commit() -> Self {
        Self { tx_id: None }
    }

    /// Returns the tracked transaction ID if this witness came from a tracked transaction.
    #[must_use]
    pub const fn tx_id(&self) -> Option<u64> {
        self.tx_id
    }
}

/// Error returned when a post-commit effect fails to run (e.g., `tx_id` mismatch or missing
/// cookie layer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfterCommitError(String);

impl AfterCommitError {
    /// Creates a new post-commit error message.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for AfterCommitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AfterCommitError {}

/// Synchronous post-commit effect executed **only** after a database transaction commits.
///
/// Implemented by `cadre_auth::SessionCookie`, `()`, `Option<T>`, and tuples `(A, B)` / `(A, B, C)`
/// so `tx.commit_and(session_cookie).await?` commits the DB write and publishes the HTTP cookie in
/// a single call, while rollback or early `?` cleanly drops the effect without publishing anything.
pub trait AfterCommit: Sized {
    /// Runs the post-commit effect using `witness` from the committed transaction.
    fn run_after_commit(self, witness: CommitWitness) -> Result<(), AfterCommitError>;
}

impl AfterCommit for () {
    fn run_after_commit(self, _witness: CommitWitness) -> Result<(), AfterCommitError> {
        Ok(())
    }
}

impl<T: AfterCommit> AfterCommit for Option<T> {
    fn run_after_commit(self, witness: CommitWitness) -> Result<(), AfterCommitError> {
        if let Some(effect) = self {
            effect.run_after_commit(witness)?;
        }
        Ok(())
    }
}

impl<A: AfterCommit, B: AfterCommit> AfterCommit for (A, B) {
    fn run_after_commit(self, witness: CommitWitness) -> Result<(), AfterCommitError> {
        self.0.run_after_commit(witness)?;
        self.1.run_after_commit(witness)?;
        Ok(())
    }
}

impl<A: AfterCommit, B: AfterCommit, C: AfterCommit> AfterCommit for (A, B, C) {
    fn run_after_commit(self, witness: CommitWitness) -> Result<(), AfterCommitError> {
        self.0.run_after_commit(witness)?;
        self.1.run_after_commit(witness)?;
        self.2.run_after_commit(witness)?;
        Ok(())
    }
}

#[test]
fn matching_transaction_numbers_do_not_identify_a_request_or_database() {
    let a = TxTracker::new();
    let b = TxTracker::new();
    let first = a.enter(Location::caller()).unwrap();
    let second = b.enter(Location::caller()).unwrap();
    assert_eq!(first.tx_id(), second.tx_id());
    assert!(a.same_slot(&a.clone()));
    assert!(!a.same_slot(&b));
    assert!(!a.same_slot(&a.sibling()));
}
