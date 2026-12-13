//! Supervised, non-overlapping routines with optional K25 scheduling.
use crate::{
    CancellationToken, CronConfig, CronScheduler, JobId, JobRegistry, LeaseLost, MissedTickPolicy,
    ScheduleExpr, Shared, cron::upsert_cursor, cron_tick_key, job::redacted_error_string,
};
use cadre_core::{Clock, SharedClock};
use cadre_data::{
    CronCursor, CronTick, Database, DatabaseScope, Db, IdempotencyOperation, PrimaryDb, Tx,
};
use futures_util::{FutureExt, future::BoxFuture};
use jiff::{SignedDuration, Timestamp};
use std::{
    any::{TypeId, type_name},
    cell::Cell,
    panic::AssertUnwindSafe,
    sync::Arc,
    time::Duration,
};
use tokio::sync::Mutex;
use topcoat::{Error, Result};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Lease {
    /// Each process runs its own copy.
    #[default]
    PerReplica,
    /// Acquire a database lease before invoking the routine.
    Exclusive,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Cursor {
    #[default]
    Memory,
    /// One shared scheduling horizon per name. Durable ticks always take a lease.
    Durable(MissedTickPolicy),
}

/// Invalid declarations are reported when the runner is constructed.
#[derive(Debug)]
pub struct Cadence {
    schedule: Result<ScheduleExpr>,
    startup: bool,
    idle: Option<Duration>,
}
impl Cadence {
    fn scheduled(schedule: Result<ScheduleExpr>) -> Self {
        Self {
            schedule,
            startup: false,
            idle: None,
        }
    }
    pub fn every(interval: impl TryInto<SignedDuration>) -> Self {
        Self::scheduled(
            interval
                .try_into()
                .map_err(|_| Error::msg("interval out of range"))
                .and_then(ScheduleExpr::every),
        )
    }
    pub fn every_secs(seconds: u64) -> Self {
        Self::every(Duration::from_secs(seconds))
    }
    pub fn every_minutes(minutes: u64) -> Self {
        Self::every_secs(minutes.saturating_mul(60))
    }
    pub fn every_hours(hours: u64) -> Self {
        Self::every_secs(hours.saturating_mul(3600))
    }
    pub fn cron(expr: &str, tz: &str) -> Self {
        Self::scheduled(ScheduleExpr::cron(expr, tz))
    }
    pub fn daily_at(hour: u8, min: u8, tz: &str) -> Self {
        Self::scheduled(ScheduleExpr::daily_at(hour, min, 0, tz))
    }
    /// Start immediately, then wait for the idle interval after each completion.
    pub fn continuous(idle: Duration) -> Self {
        Self {
            idle: Some(idle),
            ..Self::every(idle).run_on_startup()
        }
    }
    #[must_use]
    pub fn run_on_startup(mut self) -> Self {
        self.startup = true;
        self
    }
}

/// Opaque context supplied only during routine boot.
pub struct RoutineInputsContext<'a>(&'a RoutineCx);

/// Routine dependencies exclude request and delegated authority.
///
/// ```compile_fail,E0277
/// use cadre_jobs::{RoutineInputs,Delegated};
/// fn check<T: RoutineInputs>() {}
/// fn bad<B: cadre_auth::AuthBackend>() { check::<Delegated<B>>(); }
/// ```
/// ```compile_fail,E0277
/// use cadre_jobs::{RoutineInputs,Service,Delegated};
/// fn check<T: RoutineInputs>() {}
/// fn bad<B: cadre_auth::AuthBackend>() { check::<(Service<String>,((),Delegated<B>))>(); }
/// ```
/// ```compile_fail,E0308
/// use cadre_jobs::{RoutineCx, RoutineInputs};
/// fn undeclared<I: RoutineInputs>(cx: &RoutineCx) { let _ = I::resolve(cx); }
/// ```
pub trait RoutineInputs {
    /// Resources needed by a standalone scheduler.
    fn describe(_needs: &mut crate::JobNeeds) {}
    type Values: Send;
    #[doc(hidden)]
    fn resolve(cx: &RoutineInputsContext<'_>) -> Result<Self::Values>;
}
impl<J: crate::Job> RoutineInputs for crate::Enqueue<J> {
    type Values = Self;
    fn resolve(cx: &RoutineInputsContext<'_>) -> Result<Self> {
        Ok(Self::for_worker(&cx.0.jobs, None))
    }
}
impl RoutineInputs for () {
    type Values = ();
    fn resolve(_: &RoutineInputsContext<'_>) -> Result<()> {
        Ok(())
    }
}
impl<S: Clone + Send + Sync + 'static> RoutineInputs for crate::Service<S> {
    type Values = Self;
    fn describe(needs: &mut crate::JobNeeds) {
        Shared::<S>::describe(needs);
    }
    fn resolve(cx: &RoutineInputsContext<'_>) -> Result<Self> {
        Shared::<S>::resolve(cx).map(Self::from)
    }
}

