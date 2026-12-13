//! Fenced outbox claim engine implementing all 9 conditional transitions of K24
//! (`docs/5-system.md` §5.4), plus [`WorkerPool`] with continuous lease renewal during
//! graceful shutdown drain.

use std::{sync::Arc, time::Duration};

use cadre_core::Clock;
use cadre_data::{
    DEFAULT_QUEUE, OUTBOX_TABLE_NAME, OutboxEntry, OutboxId, OutboxState, find_toasty_error,
    is_busy_or_locked, timestamp_bind_value,
};
use jiff::{SignedDuration, Timestamp};
use toasty::Executor;
use toasty_core::{
    driver::{Capability, Dialect, SqlPlaceholder},
    stmt::Value,
};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;
use topcoat::{Error, Result};
use tracing::{Instrument, debug, warn};

use crate::job::{
    Delivery, JobAuth, JobCx, JobError, JobId, JobRegistry, LeaseClock, redacted_error_string,
};

/// Copyable dialect subset extracted from Toasty's `Capability` so we don't keep `&mut tx` borrowed.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SqlDialect {
    pub(crate) placeholder: Option<SqlPlaceholder>,
    pub(crate) native_timestamp: bool,
    is_postgres: bool,
}

impl SqlDialect {
    pub(crate) fn from_capability(cap: &Capability) -> Self {
        Self {
            placeholder: cap.sql_placeholder,
            native_timestamp: cap.native_timestamp,
            is_postgres: matches!(cap.sql, Some(Dialect::Postgresql)),
        }
    }
}

/// Optional job name and batch size for dead-letter recovery.
#[derive(Clone, Debug)]
pub struct DeadFilter {
    pub job_name: Option<String>,
    pub limit: std::num::NonZeroUsize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequeueReport {
    pub requeued: usize,
}

/// Resets eligible dead letters in one statement on the caller's executor.
pub async fn requeue_dead(
    exec: &mut dyn Executor,
    filter: DeadFilter,
    now: Timestamp,
) -> Result<RequeueReport> {
    let cap = SqlDialect::from_capability(exec.capability());
    let (job_clause, batch_limit) = if filter.job_name.is_some() {
        ("AND job_name = {3}", "{4}")
    } else {
        ("", "{3}")
    };
    let batch = format!(
        "SELECT id FROM {OUTBOX_TABLE_NAME} WHERE state = 'dead'
         AND (deadline_utc IS NULL OR deadline_utc > {{2}})
         {job_clause} ORDER BY id LIMIT {batch_limit}"
    );
    let update = format!(
        "UPDATE {OUTBOX_TABLE_NAME} SET state = 'ready', attempt = 1, run_at = {{1}},
         lease_until = NULL, last_error = NULL"
    );
    let template = if cap.is_postgres {
        // Materialize once so a PostgreSQL 18 rescan cannot lock another batch.
        format!(
            "WITH batch AS MATERIALIZED ({batch} FOR UPDATE SKIP LOCKED)
             {update} FROM batch WHERE {OUTBOX_TABLE_NAME}.id = batch.id
             AND {OUTBOX_TABLE_NAME}.state = 'dead'"
        )
    } else {
        format!("{update} WHERE state = 'dead' AND id IN ({batch})")
    };
    let sql = render_sql(&cap, &template)?;
    let time = timestamp_bind_value(cap.native_timestamp, now);
    let mut statement = toasty::sql::statement(sql).bind(time.clone()).bind(time);
    if let Some(job_name) = filter.job_name {
        statement = statement.bind(job_name);
    }
    let statement = statement.bind(i64::try_from(filter.limit.get()).unwrap_or(i64::MAX));
    Ok(RequeueReport {
        requeued: usize::try_from(statement.exec(exec).await?)?,
    })
}

/// Result of a fenced single-row transition on `cadre_outbox`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FencedOutcome<T = ()> {
    /// Conditional `UPDATE` matched **exactly 1 row** and committed.
    Applied(T),
    /// Conditional `UPDATE` matched **0 rows** (stale generation, expired lease, or deadline rule).
    FenceLost,
}

impl<T> FencedOutcome<T> {
    /// Returns `true` if the transition committed (`affected_rows == 1`).
    #[must_use]
    pub const fn is_applied(&self) -> bool {
        matches!(self, Self::Applied(_))
    }

    /// Returns `true` if the fence rejected the transition (`affected_rows == 0`).
    #[must_use]
    pub const fn is_fence_lost(&self) -> bool {
        matches!(self, Self::FenceLost)
    }
}

/// Claimed job row handed to a worker after a successful fenced claim/reclaim transition.
#[derive(Debug, Clone)]
pub struct ClaimedJob {
    pub id: JobId,
    pub queue: String,
    pub job_name: String,
    pub job_version: u32,
    pub payload_json: String,
    pub auth_kind: String,
    pub delegated_actor_json: Option<String>,
    pub caused_by_request_id: Option<String>,
    pub generation: i64,
    pub attempt: u32,
    pub max_attempts: u32,
    pub deadline_utc: Option<Timestamp>,
    pub lease_until: Timestamp,
    /// Authoritative UTC timestamp sampled at claim time (used to initialize the lease clock).
    pub claimed_at: Timestamp,
    /// Monotonic timestamp sampled alongside `claimed_at`.
    pub claimed_monotonic: Duration,
}

impl ClaimedJob {
    /// Builds the [`Delivery`] metadata value handed to [`Job::run`](crate::Job::run).
    #[must_use]
    pub fn delivery(&self) -> Delivery {
        Delivery::new(
            self.id,
            self.job_name.clone(),
            self.job_version,
            self.attempt,
            self.max_attempts,
            self.generation,
            self.deadline_utc,
        )
    }
}

/// Outcome of one [`OutboxEngine::claim_next`] attempt.
#[derive(Debug, Clone)]
pub enum ClaimOutcome {
    /// No eligible ready or expired-lease row exists right now.
    Empty,
    /// A ready or expired-lease row was fenced and claimed for execution.
    Claimed(Box<ClaimedJob>),
    /// A due ready row or expired-lease row had passed `deadline_utc` or exhausted `max_attempts`
    /// and was transitioned directly to `dead` without dispatching to any worker.
    DeadLetteredAtClaim {
        id: JobId,
        generation: i64,
        reason: &'static str,
    },
}

/// Outcome of [`OutboxEngine::fail_retryable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailOutcome {
    /// Transitioned back to `ready` with incremented `attempt` and backoff `next_run_at`.
    Retried { next_run_at: Timestamp },
    /// Exhausted attempts or crossed `deadline_utc`; transitioned to `dead`.
    DeadLettered,
    /// Lease expired or generation was stale (`affected_rows == 0`).
    FenceLost,
}

