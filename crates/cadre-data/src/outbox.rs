//! Transactional Outbox persistence (`OutboxEntry`), typed [`OutboxJob`] specification,
//! and atomic [`enqueue`] / [`enqueue_with`] writing strictly inside a guarded [`Tx`].
//!
//! The `cadre_outbox` table already includes the fenced-claim columns (`state`, `generation`,
//! `attempt`, `max_attempts`, `run_at`, `lease_until`, `deadline_utc`) so Module #5 (`cadre-jobs`)
//! can build fenced claim/renew/ack/retry/dead-letter workers directly on top of these rows.

use std::fmt;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use toasty::{Embed, Model};
use topcoat::{Error, Result};

use crate::{Database, Tx};

/// Typed identifier for rows in the `cadre_outbox` table.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Embed,
)]
#[serde(try_from = "i64", into = "i64")]
pub struct OutboxId(i64);

impl OutboxId {
    pub const fn get(self) -> i64 {
        self.0
    }
}

impl TryFrom<i64> for OutboxId {
    type Error = Error;

    fn try_from(value: i64) -> Result<Self> {
        if value > 0 {
            Ok(Self(value))
        } else {
            Err(Error::msg("expected a positive outbox ID"))
        }
    }
}

impl From<OutboxId> for i64 {
    fn from(id: OutboxId) -> Self {
        id.get()
    }
}

impl fmt::Display for OutboxId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Lifecycle state of an outbox row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum OutboxState {
    Ready,
    Running,
    Done,
    Dead,
}

impl OutboxState {
    /// Canonical lowercase database discriminant written by Toasty.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Done => "done",
            Self::Dead => "dead",
        }
    }
}

/// Default queue name for transactional outbox entries.
pub const DEFAULT_QUEUE: &str = "default";

/// Persisted `auth_kind` value for system/service-authorized jobs (`JobAuthKind::Service`).
pub const AUTH_KIND_SERVICE: &str = "service";

/// Persisted `auth_kind` value for actor-delegated jobs (`JobAuthKind::Delegated`).
pub const AUTH_KIND_DELEGATED: &str = "delegated";

/// Framework Toasty model storing durable transactional outbox entries (`cadre_outbox`).
#[derive(Debug, Clone, Model)]
#[table = "cadre_outbox"]
pub struct OutboxEntry {
    #[key]
    #[auto]
    pub id: OutboxId,
    #[index]
    pub queue: String,
    #[index]
    pub state: OutboxState,
    pub job_name: String,
    pub job_version: i64,
    pub payload_json: String,
    pub auth_kind: String,
    pub delegated_actor_json: Option<String>,
    pub caused_by_request_id: Option<String>,
    pub generation: i64,
    pub attempt: i64,
    pub max_attempts: i64,
    #[index]
    pub run_at: Timestamp,
    pub lease_until: Option<Timestamp>,
    pub deadline_utc: Option<Timestamp>,
    pub last_error: Option<String>,
    pub created_at: Timestamp,
}

/// Typed background job specification for transactional outbox enqueueing.
///
/// Implement this trait on plain serializable job payloads:
///
/// ```ignore
/// #[derive(Serialize, Deserialize)]
/// pub struct NotifyRefund {
///     pub refund_id: RefundId,
/// }
///
/// impl OutboxJob for NotifyRefund {
///     const NAME: &'static str = "backroom.notify_refund";
///     const VERSION: u32 = 1;
///     const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));
/// }
/// ```
pub trait OutboxJob: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// Stable machine job name across deployments.
    const NAME: &'static str;

    /// Payload schema version (default `1`).
    const VERSION: u32 = 1;

    /// Maximum delivery attempts before dead-lettering (default `5`).
    const MAX_ATTEMPTS: u32 = 5;

    /// Optional idempotency window from enqueue time (`deadline_utc = now + MAX_AGE`).
    ///
    /// Per-enqueue [`EnqueueOptions::max_age`] may shorten this window but never lengthen it.
    const MAX_AGE: Option<SignedDuration> = None;

    /// Maximum serialized JSON payload size in bytes (default `64 KiB`).
    const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
}

/// Optional per-enqueue scheduling and deadline overrides.
#[derive(Debug, Clone, Default)]
pub struct EnqueueOptions {
    /// Earliest UTC timestamp at which the job becomes eligible for claiming (default: `tx.now_utc()`).
    pub run_at: Option<Timestamp>,
    /// Optional shorter idempotency window (may shorten `J::MAX_AGE`, never lengthen it).
    pub max_age: Option<SignedDuration>,
    /// Optional override for `max_attempts` (must be `>= 1`).
    pub max_attempts: Option<u32>,
    /// Request that caused the job to be enqueued, when known.
    pub caused_by_request_id: Option<String>,
}

impl EnqueueOptions {
    /// Schedules the job to run no earlier than `run_at`.
    #[must_use]
    pub fn run_at(mut self, run_at: Timestamp) -> Self {
        self.run_at = Some(run_at);
        self
    }

    /// Shortens the job's idempotency window (`deadline_utc = enqueue_time + max_age`).
    #[must_use]
    pub fn max_age(mut self, max_age: SignedDuration) -> Self {
        self.max_age = Some(max_age);
        self
    }

