//! Frozen job surface (`Job`, `Delivery`, `JobCx`, `JobAuth`, `JobError`, `JobRegistry`,
//! and transactional [`enqueue_in`]) enforcing K24 sealed worker authority and registered-only
//! job enqueueing.

use std::{
    any::{Any, TypeId, type_name},
    collections::{HashMap, hash_map::Entry},
    fmt,
    future::Future,
    marker::PhantomData,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use cadre_auth::{Action, AuthBackend, CredentialGrant, Decision, Resource};
use cadre_core::{Clock, RequestId, redact_diagnostic};
use cadre_data::{
    __internal_outbox::NewOutboxEntry, AUTH_KIND_DELEGATED, AUTH_KIND_SERVICE, Database,
    IdentityLoader, ManagedAuth, OutboxId, PrimaryDb, Tx,
};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio_util::sync::CancellationToken;
use topcoat::{
    Error, Result,
    context::{Cx, try_context},
};

/// Stable job identifier across all delivery attempts (persisted `cadre_outbox.id`).
pub type JobId = OutboxId;

/// Maximum persisted diagnostic length in `cadre_outbox.last_error`.
pub(crate) const MAX_DIAGNOSTIC_BYTES: usize = 1024;

/// Structured job execution error distinguishing retryable failures from explicit terminal
/// dead-letter outcomes (`JobError::dead_letter`).
///
/// Any ordinary `topcoat::Error` returned from [`Job::run`] is treated as retryable (subject to
/// `max_attempts` and `deadline_utc`). Returning `JobError::dead_letter(...)` triggers K24's
/// fenced terminal dead-letter transition immediately without scheduling a retry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobError {
    terminal: bool,
    reason: String,
}

impl JobError {
    /// Creates a retryable job failure (retried with backoff if attempts and `deadline_utc` allow).
    #[must_use]
    pub fn retryable(reason: impl Into<String>) -> Self {
        Self {
            terminal: false,
            reason: reason.into(),
        }
    }

    /// Creates an explicit terminal failure that transitions the job directly to `dead` via K24's
    /// fenced terminal dead-letter transition (requiring no `next_run_at` and no attempt exhaustion).
    #[must_use]
    pub fn dead_letter(reason: impl Into<String>) -> Self {
        Self {
            terminal: true,
            reason: reason.into(),
        }
    }

    /// Returns `true` if this error requires immediate terminal dead-lettering.
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        self.terminal
    }

    /// Returns the raw error reason (always redacted via [`redact_diagnostic`] before persistence).
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// Checks whether a boxed `topcoat::Error` carries a terminal `JobError::dead_letter`.
    #[must_use]
    pub fn is_dead_letter_error(err: &Error) -> bool {
        err.downcast_ref::<Self>().is_some_and(Self::is_terminal)
    }
}

impl fmt::Display for JobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.terminal {
            write!(f, "dead_letter: {}", self.reason)
        } else {
            write!(f, "retryable: {}", self.reason)
        }
    }
}

impl std::error::Error for JobError {}

/// Formats and redacts any error for durable storage in `cadre_outbox.last_error` (K10).
#[must_use]
pub(crate) fn redacted_error_string(err: &dyn fmt::Display) -> String {
    redact_diagnostic(&err.to_string(), MAX_DIAGNOSTIC_BYTES)
}

/// Canonical identifier of an actor for [`JobAuthKind::Delegated`] background jobs.
///
/// Stored on the `cadre_outbox` row at enqueue time (never trusted from the job payload) and
/// reloaded against live grants via [`DelegatedAuthBackend`] before a delegated job acts.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ActorId(String);

impl ActorId {
    /// Creates an [`ActorId`] from any canonical string representation (e.g., user ID).
    ///
    /// # Panics
    ///
    /// Panics if `raw` is empty or whitespace-only.
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Self {
        let s = raw.into();
        assert!(!s.trim().is_empty(), "ActorId must not be empty");
        Self(s)
    }

    /// Creates an [`ActorId`] from a `Display` value (such as a typed numeric or UUID user ID).
    #[must_use]
    pub fn from_display(value: impl fmt::Display) -> Self {
        Self::new(value.to_string())
    }

    /// Returns the raw canonical string representation.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ActorId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Authority kind persisted on the `cadre_outbox` row at enqueue time.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum EnqueueAuthority {
    /// System obligation already authorized in the enqueuing transaction (default).
    #[default]
    Service,
    /// Work performed later on behalf of a specific actor whose live grants must be reloaded
    /// before acting via [`JobCx::authorize_delegated`].
    Delegated(ActorId),
}

/// Read-only view of a worker's sealed [`JobAuth`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobAuthKind<'a> {
    /// System obligation already authorized at enqueue time.
    Service,
    /// Delegated execution on behalf of the named actor (requires live grant reload).
    Delegated(&'a ActorId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum JobAuthInner {
    Service,
    Delegated(ActorId),
}

/// Opaque, sealed, dispatcher-minted worker authority exposed via [`JobCx::auth`].
///
/// - Private constructor: application code can **never** construct or forge a `JobAuth`.
/// - No `Deserialize` impl: a serialized job payload can **never** deserialize or promote its own
///   authority.
/// - Minted exclusively by the worker dispatcher from the committed `cadre_outbox` row's
///   `auth_kind` and `delegated_actor_json` columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobAuth {
    kind: JobAuthInner,
}