/// Outcome of [`WorkerPool::process_one`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessOutcome {
    /// Queue had no due or expired-lease rows.
    Idle,
    /// Claimed a row that went straight to `dead` at claim (expired deadline or exhausted retries).
    DeadLetteredAtClaim { id: JobId },
    /// Job ran and acknowledged cleanly (`state = done`).
    Acked { id: JobId },
    /// Job failed transiently and was re-queued (`state = ready`, `attempt + 1`).
    Retried { id: JobId, next_run_at: Timestamp },
    /// Job failed terminally, exhausted attempts, or crossed `deadline_utc` (`state = dead`).
    DeadLettered { id: JobId },
    /// Job finished, but its lease/generation fence was lost before persisting the outcome.
    FenceLost { id: JobId },
    /// Job was cancelled at shutdown cutoff (deliberately NOT acked; recovers via fence).
    CancelledAtCutoff { id: JobId },
}

/// Exponential backoff configuration for retryable job failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackoffPolicy {
    /// Delay before the first retry (`attempt == 1`).
    pub base: SignedDuration,
    /// Upper cap on retry backoff delay.
    pub max: SignedDuration,
}

impl Default for BackoffPolicy {
    fn default() -> Self {
        Self {
            base: SignedDuration::from_secs(1),
            max: SignedDuration::from_mins(5),
        }
    }
}

impl BackoffPolicy {
    /// Creates a fixed-delay backoff policy (useful in deterministic tests).
    #[must_use]
    pub const fn fixed(delay: SignedDuration) -> Self {
        Self {
            base: delay,
            max: delay,
        }
    }

    /// Computes retry backoff delay for 1-based `attempt` (`base * 2^(attempt - 1)` capped at `max`).
    #[must_use]
    pub fn delay_for_attempt(&self, attempt: u32) -> SignedDuration {
        let shift = attempt.saturating_sub(1).min(20);
        let mult = 1_i64 << shift;
        let base_nanos = self.base.as_nanos();
        let max_nanos = self.max.as_nanos();
        let scaled = base_nanos.saturating_mul(i128::from(mult));
        let capped = scaled.min(max_nanos).max(0);
        let secs = i64::try_from(capped / 1_000_000_000).unwrap_or(i64::MAX);
        let subsec = i32::try_from(capped % 1_000_000_000).unwrap_or(0);
        SignedDuration::new(secs, subsec)
    }
}

/// Low-level fenced SQLite/SQL claim engine over `cadre_outbox` implementing all 9 conditional
/// transitions of `docs/5-system.md` §5.4 inside short write transactions.
#[derive(Clone)]
pub struct OutboxEngine {
    db: toasty::Db,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for OutboxEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboxEngine").finish()
    }
}

impl OutboxEngine {
    /// Creates a new fenced [`OutboxEngine`] backed by `db` and injected `clock`.
    #[must_use]
    pub fn new<C: Clock>(db: toasty::Db, clock: C) -> Self {
        Self {
            db,
            clock: Arc::new(clock),
        }
    }

    /// Creates a new fenced [`OutboxEngine`] from a shared `Arc<dyn Clock>`.
    #[must_use]
    pub fn from_shared_clock(db: toasty::Db, clock: Arc<dyn Clock>) -> Self {
        Self { db, clock }
    }

    /// Returns the injected UTC timestamp for claim/renew/transition comparisons.
    #[must_use]
    pub fn now_utc(&self) -> Timestamp {
        self.clock.now_utc()
    }

    /// Returns a clone of the underlying `toasty::Db`.
    #[must_use]
    pub fn db(&self) -> toasty::Db {
        self.db.clone()
    }

    /// Claims the next eligible ready or expired-lease row from `queue` in one short write
    /// transaction, enforcing Transitions 1–4 of K24.
    pub async fn claim_next(
        &self,
        queue: &str,
        lease_duration: SignedDuration,
    ) -> Result<ClaimOutcome> {
        self.claim_matching("queue", queue, lease_duration).await
    }

    /// Claim the oldest eligible row for this name across all queues.
    pub async fn claim_next_for_job(
        &self,
        job_name: &str,
        lease_duration: SignedDuration,
    ) -> Result<ClaimOutcome> {
        self.claim_matching("job_name", job_name, lease_duration)
            .await
    }

    /// Fence expired rows even when no handler has capacity. A recoverable
    /// lease consumes one attempt and returns to ready without a new owner.
    pub async fn reconcile_expired(&self, limit: usize) -> Result<usize> {
        if limit == 0 {
            return Ok(0);
        }
        let mut db = self.db.clone();
        let cap = SqlDialect::from_capability(db.capability());
        let lock = if cap.is_postgres {
            " FOR UPDATE SKIP LOCKED"
        } else {
            ""
        };
        let now = timestamp_bind_value(cap.native_timestamp, self.now_utc());
        // One atomic statement. All SET expressions see the original row.
        let sql = render_sql(&cap, &format!(
            "UPDATE {OUTBOX_TABLE_NAME} SET
             generation = generation + 1, lease_until = NULL,
             state = CASE WHEN attempt < max_attempts AND (deadline_utc IS NULL OR deadline_utc > {{1}})
                          THEN {{s2}} ELSE {{s3}} END,
             attempt = CASE WHEN attempt < max_attempts AND (deadline_utc IS NULL OR deadline_utc > {{4}})
                            THEN attempt + 1 ELSE attempt END,
             last_error = CASE WHEN state = 'ready' THEN 'deadline_expired_before_claim'
                               WHEN deadline_utc <= {{5}} THEN 'deadline_expired_on_reclaim'
                               WHEN attempt >= max_attempts THEN 'attempts_exhausted_on_reclaim'
                               ELSE last_error END
             WHERE id IN (SELECT id FROM {OUTBOX_TABLE_NAME}
               WHERE (state = 'ready' AND deadline_utc <= {{6}})
                  OR (state = 'running' AND lease_until <= {{7}})
               ORDER BY id LIMIT {{8}}{lock})"
        ))?;
        let count = toasty::sql::statement(sql)
            .bind(now.clone())
            .bind(OutboxState::Ready.label())
            .bind(OutboxState::Dead.label())
            .bind(now.clone())
            .bind(now.clone())
            .bind(now.clone())
            .bind(now)
            .bind(i64::try_from(limit).unwrap_or(i64::MAX))
            .exec(&mut db)
            .await?;
        Ok(usize::try_from(count)?)
    }

