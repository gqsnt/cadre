use cadre_data::{
    CronCursor, CronTick, DatabaseHandle, OutboxEntry, PrimaryDb, with_framework_models,
};
use cadre_jobs::*;
use jiff::{SignedDuration, Timestamp};
use std::{
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::sync::Notify;
use topcoat::{Error, Result};

async fn database() -> toasty::Db {
    let db = toasty::Db::builder()
        .models(with_framework_models(toasty::models!()).unwrap())
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db.push_schema().await.unwrap();
    db
}
#[derive(Default)]
struct Events {
    calls: AtomicUsize,
    boots: AtomicUsize,
    entered: Notify,
    finished: Notify,
}
fn runner<R: Routine>(
    db: &toasty::Db,
    clock: &TestClock,
    events: &Arc<Events>,
    cadence: Cadence,
) -> RoutineRunner {
    let jobs = JobRegistry::builder()
        .register_on::<DefaultQueue, PurgeExpiredFlash>()
        .with_service(events.clone())
        .build()
        .unwrap();
    RoutineRunner::new(
        db.clone(),
        clock.clone(),
        jobs,
        RoutineRegistry::new().register::<R>(cadence),
        CronConfig::default(),
    )
    .unwrap()
}

#[tokio::test]
async fn registry_defaults_preserve_explicit_cadence() -> Result<()> {
    let clock = TestClock::new(Timestamp::UNIX_EPOCH);
    let routines = RoutineRegistry::new()
        .register::<PurgeExpiredFlash>(Cadence::every_minutes(5))
        .register_default::<PurgeExpiredFlash>(Cadence::every_hours(1))
        .register_default::<PurgeExpiredIdempotency>(Cadence::every_hours(1));
    let runner = RoutineRunner::new(
        database().await,
        clock.clone(),
        JobRegistry::builder().build()?,
        routines,
        CronConfig::default(),
    )?;
    assert_eq!(runner.tick_once().await?, 0);
    clock.advance(SignedDuration::from_secs(300));
    assert_eq!(runner.tick_once().await?, 1);
    clock.advance(SignedDuration::from_secs(3300));
    assert_eq!(runner.tick_once().await?, 2);
    Ok(())
}

struct GuardedRoutine(tokio::sync::Mutex<DatabaseHandle>);

impl Routine for GuardedRoutine {
    type Inputs = DatabaseInput<PrimaryDb>;
    const NAME: &'static str = "test.guarded_routine";

    fn boot(db: Self::Inputs) -> Result<Self> {
        Ok(Self(tokio::sync::Mutex::new(db)))
    }

    async fn tick(&self, cx: &RoutineCx, tick: &mut Tick<'_>) -> Result<()> {
        let mut input = self.0.lock().await;
        assert!(input.raw().is_err());
        let read = input.begin_read().await?;
        assert!(cx.db().begin().await.is_err());
        drop(read);

        let mut peer = cx.db();
        tick.atomic(async |tx| {
            assert!(input.begin_read().await.is_err());
            assert!(OutboxEntry::all().count().exec(&mut peer).await.is_err());
            assert_eq!(OutboxEntry::all().count().exec(tx).await?, 0);
            Ok(())
        })
        .await?;
        input.begin().await?.rollback().await?;
        Ok(())
    }
}

#[tokio::test]
async fn routine_boot_handle_and_tick_share_the_guard_across_repeated_ticks() -> Result<()> {
    let clock = TestClock::new(Timestamp::UNIX_EPOCH);
    let runner = runner::<GuardedRoutine>(
        &database().await,
        &clock,
        &Arc::new(Events::default()),
        Cadence::every_minutes(1),
    );
    for _ in 0..2 {
        clock.advance(SignedDuration::from_secs(60));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), runner.tick_once()).await??,
            1
        );
    }
    Ok(())
}

struct Restart(Arc<Events>);
impl Routine for Restart {
    type Inputs = (
        Shared<Arc<Events>>,
        DatabaseInput<PrimaryDb>,
        (),
        (),
        (),
        ((),),
    );
    const NAME: &'static str = "restart";
    fn boot(
        (events, _, _, _, _, _): (Arc<Events>, DatabaseHandle<PrimaryDb>, (), (), (), ((),)),
    ) -> Result<Self> {
        events.boots.fetch_add(1, SeqCst);
        Ok(Self(events))
    }
    async fn tick(&self, cx: &RoutineCx, tick: &mut Tick<'_>) -> Result<()> {
        assert_eq!(cx.now_utc(), tick.scheduled_for());
        match self.0.calls.fetch_add(1, SeqCst) {
            0 => Err(Error::msg("retry")),
            1 => panic!("restart"),
            _ => {
                self.0.entered.notify_one();
                tick.cancelled().await;
                cx.cancelled().await;
                self.0.finished.notify_one();
                Ok(())
            }
        }
    }
}