impl JobAuth {
    /// Internal dispatcher constructor from persisted row columns.
    pub(crate) fn from_persisted(
        auth_kind: &str,
        delegated_actor_json: Option<&str>,
    ) -> Result<Self> {
        match auth_kind {
            AUTH_KIND_SERVICE => {
                if delegated_actor_json.is_some() {
                    return Err(JobError::dead_letter(
                        "corrupt_auth_row: service job has delegated_actor_json",
                    )
                    .into());
                }
                Ok(Self {
                    kind: JobAuthInner::Service,
                })
            }
            AUTH_KIND_DELEGATED => {
                let raw = delegated_actor_json.ok_or_else(|| {
                    Error::from(JobError::dead_letter(
                        "corrupt_auth_row: delegated job missing delegated_actor_json",
                    ))
                })?;
                let actor: ActorId = serde_json::from_str(raw).map_err(|_| {
                    Error::from(JobError::dead_letter(
                        "corrupt_auth_row: invalid delegated_actor_json",
                    ))
                })?;
                if actor.as_str().trim().is_empty() {
                    return Err(JobError::dead_letter(
                        "corrupt_auth_row: empty delegated actor id",
                    )
                    .into());
                }
                Ok(Self {
                    kind: JobAuthInner::Delegated(actor),
                })
            }
            other => Err(JobError::dead_letter(format!(
                "corrupt_auth_row: unknown auth_kind `{other}`"
            ))
            .into()),
        }
    }

    /// Returns the sealed authority kind for this job delivery.
    #[must_use]
    pub fn kind(&self) -> JobAuthKind<'_> {
        match &self.kind {
            JobAuthInner::Service => JobAuthKind::Service,
            JobAuthInner::Delegated(actor) => JobAuthKind::Delegated(actor),
        }
    }
}

/// Fresh actor + optional bearer scope loaded for a [`JobAuthKind::Delegated`] job.
#[derive(Debug, Clone)]
pub struct DelegatedGrant<B: AuthBackend> {
    pub user: B::User,
    /// `None` evaluates with `CredentialGrant::Session` (user-level authority);
    /// `Some(g)` evaluates with `CredentialGrant::Bearer(&g)`.
    pub grant: Option<B::BearerGrant>,
}

/// Application persistence adapter enabling [`JobCx::authorize_delegated`] to reload fresh actor
/// grants and tenant membership for [`JobAuthKind::Delegated`] background jobs.
pub trait DelegatedAuthBackend<B: AuthBackend>: Send + Sync + 'static {
    /// Reloads the live actor for `actor_id` (return `Ok(None)` if deleted, disabled, or revoked).
    fn load_delegated_actor(
        &self,
        actor_id: &ActorId,
    ) -> impl Future<Output = Result<Option<DelegatedGrant<B>>>> + Send;

    /// Reloads the live tenant membership for `(tenant_id, user)` against the record's own tenant.
    fn load_delegated_membership(
        &self,
        tenant_id: &B::TenantId,
        user: &B::User,
    ) -> impl Future<Output = Result<Option<B::Membership>>> + Send;
}

impl<L: IdentityLoader> DelegatedAuthBackend<ManagedAuth<L>> for ManagedAuth<L> {
    async fn load_delegated_actor(
        &self,
        actor_id: &ActorId,
    ) -> Result<Option<DelegatedGrant<Self>>> {
        let Ok(id) = actor_id.as_str().parse() else {
            return Ok(None);
        };
        Ok(self
            .loader()
            .load_user(&mut self.db(), id)
            .await?
            .map(|user| DelegatedGrant { user, grant: None }))
    }

    async fn load_delegated_membership(
        &self,
        tenant_id: &L::TenantId,
        user: &L::User,
    ) -> Result<Option<L::Membership>> {
        self.load_membership(tenant_id, user).await
    }
}

/// Associates a delegated action with the backend used to authorize it.
pub trait DelegatedAction<R: Resource>: Action<Self::Backend, R> {
    type Backend: AuthBackend<TenantId = R::TenantId>;
}

type DelegatedLookup<'a, T> = Pin<Box<dyn Future<Output = Result<Option<T>>> + Send + 'a>>;

/// Type-erased wrapper stored in the job service map for `DelegatedAuthBackend<B>`.
trait ErasedDelegatedBackend<B: AuthBackend>: Send + Sync + 'static {
    fn load_actor<'a>(&'a self, actor_id: &'a ActorId) -> DelegatedLookup<'a, DelegatedGrant<B>>;

    fn load_membership<'a>(
        &'a self,
        tenant_id: &'a B::TenantId,
        user: &'a B::User,
    ) -> DelegatedLookup<'a, B::Membership>;
}

struct DelegatedBackendAdapter<B, D> {
    inner: D,
    _backend: PhantomData<fn() -> B>,
}

impl<B, D> ErasedDelegatedBackend<B> for DelegatedBackendAdapter<B, D>
where
    B: AuthBackend,
    D: DelegatedAuthBackend<B>,
{
    fn load_actor<'a>(&'a self, actor_id: &'a ActorId) -> DelegatedLookup<'a, DelegatedGrant<B>> {
        Box::pin(self.inner.load_delegated_actor(actor_id))
    }

    fn load_membership<'a>(
        &'a self,
        tenant_id: &'a B::TenantId,
        user: &'a B::User,
    ) -> DelegatedLookup<'a, B::Membership> {
        Box::pin(self.inner.load_delegated_membership(tenant_id, user))
    }
}

