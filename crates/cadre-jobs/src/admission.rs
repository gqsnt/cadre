//! Process-local capacity and fair scheduling for the fenced outbox.
use std::{collections::HashSet, sync::Arc, time::Duration};

use cadre_data::Tx;
use tokio::{
    sync::{Mutex, Notify, OwnedSemaphorePermit, Semaphore},
    task::JoinSet,
};
use topcoat::{Error, Result};
use tracing::warn;

use crate::{
    ActorId, CancellationToken, ClaimOutcome, Clock, DefaultQueue, Execution, Job,
    JobEnqueueOptions, JobId, JobRegistry, JobRegistryBuilder, OutboxEngine, ProcessOutcome, Queue,
    WorkerConfig, WorkerPool, job::redacted_error_string,
};

/// Marker for a shared concurrency budget.
pub trait Limit {
    const NAME: &'static str;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Priority {
    High,
    #[default]
    Normal,
    Low,
}

impl Priority {
    pub const fn weight(self) -> usize {
        match self {
            Self::High => 3,
            Self::Normal => 2,
            Self::Low => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    Process,
}

#[derive(Clone, Debug)]
pub struct AdmissionConfig {
    pub scope: Scope,
    /// Worker timing and backoff. Concurrency supplies the default standalone
    /// job cap. Claims use job names regardless of queue.
    pub worker: WorkerConfig,
    pub blocking_max: usize,
    pub reconcile_interval: Duration,
    pub reconcile_limit: usize,
}

impl Default for AdmissionConfig {
    fn default() -> Self {
        Self {
            scope: Scope::Process,
            worker: WorkerConfig::default(),
            blocking_max: std::thread::available_parallelism().map_or(1, usize::from),
            reconcile_interval: Duration::from_secs(1),
            reconcile_limit: 64,
        }
    }
}

struct Member {
    name: &'static str,
    priority: Priority,
    execution: Execution,
    max: Option<usize>,
    group: Option<usize>,
}

/// Declarative job registry and admission budgets. Zero capacity pauses a job.
#[derive(Default)]
pub struct WorkPlan {
    registry: JobRegistryBuilder,
    members: Vec<Member>,
    groups: Vec<(&'static str, usize)>,
}

impl WorkPlan {
    /// Integrate catalog jobs and resources before the application builds its registry.
    pub fn registry_mut(&mut self) -> &mut JobRegistryBuilder {
        &mut self.registry
    }

    pub fn is_empty(&self) -> bool {
        self.members.is_empty() && self.groups.is_empty()
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_service<T: Send + Sync + 'static>(mut self, service: T) -> Self {
        self.registry = self.registry.with_service(service);
        self
    }

    fn register<J: Job>(&mut self, priority: Priority, max: Option<usize>, group: Option<usize>) {
        self.registry = std::mem::take(&mut self.registry).register_on::<DefaultQueue, J>();
        self.members.push(Member {
            name: J::NAME,
            priority,
            execution: J::EXECUTION,
            max,
            group,
        });
    }

    #[must_use]
    pub fn job<J: Job>(mut self) -> Self {
        self.register::<J>(Priority::Normal, None, None);
        self
    }

    #[must_use]
    pub fn job_max<J: Job>(mut self, max: usize) -> Self {
        self.register::<J>(Priority::Normal, Some(max), None);
        self
    }

    #[must_use]
    pub fn share<L: Limit>(
        mut self,
        max: usize,
        configure: impl FnOnce(&mut ShareGroup<'_>),
    ) -> Self {
        let index = self.groups.len();
        self.groups.push((L::NAME, max));
        configure(&mut ShareGroup {
            plan: &mut self,
            index,
        });
        self
    }

    pub fn build(
        self,
        db: toasty::Db,
        clock: impl Clock,
        config: AdmissionConfig,
    ) -> Result<AdmissionArbiter> {
        AdmissionArbiter::new(db, clock, self, config)
    }
}

/// Members without a separate cap can use the entire shared budget.
pub struct ShareGroup<'a> {
    plan: &'a mut WorkPlan,
    index: usize,
}

impl ShareGroup<'_> {
    pub fn job<J: Job>(&mut self, priority: Priority) -> &mut Self {
        self.plan.register::<J>(priority, None, Some(self.index));
        self
    }

    pub fn job_max<J: Job>(&mut self, priority: Priority, max: usize) -> &mut Self {
        self.plan
            .register::<J>(priority, Some(max), Some(self.index));
        self
    }
}

#[derive(Clone)]
pub struct JobProducer {
    registry: JobRegistry,
    wake: Arc<Notify>,
    actor: Option<ActorId>,
}

impl JobProducer {
    #[must_use]
    pub fn delegated(&self, actor_id: ActorId) -> Self {
        Self {
            actor: Some(actor_id),
            ..self.clone()
        }
    }

    pub async fn enqueue_in<J: Job>(&self, tx: &mut Tx<'_>, job: J) -> Result<JobId> {
        self.enqueue_with(tx, job, JobEnqueueOptions::default())
            .await
    }

    pub async fn enqueue_with<J: Job>(
        &self,
        tx: &mut Tx<'_>,
        job: J,
        opts: JobEnqueueOptions,
    ) -> Result<JobId> {
        self.enqueue_correlated_in(tx, job, opts, None).await
    }

    pub(crate) async fn enqueue_correlated_in<J: Job>(
        &self,
        tx: &mut Tx<'_>,
        job: J,
        mut opts: JobEnqueueOptions,
        request: Option<&str>,
    ) -> Result<JobId> {
        if let Some(actor) = &self.actor {
            opts = opts.delegated(actor.clone());
        }
        let id = self
            .registry
            .enqueue_correlated_in(tx, job, opts, request)
            .await?;
        // A hint only. Polling also covers commits that race this notification.
        self.wake.notify_one();
        Ok(id)
    }
}

struct Lane {
    member: Member,
    job: Arc<Semaphore>,
    shared: Option<Arc<Semaphore>>,
}

pub(crate) struct Reservation {
    _job: OwnedSemaphorePermit,
    _shared: Option<OwnedSemaphorePermit>,
    cpu: Option<OwnedSemaphorePermit>,
}

impl Lane {
    fn reserve(&self, cpu: &Arc<Semaphore>) -> Option<Reservation> {
        let job = self.job.clone().try_acquire_owned().ok()?;
        let shared = self
            .shared
            .as_ref()
            .map(|s| s.clone().try_acquire_owned())
            .transpose()
            .ok()?;
        let cpu = match self.member.execution {
            Execution::Async => None,
            Execution::Blocking => Some(cpu.clone().try_acquire_owned().ok()?),
        };
        Some(Reservation {
            _job: job,
            _shared: shared,
            cpu,
        })
    }
}

#[derive(Default)]
struct Cursor {
    slot: usize,
    next: [usize; 3],
}

struct Scheduler {
    config: AdmissionConfig,
    lanes: Vec<Lane>,
    cpu: Arc<Semaphore>,
    cursor: Mutex<Cursor>,
    pool: WorkerPool,
}

/// Clones share both the fairness cursor and all process-local permits.
#[derive(Clone)]
pub struct AdmissionArbiter {
    inner: Arc<Scheduler>,
    producer: JobProducer,
}

fn budget(max: usize) -> Result<Arc<Semaphore>> {
    if max > Semaphore::MAX_PERMITS {
        return Err(Error::msg("admission capacity exceeds semaphore maximum"));
    }
    Ok(Arc::new(Semaphore::new(max)))
}

impl AdmissionArbiter {
    pub fn new(
        db: toasty::Db,
        clock: impl Clock,
        plan: WorkPlan,
        config: AdmissionConfig,
    ) -> Result<Self> {
        Self::from_shared_clock(db, Arc::new(clock), plan, config)
    }

    pub fn from_shared_clock(
        db: toasty::Db,
        clock: Arc<dyn Clock>,
        plan: WorkPlan,
        config: AdmissionConfig,
    ) -> Result<Self> {
        let mut plan = plan;
        let registry = std::mem::take(&mut plan.registry).build()?;
        Self::bind(db, clock, plan, registry, config)
    }

    /// Use the resolved application registry, including any catalog jobs on
    /// the default queue that would otherwise lose their worker.
    pub fn bind(
        db: toasty::Db,
        clock: Arc<dyn Clock>,
        mut plan: WorkPlan,
        registry: JobRegistry,
        config: AdmissionConfig,
    ) -> Result<Self> {
        for (name, version, queue) in registry.registered_jobs() {
            if queue == DefaultQueue::NAME && !plan.members.iter().any(|m| m.name == name) {
                plan.members.push(Member {
                    name,
                    execution: registry
                        .lookup(name, version)
                        .expect("registered job")
                        .execution,
                    priority: Priority::Normal,
                    max: None,
                    group: None,
                });
            }
        }
        if config.reconcile_interval.is_zero() || config.reconcile_limit == 0 {
            return Err(Error::msg(
                "reconciliation interval and limit must be positive",
            ));
        }

        let pool =
            WorkerPool::from_shared_clock(db, clock, registry.clone(), config.worker.clone())?;
        let mut names = HashSet::new();
        let mut shared = Vec::new();
        for &(name, max) in &plan.groups {
            if name.trim().is_empty() || !names.insert(name) {
                return Err(Error::msg(format!("empty or duplicate limit name: {name}")));
            }
            shared.push(budget(max)?);
        }
        names.clear();
        let mut lanes = Vec::new();
        for member in plan.members {
            // The SQL selector is name-based, so versions cannot have distinct budgets.
            if !names.insert(member.name) {
                return Err(Error::msg(format!(
                    "duplicate admission job name: {}",
                    member.name
                )));
            }
            let default = member
                .group
                .map_or(config.worker.concurrency, |i| plan.groups[i].1);
            lanes.push(Lane {
                job: budget(member.max.unwrap_or(default))?,
                shared: member.group.map(|i| shared[i].clone()),
                member,
            });
        }
        Ok(Self {
            inner: Arc::new(Scheduler {
                lanes,
                pool,
                cpu: budget(config.blocking_max)?,
                config,
                cursor: Mutex::default(),
            }),
            producer: JobProducer {
                registry,
                wake: Arc::new(Notify::new()),
                actor: None,
            },
        })
    }

    pub fn producer(&self) -> JobProducer {
        self.producer.clone()
    }
    pub fn engine(&self) -> &OutboxEngine {
        self.inner.pool.engine()
    }

    // Serialize selection through the SQL claim, never through execution.
    // Skip repeated priority slots on a miss, but advance only on a hit.
    async fn admit(&self) -> Result<Option<(ClaimOutcome, Reservation)>> {
        use Priority::*;
        const CYCLE: [Priority; 6] = [High, Normal, High, Low, Normal, High];
        let mut cursor = self.inner.cursor.lock().await;
        let lanes = &self.inner.lanes;
        let mut visited = [false; 3];
        for offset in 0..CYCLE.len() {
            let slot = (cursor.slot + offset) % CYCLE.len();
            let priority = CYCLE[slot];
            let index = priority as usize;
            if std::mem::replace(&mut visited[index], true) {
                continue;
            }
            for step in 0..lanes.len() {
                let i = (cursor.next[index] + step) % lanes.len();
                let lane = &lanes[i];
                if lane.member.priority != priority {
                    continue;
                }
                let Some(permits) = lane.reserve(&self.inner.cpu) else {
                    continue;
                };
                let claim = self
                    .engine()
                    .claim_next_for_job(lane.member.name, self.inner.config.worker.lease_duration)
                    .await?;
                if matches!(claim, ClaimOutcome::Empty) {
                    continue;
                }
                cursor.slot = (slot + 1) % CYCLE.len();
                cursor.next[index] = (i + 1) % lanes.len();
                return Ok(Some((claim, permits)));
            }
        }
        Ok(None)
    }

    async fn execute(
        &self,
        (claim, permits): (ClaimOutcome, Reservation),
        cutoff: CancellationToken,
    ) -> Result<ProcessOutcome> {
        match claim {
            ClaimOutcome::Empty => Ok(ProcessOutcome::Idle),
            ClaimOutcome::DeadLetteredAtClaim { id, .. } => {
                Ok(ProcessOutcome::DeadLetteredAtClaim { id })
            }
            ClaimOutcome::Claimed(job) => {
                let pool = &self.inner.pool;
                if permits.cpu.is_some() {
                    // Hold capacity through persistence and also through any
                    // blocking work that outlives cancellation of this future.
                    let reservation = Arc::new(permits);
                    pool.execute_claimed(*job, cutoff, Some(reservation.clone()))
                        .await
                } else {
                    pool.execute_claimed(*job, cutoff, None).await
                }
            }
        }
    }

    pub async fn process_one(&self, force_cancel: CancellationToken) -> Result<ProcessOutcome> {
        if force_cancel.is_cancelled() {
            return Ok(ProcessOutcome::Idle);
        }
        match self.admit().await? {
            Some(work) => self.execute(work, force_cancel).await,
            None => Ok(ProcessOutcome::Idle),
        }
    }

    pub async fn run(
        &self,
        stop_claiming: CancellationToken,
        force_cancel: CancellationToken,
    ) -> Result<()> {
        let failures = self.run_supervised(stop_claiming, force_cancel).await;
        if failures > 0 {
            return Err(Error::msg(format!("{failures} admission tasks failed")));
        }
        Ok(())
    }

    async fn sweep(&self, stop: &CancellationToken, cutoff: &CancellationToken) {
        let config = &self.inner.config;
        let mut timer = tokio::time::interval(config.reconcile_interval);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => break,
                () = cutoff.cancelled() => break,
                _ = timer.tick() => {
                    if let Err(err) = self.engine().reconcile_expired(config.reconcile_limit).await {
                        warn!("admission sweep: {}", redacted_error_string(&err));
                    }
                }
            }
        }
    }

