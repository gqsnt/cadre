//! Plain-Rust background jobs, fenced SQLite claim engine (`K24`), durable cron leases with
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
//!     A: Action<B, R, Kind = Write>,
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
//!     A: Action<B, R, Kind = Read>,
//! {
//!     let _ = Auth::<B>::authorize_read(cx, action, record);
//! }
//! ```
//!
//! 5. [`enqueue_in`] requires a guarded `&mut cadre_data::Tx<'_>` — passing a raw `&mut toasty::Db`
//!    fails at compile time:
//!
//! ```compile_fail
//! use cadre_jobs::{DefaultQueue, Delivery, Job, JobCx, JobEnqueueOptions, enqueue_in};
//! use serde::{Deserialize, Serialize};
//! use topcoat::{Result, context::Cx};
//!
//! #[derive(Serialize, Deserialize)]
//! struct Ping;
//! impl Job for Ping {
//!     type Queue = DefaultQueue;
//!     const NAME: &'static str = "ping";
//!     async fn run(self, _cx: &JobCx, _delivery: Delivery) -> Result<()> {
//!         Ok(())
//!     }
//! }
//!
//! async fn bad(cx: &Cx, db: &mut toasty::Db) {
//!     let _ = enqueue_in(cx, db, Ping, JobEnqueueOptions::default()).await;
//! }
//! ```

mod app_ext;
mod cron;
mod engine;
mod flash;
mod job;
mod supervisor;

pub use app_ext::CadreAppJobsExt;
pub use cadre_core::{Clock, Secret, SystemClock, TestClock, jiff, redact_diagnostic};
pub use cadre_http::HstsPolicy;
pub use cron::{
    CommitPhase, CronConfig, CronPattern, CronSchedule, CronScheduleBuilder, CronScheduler,
    CronTickReport, MissedTickPolicy, ScheduleExpr, SingleTickOutcome, cron_tick_key,
    resolve_civil_in_tz,
};
pub use engine::{
    BackoffPolicy, ClaimOutcome, ClaimedJob, FailOutcome, FencedOutcome, OutboxEngine,
    ProcessOutcome, WorkerConfig, WorkerPool,
};
pub use flash::PurgeExpiredFlash;
pub use job::{
    ActorId, DefaultQueue, DelegatedAuthBackend, DelegatedGrant, DelegatedProof, Delivery,
    EnqueueAuthority, Job, JobAuth, JobAuthKind, JobCx, JobEnqueueOptions, JobError, JobId,
    JobRegistry, JobRegistryBuilder, Queue, enqueue_in,
};
pub use supervisor::{
    DEFAULT_DRAIN_TIMEOUT, DEFAULT_READINESS_PROBE_TIMEOUT, ResponseFinalizer, ShutdownReport,
    Supervisor, SupervisorHandle, TrackedWebSocket, default_response_finalizer, livez, readyz,
    shutdown_signal, shutdown_token, tracked_upgrade, try_supervisor_handle,
};
pub use tokio_util::sync::CancellationToken;
