//! Request-scoped active-transaction tracker shared across Cadre crates without ORM coupling.
//!
//! `cadre-data` installs a fresh [`TxTracker`] per HTTP request and marks it while a guarded
//! database transaction (`Tx`) is open. Both `cadre-data` (guarding `db(cx)` / nested `begin*`)
//! and `cadre-auth` (guarding non-tx `login`/`logout` and pre-commit `SessionCookie::stage()`)
//! inspect it via `topcoat::context::try_context::<TxTracker>(cx)`.

use std::{
    panic::Location,
    sync::{Arc, Mutex},
};

/// Shared per-request slot recording the call site of any currently open database transaction.
#[derive(Clone, Default)]
pub struct TxTracker {
    slot: Arc<Mutex<Option<&'static Location<'static>>>>,
}

impl std::fmt::Debug for TxTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TxTracker")
            .field("active_at", &self.active_location())
            .finish()
    }
}

/// RAII guard clearing [`TxTracker`] when dropped (on `commit`, `rollback`, or early `?` drop).
pub struct TxTrackerGuard {
    slot: Arc<Mutex<Option<&'static Location<'static>>>>,
}

impl Drop for TxTrackerGuard {
    fn drop(&mut self) {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }
}

impl TxTracker {
    /// Creates an inactive tracker for a new request dispatch.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the source location where the active transaction began, if one is currently open.
    #[must_use]
    pub fn active_location(&self) -> Option<&'static Location<'static>> {
        *self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Marks a transaction active at `caller`, returning an RAII guard, or `Err(existing_caller)`
    /// if a transaction is already active on this request.
    pub fn enter(
        &self,
        caller: &'static Location<'static>,
    ) -> Result<TxTrackerGuard, &'static Location<'static>> {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = *guard {
            return Err(existing);
        }
        *guard = Some(caller);
        Ok(TxTrackerGuard {
            slot: Arc::clone(&self.slot),
        })
    }
}