#[tokio::test]
async fn memory_reboots_after_panic_and_drains_in_flight() {
    let mut db = database().await;
    let events = Arc::new(Events::default());
    let runner = runner::<Restart>(
        &db,
        &TestClock::new(Timestamp::UNIX_EPOCH),
        &events,
        Cadence::continuous(Duration::from_millis(5)),
    );
    let supervisor = Supervisor::background_only(Default::default()).routines(runner);
    let report = tokio::time::timeout(
        Duration::from_secs(5),
        supervisor.run_until(events.entered.notified()),
    )
    .await
    .unwrap();
    assert_eq!(report.outcome, DrainOutcome::Drained);
    assert_eq!(events.boots.load(SeqCst), 2);
    assert_eq!(events.calls.load(SeqCst), 3);
    events.finished.notified().await;
    assert!(CronCursor::all().exec(&mut db).await.unwrap().is_empty());
}

struct Leader(Arc<Events>);
impl Routine for Leader {
    type Inputs = Shared<Arc<Events>>;
    const NAME: &'static str = "leader";
    const LEASE: Lease = Lease::Exclusive;
    fn boot(events: Arc<Events>) -> Result<Self> {
        Ok(Self(events))
    }
    async fn tick(&self, _: &RoutineCx, _: &mut Tick<'_>) -> Result<()> {
        self.0.calls.fetch_add(1, SeqCst);
        self.0.entered.notify_one();
        self.0.finished.notified().await;
        Ok(())
    }
}
#[tokio::test]
async fn exclusive_fences_peer_and_prevents_local_overlap() {
    let db = database().await;
    let events = Arc::new(Events::default());
    let clock = TestClock::new(Timestamp::UNIX_EPOCH);
    let a = runner::<Leader>(
        &db,
        &clock,
        &events,
        Cadence::every_secs(60).run_on_startup(),
    );
    let b = runner::<Leader>(
        &db,
        &clock,
        &events,
        Cadence::every_secs(60).run_on_startup(),
    );
    let (first, ()) = tokio::join!(a.tick_once(), async {
        tokio::time::timeout(Duration::from_secs(3), events.entered.notified())
            .await
            .unwrap();
        assert_eq!(a.tick_once().await.unwrap(), 0);
        assert_eq!(b.tick_once().await.unwrap(), 0);
        events.finished.notify_one();
    });
    assert_eq!(first.unwrap(), 1);
    assert_eq!(events.calls.load(SeqCst), 1);
    clock.advance(SignedDuration::from_secs(16));
    events.finished.notify_one();
    assert_eq!(
        b.tick_once().await.unwrap(),
        0,
        "standby must not replay startup"
    );
    clock.advance(SignedDuration::from_secs(44));
    assert_eq!(b.tick_once().await.unwrap(), 1);
    assert_eq!(events.calls.load(SeqCst), 2);
}