struct DelegatedAuthSlot<B: AuthBackend>(Arc<dyn ErasedDelegatedBackend<B>>);

impl<B: AuthBackend> Clone for DelegatedAuthSlot<B> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

/// Unforgeable proof minted exclusively by [`JobCx::authorize_delegated`], proving that:
/// 1. The job ran under sealed [`JobAuthKind::Delegated`].
/// 2. The actor's live record and membership in `resource.tenant_id()` were freshly reloaded.
/// 3. `A::decide` returned [`Decision::Allow`].
pub struct DelegatedProof<'r, B: AuthBackend, R: Resource<TenantId = B::TenantId>, A: Action<B, R>>
{
    actor_id: ActorId,
    user: B::User,
    membership: Option<B::Membership>,
    resource: &'r R,
    tenant_id: Option<B::TenantId>,
    _action: PhantomData<A>,
}

impl<'r, B: AuthBackend, R: Resource<TenantId = B::TenantId>, A: Action<B, R>>
    DelegatedProof<'r, B, R, A>
{
    /// Returns the delegated [`ActorId`] from the sealed job authority.
    #[must_use]
    pub fn actor_id(&self) -> &ActorId {
        &self.actor_id
    }

    /// Returns the freshly reloaded user record.
    #[must_use]
    pub fn user(&self) -> &B::User {
        &self.user
    }

    /// Returns the freshly reloaded membership for the record's own tenant, if tenant-scoped.
    #[must_use]
    pub fn membership(&self) -> Option<&B::Membership> {
        self.membership.as_ref()
    }

    /// Returns the authorized resource.
    #[must_use]
    pub fn resource(&self) -> &'r R {
        self.resource
    }

    /// Returns the record's own tenant ID verified during authorization.
    #[must_use]
    pub fn tenant_id(&self) -> Option<&B::TenantId> {
        self.tenant_id.as_ref()
    }
}

/// Dispatcher lease clock tracking authoritative claim/renew time advanced by injected
/// [`Clock::monotonic`] between renewals (`docs/5-system.md` §5.4).
#[derive(Debug)]
pub(crate) struct LeaseClock {
    state: Mutex<(Timestamp, Duration)>,
    fence_lost: AtomicBool,
}

impl LeaseClock {
    pub(crate) fn new(sampled_utc: Timestamp, sampled_monotonic: Duration) -> Self {
        Self {
            state: Mutex::new((sampled_utc, sampled_monotonic)),
            fence_lost: AtomicBool::new(false),
        }
    }

    /// Updates the anchor after a successful database lease renewal.
    pub(crate) fn update(&self, renewed_utc: Timestamp, renewed_monotonic: Duration) {
        let mut guard = self.state.lock().expect("lease clock mutex poisoned");
        *guard = (renewed_utc, renewed_monotonic);
    }

    pub(crate) fn mark_fence_lost(&self) {
        self.fence_lost.store(true, Ordering::Release);
    }

    /// Computes the current lease-clock UTC timestamp by advancing the last claim/renew anchor
    /// by elapsed monotonic time from `clock`.
    pub(crate) fn now_utc(&self, clock: &dyn Clock) -> Timestamp {
        let (anchor_utc, anchor_mono) = *self.state.lock().expect("lease clock mutex poisoned");
        let elapsed = clock.monotonic().saturating_sub(anchor_mono);
        let Ok(signed) = SignedDuration::try_from(elapsed) else {
            return Timestamp::MAX;
        };
        anchor_utc.checked_add(signed).unwrap_or(Timestamp::MAX)
    }
}

/// Metadata for a single claimed delivery of a [`Job`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    id: JobId,
    job_name: String,
    job_version: u32,
    attempt: u32,
    max_attempts: u32,
    generation: i64,
    deadline_utc: Option<Timestamp>,
}

impl Delivery {
    pub(crate) fn new(
        id: JobId,
        job_name: String,
        job_version: u32,
        attempt: u32,
        max_attempts: u32,
        generation: i64,
        deadline_utc: Option<Timestamp>,
    ) -> Self {
        Self {
            id,
            job_name,
            job_version,
            attempt,
            max_attempts,
            generation,
            deadline_utc,
        }
    }

    /// Stable job ID across all attempts (persisted `cadre_outbox.id`).
    #[must_use]
    pub const fn id(&self) -> JobId {
        self.id
    }

    /// Machine job name (`J::NAME`).
    #[must_use]
    pub fn job_name(&self) -> &str {
        &self.job_name
    }

    /// Payload schema version (`J::VERSION`).
    #[must_use]
    pub const fn job_version(&self) -> u32 {
        self.job_version
    }

    /// 1-based attempt number (`1..=max_attempts`).
    #[must_use]
    pub const fn attempt(&self) -> u32 {
        self.attempt
    }

    /// Maximum configured attempts for this job row.
    #[must_use]
    pub const fn max_attempts(&self) -> u32 {
        self.max_attempts
    }