impl<S: Clone + Send + Sync + 'static> RoutineInputs for Shared<S> {
    fn describe(needs: &mut crate::JobNeeds) {
        needs.service::<S>();
    }
    type Values = S;
    fn resolve(cx: &RoutineInputsContext<'_>) -> Result<S> {
        cx.0.jobs
            .services()
            .get(&TypeId::of::<S>())
            .and_then(|s| s.downcast_ref())
            .cloned()
            .ok_or_else(|| Error::msg(format!("missing routine service {}", type_name::<S>())))
    }
}
impl<D: Database> RoutineInputs for Db<D> {
    fn describe(needs: &mut crate::JobNeeds) {
        needs.database::<D>();
    }
    type Values = Self;
    fn resolve(cx: &RoutineInputsContext<'_>) -> Result<Self::Values> {
        cx.0.databases
            .handle::<D>()
            .ok_or_else(|| Error::msg(format!("missing routine database {}", D::NAME)))
    }
}
macro_rules! inputs {
    ($($t:ident),+) => {
        impl<$($t:RoutineInputs),+> RoutineInputs for ($($t,)+){
            fn describe(needs:&mut crate::JobNeeds){$($t::describe(needs);)+}
            type Values=($($t::Values,)+);
            fn resolve(cx:&RoutineInputsContext<'_>)->Result<Self::Values>{Ok(($($t::resolve(cx)?,)+))}
        }
    }
}
inputs!(A);
inputs!(A, B);
inputs!(A, B, C);
inputs!(A, B, C, D);
inputs!(A, B, C, D, E);
inputs!(A, B, C, D, E, F);

/// A long-lived service booted once per runner and rebuilt after a panic.
/// Return errors to retry with bounded exponential backoff. Put durable
/// database effects inside [`Tick::atomic`] to fence them against lease loss.
pub trait Routine: Send + Sync + Sized + 'static {
    type Inputs: RoutineInputs;
    const NAME: &'static str;
    const LEASE: Lease = Lease::PerReplica;
    const CURSOR: Cursor = Cursor::Memory;
    fn boot(values: <Self::Inputs as RoutineInputs>::Values) -> Result<Self>;
    fn tick(&self, cx: &RoutineCx, tick: &mut Tick<'_>) -> impl Future<Output = Result<()>> + Send;
}

#[derive(Clone)]
pub struct RoutineCx {
    databases: DatabaseScope,
    clock: Arc<dyn Clock>,
    jobs: JobRegistry,
    stop: CancellationToken,
}
impl RoutineCx {
    pub fn clock(&self) -> &dyn Clock {
        &*self.clock
    }
    pub fn now_utc(&self) -> Timestamp {
        self.clock.now_utc()
    }
    /// Shares the transaction guard with this routine's boot inputs and [`Tick::atomic`].
    pub fn db(&self) -> Db<PrimaryDb> {
        self.databases.primary()
    }
    pub async fn cancelled(&self) {
        self.stop.cancelled().await
    }
}

/// Unchecked registry access. Prefer [`crate::Enqueue<J>`] in [`Routine::Inputs`].
pub trait RoutineCxUntypedExt {
    fn jobs(&self) -> &JobRegistry;
}
impl RoutineCxUntypedExt for RoutineCx {
    fn jobs(&self) -> &JobRegistry {
        &self.jobs
    }
}

// K25 stores one non-null outbox reference. Capture the first enqueue on
// this exact transaction, including enqueues through catalog producers.
tokio::task_local! {
    static FIRST_JOB: (usize,Cell<Option<JobId>>);
}
pub(crate) fn record_enqueue<D: Database>(tx: &Tx<'_, D>, id: JobId) {
    let _ = FIRST_JOB.try_with(|(addr, first)| {
        if *addr == std::ptr::from_ref(tx).addr() && first.get().is_none() {
            first.set(Some(id))
        }
    });
}

pub struct Tick<'a> {
    cx: &'a RoutineCx,
    config: &'a CronConfig,
    name: &'static str,
    scheduled: Timestamp,
    durable: bool,
    exclusive: bool,
    attempted: bool,
    committed: bool,
}
impl Tick<'_> {
    pub fn scheduled_for(&self) -> Timestamp {
        self.scheduled
    }
    pub async fn cancelled(&self) {
        self.cx.cancelled().await
    }

    /// Commit once, including all writes made by `async |tx| { ... }`.
    /// A successful durable tick without an explicit atomic block commits
    /// its own marker. Zero-job markers use i64::MAX as the absent outbox ID.
    pub async fn atomic<T: Send>(
        &mut self,
        f: impl AsyncFnOnce(&mut Tx<'_>) -> Result<T>
        + for<'b, 't> IdempotencyOperation<&'b mut Tx<'t>, T>
        + Send,
    ) -> Result<T> {
        if self.committed {
            return Err(Error::msg("tick already committed"));
        }
        self.attempted = true;
        let mut db = self.cx.db();
        let mut tx = db.begin().await?;
        let now = self.cx.now_utc();
        if self.exclusive {
            let cursor =
                CronCursor::filter(CronCursor::fields().schedule_id().eq(self.name.to_owned()))
                    .exec(&mut tx)
                    .await?
                    .into_iter()
                    .next()
                    .ok_or(LeaseLost)?;
            if cursor.lease_owner.as_ref() != Some(&self.config.owner_id)
                || cursor.lease_until <= Some(now)
                || (self.durable && cursor.last_scheduled_for_utc >= Some(self.scheduled))
            {
                return Err(LeaseLost.into());
            }
            upsert_cursor(
                &mut tx,
                self.name,
                self.durable.then_some(self.scheduled),
                &self.config.owner_id,
                now,
                self.config.lease_duration,
                true,
            )
            .await?;
        }
        let addr = std::ptr::from_ref(&tx).addr();
        let (value, job) = FIRST_JOB
            .scope((addr, Cell::new(None)), async {
                let result = f.run(&mut tx).await;
                (result, FIRST_JOB.with(|(_, id)| id.get()))
            })
            .await;
        let value = value?;
        if self.durable {
            CronTick::create()
                .tick_key(cron_tick_key(self.name, self.scheduled))
                .schedule_id(self.name.to_owned())
                .scheduled_for_utc(self.scheduled)
                .outbox_id(job.unwrap_or(JobId::try_from(i64::MAX)?))
                .created_at(now)
                .exec(&mut tx)
                .await?;
        }
        tx.commit().await?;
        self.committed = true;
        Ok(value)
    }
}