    async fn claim_matching(
        &self,
        column: &'static str,
        key: &str,
        lease_duration: SignedDuration,
    ) -> Result<ClaimOutcome> {
        if lease_duration <= SignedDuration::ZERO {
            return Err(Error::msg("lease_duration must be strictly positive"));
        }

        let mut db = self.db.clone();
        let capability = db.capability();
        let cap = SqlDialect::from_capability(capability);
        let row_lock = if capability.select_for_update {
            " FOR UPDATE SKIP LOCKED"
        } else {
            ""
        };
        let select_sql = render_sql(
            &cap,
            &format!(
                "SELECT id FROM {OUTBOX_TABLE_NAME}
             WHERE {column} = {{1}} AND (
               (state = {{s2}} AND (run_at <= {{3}} OR deadline_utc <= {{4}}))
               OR (state = {{s5}} AND lease_until <= {{6}})
             ) ORDER BY id ASC LIMIT 1{row_lock}"
            ),
        )?;
        let select = |now: Value| {
            toasty::sql::query(select_sql.clone())
                .bind(key.to_owned())
                .bind(OutboxState::Ready.label())
                .bind(now.clone())
                .bind(now.clone())
                .bind(OutboxState::Running.label())
                .bind(now)
        };

        // Avoid taking SQLite's writer lock on every idle lane. Re-select
        // inside BEGIN IMMEDIATE because the read is only a hint.
        if column == "job_name"
            && !cap.is_postgres
            && select(timestamp_bind_value(cap.native_timestamp, self.now_utc()))
                .exec(&mut db)
                .await?
                .is_empty()
        {
            return Ok(ClaimOutcome::Empty);
        }
        let mut tx = cadre_data::begin_write_raw(&mut db).await?;
        let now = self.clock.now_utc();
        let claimed_monotonic = self.clock.monotonic();
        let now_val = timestamp_bind_value(cap.native_timestamp, now);
        let rows = select(now_val.clone()).exec(&mut tx).await?;

        let Some(candidate_id) = extract_single_outbox_id(rows)? else {
            tx.rollback().await?;
            return Ok(ClaimOutcome::Empty);
        };

        let Some(row) = OutboxEntry::filter(OutboxEntry::fields().id().eq(candidate_id))
            .exec(&mut tx)
            .await?
            .into_iter()
            .next()
        else {
            tx.rollback().await?;
            return Ok(ClaimOutcome::Empty);
        };

        let id_i64 = row.id.get();
        let observed_gen = row.generation;
        let lease_until = now
            .checked_add(lease_duration)
            .map_err(|e| Error::msg(format!("lease_until overflow: {e}")))?;
        let lease_val = timestamp_bind_value(cap.native_timestamp, lease_until);

        let outcome = match row.state {
            OutboxState::Ready => {
                if row.deadline_utc.is_some_and(|d| now >= d) {
                    // Transition 2: claim (ready, deadline expired) -> dead, gen + 1.
                    let reason = "deadline_expired_before_claim";
                    let affected = exec_dead_letter_ready_expired(
                        &mut tx,
                        &cap,
                        id_i64,
                        observed_gen,
                        now_val,
                        reason,
                    )
                    .await?;
                    if affected == 1 {
                        tx.commit().await?;
                        ClaimOutcome::DeadLetteredAtClaim {
                            id: row.id,
                            generation: observed_gen + 1,
                            reason,
                        }
                    } else {
                        tx.rollback().await?;
                        ClaimOutcome::Empty
                    }
                } else {
                    // Transition 1: claim (ready, before deadline) -> running, gen + 1, lease_until.
                    let affected =
                        exec_claim_ready(&mut tx, &cap, id_i64, observed_gen, now_val, lease_val)
                            .await?;
                    if affected == 1 {
                        tx.commit().await?;
                        ClaimOutcome::Claimed(Box::new(ClaimedJob {
                            id: row.id,
                            queue: row.queue,
                            job_name: row.job_name,
                            job_version: u32::try_from(row.job_version).unwrap_or(0),
                            payload_json: row.payload_json,
                            auth_kind: row.auth_kind,
                            delegated_actor_json: row.delegated_actor_json,
                            caused_by_request_id: row.caused_by_request_id,
                            generation: observed_gen + 1,
                            attempt: u32::try_from(row.attempt).unwrap_or(1),
                            max_attempts: u32::try_from(row.max_attempts).unwrap_or(1),
                            deadline_utc: row.deadline_utc,
                            lease_until,
                            claimed_at: now,
                            claimed_monotonic,
                        }))
                    } else {
                        tx.rollback().await?;
                        ClaimOutcome::Empty
                    }
                }
            }
            OutboxState::Running => {
                let deadline_expired = row.deadline_utc.is_some_and(|d| now >= d);
                let exhausted = row.attempt >= row.max_attempts;
                if exhausted || deadline_expired {
                    // Transition 4: reclaim (expired lease, exhausted or deadline expired) -> dead, gen + 1.
                    let reason = if deadline_expired {
                        "deadline_expired_on_reclaim"
                    } else {
                        "attempts_exhausted_on_reclaim"
                    };
                    let affected = exec_dead_letter_expired_exhausted(
                        &mut tx,
                        &cap,
                        id_i64,
                        observed_gen,
                        now_val,
                        reason,
                    )
                    .await?;
                    if affected == 1 {
                        tx.commit().await?;
                        ClaimOutcome::DeadLetteredAtClaim {
                            id: row.id,
                            generation: observed_gen + 1,
                            reason,
                        }
                    } else {
                        tx.rollback().await?;
                        ClaimOutcome::Empty
                    }
                } else {
                    // Transition 3: reclaim (expired lease, retries left, before deadline) -> running, gen + 1, attempt + 1.
                    let affected = exec_reclaim_expired(
                        &mut tx,
                        &cap,
                        id_i64,
                        observed_gen,
                        now_val,
                        lease_val,
                    )
                    .await?;
                    if affected == 1 {
                        tx.commit().await?;
                        ClaimOutcome::Claimed(Box::new(ClaimedJob {
                            id: row.id,
                            queue: row.queue,
                            job_name: row.job_name,
                            job_version: u32::try_from(row.job_version).unwrap_or(0),
                            payload_json: row.payload_json,
                            auth_kind: row.auth_kind,
                            delegated_actor_json: row.delegated_actor_json,
                            caused_by_request_id: row.caused_by_request_id,
                            generation: observed_gen + 1,
                            attempt: u32::try_from(row.attempt + 1).unwrap_or(1),
                            max_attempts: u32::try_from(row.max_attempts).unwrap_or(1),
                            deadline_utc: row.deadline_utc,
                            lease_until,
                            claimed_at: now,
                            claimed_monotonic,
                        }))
                    } else {
                        tx.rollback().await?;
                        ClaimOutcome::Empty
                    }
                }
            }
            OutboxState::Done | OutboxState::Dead => {
                tx.rollback().await?;
                ClaimOutcome::Empty
            }
        };

        Ok(outcome)
    }