    /// Overrides the maximum delivery attempts (must be `>= 1`).
    #[must_use]
    pub fn max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = Some(max_attempts);
        self
    }
}

/// Atomically enqueues `job` into `cadre_outbox` inside the open business transaction `tx`,
/// using `tx.now_utc()` from the injected `Clock`.
///
/// If `tx` rolls back or drops without `commit()`, zero outbox rows remain.
pub async fn enqueue<J: OutboxJob>(tx: &mut Tx<'_>, job: &J) -> Result<OutboxId> {
    enqueue_with(tx, job, EnqueueOptions::default()).await
}

/// Atomically enqueues `job` with explicit [`EnqueueOptions`] inside `tx`.
pub async fn enqueue_with<J: OutboxJob>(
    tx: &mut Tx<'_>,
    job: &J,
    options: EnqueueOptions,
) -> Result<OutboxId> {
    if J::NAME.trim().is_empty() {
        return Err(Error::msg("OutboxJob::NAME must not be empty"));
    }

    let max_attempts = options.max_attempts.unwrap_or(J::MAX_ATTEMPTS);
    if max_attempts == 0 {
        return Err(Error::msg("outbox max_attempts must be at least 1"));
    }

    let payload_json = serde_json::to_string(job)
        .map_err(|e| Error::msg(format!("failed to serialize outbox job `{}`: {e}", J::NAME)))?;
    if payload_json.len() > J::MAX_PAYLOAD_BYTES {
        return Err(Error::msg(format!(
            "outbox job `{}` payload ({} bytes) exceeds limit ({} bytes)",
            J::NAME,
            payload_json.len(),
            J::MAX_PAYLOAD_BYTES,
        )));
    }

    let now = tx.now_utc();
    let effective_age = resolve_max_age(J::MAX_AGE, options.max_age)?;
    let deadline_utc = match effective_age {
        Some(age) => {
            if age <= SignedDuration::ZERO {
                return Err(Error::msg("outbox max_age must be positive"));
            }
            Some(now.checked_add(age).map_err(|e| {
                Error::msg(format!(
                    "outbox deadline_utc overflow for `{}`: {e}",
                    J::NAME
                ))
            })?)
        }
        None => None,
    };
    let run_at = options.run_at.unwrap_or(now);
    if let Some(deadline) = deadline_utc
        && run_at >= deadline
    {
        return Err(Error::msg(format!(
            "outbox job `{}` run_at ({run_at}) must be strictly before deadline_utc ({deadline})",
            J::NAME,
        )));
    }

    NewOutboxEntry {
        queue: DEFAULT_QUEUE,
        job_name: J::NAME,
        job_version: J::VERSION,
        payload_json,
        delegated_actor_json: None,
        caused_by_request_id: options.caused_by_request_id,
        max_attempts,
        run_at,
        deadline_utc,
        created_at: now,
    }
    .insert(tx)
    .await
}

/// Validated, serialized job data for a new outbox row.
pub struct NewOutboxEntry {
    pub queue: &'static str,
    pub job_name: &'static str,
    pub job_version: u32,
    pub payload_json: String,
    pub delegated_actor_json: Option<String>,
    pub caused_by_request_id: Option<String>,
    pub max_attempts: u32,
    pub run_at: Timestamp,
    pub deadline_utc: Option<Timestamp>,
    pub created_at: Timestamp,
}

impl NewOutboxEntry {
    /// Writes the initial ready row inside the caller's guarded transaction.
    pub async fn insert(self, tx: &mut Tx<'_, impl Database>) -> Result<OutboxId> {
        let auth_kind = if self.delegated_actor_json.is_some() {
            AUTH_KIND_DELEGATED
        } else {
            AUTH_KIND_SERVICE
        };
        let entry = OutboxEntry::create()
            .queue(self.queue.to_owned())
            .state(OutboxState::Ready)
            .job_name(self.job_name.to_owned())
            .job_version(i64::from(self.job_version))
            .payload_json(self.payload_json)
            .auth_kind(auth_kind.to_owned())
            .delegated_actor_json(self.delegated_actor_json)
            .caused_by_request_id(self.caused_by_request_id)
            .generation(0)
            .attempt(1)
            .max_attempts(i64::from(self.max_attempts))
            .run_at(self.run_at)
            .lease_until(None)
            .deadline_utc(self.deadline_utc)
            .last_error(None)
            .created_at(self.created_at)
            .exec(tx)
            .await?;

        Ok(entry.id)
    }
}

fn resolve_max_age(
    type_max: Option<SignedDuration>,
    override_max: Option<SignedDuration>,
) -> Result<Option<SignedDuration>> {
    match (type_max, override_max) {
        (Some(base), Some(req)) => {
            if req > base {
                return Err(Error::msg(
                    "EnqueueOptions::max_age cannot lengthen OutboxJob::MAX_AGE",
                ));
            }
            Ok(Some(req))
        }
        (Some(base), None) => Ok(Some(base)),
        (None, Some(req)) => Ok(Some(req)),
        (None, None) => Ok(None),
    }
}