trait Instance: Send + Sync {
    fn invoke<'a>(&'a self, cx: &'a RoutineCx, tick: &'a mut Tick<'_>)
    -> BoxFuture<'a, Result<()>>;
}
impl<R: Routine> Instance for R {
    fn invoke<'a>(
        &'a self,
        cx: &'a RoutineCx,
        tick: &'a mut Tick<'_>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.tick(cx, tick))
    }
}
type Boot = fn(&RoutineCx) -> Result<Box<dyn Instance>>;
struct Declaration {
    marker: TypeId,
    needs: fn(&mut crate::JobNeeds),
    name: &'static str,
    lease: Lease,
    cursor: Cursor,
    cadence: Cadence,
    boot: Boot,
}
#[derive(Default)]
pub struct RoutineRegistry(Vec<Declaration>);
impl RoutineRegistry {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn describe_inputs(&self, needs: &mut crate::JobNeeds) {
        for declaration in &self.0 {
            (declaration.needs)(needs);
        }
    }

    pub fn new() -> Self {
        Self::default()
    }
    #[must_use]
    pub fn register_default<R: Routine>(self, cadence: Cadence) -> Self {
        if self.0.iter().any(|d| d.marker == TypeId::of::<R>()) {
            self
        } else {
            self.register::<R>(cadence)
        }
    }