    /// **Transition 5 (`renew`):** extends `lease_until = now + lease_duration` iff
    /// `id = j AND generation = g AND state = 'running' AND lease_until > now AND (deadline_utc IS NULL OR now < deadline_utc)`.
    ///
    /// Returns the paired UTC and monotonic samples in `Applied` on `affected_rows == 1`
    /// so the caller can advance the lease clock, or `FenceLost` on `affected_rows == 0`.
    pub async fn renew(
        &self,
        id: JobId,
        generation: i64,
        lease_duration: SignedDuration,
    ) -> Result<FencedOutcome<(Timestamp, Duration)>> {
        if lease_duration <= SignedDuration::ZERO {
            return Err(Error::msg("lease_duration must be strictly positive"));
        }
        let mut db = self.db.clone();
        let mut tx = cadre_data::begin_write_raw(&mut db).await?;
        let cap = SqlDialect::from_capability(tx.capability());
        let now = self.clock.now_utc();
        let sampled_monotonic = self.clock.monotonic();
        let next_lease = now
            .checked_add(lease_duration)
            .map_err(|e| Error::msg(format!("lease_until overflow: {e}")))?;

        let sql = render_sql(
            &cap,
            &format!(
                "UPDATE {OUTBOX_TABLE_NAME} \
                 SET lease_until = {{1}} \
                 WHERE id = {{2}} AND generation = {{3}} AND state = {{s4}} \
                   AND lease_until > {{5}} \
                   AND (deadline_utc IS NULL OR {{6}} < deadline_utc)"
            ),
        )?;
        let now_val = timestamp_bind_value(cap.native_timestamp, now);
        let affected = toasty::sql::statement(sql)
            .bind(timestamp_bind_value(cap.native_timestamp, next_lease))
            .bind(id.get())
            .bind(generation)
            .bind(OutboxState::Running.label())
            .bind(now_val.clone())
            .bind(now_val)
            .exec(&mut tx)
            .await?;

        if affected == 1 {
            tx.commit().await?;
            Ok(FencedOutcome::Applied((now, sampled_monotonic)))
        } else {
            tx.rollback().await?;
            Ok(FencedOutcome::FenceLost)
        }
    }

    /// **Transition 6 (`ack`):** marks `state = 'done'` iff
    /// `id = j AND generation = g AND state = 'running' AND lease_until > now`.
    ///
    /// Intentionally **ignores `deadline_utc`** so a confirmed external send initiated before the
    /// cutoff still commits `done` if `now` crosses `deadline_utc` before `ack` commits while the
    /// lease remains valid.
    pub async fn ack(&self, id: JobId, generation: i64) -> Result<FencedOutcome> {
        let mut db = self.db.clone();
        let mut tx = cadre_data::begin_write_raw(&mut db).await?;
        let cap = SqlDialect::from_capability(tx.capability());
        let now = self.clock.now_utc();

        let sql = render_sql(
            &cap,
            &format!(
                "UPDATE {OUTBOX_TABLE_NAME} \
                 SET state = {{s1}}, lease_until = NULL, last_error = NULL \
                 WHERE id = {{2}} AND generation = {{3}} AND state = {{s4}} AND lease_until > {{5}}"
            ),
        )?;
        let affected = toasty::sql::statement(sql)
            .bind(OutboxState::Done.label())
            .bind(id.get())
            .bind(generation)
            .bind(OutboxState::Running.label())
            .bind(timestamp_bind_value(cap.native_timestamp, now))
            .exec(&mut tx)
            .await?;

        if affected == 1 {
            tx.commit().await?;
            Ok(FencedOutcome::Applied(()))
        } else {
            tx.rollback().await?;
            Ok(FencedOutcome::FenceLost)
        }
    }

    /// **Transition 7 (`retry`):** re-queues to `state = 'ready'`, `run_at = next_run_at`,
    /// `attempt = attempt + 1` iff
    /// `id = j AND generation = g AND state = 'running' AND lease_until > now AND attempt < max_attempts AND (deadline_utc IS NULL OR (now < deadline_utc AND next_run_at < deadline_utc))`.
    pub async fn retry(
        &self,
        id: JobId,
        generation: i64,
        next_run_at: Timestamp,
        redacted_error: &str,
    ) -> Result<FencedOutcome> {
        let mut db = self.db.clone();
        let mut tx = cadre_data::begin_write_raw(&mut db).await?;
        let cap = SqlDialect::from_capability(tx.capability());
        let now = self.clock.now_utc();
        let affected = exec_retry(
            &mut tx,
            &cap,
            id.get(),
            generation,
            timestamp_bind_value(cap.native_timestamp, now),
            timestamp_bind_value(cap.native_timestamp, next_run_at),
            redacted_error,
        )
        .await?;

        if affected == 1 {
            tx.commit().await?;
            Ok(FencedOutcome::Applied(()))
        } else {
            tx.rollback().await?;
            Ok(FencedOutcome::FenceLost)
        }
    }

    /// **Transition 8 (`dead-letter` for retry-exhausted / deadline-passed / next-retry-past-deadline):**
    /// exact complement of Transition 7 under a valid lease:
    /// `id = j AND generation = g AND state = 'running' AND lease_until > now AND (attempt >= max_attempts OR (deadline_utc IS NOT NULL AND (now >= deadline_utc OR next_run_at >= deadline_utc)))`.
    pub async fn dead_letter_exhausted_or_past_deadline(
        &self,
        id: JobId,
        generation: i64,
        next_run_at: Timestamp,
        redacted_error: &str,
    ) -> Result<FencedOutcome> {
        let mut db = self.db.clone();
        let mut tx = cadre_data::begin_write_raw(&mut db).await?;
        let cap = SqlDialect::from_capability(tx.capability());
        let now = self.clock.now_utc();
        let affected = exec_dead_letter_exhausted(
            &mut tx,
            &cap,
            id.get(),
            generation,
            timestamp_bind_value(cap.native_timestamp, now),
            timestamp_bind_value(cap.native_timestamp, next_run_at),
            redacted_error,
        )
        .await?;

        if affected == 1 {
            tx.commit().await?;
            Ok(FencedOutcome::Applied(()))
        } else {
            tx.rollback().await?;
            Ok(FencedOutcome::FenceLost)
        }
    }