    /// Current fenced claim generation.
    #[must_use]
    pub const fn generation(&self) -> i64 {
        self.generation
    }

    /// Optional persisted idempotency cutoff timestamp (`deadline_utc`).
    #[must_use]
    pub const fn deadline_utc(&self) -> Option<Timestamp> {
        self.deadline_utc
    }

    /// Deterministic idempotency key stable across all delivery attempts of this job.
    #[must_use]
    pub fn idempotency_key(&self) -> String {
        format!("{}:v{}:{}", self.job_name, self.job_version, self.id)
    }

    /// Final pre-send deadline guard (`docs/5-system.md` §5.4, K24).
    ///
    /// Call immediately before the irreversible external provider dispatch (after all DB loads,
    /// template rendering, connection checkout, and token refreshes, with no `.await` remaining
    /// before sending).
    ///
    /// Uses the dispatcher's lease clock (`cx.lease_now_utc()`). Returns
    /// `Err(JobError::dead_letter("idempotency_window_expired"))` when `now >= deadline_utc`,
    /// causing the worker engine to persist `state = dead` via the fenced terminal transition
    /// with zero external calls and no `next_run_at`.
    /// Returns a retryable `lease_fence_lost` error if the renewer has lost the delivery's fence.
    pub fn ensure_before_deadline(&self, cx: &JobCx) -> Result<()> {
        if let Some(deadline) = self.deadline_utc {
            let now = cx.lease_now_utc();
            if now >= deadline {
                return Err(JobError::dead_letter("idempotency_window_expired").into());
            }
        }
        if cx.lease_clock.fence_lost.load(Ordering::Acquire) {
            return Err(JobError::retryable("lease_fence_lost").into());
        }
        Ok(())
    }
}

/// Logical outbox queue identified by its stable persisted name.
pub trait Queue: Send + Sync + 'static {
    /// Database that stores this queue's outbox.
    type Db: Database;

    const NAME: &'static str;
}

/// The framework's default outbox queue.
pub struct DefaultQueue;

impl Queue for DefaultQueue {
    type Db = PrimaryDb;

    const NAME: &'static str = cadre_data::DEFAULT_QUEUE;
}

/// Frozen typed background job contract (`docs/5-system.md` §5.4, K24).
pub trait Job: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// Queue polled by workers handling this job.
    type Queue: Queue;

    /// Stable machine job name across deployments.
    const NAME: &'static str;

    /// Payload schema version (default `1`).
    const VERSION: u32 = 1;

    /// Maximum delivery attempts before dead-lettering (default `5`).
    const MAX_ATTEMPTS: u32 = 5;

    /// Optional idempotency window from enqueue time (`deadline_utc = now + MAX_AGE`).
    ///
    /// For finite provider idempotency retention windows, choose
    /// `MAX_AGE <= retention - (max_clock_skew + renew_interval + provider_timeout)`.
    /// Per-enqueue [`JobEnqueueOptions::max_age`] may shorten this window, never lengthen it.
    const MAX_AGE: Option<SignedDuration> = None;

    /// Maximum serialized JSON payload size in bytes (default `64 KiB`).
    const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

    /// Executes one delivery attempt of this job with a worker-only [`JobCx`].
    fn run(self, cx: &JobCx, delivery: Delivery) -> impl Future<Output = Result<()>> + Send;
}

/// Options supplied to [`enqueue_in`] / [`JobCx::enqueue_in`] / [`JobRegistry::enqueue_in`].
#[derive(Debug, Clone, Default)]
pub struct JobEnqueueOptions {
    /// Earliest UTC timestamp at which the job becomes eligible for claiming (default: `tx.now_utc()`).
    pub run_at: Option<Timestamp>,
    /// Optional shorter idempotency window (may shorten `J::MAX_AGE`, never lengthen it).
    pub max_age: Option<SignedDuration>,
    /// Optional override for `max_attempts` (must be `>= 1`).
    pub max_attempts: Option<u32>,
    /// Optional explicit queue name, which must match the job's declared queue.
    pub queue: Option<String>,
    /// Sealed worker authority persisted at enqueue time (default [`EnqueueAuthority::Service`]).
    pub authority: EnqueueAuthority,
}

impl JobEnqueueOptions {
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

    /// Requires the job's declared queue to match this name.
    #[must_use]
    pub fn queue(mut self, queue: impl Into<String>) -> Self {
        self.queue = Some(queue.into());
        self
    }

    /// Marks the job as running with [`JobAuthKind::Delegated`] authority on behalf of `actor_id`.
    #[must_use]
    pub fn delegated(mut self, actor_id: ActorId) -> Self {
        self.authority = EnqueueAuthority::Delegated(actor_id);
        self
    }
}

/// Worker execution context handed to [`Job::run`].
///
/// Deliberately distinct from `topcoat::context::Cx`: workers have no HTTP request, session,
/// bearer token, or request tenant, so request-bound `cadre_auth::Auth::authorize*` functions
/// fail to compile if called inside a job.
pub struct JobCx {
    db: toasty::Db,
    clock: Arc<dyn Clock>,
    registry: JobRegistry,
    services: Arc<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
    auth: JobAuth,
    caused_by_request_id: Option<String>,
    lease_clock: Arc<LeaseClock>,
    shutdown: CancellationToken,
}

