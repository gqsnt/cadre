//! Plain-Rust data integrity, guarded transactions, structured DB constraint classification,
//! proof-bound tenant SQL/CAS, transactional outbox persistence, and bound cursor pagination
//! over `cadre-core` + `cadre-auth` + Toasty `0.11.0` + Topcoat `0.12.1` — zero proc macros.
//!
//! # Compile-time guarantees
//!
//! 1. `Tx<'a>` has private fields — application code cannot forge a guarded transaction:
//!
//! ```compile_fail
//! use cadre_data::Tx;
//! fn forge<'a>(tx: toasty::Transaction<'a>) -> Tx<'a> {
//!     Tx { inner: tx }
//! }
//! ```
//!
//! 2. Mutating [`sql`] rejects a read-only [`cadre_auth::ReadProof`] at compile time:
//!
//! ```compile_fail
//! use cadre_auth::{Action, AuthBackend, CredentialGrant, Decision, Read, ReadProof, Resource};
//! use cadre_data::sql;
//!
//! fn bad<B, R, A>(read_proof: &ReadProof<'_, B, R, A>)
//! where
//!     B: AuthBackend<TenantId = i64>,
//!     R: Resource<TenantId = i64>,
//!     A: Action<B, R, Kind = Read>,
//! {
//!     let _ = sql(read_proof, "UPDATE orders SET status = 'archived' WHERE org_id = {tenant}");
//! }
//! ```
//!
//! 3. [`sql`] requires a `&'static str` template — dynamic SQL strings fail to compile:
//!
//! ```compile_fail
//! use cadre_auth::{Action, AuthBackend, Proof, Resource, Write};
//! use cadre_data::sql;
//!
//! fn bad<B, R, A>(proof: &Proof<'_, B, R, A>, user_input: String)
//! where
//!     B: AuthBackend<TenantId = i64>,
//!     R: Resource<TenantId = i64>,
//!     A: Action<B, R, Kind = Write>,
//! {
//!     let dynamic = format!("DELETE FROM orders WHERE org_id = {{tenant}} AND ref = '{user_input}'");
//!     let _ = sql(proof, &dynamic);
//! }
//! ```
//!
//! 4. Raw outbox enqueueing is sealed off the crate root:
//!
//! ```compile_fail
//! use cadre_data::enqueue;
//! ```
//!
//! ```compile_fail
//! use cadre_data::enqueue_with;
//! ```
//!
//! The internal enqueue function still requires a guarded transaction:
//!
//! ```compile_fail
//! use cadre_data::{OutboxJob, __internal_outbox::enqueue};
//!
//! async fn bad<J: OutboxJob>(db: &mut toasty::Db, job: &J) {
//!     let _ = enqueue(db, job).await;
//! }
//! ```
//!
//! 5. [`TenantStatement::exec`] requires `&mut Tx<'_>` — passing a raw `toasty::Db` fails to compile:
//!
//! ```compile_fail
//! use cadre_auth::{Action, AuthBackend, Proof, Resource, Write};
//! use cadre_data::sql;
//!
//! async fn bad<B, R, A>(db: &mut toasty::Db, proof: &Proof<'_, B, R, A>)
//! where
//!     B: AuthBackend<TenantId = i64>,
//!     R: Resource<TenantId = i64>,
//!     A: Action<B, R, Kind = Write>,
//! {
//!     let _ = sql(proof, "UPDATE orders SET version = 2 WHERE org_id = {tenant}").exec(db).await;
//! }
//! ```
//!
//! 6. Mutating [`sql`] rejects a delegated proof for a read action:
//!
//! ```compile_fail,E0271
//! use cadre_auth::{Action, AuthBackend, DelegatedProof, Read, Resource};
//! use cadre_data::sql;
//!
//! fn bad<B, R, A>(proof: &DelegatedProof<'_, B, R, A>)
//! where
//!     B: AuthBackend<TenantId = i64>,
//!     R: Resource<TenantId = i64>,
//!     A: Action<B, R, Kind = Read>,
//! {
//!     let _ = sql(proof, "UPDATE orders SET status = 'archived' WHERE org_id = {tenant}");
//! }
//! ```
//!
//! A guarded transaction starts on a [`Db`].
//!
//! ```compile_fail
//! use cadre_data::{Database, Tx};
//! async fn from_raw<D: Database>(db: &mut toasty::Db) -> topcoat::Result<Tx<'_, D>> {
//!     Ok(db.begin().await?)
//! }
//! ```
//!
//! ```compile_fail
//! use cadre_data::begin_write_for;
//! ```
//!
//! ```compile_fail
//! use cadre_data::begin_immediate;
//! ```
//!
//! ```compile_fail
//! use cadre_data::{PrimaryDb, SystemClock, Tx};
//! async fn from_raw(db: &mut toasty::Db) {
//!     let _ = Tx::<PrimaryDb>::begin_write_detached(db, SystemClock).await;
//! }
//! ```