struct Fanout(Arc<Events>, Enqueue<PurgeExpiredFlash>);
impl Routine for Fanout {
    type Inputs = (Shared<Arc<Events>>, Enqueue<PurgeExpiredFlash>);
    const NAME: &'static str = "fanout";
    const CURSOR: Cursor = Cursor::Durable(MissedTickPolicy::CatchUp {
        max: NonZeroU32::new(2).unwrap(),
    });
    fn boot((events, jobs): (Arc<Events>, Enqueue<PurgeExpiredFlash>)) -> Result<Self> {
        Ok(Self(events, jobs))
    }
    async fn tick(&self, _: &RoutineCx, tick: &mut Tick<'_>) -> Result<()> {
        tick.atomic(async |tx| {
            for _ in 0..2 {
                self.1.enqueue(tx, PurgeExpiredFlash).await?;
            }
            if self.0.calls.fetch_add(1, SeqCst) == 0 {
                return Err(Error::msg("rollback"));
            }
            Ok(())
        })
        .await
    }
}
#[tokio::test]
async fn bounded_catchup_rollback_then_atomic_fanout() {
    let mut db = database().await;
    let start: Timestamp = "2026-03-04T00:00:00Z".parse().unwrap();
    let clock = TestClock::new(start);
    let r = runner::<Fanout>(&db, &clock, &Arc::default(), Cadence::every_minutes(1));
    r.seed_cursor(Fanout::NAME, start).await.unwrap();
    clock.advance(SignedDuration::from_mins(10));
    assert!(r.tick_once().await.is_err());
    assert_eq!(
        r.load_cursor(Fanout::NAME)
            .await
            .unwrap()
            .unwrap()
            .last_scheduled_for_utc,
        Some(start)
    );
    assert!(OutboxEntry::all().exec(&mut db).await.unwrap().is_empty());
    assert!(CronTick::all().exec(&mut db).await.unwrap().is_empty());
    assert_eq!(r.tick_once().await.unwrap(), 2);
    assert_eq!(r.tick_once().await.unwrap(), 0);
    let jobs = OutboxEntry::all().exec(&mut db).await.unwrap();
    let mut ticks = CronTick::all().exec(&mut db).await.unwrap();
    ticks.sort_by_key(|t| t.scheduled_for_utc);
    assert_eq!(jobs.len(), 4);
    assert_eq!(ticks.len(), 2);
    for (i, t) in ticks.iter().enumerate() {
        assert_eq!(
            t.scheduled_for_utc,
            start + SignedDuration::from_mins(9 + i as i64)
        );
        assert!(jobs.iter().any(|j| j.id == t.outbox_id));
    }
    assert_eq!(
        r.load_cursor(Fanout::NAME)
            .await
            .unwrap()
            .unwrap()
            .last_scheduled_for_utc,
        Some(clock.now_utc())
    );
}

struct Calendar<const SKIP: bool>;
impl<const SKIP: bool> Routine for Calendar<SKIP> {
    type Inputs = ();
    const NAME: &'static str = "calendar";
    const CURSOR: Cursor = Cursor::Durable(if SKIP {
        MissedTickPolicy::Skip
    } else {
        MissedTickPolicy::RunLatest
    });
    fn boot(_: ()) -> Result<Self> {
        Ok(Self)
    }
    async fn tick(&self, _: &RoutineCx, _: &mut Tick<'_>) -> Result<()> {
        Ok(())
    }
}
#[tokio::test]
async fn latest_uses_first_valid_gap_and_first_fold_and_skip_advances() {
    for (now, expected) in [
        ("2026-03-29T04:00:00Z", "2026-03-29T01:00:00Z"),
        ("2026-10-25T04:00:00Z", "2026-10-25T00:30:00Z"),
    ] {
        for skip in [true, false] {
            let mut db = database().await;
            let clock = TestClock::new(now.parse().unwrap());
            let events = Arc::default();
            let r = if skip {
                runner::<Calendar<true>>(
                    &db,
                    &clock,
                    &events,
                    Cadence::cron("30 2 * * *", "Europe/Paris"),
                )
            } else {
                runner::<Calendar<false>>(
                    &db,
                    &clock,
                    &events,
                    Cadence::daily_at(2, 30, "Europe/Paris"),
                )
            };
            r.seed_cursor("calendar", clock.now_utc() - SignedDuration::from_hours(72))
                .await
                .unwrap();
            assert_eq!(r.tick_once().await.unwrap(), usize::from(!skip));
            let ticks = CronTick::all().exec(&mut db).await.unwrap();
            let cursor = r.load_cursor("calendar").await.unwrap().unwrap();
            if skip {
                assert!(ticks.is_empty());
                assert_eq!(cursor.last_scheduled_for_utc, Some(clock.now_utc()));
            } else {
                assert_eq!(ticks.len(), 1);
                assert_eq!(
                    ticks[0].scheduled_for_utc,
                    expected.parse::<Timestamp>().unwrap()
                );
            }
        }
    }
}