impl fmt::Debug for JobCx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JobCx")
            .field("auth", &self.auth)
            .field("shutdown_cancelled", &self.shutdown.is_cancelled())
            .finish()
    }
}

impl JobCx {
    pub(crate) fn new(
        db: toasty::Db,
        clock: Arc<dyn Clock>,
        registry: JobRegistry,
        auth: JobAuth,
        caused_by_request_id: Option<String>,
        lease_clock: Arc<LeaseClock>,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            db,
            clock,
            services: registry.services(),
            registry,
            auth,
            caused_by_request_id,
            lease_clock,
            shutdown,
        }
    }

    /// Returns a clone of the shared `toasty::Db` handle.
    #[must_use]
    pub fn db(&self) -> toasty::Db {
        self.db.clone()
    }

    /// Returns the injected [`Clock`].
    #[must_use]
    pub fn clock(&self) -> &dyn Clock {
        &*self.clock
    }

    /// Returns the current UTC wall timestamp from the injected [`Clock`].
    #[must_use]
    pub fn now_utc(&self) -> Timestamp {
        self.clock.now_utc()
    }

    /// Returns the current lease-clock UTC timestamp (claim/renew anchor + elapsed monotonic time).
    #[must_use]
    pub fn lease_now_utc(&self) -> Timestamp {
        self.lease_clock.now_utc(&*self.clock)
    }

    /// Returns the opaque, sealed, dispatcher-minted [`JobAuth`] for this delivery.
    #[must_use]
    pub fn auth(&self) -> &JobAuth {
        &self.auth
    }

    /// Returns the ID of the HTTP request that originated this job, when known.
    #[must_use]
    pub fn caused_by_request_id(&self) -> Option<&str> {
        self.caused_by_request_id.as_deref()
    }

    /// Returns the cutoff [`CancellationToken`] for cooperative cancellation at drain cutoff.
    #[must_use]
    pub fn shutdown(&self) -> &CancellationToken {
        &self.shutdown
    }

    /// Retrieves a typed service registered via [`JobRegistryBuilder::with_service`].
    pub fn service<T: Send + Sync + 'static>(&self) -> Result<&T> {
        self.try_service::<T>().ok_or_else(|| {
            Error::msg(format!(
                "job service `{}` is not registered on JobRegistry (call `.with_service(...)`)",
                type_name::<T>()
            ))
        })
    }

    /// Retrieves an optional typed service registered via [`JobRegistryBuilder::with_service`].
    #[must_use]
    pub fn try_service<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.services
            .get(&TypeId::of::<T>())
            .and_then(|arc| arc.downcast_ref::<T>())
    }

    /// Begins a primary database write transaction backed by the worker's injected [`Clock`].
    pub async fn begin_immediate<'a>(&self, db: &'a mut toasty::Db) -> Result<Tx<'a>> {
        self.begin_write(db).await
    }

    /// Begins a primary database write transaction backed by the worker's injected [`Clock`].
    pub async fn begin_write<'a>(&self, db: &'a mut toasty::Db) -> Result<Tx<'a, PrimaryDb>> {
        self.begin_write_for::<PrimaryDb>(db).await
    }

    /// Begins a write transaction on the supplied handle for `D` using the worker's [`Clock`].
    pub async fn begin_write_for<'a, D: Database>(
        &self,
        db: &'a mut toasty::Db,
    ) -> Result<Tx<'a, D>> {
        let clock = ArcClock(Arc::clone(&self.clock));
        Ok(Tx::begin_write_detached(db, clock).await?)
    }

    /// Enqueues a follow-up registered [`Job`] atomically inside the caller's open transaction `tx`.
    pub async fn enqueue_in<J: Job>(
        &self,
        tx: &mut Tx<'_, <J::Queue as Queue>::Db>,
        job: J,
        options: JobEnqueueOptions,
    ) -> Result<JobId> {
        self.registry
            .enqueue_correlated_in(tx, job, options, self.caused_by_request_id())
            .await
    }

    /// Reloads the actor and membership using the action's declared backend.
    pub async fn authorize_action<'r, R, A>(
        &self,
        action: A,
        resource: &'r R,
    ) -> Result<DelegatedProof<'r, A::Backend, R, A>>
    where
        R: Resource,
        A: DelegatedAction<R>,
    {
        self.authorize_delegated::<A::Backend, _, _>(action, resource)
            .await
    }

    /// Authorizes a [`JobAuthKind::Delegated`] job against `action` and `resource` by reloading
    /// fresh actor grants and tenant membership (using `resource.tenant_id()`, never trusting a
    /// payload tenant ID on its own).
    ///
    /// Fails closed to [`JobError::dead_letter`] if:
    /// - this delivery is `JobAuthKind::Service`,
    /// - no [`DelegatedAuthBackend<B>`] was registered,
    /// - the actor was deleted/revoked, or
    /// - `action.decide(...)` returns `Deny` or `Hide`.
    pub async fn authorize_delegated<'r, B, R, A>(
        &self,
        action: A,
        resource: &'r R,
    ) -> Result<DelegatedProof<'r, B, R, A>>
    where
        B: AuthBackend,
        R: Resource<TenantId = B::TenantId>,
        A: Action<B, R>,
    {
        let actor_id = match self.auth.kind() {
            JobAuthKind::Delegated(actor_id) => actor_id.clone(),
            JobAuthKind::Service => {
                return Err(JobError::dead_letter(
                    "delegated_authority_required: job ran with Service authority",
                )
                .into());
            }
        };

        let slot = self.try_service::<DelegatedAuthSlot<B>>().ok_or_else(|| {
            Error::from(JobError::dead_letter(format!(
                "delegated_auth_backend_not_configured for `{}`",
                type_name::<B>()
            )))
        })?;

        let Some(loaded) = slot.0.load_actor(&actor_id).await? else {
            return Err(JobError::dead_letter("delegated_actor_not_found_or_revoked").into());
        };

        let tenant_id = resource.tenant_id().cloned();
        let membership = match tenant_id.as_ref() {
            Some(tid) => slot.0.load_membership(tid, &loaded.user).await?,
            None => None,
        };

        let grant = match loaded.grant.as_ref() {
            Some(g) => CredentialGrant::Bearer(g),
            None => CredentialGrant::Session,
        };

        match action.decide(&loaded.user, membership.as_ref(), grant, resource) {
            Decision::Allow => Ok(DelegatedProof {
                actor_id,
                user: loaded.user,
                membership,
                resource,
                tenant_id,
                _action: PhantomData,
            }),
            Decision::Deny => Err(JobError::dead_letter("delegated_authorization_denied").into()),
            Decision::Hide => Err(JobError::dead_letter("delegated_authorization_hidden").into()),
        }
    }
}