    #[must_use]
    pub fn register<R: Routine>(mut self, cadence: Cadence) -> Self {
        self.0.push(Declaration {
            marker: TypeId::of::<R>(),
            needs: R::Inputs::describe,
            name: R::NAME,
            lease: R::LEASE,
            cursor: R::CURSOR,
            cadence,
            boot: |cx| {
                let values = R::Inputs::resolve(&RoutineInputsContext(cx))?;
                Ok(Box::new(R::boot(values)?))
            },
        });
        self
    }
}
struct Entry {
    // Boot inputs live across ticks. The entry lock serializes ticks, so the
    // context can share their trackers without coupling independent routines.
    cx: RoutineCx,
    name: &'static str,
    exclusive: bool,
    cursor: Cursor,
    expr: ScheduleExpr,
    idle: Option<Duration>,
    boot: Boot,
    state: Mutex<State>,
}
struct State {
    instance: Option<Box<dyn Instance>>,
    last: Timestamp,
    startup: bool,
}
#[derive(Clone)]
pub struct RoutineRunner {
    primary: toasty::Db,
    clock: Arc<dyn Clock>,
    scheduler: CronScheduler,
    config: CronConfig,
    entries: Arc<[Entry]>,
}
impl RoutineRunner {
    pub fn new(
        db: toasty::Db,
        clock: impl Clock,
        jobs: JobRegistry,
        routines: RoutineRegistry,
        config: CronConfig,
    ) -> Result<Self> {
        Self::from_shared_clock(db, Arc::new(clock), jobs, routines, config)
    }
    pub fn from_shared_clock(
        db: toasty::Db,
        clock: Arc<dyn Clock>,
        jobs: JobRegistry,
        routines: RoutineRegistry,
        config: CronConfig,
    ) -> Result<Self> {
        let scheduler = CronScheduler::from_shared_clock(
            db.clone(),
            clock.clone(),
            jobs.clone(),
            vec![],
            config.clone(),
        )?;
        // The cursor, lease and Tick::atomic must use the scheduler's primary
        // even if the registry was built with a different default pool.
        let databases = jobs
            .databases(db.clone())
            .with_database::<PrimaryDb>(db.clone());
        let mut names = std::collections::BTreeSet::new();
        let mut entries = Vec::new();
        for d in routines.0 {
            if d.name.trim().is_empty() || !names.insert(d.name) {
                return Err(Error::msg(format!(
                    "invalid or duplicate routine name {}",
                    d.name
                )));
            }
            let cx = RoutineCx {
                databases: DatabaseScope::new(databases.clone(), SharedClock(clock.clone())),
                clock: clock.clone(),
                jobs: jobs.clone(),
                stop: CancellationToken::new(),
            };
            let instance = (d.boot)(&cx)?;
            entries.push(Entry {
                cx,
                name: d.name,
                exclusive: d.lease == Lease::Exclusive || d.cursor != Cursor::Memory,
                cursor: d.cursor,
                expr: d.cadence.schedule?,
                idle: d.cadence.idle,
                boot: d.boot,
                state: Mutex::new(State {
                    instance: Some(instance),
                    last: clock.now_utc(),
                    startup: d.cadence.startup,
                }),
            });
        }
        Ok(Self {
            primary: db,
            clock,
            scheduler,
            config,
            entries: entries.into(),
        })
    }
    pub async fn seed_cursor(&self, name: &str, last: Timestamp) -> Result<()> {
        self.scheduler.seed_cursor(name, last).await
    }
    pub async fn load_cursor(&self, name: &str) -> Result<Option<CronCursor>> {
        self.scheduler.load_cursor(name).await
    }

    /// Evaluate each available routine once using the injected clock.
    pub async fn tick_once(&self) -> Result<usize> {
        let mut count = 0;
        for entry in self.entries.iter() {
            count += self.evaluate(entry, &entry.cx).await?;
        }
        Ok(count)
    }

    async fn claim(&self, name: &str, horizon: Option<Timestamp>) -> Result<bool> {
        let mut db = Db::<PrimaryDb>::new(self.primary.clone(), SharedClock(self.clock.clone()));
        let mut tx = db.begin().await?;
        let result = upsert_cursor(
            &mut tx,
            name,
            horizon,
            &self.config.owner_id,
            self.clock.now_utc(),
            self.config.lease_duration,
            true,
        )
        .await;
        match result {
            Ok(()) => {
                tx.commit().await?;
                Ok(true)
            }
            Err(e) if e.downcast_ref::<LeaseLost>().is_some() => Ok(false),
            Err(e) => Err(e),
        }
    }

    // Poll alongside the tick so a renewal waiting for the same database
    // connection never prevents the tick from completing its transaction.
    async fn renew(&self, name: &str) -> Result<()> {
        let delay =
            (Duration::try_from(self.config.lease_duration)? / 3).max(Duration::from_millis(1));
        loop {
            tokio::time::sleep(delay).await;
            let cursor = self.load_cursor(name).await?.ok_or(LeaseLost)?;
            if cursor.lease_owner.as_ref() != Some(&self.config.owner_id)
                || cursor.lease_until <= Some(self.clock.now_utc())
                || !self.claim(name, None).await?
            {
                return Err(LeaseLost.into());
            }
        }
    }

