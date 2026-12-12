use std::{sync::Arc, time::Duration};

use cadre_data::{
    DatabaseHandle, OutboxEntry, OutboxState, PrimaryDb, SharedClock, with_framework_models,
};
use cadre_jobs::{
    AdmissionArbiter, AdmissionConfig, CancellationToken, ClaimOutcome, Delivery, Execution, Job,
    JobCx, JobEnqueueOptions, Limit, Priority, ProcessOutcome, Shared, Supervisor,
    SupervisorHandle, TestClock, WorkPlan,
};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};
use topcoat::Result;

const WAIT: Duration = Duration::from_secs(5);

struct Budget;
impl Limit for Budget {
    const NAME: &'static str = "budget";
}

struct Start {
    name: &'static str,
    seq: usize,
    release: oneshot::Sender<()>,
}
type Log = mpsc::UnboundedSender<Start>;

macro_rules! job {
    ($name:ident, $execution:expr) => {
        #[derive(Serialize, Deserialize)]
        struct $name(usize);
        impl Job for $name {
            type Inputs = Shared<Log>;
            const NAME: &'static str = stringify!($name);
            const EXECUTION: Execution = $execution;
            async fn run(self, _: &JobCx, _: Delivery, log: Log) -> Result<()> {
                let (release, mut gate) = oneshot::channel();
                log.send(Start {
                    name: Self::NAME,
                    seq: self.0,
                    release,
                })
                .unwrap();
                if Self::EXECUTION == Execution::Blocking {
                    let until = std::time::Instant::now() + WAIT;
                    while matches!(gate.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
                        assert!(std::time::Instant::now() < until);
                        std::thread::sleep(Duration::from_millis(1));
                    }
                } else {
                    gate.await.unwrap();
                }
                Ok(())
            }
        }
    };
}
job!(A, Execution::Async);
job!(B, Execution::Async);
job!(C, Execution::Async);
job!(Cpu, Execution::Blocking);

struct Fixture {
    arb: AdmissionArbiter,
    handle: DatabaseHandle<PrimaryDb>,
    clock: TestClock,
    starts: mpsc::UnboundedReceiver<Start>,
}

impl Fixture {
    async fn new(plan: WorkPlan) -> Self {
        let db = toasty::Db::builder()
            .models(with_framework_models(toasty::models!()).unwrap())
            .connect("sqlite::memory:")
            .await
            .unwrap();
        db.push_schema().await.unwrap();
        let clock = TestClock::new("2026-06-01T12:00:00Z".parse().unwrap());
        let handle = DatabaseHandle::new(db.clone(), SharedClock(Arc::new(clock.clone())));
        let (log, starts) = mpsc::unbounded_channel::<Start>();
        let config = AdmissionConfig {
            blocking_max: 1,
            ..Default::default()
        };
        let arb = plan
            .with_service(log)
            .build(db, clock.clone(), config)
            .unwrap();
        Self {
            arb,
            handle,
            clock,
            starts,
        }
    }