#[derive(Clone)]
pub(crate) struct ArcClock(pub(crate) Arc<dyn Clock>);

impl Clock for ArcClock {
    fn now_utc(&self) -> Timestamp {
        self.0.now_utc()
    }

    fn monotonic(&self) -> Duration {
        self.0.monotonic()
    }
}

type JobDispatchFn = Arc<
    dyn Fn(String, JobCx, Delivery) -> Pin<Box<dyn Future<Output = Result<()>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub(crate) struct RegisteredJob {
    pub(crate) type_id: TypeId,
    pub(crate) name: &'static str,
    pub(crate) queue: &'static str,
    pub(crate) version: u32,
    pub(crate) max_attempts: u32,
    pub(crate) max_age: Option<SignedDuration>,
    pub(crate) max_payload_bytes: usize,
    pub(crate) dispatch: JobDispatchFn,
}

#[derive(Clone)]
struct JobRegistryInner {
    by_key: HashMap<(&'static str, u32), RegisteredJob>,
    services: Arc<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
}

/// Immutable registry of typed [`Job`] handlers and worker services (`K24`).
///
/// Shared between HTTP handlers (installed in Topcoat `Cx` via `CadreApp::with`),
/// `WorkerPool`, and `CronScheduler`. Enqueuing any job type not registered here fails inside
/// the business transaction with zero persisted outbox rows.
#[derive(Clone)]
pub struct JobRegistry {
    inner: Arc<JobRegistryInner>,
}

impl fmt::Debug for JobRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<_> = self.inner.by_key.keys().copied().collect();
        names.sort_unstable();
        f.debug_struct("JobRegistry")
            .field("jobs", &names)
            .field("services_count", &self.inner.services.len())
            .finish()
    }
}

impl JobRegistry {
    /// Starts building a [`JobRegistry`].
    #[must_use]
    pub fn builder() -> JobRegistryBuilder {
        JobRegistryBuilder::default()
    }

    /// Returns `true` if `J` (`(J::NAME, J::VERSION)`) is registered in this registry.
    #[must_use]
    pub fn is_registered<J: Job>(&self) -> bool {
        self.inner
            .by_key
            .get(&(J::NAME, J::VERSION))
            .is_some_and(|spec| spec.type_id == TypeId::of::<J>())
    }

