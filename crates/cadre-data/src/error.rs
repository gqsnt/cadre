//! Structured database error & constraint classification over `toasty::Error`.
//!
//! Avoids brittle error-string matching by inspecting Toasty's own typed error
//! predicates and walking `std::error::Error::source()` into typed driver errors
//! (such as `rusqlite::Error::SqliteFailure` under the `sqlite` feature).

use std::error::Error as StdError;

use cadre_forms::{ErrorMapper, Problem};
use http::StatusCode;
use topcoat::context::Cx;

/// Tri-state database constraint classification returned by [`classify_constraint`].
///
/// Explicitly distinguishes `Other` (known SQLite error that is not a unique/FK constraint) from
/// `UnknownDriver` (either the `sqlite` feature is disabled or the error originated from a
/// non-SQLite driver whose typed constraint error is not yet classified).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstraintKind {
    /// `UNIQUE` or `PRIMARY KEY` constraint violation.
    Unique,
    /// `FOREIGN KEY` constraint violation.
    ForeignKey,
    /// Recognized driver error that is neither a `UNIQUE`/`PRIMARY KEY` nor `FOREIGN KEY` constraint.
    Other,
    /// Driver error could not be inspected (e.g. non-SQLite driver or `sqlite` feature disabled).
    UnknownDriver,
}

/// Classifies the database constraint kind of `err` honestly without silently returning `false`
/// on unrecognized drivers.
#[must_use]
pub fn classify_constraint(err: &toasty::Error) -> ConstraintKind {
    #[cfg(feature = "sqlite")]
    if let Some(code) = find_sqlite_error(err) {
        return match code.extended_code {
            rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
            | rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY => ConstraintKind::Unique,
            rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY => ConstraintKind::ForeignKey,
            _ => ConstraintKind::Other,
        };
    }

    #[cfg(not(feature = "sqlite"))]
    let _ = err;

    ConstraintKind::UnknownDriver
}

/// Built-in [`cadre_forms::ErrorMapper`] translating standard Toasty / `cadre-data` errors into
/// structured HTTP [`Problem`] responses:
/// - `RecordNotFound` -> `404 Not Found`
/// - `ConditionFailed` -> `409 Conflict`
/// - Uncaught `UNIQUE` / `PRIMARY KEY` violation -> `409 Conflict`
/// - Database busy / locked / serialization / timeout -> `503 Service Unavailable`
///
/// Register your application's domain mapper BEFORE `DataErrorMapper` (or let `CadreApp` append
/// `DataErrorMapper` automatically after your mappers) so handlers and domain mappers can still
/// turn specific constraint errors into field-level `422`s while uncaught DB errors never leak `500`.
#[derive(Debug, Clone, Copy, Default)]
pub struct DataErrorMapper;

impl ErrorMapper for DataErrorMapper {
    fn map(&self, _cx: &Cx, error: &topcoat::Error) -> Option<Problem> {
        if let Some(conflict) = error.downcast_ref::<crate::IdempotencyConflictError>() {
            return Some(Problem::conflict(
                "idempotency_conflict",
                conflict.to_string(),
            ));
        }
        let toasty_err = find_toasty_error(error)?;
        if is_record_not_found(toasty_err) {
            return Some(Problem::not_found(
                "record_not_found",
                "The requested resource was not found.",
            ));
        }
        if is_condition_failed(toasty_err) {
            return Some(Problem::conflict(
                "conflict",
                "Concurrent modification conflict; please retry.",
            ));
        }
        if is_unique_violation(toasty_err) {
            return Some(Problem::conflict(
                "unique_violation",
                "A conflicting record with the same unique key already exists.",
            ));
        }
        if is_busy_or_locked(toasty_err) {
            return Some(
                Problem::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "database_busy",
                    "Service Unavailable",
                )
                .with_detail("The database is temporarily busy; please retry."),
            );
        }
        None
    }
}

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