    async fn add<J: Job>(&mut self, make: fn(usize) -> J, count: usize) {
        let mut tx = self.handle.begin().await.unwrap();
        for seq in 0..count {
            self.arb
                .producer()
                .enqueue_in(&mut tx, make(seq))
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
    }

    async fn start(&mut self) -> (Start, JoinHandle<ProcessOutcome>) {
        let arb = self.arb.clone();
        let task =
            tokio::spawn(async move { arb.process_one(CancellationToken::new()).await.unwrap() });
        let event = timeout(WAIT, self.starts.recv()).await.unwrap().unwrap();
        (event, task)
    }

    async fn hold<J: Job>(&mut self, seq: usize) -> (Start, JoinHandle<ProcessOutcome>) {
        let work = self.start().await;
        assert_eq!((work.0.name, work.0.seq), (J::NAME, seq));
        work
    }

    async fn idle(&self) {
        assert_eq!(
            timeout(WAIT, self.arb.process_one(CancellationToken::new()))
                .await
                .unwrap()
                .unwrap(),
            ProcessOutcome::Idle
        );
    }
}

async fn finish((event, task): (Start, JoinHandle<ProcessOutcome>)) {
    event.release.send(()).unwrap();
    assert!(matches!(
        timeout(WAIT, task).await.unwrap().unwrap(),
        ProcessOutcome::Acked { .. }
    ));
}

#[tokio::test]
async fn standalone_cap_is_shared_by_concurrent_callers() {
    let mut f = Fixture::new(WorkPlan::new().job_max::<A>(3)).await;
    f.add(A, 4).await;
    let a = f.hold::<A>(0).await;
    let b = f.hold::<A>(1).await;
    let c = f.hold::<A>(2).await;
    f.idle().await;
    finish(b).await;
    finish(f.hold::<A>(3).await).await;
    finish(a).await;
    finish(c).await;
}

fn shared() -> WorkPlan {
    WorkPlan::new().share::<Budget>(3, |g| {
        g.job_max::<A>(Priority::Normal, 1)
            .job_max::<B>(Priority::Normal, 2)
            .job_max::<C>(Priority::Normal, 3);
    })
}

#[tokio::test]
async fn saturated_members_are_skipped_within_shared_cap() {
    let mut f = Fixture::new(shared()).await;
    f.add(A, 4).await;
    f.add(B, 4).await;
    let a = f.hold::<A>(0).await;
    let b = f.hold::<B>(0).await;
    let b2 = f.hold::<B>(1).await;
    f.add(C, 2).await;
    f.idle().await;
    finish(b).await;
    finish(f.hold::<C>(0).await).await;
    finish(f.hold::<B>(2).await).await;
    finish(a).await;
    finish(b2).await;
}

#[tokio::test]
async fn new_equal_priority_member_gets_next_free_slot() {
    let mut f = Fixture::new(shared()).await;
    f.add(C, 5).await;
    let x = f.hold::<C>(0).await;
    let y = f.hold::<C>(1).await;
    let z = f.hold::<C>(2).await;
    f.add(A, 1).await;
    f.idle().await;
    finish(y).await;
    finish(f.hold::<A>(0).await).await;
    finish(x).await;
    finish(z).await;
}

#[tokio::test]
async fn high_bypasses_backlog_and_low_keeps_one_in_four() {
    let mut f = Fixture::new(WorkPlan::new().share::<Budget>(1, |g| {
        g.job::<A>(Priority::High).job::<B>(Priority::Low);
    }))
    .await;
    f.add(B, 100).await;
    f.add(A, 1).await;
    finish(f.hold::<A>(0).await).await;
    f.add(A, 20).await;
    let mut order = Vec::new();
    for _ in 0..12 {
        let work = f.start().await;
        order.push(work.0.name);
        finish(work).await;
    }
    assert!(order.windows(4).all(|window| window.contains(&B::NAME)));
    assert_eq!(order.iter().filter(|&&name| name == A::NAME).count(), 9);
}

#[tokio::test]
async fn unregistered_enqueue_rolls_back() {
    let mut f = Fixture::new(WorkPlan::new().job::<A>()).await;
    let mut tx = f.handle.begin().await.unwrap();
    let producer = f.arb.producer();
    producer.enqueue_in(&mut tx, A(0)).await.unwrap();
    let err = producer.enqueue_in(&mut tx, B(1)).await.unwrap_err();
    assert!(err.to_string().contains("not registered"));
    tx.rollback().await.unwrap();
    assert!(
        OutboxEntry::all()
            .exec(&mut f.arb.engine().db())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn sweep_fences_paused_ready_and_running_rows_in_bounded_batches() {
    let mut f = Fixture::new(WorkPlan::new().job_max::<A>(0)).await;
    let producer = f.arb.producer();
    let second = SignedDuration::from_secs(1);
    let mut tx = f.handle.begin().await.unwrap();
    producer
        .enqueue_with(&mut tx, A(0), JobEnqueueOptions::default().max_attempts(1))
        .await
        .unwrap();
    producer.enqueue_in(&mut tx, A(1)).await.unwrap();
    producer
        .enqueue_with(&mut tx, A(2), JobEnqueueOptions::default().max_age(second))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let engine = f.arb.engine();
    for _ in 0..2 {
        assert!(matches!(
            engine.claim_next_for_job(A::NAME, second).await.unwrap(),
            ClaimOutcome::Claimed(_)
        ));
    }
    f.clock.advance(second);
    f.idle().await;
    assert_eq!(engine.reconcile_expired(2).await.unwrap(), 2);
    assert_eq!(engine.reconcile_expired(2).await.unwrap(), 1);
    assert_eq!(engine.reconcile_expired(2).await.unwrap(), 0);
    let mut rows = OutboxEntry::all().exec(&mut engine.db()).await.unwrap();
    rows.sort_by_key(|r| r.id.get());
    assert_eq!(rows[0].state, OutboxState::Dead);
    assert_eq!(rows[1].state, OutboxState::Ready);
    assert_eq!((rows[1].attempt, rows[1].generation), (2, 2));
    assert_eq!(rows[2].state, OutboxState::Dead);
    assert!(rows.iter().all(|r| r.lease_until.is_none()));
}

#[tokio::test]
async fn blocking_saturation_leaves_async_runtime_free() {
    let mut f = Fixture::new(WorkPlan::new().job::<Cpu>().job::<A>()).await;
    f.add(Cpu, 2).await;
    let cpu = f.hold::<Cpu>(0).await;
    f.idle().await;
    f.add(A, 1).await;
    finish(f.hold::<A>(0).await).await;
    finish(cpu).await;
    finish(f.hold::<Cpu>(1).await).await;
}

#[tokio::test]
async fn supervisor_drains_admitted_jobs() {
    let mut f = Fixture::new(WorkPlan::new().job_max::<A>(1)).await;
    f.add(A, 1).await;
    let supervisor = Supervisor::background_only(SupervisorHandle::new()).admission(f.arb.clone());
    let report = timeout(
        WAIT,
        supervisor.run_until(async {
            let event = f.starts.recv().await.unwrap();
            event.release.send(()).unwrap();
        }),
    )
    .await
    .unwrap();
    assert!(report.drained_cleanly());
    let rows = OutboxEntry::all()
        .exec(&mut f.arb.engine().db())
        .await
        .unwrap();
    assert_eq!(rows[0].state, OutboxState::Done);
}

#[tokio::test]
async fn cutoff_keeps_shared_budget_until_blocking_handler_exits() {
    let mut f = Fixture::new(WorkPlan::new().share::<Budget>(1, |g| {
        g.job::<Cpu>(Priority::Normal).job::<A>(Priority::Normal);
    }))
    .await;
    f.add(Cpu, 1).await;
    f.add(A, 1).await;
    let cutoff = CancellationToken::new();
    let arb = f.arb.clone();
    let token = cutoff.clone();
    let task = tokio::spawn(async move { arb.process_one(token).await.unwrap() });
    let event = timeout(WAIT, f.starts.recv()).await.unwrap().unwrap();
    assert_eq!(event.name, Cpu::NAME);
    cutoff.cancel();
    assert!(matches!(
        timeout(WAIT, task).await.unwrap().unwrap(),
        ProcessOutcome::CancelledAtCutoff { .. }
    ));
    f.idle().await;
    event.release.send(()).unwrap();
}

#[tokio::test]
async fn full_priority_cycle_apportions_three_two_one() {
    let mut f = Fixture::new(WorkPlan::new().share::<Budget>(1, |g| {
        g.job::<A>(Priority::High)
            .job::<B>(Priority::Normal)
            .job::<C>(Priority::Low);
    }))
    .await;
    f.add(A, 6).await;
    f.add(B, 6).await;
    f.add(C, 6).await;
    let mut counts = [0; 3];
    for _ in 0..6 {
        let work = f.start().await;
        let i = [A::NAME, B::NAME, C::NAME]
            .iter()
            .position(|&n| n == work.0.name)
            .unwrap();
        counts[i] += 1;
        finish(work).await;
    }
    assert_eq!(counts, [3, 2, 1]);
}
