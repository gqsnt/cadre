//! Plain-Rust background jobs, fenced outbox claim engine (`K24`), durable cron leases with
//! persisted cursors (`K25`), and coordinated graceful shutdown [`Supervisor`] (`docs/5-system.md`
//! §5.4–§5.5) — zero proc macros.
//!
//! # Compile-time guarantees
//!
//! 1. [`JobAuth`] has a private inner representation — application code cannot forge worker authority:
//!
//! ```compile_fail
//! use cadre_jobs::JobAuth;
//!
//! fn forge() -> JobAuth {
//!     JobAuth { kind: () }
//! }
//! ```
//!
//! 2. [`JobAuth`] deliberately does **not** implement `serde::Deserialize`, so a job payload can
//!    never deserialize or self-promote authority:
//!
//! ```compile_fail
//! use cadre_jobs::JobAuth;
//! use serde::Deserialize;
//!
//! #[derive(Deserialize)]
//! struct BadPayload {
//!     auth: JobAuth,
//! }
//! ```
//!
//! 3. Workers receive [`JobCx`], never `topcoat::context::Cx`, so calling request-bound
//!    `cadre_auth::Auth::authorize_in_tx` inside a job fails at compile time:
//!
//! ```compile_fail
//! use cadre_auth::{Action, Auth, AuthBackend, AuthRecheck, Resource, Write};
//! use cadre_data::Tx;
//! use cadre_jobs::JobCx;
//!
//! async fn bad_worker<B, R, A>(cx: &JobCx, tx: &mut Tx<'_>, action: A, record: &R)
//! where
//!     B: AuthBackend + AuthRecheck<Tx<'_>>,
//!     R: Resource<TenantId = B::TenantId>,
//!     A: Action<Backend = B, Resource = R, Kind = Write>,
//! {
//!     let _ = Auth::<B>::authorize_in_tx(cx, tx, action, record).await;
//! }
//! ```
//!
//! 4. Calling request-bound `cadre_auth::Auth::authorize_read` with `&JobCx` also fails at compile time:
//!
//! ```compile_fail
//! use cadre_auth::{Action, Auth, AuthBackend, Read, Resource};
//! use cadre_jobs::JobCx;
//!
//! fn bad_worker_read<B, R, A>(cx: &JobCx, action: A, record: &R)
//! where
//!     B: AuthBackend,
//!     R: Resource<TenantId = B::TenantId>,
//!     A: Action<Backend = B, Resource = R, Kind = Read>,
//! {
//!     let _ = Auth::<B>::authorize_read(cx, action, record);
//! }
//! ```
//!
//! 5. [`enqueue_in`] requires a guarded `&mut cadre_data::Tx<'_>` — passing a raw `&mut toasty::Db`
//!    fails at compile time:
//!
//! ```compile_fail
//! use cadre_jobs::{Delivery, Job, JobCx, JobEnqueueOptions, enqueue_in};
//! use serde::{Deserialize, Serialize};
//! use topcoat::{Result, context::Cx};
//!
//! #[derive(Serialize, Deserialize)]
//! struct Ping;
//! impl Job for Ping {
//!     type Inputs = ();
//!     const NAME: &'static str = "ping";
//!     async fn run(self, _cx: &JobCx, _delivery: Delivery, _: ()) -> Result<()> {
//!         Ok(())
//!     }
//! }
//!
//! async fn bad(cx: &Cx, db: &mut toasty::Db) {
//!     let _ = enqueue_in(cx, db, Ping, JobEnqueueOptions::default()).await;
//! }
//! ```
//!
//! 6. [`enqueue_in`] requires the primary outbox transaction.
//!
//! ```compile_fail,E0308
//! use cadre_data::{Database, Tx};
//! use cadre_jobs::{Job, JobEnqueueOptions, enqueue_in};
//! use topcoat::context::Cx;
//!
//! struct AnalyticsDb;
//! impl Database for AnalyticsDb {
//!     const NAME: &'static str = "analytics";
//! }
//!
//! async fn wrong_database<J: Job>(
//!     cx: &Cx,
//!     tx: &mut Tx<'_, AnalyticsDb>,
//!     job: J,
//! ) {
//!     let _ = enqueue_in(cx, tx, job, JobEnqueueOptions::default()).await;
//! }
//! ```

mod admission;
pub use admission::{
    AdmissionArbiter, AdmissionConfig, JobProducer, Limit, Priority, Scope, ShareGroup, WorkPlan,
};
mod catalog;
mod cron;
mod schedules;
pub use catalog::{Catalog, CatalogVisitor, ContainsJob, ContainsQueue, Housekeeping, Jobs, On};
pub use schedules::{JobSchedules, SchedulePolicy};
mod engine;
mod enqueue;
pub use enqueue::{DelegatedJob, Job as Enqueue, RequestJobProducer};
mod flash;
mod idempotency;
mod job;
mod supervisor;

pub use cadre_auth::{
    ActorId, DelegatedAction, DelegatedAuthBackend, DelegatedGrant, DelegatedProof,
};
pub use cadre_core::{Clock, Secret, SystemClock, TestClock, jiff, redact_diagnostic};
pub use cadre_data::Db as DatabaseInput;
pub use cadre_http::HstsPolicy;
pub use cron::{
    CommitPhase, CronConfig, CronPattern, CronSchedule, CronScheduleBuilder, CronScheduler,
    CronTickReport, LeaseLost, MissedTickPolicy, ScheduleExpr, SingleTickOutcome, cron_tick_key,
    resolve_civil_in_tz,
};
pub use engine::{
    BackoffPolicy, ClaimOutcome, ClaimedJob, DeadFilter, FailOutcome, FencedOutcome, OutboxEngine,
    ProcessOutcome, RequeueReport, WorkerConfig, WorkerPool, requeue_dead,
};
pub use flash::PurgeExpiredFlash;
pub use idempotency::PurgeExpiredIdempotency;
/// Compatibility name for the resolved delegated job input.
pub type DelegatedFor<B> = Delegated<B>;
pub use job::{
    DefaultQueue, Delegated, Delivery, EnqueueAuthority, Execution, Job, JobAuth, JobAuthKind,
    JobCx, JobCxUntypedExt, JobEnqueueOptions, JobError, JobId, JobInputs, JobNeeds, JobRegistry,
    JobRegistryBuilder, PlainJob, Queue, Service, Shared, enqueue_in, request_service,
};
pub use supervisor::{
    DEFAULT_DRAIN_TIMEOUT, DEFAULT_READINESS_PROBE_TIMEOUT, DrainOutcome, ResponseFinalizer,
    ShutdownReport, Supervisor, SupervisorHandle, TrackedWebSocket, default_response_finalizer,
    livez, readyz, shutdown_signal, shutdown_token, tracked_upgrade, try_supervisor_handle,
};
pub use tokio_util::sync::CancellationToken;

mod background;
mod routine;
pub use background::{Background, BackgroundConfig, SpawnRejected, Spawned};
pub use routine::{
    Cadence, Cursor, Lease, Routine, RoutineCx, RoutineCxUntypedExt, RoutineInputs,
    RoutineInputsContext, RoutineRegistry, RoutineRunner, Tick,
};

// Job and Routine share these names. Keep glob imports unambiguous.
impl PurgeExpiredFlash {
    pub const NAME: &'static str = <Self as Job>::NAME;
    pub const VERSION: u32 = <Self as Job>::VERSION;
}
impl PurgeExpiredIdempotency {
    pub const NAME: &'static str = <Self as Job>::NAME;
    pub const VERSION: u32 = <Self as Job>::VERSION;
}