    /// **Transition 9 (`dead-letter` fenced terminal):** invoked when the pre-send deadline guard
    /// observes `now >= deadline_utc` or a job returns `JobError::dead_letter(...)`. Requires NO
    /// `next_run_at` and NO attempt exhaustion; checks
    /// `id = j AND generation = g AND state = 'running' AND lease_until > now`.
    pub async fn dead_letter_terminal(
        &self,
        id: JobId,
        generation: i64,
        redacted_error: &str,
    ) -> Result<FencedOutcome> {
        let mut db = self.db.clone();
        let mut tx = cadre_data::begin_write_raw(&mut db).await?;
        let cap = SqlDialect::from_capability(tx.capability());
        let now = self.clock.now_utc();

        let sql = render_sql(
            &cap,
            &format!(
                "UPDATE {OUTBOX_TABLE_NAME} \
                 SET state = {{s1}}, lease_until = NULL, last_error = {{2}} \
                 WHERE id = {{3}} AND generation = {{4}} AND state = {{s5}} AND lease_until > {{6}}"
            ),
        )?;
        let affected = toasty::sql::statement(sql)
            .bind(OutboxState::Dead.label())
            .bind(redacted_error.to_owned())
            .bind(id.get())
            .bind(generation)
            .bind(OutboxState::Running.label())
            .bind(timestamp_bind_value(cap.native_timestamp, now))
            .exec(&mut tx)
            .await?;

        if affected == 1 {
            tx.commit().await?;
            Ok(FencedOutcome::Applied(()))
        } else {
            tx.rollback().await?;
            Ok(FencedOutcome::FenceLost)
        }
    }

    /// Atomically applies Transition 7 (`retry`) or its exact complement Transition 8 (`dead`)
    /// inside one write transaction using one consistent `now` sample.
    pub async fn fail_retryable(
        &self,
        id: JobId,
        generation: i64,
        backoff_delay: SignedDuration,
        redacted_error: &str,
    ) -> Result<FailOutcome> {
        let mut db = self.db.clone();
        let mut tx = cadre_data::begin_write_raw(&mut db).await?;
        let cap = SqlDialect::from_capability(tx.capability());
        let now = self.clock.now_utc();
        let next_run_at = now
            .checked_add(backoff_delay)
            .map_err(|e| Error::msg(format!("next_run_at overflow: {e}")))?;
        let now_val = timestamp_bind_value(cap.native_timestamp, now);
        let next_val = timestamp_bind_value(cap.native_timestamp, next_run_at);
        let id_i64 = id.get();

        let retried = exec_retry(
            &mut tx,
            &cap,
            id_i64,
            generation,
            now_val.clone(),
            next_val.clone(),
            redacted_error,
        )
        .await?;
        if retried == 1 {
            tx.commit().await?;
            return Ok(FailOutcome::Retried { next_run_at });
        }

        let dead = exec_dead_letter_exhausted(
            &mut tx,
            &cap,
            id_i64,
            generation,
            now_val,
            next_val,
            redacted_error,
        )
        .await?;
        if dead == 1 {
            tx.commit().await?;
            return Ok(FailOutcome::DeadLettered);
        }

        tx.rollback().await?;
        Ok(FailOutcome::FenceLost)
    }
}

async fn exec_claim_ready(
    tx: &mut toasty::Transaction<'_>,
    cap: &SqlDialect,
    id: i64,
    observed_gen: i64,
    now_val: Value,
    lease_val: Value,
) -> Result<u64> {
    let sql = render_sql(
        cap,
        &format!(
            "UPDATE {OUTBOX_TABLE_NAME} \
             SET state = {{s1}}, generation = generation + 1, lease_until = {{2}} \
             WHERE id = {{3}} AND state = {{s4}} AND generation = {{5}} \
               AND run_at <= {{6}} AND (deadline_utc IS NULL OR {{7}} < deadline_utc)"
        ),
    )?;
    let affected = toasty::sql::statement(sql)
        .bind(OutboxState::Running.label())
        .bind(lease_val)
        .bind(id)
        .bind(OutboxState::Ready.label())
        .bind(observed_gen)
        .bind(now_val.clone())
        .bind(now_val)
        .exec(tx)
        .await?;
    Ok(affected)
}

async fn exec_dead_letter_ready_expired(
    tx: &mut toasty::Transaction<'_>,
    cap: &SqlDialect,
    id: i64,
    observed_gen: i64,
    now_val: Value,
    reason: &str,
) -> Result<u64> {
    let sql = render_sql(
        cap,
        &format!(
            "UPDATE {OUTBOX_TABLE_NAME} \
             SET state = {{s1}}, generation = generation + 1, lease_until = NULL, last_error = {{2}} \
             WHERE id = {{3}} AND state = {{s4}} AND generation = {{5}} \
               AND deadline_utc IS NOT NULL AND {{6}} >= deadline_utc"
        ),
    )?;
    let affected = toasty::sql::statement(sql)
        .bind(OutboxState::Dead.label())
        .bind(reason.to_owned())
        .bind(id)
        .bind(OutboxState::Ready.label())
        .bind(observed_gen)
        .bind(now_val)
        .exec(tx)
        .await?;
    Ok(affected)
}

async fn exec_reclaim_expired(
    tx: &mut toasty::Transaction<'_>,
    cap: &SqlDialect,
    id: i64,
    observed_gen: i64,
    now_val: Value,
    lease_val: Value,
) -> Result<u64> {
    let sql = render_sql(
        cap,
        &format!(
            "UPDATE {OUTBOX_TABLE_NAME} \
             SET state = {{s1}}, generation = generation + 1, attempt = attempt + 1, lease_until = {{2}} \
             WHERE id = {{3}} AND state = {{s4}} AND generation = {{5}} \
               AND lease_until <= {{6}} AND attempt < max_attempts \
               AND (deadline_utc IS NULL OR {{7}} < deadline_utc)"
        ),
    )?;
    let affected = toasty::sql::statement(sql)
        .bind(OutboxState::Running.label())
        .bind(lease_val)
        .bind(id)
        .bind(OutboxState::Running.label())
        .bind(observed_gen)
        .bind(now_val.clone())
        .bind(now_val)
        .exec(tx)
        .await?;
    Ok(affected)
}

async fn exec_dead_letter_expired_exhausted(
    tx: &mut toasty::Transaction<'_>,
    cap: &SqlDialect,
    id: i64,
    observed_gen: i64,
    now_val: Value,
    reason: &str,
) -> Result<u64> {
    let sql = render_sql(
        cap,
        &format!(
            "UPDATE {OUTBOX_TABLE_NAME} \
             SET state = {{s1}}, generation = generation + 1, lease_until = NULL, last_error = {{2}} \
             WHERE id = {{3}} AND state = {{s4}} AND generation = {{5}} \
               AND lease_until <= {{6}} \
               AND (attempt >= max_attempts OR (deadline_utc IS NOT NULL AND {{7}} >= deadline_utc))"
        ),
    )?;
    let affected = toasty::sql::statement(sql)
        .bind(OutboxState::Dead.label())
        .bind(reason.to_owned())
        .bind(id)
        .bind(OutboxState::Running.label())
        .bind(observed_gen)
        .bind(now_val.clone())
        .bind(now_val)
        .exec(tx)
        .await?;
    Ok(affected)
}