fn supervisor() -> Supervisor {
    Supervisor::background_only(Default::default())
        .with_background_config(BackgroundConfig {
            max_in_flight: 1,
            max_blocking: 1,
        })
        .drain(Duration::from_millis(100))
}
#[tokio::test]
async fn background_saturation_drain_and_cutoff() {
    let supervisor = supervisor();
    let bg = supervisor.background();
    let task = bg.spawn("hung", std::future::pending()).unwrap();
    assert_eq!(
        bg.spawn("full", async { Ok(()) }).unwrap_err(),
        SpawnRejected::Saturated
    );
    let report = supervisor.run_until(async {}).await;
    assert_eq!(report.outcome, DrainOutcome::Cutoff);
    task.join().await.unwrap();
    assert_eq!(
        bg.spawn("late", async { Ok(()) }).unwrap_err(),
        SpawnRejected::Draining
    );
    assert_eq!(
        bg.spawn_blocking("late", || Ok(())).unwrap_err(),
        SpawnRejected::Draining
    );
}
#[tokio::test]
async fn blocking_permit_survives_aborted_waiter_and_shutdown_waits() {
    let supervisor = supervisor();
    let bg = supervisor.background();
    let (started, rx) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let waiter = bg
        .spawn_blocking("blocked", move || {
            started.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(())
        })
        .unwrap();
    rx.await.unwrap();
    waiter.abort();
    assert!(waiter.join().await.unwrap_err().is_cancelled());
    assert_eq!(
        bg.spawn_blocking("full", || Ok(())).unwrap_err(),
        SpawnRejected::Saturated
    );
    let drain = supervisor.handle().drain_token();
    let shutdown = tokio::spawn(supervisor.run_until(async {}));
    drain.cancelled().await;
    tokio::task::yield_now().await;
    assert!(!shutdown.is_finished());
    release.send(()).unwrap();
    assert_eq!(shutdown.await.unwrap().outcome, DrainOutcome::Drained);
}

struct Stale(Arc<Events>, Enqueue<PurgeExpiredFlash>);
impl Routine for Stale {
    type Inputs = (Shared<Arc<Events>>, Enqueue<PurgeExpiredFlash>);
    const NAME: &'static str = "stale";
    const CURSOR: Cursor = Cursor::Durable(MissedTickPolicy::RunLatest);
    fn boot((events, jobs): (Arc<Events>, Enqueue<PurgeExpiredFlash>)) -> Result<Self> {
        Ok(Self(events, jobs))
    }
    async fn tick(&self, _: &RoutineCx, tick: &mut Tick<'_>) -> Result<()> {
        if self.0.calls.fetch_add(1, SeqCst) == 0 {
            self.0.entered.notify_one();
            self.0.finished.notified().await;
        }
        tick.atomic(async |tx| {
            self.1.enqueue(tx, PurgeExpiredFlash).await?;
            Ok(())
        })
        .await
    }
}

#[tokio::test]
async fn takeover_fences_stale_atomic_write() {
    let mut db = database().await;
    let events = Arc::new(Events::default());
    let clock = TestClock::new("2026-03-04T00:00:00Z".parse().unwrap());
    let a = runner::<Stale>(&db, &clock, &events, Cadence::every_hours(1));
    let b = runner::<Stale>(&db, &clock, &events, Cadence::every_hours(1));
    a.seed_cursor(Stale::NAME, clock.now_utc()).await.unwrap();
    clock.advance(SignedDuration::from_hours(1));
    let (stale, ()) = tokio::join!(a.tick_once(), async {
        tokio::time::timeout(Duration::from_secs(3), events.entered.notified())
            .await
            .unwrap();
        clock.advance(SignedDuration::from_secs(16));
        assert_eq!(b.tick_once().await.unwrap(), 1);
        events.finished.notify_one();
    });
    assert!(stale.unwrap_err().downcast_ref::<LeaseLost>().is_some());
    assert_eq!(CronTick::all().exec(&mut db).await.unwrap().len(), 1);
    assert_eq!(OutboxEntry::all().exec(&mut db).await.unwrap().len(), 1);
}

#[tokio::test]
async fn background_recovers_capacity_and_finishes_during_drain() {
    let supervisor = supervisor();
    let bg = supervisor.background();
    bg.spawn("error", async { Err(Error::msg("expected")) })
        .unwrap()
        .join()
        .await
        .unwrap();
    bg.spawn("panic", async { panic!("expected") })
        .unwrap()
        .join()
        .await
        .unwrap();
    let drain = supervisor.handle().drain_token();
    let (done, mut rx) = tokio::sync::oneshot::channel();
    bg.spawn("finish", async move {
        drain.cancelled().await;
        tokio::task::yield_now().await;
        done.send(()).unwrap();
        Ok(())
    })
    .unwrap();
    assert_eq!(
        supervisor.run_until(async {}).await.outcome,
        DrainOutcome::Drained
    );
    rx.try_recv().unwrap();
}