mod app;
mod auth_store;
mod cursor;
mod database;
mod error;
mod exec_auth;
mod flash_store;
mod idempotency;
mod models;
mod outbox;
mod sql;
mod tx;

pub use app::{CadreApp, StartupErrors, password_hasher, public_origin, rate_limiter};
pub use auth_store::{
    AuthUser, BearerEntryId, BearerTokenMetadata, CadreBearerToken, CadreSession,
    ClearStaleDecision, IdentityLoader, IssuedBearer, ManagedAuth, SessionEntryId,
};
pub use cadre_auth::{PasswordHasher, SignedUrlConfig};
pub use cadre_core::{
    AfterCommit, AfterCommitError, Clock, CommitWitness, PublicOrigin, SharedClock, SystemClock,
    TestClock,
};
pub use cadre_http::{
    BucketCheck, HstsPolicy, LimitDecision, LimitFuture, LimitKey, LocalRateLimiter, RateLimit,
    RateLimiter, RateLimiterError, RouteLimitExt, check_rate_limit,
};
pub use cursor::{Paged, PerPage, next_cursor, open_cursor};
pub use database::{Database, DatabaseMap, Driver, PrimaryDb, Schema};
/// A typed database dependency. Defaults to the primary database.
pub type Db<D = PrimaryDb> = database::Db<D>;
pub use Db as DatabaseHandle;
pub use error::{
    ConstraintKind, DataErrorMapper, ToastyErrorExt, classify_constraint, find_toasty_error,
    is_busy_or_locked, is_condition_failed, is_foreign_key_violation, is_record_not_found,
    is_serialization_failure, is_transaction_timeout, is_unique_violation,
};
pub use exec_auth::{DbAuth, DelegatedAuthRecheck, ExecAuthBackend, ExecDelegatedActor};
pub use flash_store::{FlashEntry, FlashId, ToastyFlashStore, timestamp_bind_value};
#[doc(hidden)]
pub use garde;
pub use idempotency::{
    IdempotencyConflictError, IdempotencyEntry, IdempotencyEntryId, IdempotencyKey,
    IdempotencyOperation, IdempotencyScope, idempotency_key, purge_expired_idempotency,
    try_idempotency_key,
};
pub use models::{
    CRON_CURSORS_TABLE_NAME, CRON_TICKS_TABLE_NAME, CronCursor, CronTick, CronTickId,
    FLASH_TABLE_NAME, MissingFrameworkModelsError, ModelMergeError, OUTBOX_TABLE_NAME,
    framework_models, with_framework_models,
};
pub use outbox::{
    AUTH_KIND_DELEGATED, AUTH_KIND_SERVICE, DEFAULT_QUEUE, EnqueueOptions, OutboxEntry, OutboxId,
    OutboxJob, OutboxState,
};
pub use sql::{
    TenantAuthority, TenantKey, TenantOwned, TenantQuery, TenantStatement, WriteAuthority,
    exec_sql_with_placeholders, load_in_tenant, sql, sql_query, update_one,
};
pub use tx::{Data, Tx, begin_write_raw, database, db, db_for, now_utc};

/// Internal transactional outbox support for Cadre crates.
#[doc(hidden)]
pub mod __internal_outbox {
    pub use crate::outbox::{NewOutboxEntry, enqueue, enqueue_with};
}

mod deferred_driver;
#[doc(hidden)]
pub use deferred_driver::DatabaseActivation;