    pub(crate) async fn run_supervised(
        &self,
        stop: CancellationToken,
        cutoff: CancellationToken,
    ) -> usize {
        let (_, failures) = tokio::join!(self.sweep(&stop, &cutoff), self.dispatch(&stop, &cutoff));
        failures
    }

    async fn dispatch(&self, stop: &CancellationToken, cutoff: &CancellationToken) -> usize {
        let mut tasks = JoinSet::new();
        let mut failures = 0;
        loop {
            while let Some(result) = tasks.try_join_next() {
                failures += usize::from(result.is_err());
            }
            if stop.is_cancelled() || cutoff.is_cancelled() {
                break;
            }
            match self.admit().await {
                Ok(Some(work)) => {
                    let arbiter = self.clone();
                    let token = cutoff.clone();
                    tasks.spawn(async move {
                        if let Err(err) = arbiter.execute(work, token).await {
                            warn!("admission execution: {}", redacted_error_string(&err));
                        }
                    });
                    continue;
                }
                Ok(None) => {}
                Err(err) => warn!("admission claim: {}", redacted_error_string(&err)),
            }
            tokio::select! {
                () = stop.cancelled() => break,
                () = cutoff.cancelled() => break,
                () = self.producer.wake.notified() => {}
                () = tokio::time::sleep(self.inner.config.worker.poll_interval) => {}
                Some(result) = tasks.join_next() => failures += usize::from(result.is_err()),
            }
        }
        while let Some(result) = tasks.join_next().await {
            failures += usize::from(result.is_err());
        }
        failures
    }
}