async fn exec_retry(
    tx: &mut toasty::Transaction<'_>,
    cap: &SqlDialect,
    id: i64,
    generation: i64,
    now_val: Value,
    next_run_val: Value,
    redacted_error: &str,
) -> Result<u64> {
    let sql = render_sql(
        cap,
        &format!(
            "UPDATE {OUTBOX_TABLE_NAME} \
             SET state = {{s1}}, run_at = {{2}}, attempt = attempt + 1, lease_until = NULL, last_error = {{3}} \
             WHERE id = {{4}} AND generation = {{5}} AND state = {{s6}} \
               AND lease_until > {{7}} AND attempt < max_attempts \
               AND (deadline_utc IS NULL OR ({{8}} < deadline_utc AND {{9}} < deadline_utc))"
        ),
    )?;
    let affected = toasty::sql::statement(sql)
        .bind(OutboxState::Ready.label())
        .bind(next_run_val.clone())
        .bind(redacted_error.to_owned())
        .bind(id)
        .bind(generation)
        .bind(OutboxState::Running.label())
        .bind(now_val.clone())
        .bind(now_val)
        .bind(next_run_val)
        .exec(tx)
        .await?;
    Ok(affected)
}

async fn exec_dead_letter_exhausted(
    tx: &mut toasty::Transaction<'_>,
    cap: &SqlDialect,
    id: i64,
    generation: i64,
    now_val: Value,
    next_run_val: Value,
    redacted_error: &str,
) -> Result<u64> {
    let sql = render_sql(
        cap,
        &format!(
            "UPDATE {OUTBOX_TABLE_NAME} \
             SET state = {{s1}}, lease_until = NULL, last_error = {{2}} \
             WHERE id = {{3}} AND generation = {{4}} AND state = {{s5}} \
               AND lease_until > {{6}} \
               AND (attempt >= max_attempts OR (deadline_utc IS NOT NULL AND ({{7}} >= deadline_utc OR {{8}} >= deadline_utc)))"
        ),
    )?;
    let affected = toasty::sql::statement(sql)
        .bind(OutboxState::Dead.label())
        .bind(redacted_error.to_owned())
        .bind(id)
        .bind(generation)
        .bind(OutboxState::Running.label())
        .bind(now_val.clone())
        .bind(now_val)
        .bind(next_run_val)
        .exec(tx)
        .await?;
    Ok(affected)
}

/// Renders numbered parameters. On PostgreSQL, `{sN}` casts the bound state label
/// to the enum so comparisons can use an index on the state column.
pub(crate) fn render_sql(cap: &SqlDialect, template: &str) -> Result<String> {
    let style = cap.placeholder.ok_or_else(|| {
        Error::msg("cadre-jobs requires a SQL driver with placeholder support (SQLite/PostgreSQL)")
    })?;
    let mut out = String::with_capacity(template.len());
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let is_state = bytes.get(i + 1) == Some(&b's');
            let start = i + 1 + usize::from(is_state);
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > start && end < bytes.len() && bytes[end] == b'}' {
                let num = &template[start..end];
                let cast_state = is_state && cap.is_postgres;
                if cast_state {
                    out.push_str("CAST(");
                }
                match style {
                    SqlPlaceholder::NumberedQuestionMark => {
                        out.push('?');
                        out.push_str(num);
                    }
                    SqlPlaceholder::DollarNumber => {
                        out.push('$');
                        out.push_str(num);
                    }
                    SqlPlaceholder::QuestionMark => {
                        out.push('?');
                    }
                }
                if cast_state {
                    out.push_str(" AS outbox_state)");
                }
                i = end + 1;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    Ok(out)
}

fn extract_single_outbox_id(rows: Vec<Value>) -> Result<Option<OutboxId>> {
    let Some(first) = rows.into_iter().next() else {
        return Ok(None);
    };
    let val = match first {
        Value::Record(mut rec) => rec.fields.pop(),
        other => Some(other),
    };
    match val {
        Some(Value::I64(id)) => Ok(Some(OutboxId::try_from(id)?)),
        Some(Value::U64(id)) => Ok(Some(OutboxId::try_from(i64::try_from(id)?)?)),
        other => Err(Error::msg(format!(
            "unexpected cadre_outbox.id query value: {other:?}"
        ))),
    }
}

/// Configuration for [`WorkerPool`].
#[derive(Debug, Clone)]
pub struct WorkerConfig {
    /// Queue name polled by this worker pool (default `"default"`).
    pub queue: String,
    /// Number of concurrent worker tasks (default `4`).
    pub concurrency: usize,
    /// Lease duration granted per claim and per renewal (default `30s`).
    pub lease_duration: SignedDuration,
    /// Interval between background lease renewals while a job is running (default `10s`).
    pub renew_interval: Duration,
    /// Idle sleep interval when no jobs are ready (default `50ms`).
    pub poll_interval: Duration,
    /// Backoff policy for retryable job errors.
    pub backoff: BackoffPolicy,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            queue: DEFAULT_QUEUE.to_owned(),
            concurrency: 4,
            lease_duration: SignedDuration::from_secs(30),
            renew_interval: Duration::from_secs(10),
            poll_interval: Duration::from_millis(50),
            backoff: BackoffPolicy::default(),
        }
    }
}

impl WorkerConfig {
    /// Validates configuration invariants before starting the worker pool.
    pub fn validate(&self) -> Result<()> {
        if self.poll_interval.is_zero() {
            return Err(Error::msg("WorkerConfig::poll_interval must be positive"));
        }
        if self.queue.trim().is_empty() {
            return Err(Error::msg("WorkerConfig::queue must not be empty"));
        }
        if self.concurrency == 0 {
            return Err(Error::msg("WorkerConfig::concurrency must be >= 1"));
        }
        if self.lease_duration <= SignedDuration::ZERO {
            return Err(Error::msg("WorkerConfig::lease_duration must be positive"));
        }
        if self.renew_interval.is_zero() {
            return Err(Error::msg("WorkerConfig::renew_interval must be positive"));
        }
        if let Ok(lease_std) = Duration::try_from(self.lease_duration)
            && self.renew_interval >= lease_std
        {
            return Err(Error::msg(
                "WorkerConfig::renew_interval must be strictly shorter than lease_duration",
            ));
        }
        Ok(())
    }
}

struct ClaimedJobTasks {
    job_done: CancellationToken,
    renew_handle: JoinHandle<()>,
    run_handle: JoinHandle<Result<()>>,
}