    /// Returns the count of registered job handlers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.by_key.len()
    }

    /// Returns `true` if no job handlers are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.by_key.is_empty()
    }

    /// Returns distinct registered queue names in lexical order.
    #[must_use]
    pub fn registered_queues(&self) -> Vec<&'static str> {
        let mut queues: Vec<_> = self.inner.by_key.values().map(|job| job.queue).collect();
        queues.sort_unstable();
        queues.dedup();
        queues
    }

    /// Returns registered (name, version, queue) tuples, ordered by name and version.
    #[must_use]
    pub fn registered_jobs(&self) -> Vec<(&'static str, u32, &'static str)> {
        let mut jobs: Vec<_> = self
            .inner
            .by_key
            .values()
            .map(|job| (job.name, job.version, job.queue))
            .collect();
        jobs.sort_unstable();
        jobs
    }

    pub(crate) fn lookup(&self, name: &str, version: u32) -> Option<&RegisteredJob> {
        self.inner
            .by_key
            .values()
            .find(|spec| spec.name == name && spec.version == version)
    }

    pub(crate) fn services(&self) -> Arc<HashMap<TypeId, Arc<dyn Any + Send + Sync>>> {
        Arc::clone(&self.inner.services)
    }

    /// Atomically enqueues a registered [`Job`] inside the caller's open transaction `tx`.
    ///
    /// Fails immediately (before any SQL write) if `J` is not registered, if `max_age` tries to
    /// lengthen `J::MAX_AGE`, if `run_at >= deadline_utc`, or if payload serialization exceeds
    /// `J::MAX_PAYLOAD_BYTES`. An explicit queue must match `J::Queue::NAME`.
    pub async fn enqueue_in<J: Job>(
        &self,
        tx: &mut Tx<'_, <J::Queue as Queue>::Db>,
        job: J,
        options: JobEnqueueOptions,
    ) -> Result<JobId> {
        self.enqueue_correlated_in(tx, job, options, None).await
    }

    async fn enqueue_correlated_in<J: Job>(
        &self,
        tx: &mut Tx<'_, <J::Queue as Queue>::Db>,
        job: J,
        options: JobEnqueueOptions,
        caused_by_request_id: Option<&str>,
    ) -> Result<JobId> {
        let Some(spec) = self.inner.by_key.get(&(J::NAME, J::VERSION)) else {
            return Err(Error::msg(format!(
                "job `{}@v{}` is not registered on JobRegistry (call `.register::<{}>()`)",
                J::NAME,
                J::VERSION,
                type_name::<J>()
            )));
        };
        if spec.type_id != TypeId::of::<J>() {
            return Err(Error::msg(format!(
                "job key `{}@v{}` is registered to a different Rust type than `{}`",
                J::NAME,
                J::VERSION,
                type_name::<J>()
            )));
        }

        let max_attempts = options.max_attempts.unwrap_or(spec.max_attempts);
        if max_attempts == 0 {
            return Err(Error::msg("job max_attempts must be at least 1"));
        }

        if let Some(queue) = options.queue.as_deref()
            && queue != spec.queue
        {
            return Err(Error::msg(format!(
                "job `{}@v{}` queue mismatch: declared `{}`, requested `{queue}`",
                spec.name, spec.version, spec.queue
            )));
        }

        let payload_json = serde_json::to_string(&job)
            .map_err(|e| Error::msg(format!("failed to serialize job `{}`: {e}", J::NAME)))?;
        if payload_json.len() > spec.max_payload_bytes {
            return Err(Error::msg(format!(
                "job `{}` payload ({} bytes) exceeds limit ({} bytes)",
                J::NAME,
                payload_json.len(),
                spec.max_payload_bytes
            )));
        }

        let now = tx.now_utc();
        let effective_age = resolve_max_age(spec.max_age, options.max_age)?;
        let deadline_utc = match effective_age {
            Some(age) => {
                if age <= SignedDuration::ZERO {
                    return Err(Error::msg("job max_age must be strictly positive"));
                }
                Some(now.checked_add(age).map_err(|e| {
                    Error::msg(format!("job deadline_utc overflow for `{}`: {e}", J::NAME))
                })?)
            }
            None => None,
        };

        let run_at = options.run_at.unwrap_or(now);
        if let Some(deadline) = deadline_utc
            && run_at >= deadline
        {
            return Err(Error::msg(format!(
                "job `{}` run_at ({run_at}) must be strictly before deadline_utc ({deadline})",
                J::NAME
            )));
        }

        let delegated_actor_json = match options.authority {
            EnqueueAuthority::Service => None,
            EnqueueAuthority::Delegated(actor_id) => {
                let encoded = serde_json::to_string(&actor_id).map_err(|e| {
                    Error::msg(format!("failed to serialize delegated actor id: {e}"))
                })?;
                Some(encoded)
            }
        };

        NewOutboxEntry {
            queue: spec.queue,
            job_name: spec.name,
            job_version: spec.version,
            payload_json,
            delegated_actor_json,
            caused_by_request_id: caused_by_request_id.map(str::to_owned),
            max_attempts,
            run_at,
            deadline_utc,
            created_at: now,
        }
        .insert(tx)
        .await
    }
}

/// Builder for [`JobRegistry`], catching duplicate job registrations, empty names, non-positive
/// `MAX_AGE`, and duplicate worker service types at build time.
#[derive(Default)]
pub struct JobRegistryBuilder {
    by_key: HashMap<(&'static str, u32), RegisteredJob>,
    services: Arc<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
    errors: Vec<String>,
}

impl JobRegistryBuilder {
    /// Registers a typed [`Job`] implementation (reads `J::NAME`, `J::VERSION`, `J::MAX_ATTEMPTS`,
    /// `J::MAX_AGE`, and `J::MAX_PAYLOAD_BYTES`).
    #[must_use]
    pub fn register<J: Job>(mut self) -> Self {
        if J::NAME.trim().is_empty() {
            self.errors.push(format!(
                "Job::NAME must not be empty for `{}`",
                type_name::<J>()
            ));
            return self;
        }
        if J::Queue::NAME.trim().is_empty() {
            self.errors.push(format!(
                "Queue::NAME must not be empty for `{}@v{}`",
                J::NAME,
                J::VERSION
            ));
            return self;
        }
        if J::MAX_ATTEMPTS == 0 {
            self.errors.push(format!(
                "Job::MAX_ATTEMPTS must be >= 1 for `{}@v{}`",
                J::NAME,
                J::VERSION
            ));
            return self;
        }
        if let Some(age) = J::MAX_AGE
            && age <= SignedDuration::ZERO
        {
            self.errors.push(format!(
                "Job::MAX_AGE must be strictly positive for `{}@v{}` (got {age})",
                J::NAME,
                J::VERSION
            ));
            return self;
        }
        let key = (J::NAME, J::VERSION);
        if self.by_key.contains_key(&key) {
            self.errors.push(format!(
                "duplicate job registration for `{}@v{}`",
                J::NAME,
                J::VERSION
            ));
            return self;
        }
        let dispatch: JobDispatchFn = Arc::new(|payload_json, cx, delivery| {
            Box::pin(async move {
                let job: J = serde_json::from_str(&payload_json).map_err(|e| {
                    Error::from(JobError::dead_letter(format!(
                        "payload_decode_failed for `{}@v{}`: {e}",
                        J::NAME,
                        J::VERSION
                    )))
                })?;
                job.run(&cx, delivery).await
            })
        });
        self.by_key.insert(
            key,
            RegisteredJob {
                type_id: TypeId::of::<J>(),
                name: J::NAME,
                queue: J::Queue::NAME,
                version: J::VERSION,
                max_attempts: J::MAX_ATTEMPTS,
                max_age: J::MAX_AGE,
                max_payload_bytes: J::MAX_PAYLOAD_BYTES,
                dispatch,
            },
        );
        self
    }

