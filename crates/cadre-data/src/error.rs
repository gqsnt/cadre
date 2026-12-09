//! Structured database error & constraint classification over `toasty::Error`.
//!
//! Avoids brittle error-string matching by inspecting Toasty's own typed error
//! predicates and walking `std::error::Error::source()` into typed driver errors
//! (such as `rusqlite::Error::SqliteFailure` under the `sqlite` feature).

use std::error::Error as StdError;

/// Extracts a [`toasty::Error`] from a [`topcoat::Error`], if present.
#[must_use]
pub fn find_toasty_error(err: &topcoat::Error) -> Option<&toasty::Error> {
    err.downcast_ref::<toasty::Error>()
}

/// Returns `true` if `err` is Toasty's `RecordNotFound` error.
#[must_use]
pub fn is_record_not_found(err: &toasty::Error) -> bool {
    err.is_record_not_found()
}

/// Returns `true` if `err` is Toasty's optimistic-concurrency `ConditionFailed` error.
#[must_use]
pub fn is_condition_failed(err: &toasty::Error) -> bool {
    err.is_condition_failed()
}

/// Returns `true` if `err` is a database serialization failure.
#[must_use]
pub fn is_serialization_failure(err: &toasty::Error) -> bool {
    err.is_serialization_failure()
}

/// Returns `true` if `err` is a database transaction timeout.
#[must_use]
pub fn is_transaction_timeout(err: &toasty::Error) -> bool {
    err.is_transaction_timeout()
}

/// Returns `true` if `err` represents a `UNIQUE` or `PRIMARY KEY` constraint violation.
///
/// Under the `sqlite` feature, walks the `std::error::Error::source()` chain and
/// downcasts to `rusqlite::Error::SqliteFailure`, checking `SQLITE_CONSTRAINT_UNIQUE`
/// and `SQLITE_CONSTRAINT_PRIMARYKEY` directly with zero string matching.
#[must_use]
pub fn is_unique_violation(err: &toasty::Error) -> bool {
    #[cfg(feature = "sqlite")]
    if let Some(code) = find_sqlite_error(err) {
        return code.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
            || code.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY;
    }

    #[cfg(not(feature = "sqlite"))]
    let _ = err;

    false
}

/// Returns `true` if `err` represents a `FOREIGN KEY` constraint violation.
#[must_use]
pub fn is_foreign_key_violation(err: &toasty::Error) -> bool {
    #[cfg(feature = "sqlite")]
    if let Some(code) = find_sqlite_error(err) {
        return code.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY;
    }

    #[cfg(not(feature = "sqlite"))]
    let _ = err;

    false
}

/// Returns `true` if `err` represents a lock/busy/serialization/timeout contention error
/// (e.g. SQLite `SQLITE_BUSY` or `SQLITE_LOCKED`).
#[must_use]
pub fn is_busy_or_locked(err: &toasty::Error) -> bool {
    if err.is_serialization_failure() || err.is_transaction_timeout() {
        return true;
    }

    #[cfg(feature = "sqlite")]
    if let Some(code) = find_sqlite_error(err) {
        return matches!(
            code.code,
            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
        );
    }

    false
}

#[cfg(feature = "sqlite")]
fn find_sqlite_error(err: &toasty::Error) -> Option<rusqlite::ffi::Error> {
    let mut current: Option<&(dyn StdError + 'static)> = Some(err);
    while let Some(source) = current {
        if let Some(rusqlite::Error::SqliteFailure(ffi_err, _)) =
            source.downcast_ref::<rusqlite::Error>()
        {
            return Some(*ffi_err);
        }
        current = source.source();
    }
    None
}

/// Ergonomic classification methods directly on [`toasty::Error`].
pub trait ToastyErrorExt {
    fn is_unique_violation(&self) -> bool;
    fn is_foreign_key_violation(&self) -> bool;
    fn is_busy_or_locked(&self) -> bool;
}

impl ToastyErrorExt for toasty::Error {
    fn is_unique_violation(&self) -> bool {
        is_unique_violation(self)
    }

    fn is_foreign_key_violation(&self) -> bool {
        is_foreign_key_violation(self)
    }

    fn is_busy_or_locked(&self) -> bool {
        is_busy_or_locked(self)
    }
}