impl ClaimedJobTasks {
    fn abort(&self) {
        self.job_done.cancel();
        self.renew_handle.abort();
        self.run_handle.abort();
    }
}

impl Drop for ClaimedJobTasks {
    fn drop(&mut self) {
        self.abort();
    }
}

/// Coordinated worker pool polling `cadre_outbox`, maintaining active lease renewals throughout
/// the shutdown drain window, and cancelling un-acked work cleanly at drain cutoff.
#[derive(Clone)]
pub struct WorkerPool {
    databases: cadre_data::DatabaseMap,
    engine: OutboxEngine,
    registry: JobRegistry,
    config: WorkerConfig,
}

impl std::fmt::Debug for WorkerPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerPool")
            .field("queue", &self.config.queue)
            .field("concurrency", &self.config.concurrency)
            .finish()
    }
}

impl WorkerPool {
    /// Creates a new [`WorkerPool`] over `db`, `clock`, `registry`, and `config`.
    pub fn new<C: Clock>(
        db: toasty::Db,
        clock: C,
        registry: JobRegistry,
        config: WorkerConfig,
    ) -> Result<Self> {
        Self::from_shared_clock(db, Arc::new(clock), registry, config)
    }

    /// Creates a new [`WorkerPool`] sharing an existing `Arc<dyn Clock>`.
    pub fn from_shared_clock(
        db: toasty::Db,
        clock: Arc<dyn Clock>,
        registry: JobRegistry,
        config: WorkerConfig,
    ) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            databases: registry.databases(db.clone()),
            engine: OutboxEngine::from_shared_clock(db, clock),
            registry,
            config,
        })
    }

    /// Returns a reference to the underlying [`OutboxEngine`].
    #[must_use]
    pub fn engine(&self) -> &OutboxEngine {
        &self.engine
    }

    /// Claims and executes at most one job synchronously with an optional cutoff token.
    ///
    /// Designed both for the worker loop and for deterministic single-step tests under `TestClock`.
    pub async fn process_one(&self, force_cancel: CancellationToken) -> Result<ProcessOutcome> {
        let claim = self
            .engine
            .claim_next(&self.config.queue, self.config.lease_duration)
            .await?;

        match claim {
            ClaimOutcome::Empty => Ok(ProcessOutcome::Idle),
            ClaimOutcome::DeadLetteredAtClaim { id, .. } => {
                Ok(ProcessOutcome::DeadLetteredAtClaim { id })
            }
            ClaimOutcome::Claimed(claimed) => {
                self.execute_claimed(*claimed, force_cancel, None).await
            }
        }
    }

    /// Runs `config.concurrency` worker tasks until:
    /// - `stop_claiming` is cancelled (stops claiming new jobs; in-flight jobs finish and **keep
    ///   renewing their leases** throughout the drain window!), and
    /// - all in-flight jobs complete or `force_cancel` fires at drain cutoff (cancelling remaining
    ///   in-flight jobs without `ack` so the persisted fence recovers them with `generation + 1`).
    pub async fn run(
        &self,
        stop_claiming: CancellationToken,
        force_cancel: CancellationToken,
    ) -> Result<()> {
        self.run_supervised(stop_claiming, force_cancel)
            .await
            .map(|_| ())
    }

    pub(crate) async fn run_supervised(
        &self,
        stop_claiming: CancellationToken,
        force_cancel: CancellationToken,
    ) -> Result<usize> {
        self.config.validate()?;
        let mut tasks = JoinSet::new();
        for worker_idx in 0..self.config.concurrency {
            let pool = self.clone();
            let stop = stop_claiming.clone();
            let cutoff = force_cancel.clone();
            tasks.spawn(async move {
                pool.worker_loop(worker_idx, stop, cutoff).await;
            });
        }
        let mut failures = 0;
        while let Some(joined) = tasks.join_next().await {
            if let Err(err) = joined {
                failures += 1;
                warn!("worker task panicked: {err}");
            }
        }
        Ok(failures)
    }

    async fn worker_loop(
        &self,
        worker_idx: usize,
        stop_claiming: CancellationToken,
        force_cancel: CancellationToken,
    ) {
        loop {
            if stop_claiming.is_cancelled() || force_cancel.is_cancelled() {
                debug!(worker_idx, "worker stopping claims for shutdown drain");
                break;
            }

            let claim = tokio::select! {
                biased;
                () = force_cancel.cancelled() => break,
                result = self.engine.claim_next(&self.config.queue, self.config.lease_duration) => result,
            };
            let claimed = match claim {
                Ok(c) => c,
                Err(err) => {
                    if find_toasty_error(&err).is_some_and(is_busy_or_locked) {
                        debug!(worker_idx, "sqlite busy during claim; backing off briefly");
                    } else {
                        warn!(
                            worker_idx,
                            "claim_next error: {}",
                            redacted_error_string(&err)
                        );
                    }
                    tokio::select! {
                        () = tokio::time::sleep(self.config.poll_interval) => continue,
                        () = stop_claiming.cancelled() => break,
                        () = force_cancel.cancelled() => break,
                    }
                }
            };

            match claimed {
                ClaimOutcome::Empty => {
                    tokio::select! {
                        () = tokio::time::sleep(self.config.poll_interval) => {}
                        () = stop_claiming.cancelled() => break,
                        () = force_cancel.cancelled() => break,
                    }
                }
                ClaimOutcome::DeadLetteredAtClaim { id, reason, .. } => {
                    warn!(worker_idx, job_id = %id, reason, "dead-lettered expired/exhausted job at claim");
                }
                ClaimOutcome::Claimed(job) => {
                    if let Err(err) = self.execute_claimed(*job, force_cancel.clone(), None).await {
                        warn!(
                            worker_idx,
                            "worker transition persistence error: {}",
                            redacted_error_string(&err)
                        );
                    }
                }
            }
        }
    }

    #[tracing::instrument(
        name = "outbox_job",
        skip_all,
        fields(job_id = %claimed.id, request_id = claimed.caused_by_request_id.as_deref())
    )]
    pub(crate) async fn execute_claimed(
        &self,
        claimed: ClaimedJob,
        force_cancel: CancellationToken,
        blocking: Option<Arc<crate::admission::Reservation>>,
    ) -> Result<ProcessOutcome> {
        let job_id = claimed.id;
        let generation = claimed.generation;
        let delivery = claimed.delivery();

        // Mint sealed JobAuth exclusively from persisted row columns.
        let auth = match JobAuth::from_persisted(
            &claimed.auth_kind,
            claimed.delegated_actor_json.as_deref(),
        ) {
            Ok(auth) => auth,
            Err(err) => {
                let redacted = redacted_error_string(&err);
                return match self
                    .engine
                    .dead_letter_terminal(job_id, generation, &redacted)
                    .await?
                {
                    FencedOutcome::Applied(()) => Ok(ProcessOutcome::DeadLettered { id: job_id }),
                    FencedOutcome::FenceLost => Ok(ProcessOutcome::FenceLost { id: job_id }),
                };
            }
        };

        // Look up registered handler for (job_name, job_version).
        let Some(spec) = self
            .registry
            .lookup(&claimed.job_name, claimed.job_version)
            .cloned()
        else {
            let reason = format!(
                "unregistered_job_handler: `{}@v{}`",
                claimed.job_name, claimed.job_version
            );
            let delay = self.config.backoff.delay_for_attempt(claimed.attempt);
            return match self
                .engine
                .fail_retryable(job_id, generation, delay, &reason)
                .await?
            {
                FailOutcome::Retried { next_run_at } => Ok(ProcessOutcome::Retried {
                    id: job_id,
                    next_run_at,
                }),
                FailOutcome::DeadLettered => Ok(ProcessOutcome::DeadLettered { id: job_id }),
                FailOutcome::FenceLost => Ok(ProcessOutcome::FenceLost { id: job_id }),
            };
        };

        let lease_clock = Arc::new(LeaseClock::new(
            claimed.claimed_at,
            claimed.claimed_monotonic,
        ));
        let job_cx = JobCx::new(
            self.databases.clone(),
            Arc::clone(&self.engine.clock),
            self.registry.clone(),
            auth,
            claimed.caused_by_request_id,
            Arc::clone(&lease_clock),
            force_cancel.clone(),
        );

        // Background lease renewer keeps renewing throughout execution AND shutdown drain
        // until the job completes or `force_cancel` fires at cutoff.
        let job_done = CancellationToken::new();
        let renew_handle = {
            let engine = self.engine.clone();
            let renew_interval = self.config.renew_interval;
            let lease_duration = self.config.lease_duration;
            let lease_clock = Arc::clone(&lease_clock);
            let done = job_done.clone();
            let cutoff = force_cancel.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        () = tokio::time::sleep(renew_interval) => {}
                        () = done.cancelled() => break,
                        () = cutoff.cancelled() => break,
                    }
                    match engine.renew(job_id, generation, lease_duration).await {
                        Ok(FencedOutcome::Applied((renewed_utc, renewed_monotonic))) => {
                            lease_clock.update(renewed_utc, renewed_monotonic);
                        }
                        Ok(FencedOutcome::FenceLost) => {
                            lease_clock.mark_fence_lost();
                            debug!(%job_id, generation, "lease renew lost fence; stopping renewer");
                            break;
                        }
                        Err(err) => {
                            warn!(
                                %job_id,
                                generation,
                                "lease renew error: {}",
                                redacted_error_string(&err)
                            );
                        }
                    }
                }
            })
        };

        let handler = async move {
            if job_cx.shutdown().is_cancelled() {
                return Ok(());
            }
            (spec.dispatch)(claimed.payload_json, job_cx, delivery).await
        }
        .in_current_span();
        let run_handle = if let Some(permit) = blocking {
            tokio::task::spawn_blocking(move || {
                // A started blocking task survives abort. Keep its budget until it exits.
                let _permit = permit;
                tokio::runtime::Handle::current().block_on(handler)
            })
        } else {
            tokio::spawn(handler)
        };
        let mut tasks = ClaimedJobTasks {
            job_done,
            renew_handle,
            run_handle,
        };
        let run_result = tokio::select! {
            biased;
            () = force_cancel.cancelled() => {
                tasks.abort();
                let _ = (&mut tasks.renew_handle).await;
                // Leave the persisted lease to expire so another worker can reclaim it.
                return Ok(ProcessOutcome::CancelledAtCutoff { id: job_id });
            }
            result = async {
                let result = (&mut tasks.run_handle).await;
                tasks.job_done.cancel();
                if result.is_err() {
                    tasks.renew_handle.abort();
                }
                // Keep the final transition ordered after the renewer has stopped.
                let _ = (&mut tasks.renew_handle).await;
                result
            } => result,
        };
        let run_result = match run_result {
            Ok(result) => result,
            Err(err) if err.is_panic() => {
                let payload = err.into_panic();
                let message = payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("non-string panic payload");
                Err(Error::msg(format!("job handler panicked: {message}")))
            }
            Err(err) => Err(Error::msg(format!("job handler task failed: {err}"))),
        };

        match run_result {
            Ok(()) => match self.engine.ack(job_id, generation).await? {
                FencedOutcome::Applied(()) => Ok(ProcessOutcome::Acked { id: job_id }),
                FencedOutcome::FenceLost => Ok(ProcessOutcome::FenceLost { id: job_id }),
            },
            Err(err) => {
                let redacted = redacted_error_string(&err);
                if JobError::is_dead_letter_error(&err) {
                    match self
                        .engine
                        .dead_letter_terminal(job_id, generation, &redacted)
                        .await?
                    {
                        FencedOutcome::Applied(()) => {
                            Ok(ProcessOutcome::DeadLettered { id: job_id })
                        }
                        FencedOutcome::FenceLost => Ok(ProcessOutcome::FenceLost { id: job_id }),
                    }
                } else {
                    let delay = self.config.backoff.delay_for_attempt(claimed.attempt);
                    match self
                        .engine
                        .fail_retryable(job_id, generation, delay, &redacted)
                        .await?
                    {
                        FailOutcome::Retried { next_run_at } => Ok(ProcessOutcome::Retried {
                            id: job_id,
                            next_run_at,
                        }),
                        FailOutcome::DeadLettered => {
                            Ok(ProcessOutcome::DeadLettered { id: job_id })
                        }
                        FailOutcome::FenceLost => Ok(ProcessOutcome::FenceLost { id: job_id }),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Capability, SqlDialect, render_sql};

    const STATE_UPDATE: &str =
        "UPDATE cadre_outbox SET state = {s1} WHERE id = {2} AND state = {s3}";

    #[test]
    fn renders_postgres_state_parameters_as_enums() {
        let dialect = SqlDialect::from_capability(&Capability::POSTGRESQL);
        assert_eq!(
            render_sql(&dialect, STATE_UPDATE).unwrap(),
            "UPDATE cadre_outbox SET state = CAST($1 AS outbox_state) WHERE id = $2 AND state = CAST($3 AS outbox_state)"
        );
    }

    #[test]
    fn renders_sqlite_state_parameters_as_numbered_placeholders() {
        let dialect = SqlDialect::from_capability(&Capability::SQLITE);
        assert_eq!(
            render_sql(&dialect, STATE_UPDATE).unwrap(),
            "UPDATE cadre_outbox SET state = ?1 WHERE id = ?2 AND state = ?3"
        );
    }
}