    /// Registers a shared service accessible from workers via [`JobCx::service::<T>()`].
    ///
    /// Registering the same concrete type `T` twice is reported as a build error.
    #[must_use]
    pub fn with_service<T: Send + Sync + 'static>(mut self, service: T) -> Self {
        let tid = TypeId::of::<T>();
        if let Entry::Vacant(entry) = Arc::make_mut(&mut self.services).entry(tid) {
            entry.insert(Arc::new(service));
        } else {
            self.errors.push(format!(
                "duplicate worker service registered on JobRegistry: `{}`",
                type_name::<T>()
            ));
        }
        self
    }

    /// Shares services with the application. Types supplied by multiple registrations are
    /// reported as build errors, including types already added via [`Self::with_service`].
    #[must_use]
    pub fn with_shared_services(
        mut self,
        services: Arc<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
    ) -> Self {
        if self.services.is_empty() {
            self.services = services;
        } else if !services.is_empty() {
            let existing = Arc::make_mut(&mut self.services);
            for (id, service) in services.iter() {
                if let Entry::Vacant(entry) = existing.entry(*id) {
                    entry.insert(Arc::clone(service));
                } else {
                    self.errors.push(format!(
                        "duplicate shared worker service registered on JobRegistry: {id:?}"
                    ));
                }
            }
        }
        self
    }

    /// Registers a [`DelegatedAuthBackend<B>`] so [`JobAuthKind::Delegated`] jobs can call
    /// [`JobCx::authorize_delegated::<B, _, _>`] with fresh grant reloads.
    #[must_use]
    pub fn with_delegated_auth<B, D>(self, backend: D) -> Self
    where
        B: AuthBackend,
        D: DelegatedAuthBackend<B>,
    {
        let adapter: Arc<dyn ErasedDelegatedBackend<B>> = Arc::new(DelegatedBackendAdapter {
            inner: backend,
            _backend: PhantomData,
        });
        self.with_service(DelegatedAuthSlot(adapter))
    }

    /// Builds the immutable [`JobRegistry`], failing if any registration invariant was violated.
    pub fn build(self) -> Result<JobRegistry> {
        if !self.errors.is_empty() {
            return Err(Error::msg(format!(
                "JobRegistry configuration failed:\n  - {}",
                self.errors.join("\n  - ")
            )));
        }
        Ok(JobRegistry {
            inner: Arc::new(JobRegistryInner {
                by_key: self.by_key,
                services: self.services,
            }),
        })
    }
}

/// Atomically enqueues a registered [`Job`] inside an HTTP handler's open transaction `tx`
/// using the [`JobRegistry`] installed on `cx` (`docs/5-system.md` §5.4, K24).
///
/// Fails inside the business transaction (leaving zero outbox rows) if:
/// - `JobRegistry` was not mounted on `CadreApp` / `Router`,
/// - `J` was not registered on the `JobRegistry`, or
/// - `options` violates `J::MAX_AGE` / `run_at < deadline_utc`.
pub async fn enqueue_in<J: Job>(
    cx: &Cx,
    tx: &mut Tx<'_, <J::Queue as Queue>::Db>,
    job: J,
    options: JobEnqueueOptions,
) -> Result<JobId> {
    let registry = try_context::<JobRegistry>(cx).ok_or_else(|| {
        Error::msg(
            "cadre_jobs::JobRegistry is not installed on this Router (call `.with(registry)` on CadreApp)",
        )
    })?;
    registry
        .enqueue_correlated_in(
            tx,
            job,
            options,
            try_context::<RequestId>(cx).map(RequestId::as_str),
        )
        .await
}

fn resolve_max_age(
    type_max: Option<SignedDuration>,
    override_max: Option<SignedDuration>,
) -> Result<Option<SignedDuration>> {
    match (type_max, override_max) {
        (Some(base), Some(req)) => {
            if req > base {
                return Err(Error::msg(
                    "JobEnqueueOptions::max_age cannot lengthen Job::MAX_AGE",
                ));
            }
            Ok(Some(req))
        }
        (Some(base), None) => Ok(Some(base)),
        (None, Some(req)) => Ok(Some(req)),
        (None, None) => Ok(None),
    }
}