    async fn evaluate(&self, e: &Entry, cx: &RoutineCx) -> Result<usize> {
        let Ok(mut state) = e.state.try_lock() else {
            return Ok(0);
        };
        let now = cx.now_utc();
        let durable = e.cursor != Cursor::Memory;
        let (last, policy) = match e.cursor {
            Cursor::Memory => (Some(state.last), MissedTickPolicy::RunLatest),
            Cursor::Durable(policy) => (
                self.load_cursor(e.name)
                    .await?
                    .and_then(|c| c.last_scheduled_for_utc),
                policy,
            ),
        };
        let mut due = if let Some(last) = last {
            if let Some(idle) = e.idle {
                if now.duration_since(last) >= SignedDuration::try_from(idle)? {
                    vec![now]
                } else {
                    vec![]
                }
            } else {
                let (total, mut tail) = e.expr.due_summary(last, now, policy)?;
                if policy == MissedTickPolicy::Skip
                    && (total > 1
                        || tail
                            .first()
                            .is_some_and(|t| now.duration_since(*t) > SignedDuration::from_secs(1)))
                {
                    self.claim(e.name, Some(now)).await?;
                    return Ok(0);
                }
                if let MissedTickPolicy::CatchUp { max } = policy {
                    tail.drain(..tail.len().saturating_sub(max.get() as usize));
                }
                tail
            }
        } else if e.expr.matches_exact(now)? || state.startup {
            vec![now]
        } else {
            self.claim(e.name, Some(now)).await?;
            return Ok(0);
        };
        if state.startup && due.is_empty() {
            if durable && last >= Some(now) {
                state.startup = false;
            } else {
                due.push(now);
            }
        }
        let mut count = 0;
        for scheduled in due {
            if cx.stop.is_cancelled() {
                break;
            }
            if e.exclusive && !self.claim(e.name, None).await? {
                // A standby must not replay the leader's startup or interval
                // tick when the lease expires before the next scheduled time.
                state.startup = false;
                if !durable {
                    state.last = scheduled;
                }
                break;
            }
            if durable
                && self
                    .load_cursor(e.name)
                    .await?
                    .is_some_and(|c| c.last_scheduled_for_utc >= Some(scheduled))
            {
                continue;
            }
            if cx.stop.is_cancelled() {
                break;
            }
            let mut tick = Tick {
                cx,
                config: &self.config,
                name: e.name,
                scheduled,
                durable,
                exclusive: e.exclusive,
                attempted: false,
                committed: false,
            };
            let work = async {
                if state.instance.is_none() {
                    state.instance = Some((e.boot)(cx)?);
                }
                state
                    .instance
                    .as_ref()
                    .unwrap()
                    .invoke(cx, &mut tick)
                    .await?;
                if durable && !tick.committed {
                    if tick.attempted {
                        return Err(Error::msg("routine atomic transaction did not commit"));
                    }
                    tick.atomic(async |_| Ok(())).await?;
                }
                Ok::<_, Error>(())
            };
            let result = AssertUnwindSafe(async {
                tokio::select! {
                    result = work => result,
                    lost = self.renew(e.name), if e.exclusive => lost,
                }
            })
            .catch_unwind()
            .await;
            match result {
                Ok(result) => result?,
                Err(_) => {
                    state.instance = None;
                    return Err(Error::msg(format!("routine {} panicked", e.name)));
                }
            }
            state.startup = false;
            state.last = if e.idle.is_some() {
                cx.now_utc()
            } else {
                scheduled
            };
            count += 1;
        }
        Ok(count)
    }

    /// Each routine runs independently. Drain stops new ticks and cutoff
    /// drops in-flight futures, rolling back open transactions.
    pub async fn run(&self, stop: CancellationToken, cutoff: CancellationToken) -> Result<()> {
        let loops = self.entries.iter().map(|entry| {
            let cx = RoutineCx {
                stop: stop.clone(),
                ..entry.cx.clone()
            };
            async move { self.run_entry(entry, &cx).await }
        });
        tokio::select! {
            biased;
            () = cutoff.cancelled() => {},
            _ = futures_util::future::join_all(loops) => {},
        }
        Ok(())
    }

    async fn run_entry(&self, entry: &Entry, cx: &RoutineCx) {
        const INITIAL: Duration = Duration::from_millis(50);
        let mut backoff = INITIAL;
        while !cx.stop.is_cancelled() {
            let delay = match self.evaluate(entry, cx).await {
                Ok(_) => {
                    backoff = INITIAL;
                    entry.idle.unwrap_or(self.config.poll_interval)
                }
                Err(err) => {
                    tracing::warn!(
                        routine = entry.name,
                        error = %redacted_error_string(&err),
                        "routine failed, retrying"
                    );
                    let delay = backoff;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                    delay
                }
            };
            tokio::select! {
                () = cx.cancelled() => break,
                () = tokio::time::sleep(delay) => {},
            }
        }
    }
}
