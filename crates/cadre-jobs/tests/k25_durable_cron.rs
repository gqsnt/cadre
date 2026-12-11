//! K25 durable cron leases, persisted scheduling cursors, explicit missed-tick policies
//! (`Skip`, `RunLatest`, bounded `CatchUp { max }`), IANA DST gap/fold handling, racing
//! schedulers, and commit-phase cancellation (both before and after Toasty `COMMIT` dispatch).

use std::{
    future::Future,
    num::NonZeroU32,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use cadre_core::{Clock, TestClock};
use cadre_data::{
    CronTick, DatabaseHandle, OutboxEntry, PrimaryDb, SharedClock, with_framework_models,
};
use cadre_jobs::{
    CronConfig, CronSchedule, CronScheduler, DefaultQueue, Delivery, Job, JobCx, JobRegistry,
    MissedTickPolicy, ScheduleExpr, SingleTickOutcome, cron_tick_key, resolve_civil_in_tz,
};
use jiff::{SignedDuration, Timestamp, civil::date, tz::TimeZone};
use serde::{Deserialize, Serialize};
use topcoat::Result;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ScheduledPing {
    scheduled_for: String,
}

impl Job for ScheduledPing {
    type Inputs = ();
    const NAME: &'static str = "test.scheduled_ping";
    async fn run(self, _cx: &JobCx, _delivery: Delivery, _: ()) -> Result<()> {
        Ok(())
    }
}

async fn fresh_memory_db() -> toasty::Db {
    let models = with_framework_models(toasty::models!()).unwrap();
    let db = toasty::Db::builder()
        .models(models)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db.push_schema().await.unwrap();
    db
}

fn registry() -> JobRegistry {
    JobRegistry::builder()
        .register_on::<DefaultQueue, ScheduledPing>()
        .build()
        .unwrap()
}

#[tokio::test]
async fn restart_missed_ticks_under_all_three_policies_and_catchup_exceeding_max() {
    let mut db = fresh_memory_db().await;
    let start: Timestamp = "2026-06-01T12:00:00Z".parse().unwrap();
    let clock = TestClock::new(start);
    let reg = registry();

    let sched_skip = CronSchedule::new(
        "s.skip",
        ScheduleExpr::every(SignedDuration::from_mins(1)).unwrap(),
        |ts| ScheduledPing {
            scheduled_for: ts.to_string(),
        },
    )
    .missed_policy(MissedTickPolicy::Skip);

    let sched_latest = CronSchedule::new(
        "s.latest",
        ScheduleExpr::every(SignedDuration::from_mins(1)).unwrap(),
        |ts| ScheduledPing {
            scheduled_for: ts.to_string(),
        },
    )
    .missed_policy(MissedTickPolicy::RunLatest);

    let sched_catchup = CronSchedule::new(
        "s.catchup",
        ScheduleExpr::every(SignedDuration::from_mins(1)).unwrap(),
        |ts| ScheduledPing {
            scheduled_for: ts.to_string(),
        },
    )
    .missed_policy(MissedTickPolicy::CatchUp {
        max: NonZeroU32::new(2).unwrap(),
    });

    let scheduler = CronScheduler::new(
        db.clone(),
        clock.clone(),
        reg.clone(),
        vec![sched_skip, sched_latest, sched_catchup],
        CronConfig::default(),
    )
    .unwrap();

    // Seed all three cursors at 12:00:00Z (as committed before process crash/downtime).
    scheduler.seed_cursor("s.skip", start).await.unwrap();
    scheduler.seed_cursor("s.latest", start).await.unwrap();
    scheduler.seed_cursor("s.catchup", start).await.unwrap();

    // Process is down for 5 full minutes (5 missed ticks: 12:01, 12:02, 12:03, 12:04, 12:05).
    clock.advance(SignedDuration::from_mins(5));
    let now = clock.now_utc();

    // Simulate a fresh restarted scheduler process with a new owner_id.
    let restarted = CronScheduler::new(
        db.clone(),
        clock.clone(),
        reg,
        vec![
            CronSchedule::new(
                "s.skip",
                ScheduleExpr::every(SignedDuration::from_mins(1)).unwrap(),
                |ts| ScheduledPing {
                    scheduled_for: ts.to_string(),
                },
            )
            .missed_policy(MissedTickPolicy::Skip),
            CronSchedule::new(
                "s.latest",
                ScheduleExpr::every(SignedDuration::from_mins(1)).unwrap(),
                |ts| ScheduledPing {
                    scheduled_for: ts.to_string(),
                },
            )
            .missed_policy(MissedTickPolicy::RunLatest),
            CronSchedule::new(
                "s.catchup",
                ScheduleExpr::every(SignedDuration::from_mins(1)).unwrap(),
                |ts| ScheduledPing {
                    scheduled_for: ts.to_string(),
                },
            )
            .missed_policy(MissedTickPolicy::CatchUp {
                max: NonZeroU32::new(2).unwrap(),
            }),
        ],
        CronConfig {
            owner_id: "restarted-node".into(),
            ..CronConfig::default()
        },
    )
    .unwrap();

    // Wait past old lease (15s) or advance 0s since we only test cursor recovery after 5m downtime.
    let report = restarted.tick_once().await.unwrap();

    // Skip: 0 committed, 5 skipped, cursor advanced to `now` (12:05:00Z).
    let skip_ticks: Vec<_> = report
        .committed
        .iter()
        .filter(|(id, _, _)| id == "s.skip")
        .collect();
    assert!(skip_ticks.is_empty());
    assert_eq!(
        restarted
            .load_cursor("s.skip")
            .await
            .unwrap()
            .unwrap()
            .last_scheduled_for_utc,
        Some(now)
    );

    // RunLatest: 1 committed (12:05:00Z), 4 skipped, cursor at 12:05:00Z.
    let latest_ticks: Vec<_> = report
        .committed
        .iter()
        .filter(|(id, _, _)| id == "s.latest")
        .collect();
    assert_eq!(latest_ticks.len(), 1);
    assert_eq!(
        latest_ticks[0].1,
        "2026-06-01T12:05:00Z".parse::<Timestamp>().unwrap()
    );

    // CatchUp { max: 2 }: skipped oldest 3 (12:01..=12:03), enqueued 12:04 then 12:05 oldest-first!
    let catchup_ticks: Vec<_> = report
        .committed
        .iter()
        .filter(|(id, _, _)| id == "s.catchup")
        .collect();
    assert_eq!(catchup_ticks.len(), 2);
    assert_eq!(
        catchup_ticks[0].1,
        "2026-06-01T12:04:00Z".parse::<Timestamp>().unwrap()
    );
    assert_eq!(
        catchup_ticks[1].1,
        "2026-06-01T12:05:00Z".parse::<Timestamp>().unwrap()
    );
    assert_eq!(report.skipped_count, 5 + 4 + 3);

    // A second tick_once at the same timestamp commits ZERO additional ticks (no backfill loop!).
    let report2 = restarted.tick_once().await.unwrap();
    assert!(report2.committed.is_empty());
    assert_eq!(report2.skipped_count, 0);

    let all_jobs = OutboxEntry::all().exec(&mut db).await.unwrap();
    assert_eq!(
        all_jobs.len(),
        3,
        "1 RunLatest + 2 bounded CatchUp = 3 total jobs"
    );
}

#[tokio::test]
async fn dst_spring_forward_gap_and_fall_back_fold_in_america_new_york() {
    let mut db = fresh_memory_db().await;
    let ny = TimeZone::get("America/New_York").unwrap();

    // --- 1. Spring-forward DST gap: 2026-03-08 02:30 in America/New_York ---
    // Clocks jump from 01:59:59 EST (-05:00) directly to 03:00:00 EDT (-04:00 = 07:00:00Z).
    // K25 rule: fires ONCE at the first valid instant after the gap (2026-03-08T07:00:00Z).
    let gap_instant = resolve_civil_in_tz(date(2026, 3, 8).at(2, 30, 0, 0), &ny).unwrap();
    assert_eq!(
        gap_instant,
        "2026-03-08T07:00:00Z".parse::<Timestamp>().unwrap(),
        "DST gap 02:30 NY must resolve to first valid instant after gap (03:00 EDT = 07:00Z)"
    );

    let gap_expr = ScheduleExpr::daily_at(2, 30, 0, "America/New_York").unwrap();
    let gap_start: Timestamp = "2026-03-08T05:00:00Z".parse().unwrap(); // 00:00 EST
    let gap_end: Timestamp = "2026-03-08T12:00:00Z".parse().unwrap(); // 08:00 EDT
    let gap_due = gap_expr.due_instants_between(gap_start, gap_end).unwrap();
    assert_eq!(
        gap_due,
        vec!["2026-03-08T07:00:00Z".parse::<Timestamp>().unwrap()]
    );

    // --- 2. Fall-back DST fold: 2026-11-01 01:30 in America/New_York ---
    // 01:30 occurs twice: first at 05:30Z (EDT -04:00), second at 06:30Z (EST -05:00).
    // K25 rule: fires ONCE at the FIRST occurrence (05:30Z), never doubled at 06:30Z!
    let fold_instant = resolve_civil_in_tz(date(2026, 11, 1).at(1, 30, 0, 0), &ny).unwrap();
    assert_eq!(
        fold_instant,
        "2026-11-01T05:30:00Z".parse::<Timestamp>().unwrap(),
        "DST fold 01:30 NY must resolve to first occurrence (01:30 EDT = 05:30Z)"
    );

    let fold_clock = TestClock::new("2026-11-01T04:00:00Z".parse().unwrap()); // 00:00 EDT
    let fold_sched = CronSchedule::new(
        "ny.fold.0130",
        ScheduleExpr::cron("30 1 * * *", "America/New_York").unwrap(),
        |ts| ScheduledPing {
            scheduled_for: ts.to_string(),
        },
    )
    .missed_policy(MissedTickPolicy::CatchUp {
        max: NonZeroU32::new(5).unwrap(),
    });
    let scheduler = CronScheduler::new(
        db.clone(),
        fold_clock.clone(),
        registry(),
        vec![fold_sched],
        CronConfig::default(),
    )
    .unwrap();
    scheduler
        .seed_cursor("ny.fold.0130", fold_clock.now_utc())
        .await
        .unwrap();

    // Advance to first 01:30 (05:30Z EDT) -> fires once!
    fold_clock.set("2026-11-01T05:30:00Z".parse().unwrap());
    let r1 = scheduler.tick_once().await.unwrap();
    assert_eq!(r1.committed.len(), 1);
    assert_eq!(
        r1.committed[0].1,
        "2026-11-01T05:30:00Z".parse::<Timestamp>().unwrap()
    );

    // Advance to second 01:30 (06:30Z EST) and 08:00Z -> must NOT fire a second time!
    fold_clock.set("2026-11-01T06:30:00Z".parse().unwrap());
    let r2 = scheduler.tick_once().await.unwrap();
    assert!(
        r2.committed.is_empty(),
        "DST fold must NOT double-fire at 01:30 EST"
    );

    fold_clock.set("2026-11-01T08:00:00Z".parse().unwrap());
    let r3 = scheduler.tick_once().await.unwrap();
    assert!(r3.committed.is_empty());

    let ticks = CronTick::all().exec(&mut db).await.unwrap();
    assert_eq!(ticks.len(), 1);
}

#[tokio::test]
async fn racing_schedulers_and_commit_cancellation_before_and_after_commit_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("cron_cancel.db");
    let url = format!("sqlite://{}", db_path.display());

    let models_a = with_framework_models(toasty::models!()).unwrap();
    let mut db_a = toasty::Db::builder()
        .models(models_a)
        .connect(&url)
        .await
        .unwrap();
    db_a.push_schema().await.unwrap();

    let models_b = with_framework_models(toasty::models!()).unwrap();
    let db_b = toasty::Db::builder()
        .models(models_b)
        .connect(&url)
        .await
        .unwrap();

    let t0: Timestamp = "2026-06-01T12:00:00Z".parse().unwrap();
    let t1: Timestamp = "2026-06-01T12:01:00Z".parse().unwrap();
    let clock = TestClock::new(t1);
    let reg = registry();

    let schedule = CronSchedule::new(
        "s.atomic",
        ScheduleExpr::every(SignedDuration::from_mins(1)).unwrap(),
        |ts| ScheduledPing {
            scheduled_for: ts.to_string(),
        },
    )
    .missed_policy(MissedTickPolicy::RunLatest);

    let sched_a = CronScheduler::new(
        db_a.clone(),
        clock.clone(),
        reg.clone(),
        vec![schedule.clone()],
        CronConfig {
            owner_id: "node-a".into(),
            ..CronConfig::default()
        },
    )
    .unwrap();
    let sched_b = CronScheduler::new(
        db_b.clone(),
        clock.clone(),
        reg.clone(),
        vec![schedule.clone()],
        CronConfig {
            owner_id: "node-b".into(),
            ..CronConfig::default()
        },
    )
    .unwrap();
    sched_a.seed_cursor("s.atomic", t0).await.unwrap();

    // --- 1. Cancel BEFORE COMMIT dispatch ---
    // Drop the tick future inside `before_commit` hook (all 3 writes executed inside IMMEDIATE tx,
    // `tx.commit()` NOT yet called).
    {
        let cancel_fut = sched_a.commit_single_tick_with_hook(&schedule, t1, t1, |_| async {
            // Returning Err simulates task abort/cancellation prior to `tx.commit()`.
            Err(topcoat::Error::msg("cancelled before COMMIT dispatch"))
        });
        let err = cancel_fut
            .await
            .expect_err("expected pre-commit cancellation");
        assert!(err.to_string().contains("cancelled before COMMIT"));
    }
    // Wait briefly for Toasty's fire-and-forget drop rollback on the connection task.
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Verify full atomic rollback: 0 ticks, 0 outbox jobs, cursor STILL at t0!
    assert_eq!(CronTick::all().exec(&mut db_a).await.unwrap().len(), 0);
    assert_eq!(OutboxEntry::all().exec(&mut db_a).await.unwrap().len(), 0);
    assert_eq!(
        sched_a
            .load_cursor("s.atomic")
            .await
            .unwrap()
            .unwrap()
            .last_scheduled_for_utc,
        Some(t0)
    );

    // --- 2. Cancel AFTER COMMIT dispatch, BEFORE its reply (Toasty connection-task seam!) ---
    // Poll `tx.commit()` ONCE so Toasty synchronously queues `Transaction::Commit` onto the
    // background ConnectionTask `in_tx` channel (`toasty-0.11.0/src/db/connection.rs:68`), then
    // IMMEDIATELY drop the commit future before awaiting the oneshot reply!
    {
        let mut handle = DatabaseHandle::<PrimaryDb>::new(
            db_a.clone(),
            SharedClock(std::sync::Arc::new(clock.clone())),
        );
        let mut tx = handle.begin().await.unwrap();
        let outbox_id = reg
            .enqueue_in(
                &mut tx,
                ScheduledPing {
                    scheduled_for: t1.to_string(),
                },
                Default::default(),
            )
            .await
            .unwrap();
        CronTick::create()
            .tick_key(cron_tick_key("s.atomic", t1))
            .schedule_id("s.atomic".to_owned())
            .scheduled_for_utc(t1)
            .outbox_id(outbox_id)
            .created_at(t1)
            .exec(&mut tx)
            .await
            .unwrap();
        // Advance cursor inside the same atomic 3-part transaction.
        toasty::sql::statement(
            "UPDATE cadre_cron_cursors SET last_scheduled_for_utc = ?1, updated_at = ?1 \
             WHERE schedule_id = ?2",
        )
        .bind(format!("{t1:.9}"))
        .bind("s.atomic")
        .exec(&mut tx)
        .await
        .unwrap();

        // Poll `tx.commit()` exactly once and drop it immediately (cancelling before reply!).
        let commit_fut = tx.commit();
        poll_once_and_drop(commit_fut).await;
    }

    // Give Toasty's ConnectionTask time to process the queued Commit (and trailing no-op Rollback).
    tokio::time::sleep(Duration::from_millis(80)).await;

    // The atomic 3-part transaction committed whole (no half-tick possible!).
    assert_eq!(CronTick::all().exec(&mut db_a).await.unwrap().len(), 1);
    assert_eq!(OutboxEntry::all().exec(&mut db_a).await.unwrap().len(), 1);
    assert_eq!(
        sched_a
            .load_cursor("s.atomic")
            .await
            .unwrap()
            .unwrap()
            .last_scheduled_for_utc,
        Some(t1)
    );

    // Recovery scheduler B (on independent connection) reads durable cursor + unique tick row:
    // - `tick_once()` sees cursor already at t1 -> 0 new ticks!
    // - Even forcing `commit_single_tick` for t1 hits UNIQUE -> `AlreadyCommitted`, 0 duplicate jobs!
    let rec_report = sched_b.tick_once().await.unwrap();
    assert!(rec_report.committed.is_empty());
    let race_outcome = sched_b.commit_single_tick(&schedule, t1, t1).await.unwrap();
    assert_eq!(race_outcome, SingleTickOutcome::AlreadyCommitted);
    assert_eq!(CronTick::all().exec(&mut db_a).await.unwrap().len(), 1);
    assert_eq!(OutboxEntry::all().exec(&mut db_a).await.unwrap().len(), 1);
}

/// Polls `fut` once (enough for `toasty::Transaction::commit` to enqueue `Transaction::Commit`
/// synchronously onto `ConnectionHandle.in_tx`) and drops it immediately without awaiting reply.
async fn poll_once_and_drop<F: Future>(fut: F) {
    struct PollOnce<F>(Option<F>);
    impl<F: Future> Future for PollOnce<F> {
        type Output = ();
        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
            // SAFETY: We only project to `Option<F>`, poll once, then immediately drop it.
            let this = unsafe { self.get_unchecked_mut() };
            if let Some(f) = this.0.as_mut() {
                let pinned = unsafe { Pin::new_unchecked(f) };
                let _ = pinned.poll(cx);
            }
            this.0 = None;
            Poll::Ready(())
        }
    }
    PollOnce(Some(fut)).await;
}

fn every_sec(id: &str, policy: MissedTickPolicy) -> CronSchedule {
    CronSchedule::new(
        id.to_owned(),
        ScheduleExpr::every(SignedDuration::from_secs(1)).unwrap(),
        |ts| ScheduledPing {
            scheduled_for: ts.to_string(),
        },
    )
    .missed_policy(policy)
}

#[tokio::test]
async fn outage_exceeding_100k_intervals_runlatest_and_catchup_are_exact() {
    let db = fresh_memory_db().await;
    let start: Timestamp = "2026-06-01T00:00:00Z".parse().unwrap();
    let clock = TestClock::new(start);
    let at = |k: i64| start.checked_add(SignedDuration::from_secs(k)).unwrap();

    let latest = CronScheduler::new(
        db.clone(),
        clock.clone(),
        registry(),
        vec![every_sec("big.latest", MissedTickPolicy::RunLatest)],
        CronConfig::default(),
    )
    .unwrap();
    let catchup = CronScheduler::new(
        db.clone(),
        clock.clone(),
        registry(),
        vec![every_sec(
            "big.catchup",
            MissedTickPolicy::CatchUp {
                max: NonZeroU32::new(2).unwrap(),
            },
        )],
        CronConfig::default(),
    )
    .unwrap();
    latest.seed_cursor("big.latest", start).await.unwrap();
    catchup.seed_cursor("big.catchup", start).await.unwrap();

    clock.advance(SignedDuration::from_secs(100_005));

    let r = latest.tick_once().await.unwrap();
    assert_eq!(r.committed.len(), 1);
    assert_eq!(r.committed[0].1, at(100_005));
    assert_eq!(r.skipped_count, 100_004);

    let r = catchup.tick_once().await.unwrap();
    let got: Vec<_> = r.committed.iter().map(|c| c.1).collect();
    assert_eq!(got, vec![at(100_004), at(100_005)]);
    assert_eq!(r.skipped_count, 100_003);
}

#[tokio::test]
async fn stale_scheduler_below_advanced_cursor_is_already_committed_and_seed_resets_backward() {
    let mut db = fresh_memory_db().await;
    let t0: Timestamp = "2026-06-01T12:00:00Z".parse().unwrap();
    let clock = TestClock::new(t0);
    let schedule = CronSchedule::new(
        "s.stale",
        ScheduleExpr::every(SignedDuration::from_mins(1)).unwrap(),
        |ts| ScheduledPing {
            scheduled_for: ts.to_string(),
        },
    );
    let mk = |owner: &str| {
        CronScheduler::new(
            db.clone(),
            clock.clone(),
            registry(),
            vec![schedule.clone()],
            CronConfig {
                owner_id: owner.into(),
                ..CronConfig::default()
            },
        )
        .unwrap()
    };
    let stale = mk("node-stale");
    let peer = mk("node-peer");

    let t2 = t0.checked_add(SignedDuration::from_mins(2)).unwrap();
    peer.seed_cursor("s.stale", t2).await.unwrap();
    let lost = stale
        .advance_cursor_skip("s.stale", t2, t0)
        .await
        .unwrap_err();
    assert!(lost.is::<cadre_jobs::LeaseLost>());
    let before = peer.load_cursor("s.stale").await.unwrap().unwrap();

    for target in [t0.checked_add(SignedDuration::from_mins(1)).unwrap(), t2] {
        let out = stale
            .commit_single_tick(&schedule, target, clock.now_utc())
            .await
            .unwrap();
        assert_eq!(out, SingleTickOutcome::AlreadyCommitted);
    }
    let after = peer.load_cursor("s.stale").await.unwrap().unwrap();
    assert_eq!(after.last_scheduled_for_utc, Some(t2));
    assert_eq!(after.lease_owner.as_deref(), Some("node-peer"));
    assert_eq!(after.lease_until, before.lease_until);
    assert!(CronTick::all().exec(&mut db).await.unwrap().is_empty());
    assert!(OutboxEntry::all().exec(&mut db).await.unwrap().is_empty());

    // seed_cursor overwrites directly, even backward.
    peer.seed_cursor("s.stale", t0).await.unwrap();
    assert_eq!(
        peer.load_cursor("s.stale")
            .await
            .unwrap()
            .unwrap()
            .last_scheduled_for_utc,
        Some(t0)
    );
}

#[test]
fn zero_interval_every_errors_without_panic_and_default_owner_ids_differ() {
    let bad = ScheduleExpr::Every {
        interval: SignedDuration::ZERO,
        anchor_utc: Timestamp::UNIX_EPOCH,
    };
    let now: Timestamp = "2026-06-01T12:00:00Z".parse().unwrap();
    assert!(
        bad.due_instants_between(Timestamp::UNIX_EPOCH, now)
            .is_err()
    );
    assert_ne!(
        CronConfig::default().owner_id,
        CronConfig::default().owner_id
    );
}

#[tokio::test]
async fn flash_purge_schedule_enqueues_on_default_queue_and_keeps_unexpired_rows() {
    use cadre_data::{DEFAULT_QUEUE, FlashEntry, OutboxState};
    use cadre_jobs::{
        CancellationToken, CronScheduleBuilder, ProcessOutcome, PurgeExpiredFlash, WorkerConfig,
        WorkerPool,
    };

    let mut db = fresh_memory_db().await;
    let start: Timestamp = "2026-06-01T12:00:00Z".parse().unwrap();
    let clock = TestClock::new(start);
    let interval = SignedDuration::from_secs(60);
    let tick = start.checked_add(interval).unwrap();
    for (nonce, expires_at) in [
        ("expired", tick),
        (
            "unexpired",
            tick.checked_add(SignedDuration::from_nanos(1)).unwrap(),
        ),
    ] {
        FlashEntry::create()
            .nonce_hash(nonce.to_owned())
            .recipient_hash("guest".to_owned())
            .destination("/".to_owned())
            .payload_json("{}".to_owned())
            .created_at(start)
            .expires_at(expires_at)
            .exec(&mut db)
            .await
            .unwrap();
    }

    let (schedules, registry) = CronScheduleBuilder::new()
        .flash_purge(ScheduleExpr::every(interval).unwrap())
        .build_with_registry(JobRegistry::builder())
        .unwrap();
    let schedule_id = schedules[0].id().to_owned();
    let scheduler = CronScheduler::new(
        db.clone(),
        clock.clone(),
        registry.clone(),
        schedules,
        CronConfig::default(),
    )
    .unwrap();
    scheduler.seed_cursor(&schedule_id, start).await.unwrap();

    let pool =
        WorkerPool::new(db.clone(), clock.clone(), registry, WorkerConfig::default()).unwrap();
    assert!(matches!(
        pool.process_one(CancellationToken::new()).await.unwrap(),
        ProcessOutcome::Idle
    ));
    clock.advance(interval);

    let report = scheduler.tick_once().await.unwrap();
    let [(id, scheduled_for, outbox_id)] = report.committed.as_slice() else {
        panic!("expected one flash purge tick, got {report:?}");
    };
    assert_eq!(id, &schedule_id);
    assert_eq!(*scheduled_for, tick);

    pool.process_one(CancellationToken::new()).await.unwrap();
    let rows = OutboxEntry::all().exec(&mut db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, *outbox_id);
    assert_eq!(rows[0].queue, DEFAULT_QUEUE);
    assert_eq!(rows[0].job_name, PurgeExpiredFlash::NAME);
    assert_eq!(rows[0].state, OutboxState::Done);

    let remaining = FlashEntry::all().exec(&mut db).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].nonce_hash, "unexpired");
}

#[tokio::test]
async fn idempotency_purge_cron_runs_on_default_queue() {
    use cadre_data::{DEFAULT_QUEUE, IdempotencyEntry, OutboxState};
    use cadre_jobs::{
        CancellationToken, CronScheduleBuilder, PurgeExpiredIdempotency, WorkerConfig, WorkerPool,
    };

    let mut db = fresh_memory_db().await;
    let start: Timestamp = "2026-06-01T12:00:00Z".parse().unwrap();
    let clock = TestClock::new(start);
    let interval = SignedDuration::from_secs(60);
    for (key, expires_at) in [
        ("expired", start.checked_add(interval).unwrap()),
        ("live", start.checked_add(interval * 2).unwrap()),
    ] {
        IdempotencyEntry::create()
            .scope_key(key)
            .request_hash("test")
            .response_json("{}")
            .created_at(start)
            .expires_at(expires_at)
            .exec(&mut db)
            .await
            .unwrap();
    }

    let builder = CronScheduleBuilder::new();
    assert!(!builder.has_idempotency_purge());
    let builder = builder.idempotency_purge(ScheduleExpr::every(interval).unwrap());
    assert!(builder.has_idempotency_purge());
    let (schedules, registry) = builder.build_with_registry(JobRegistry::builder()).unwrap();
    let scheduler = CronScheduler::new(
        db.clone(),
        clock.clone(),
        registry.clone(),
        schedules,
        CronConfig::default(),
    )
    .unwrap();
    scheduler
        .seed_cursor(PurgeExpiredIdempotency::NAME, start)
        .await
        .unwrap();
    clock.advance(interval);
    assert_eq!(scheduler.tick_once().await.unwrap().committed.len(), 1);
    let pool = WorkerPool::new(db.clone(), clock, registry, WorkerConfig::default()).unwrap();
    pool.process_one(CancellationToken::new()).await.unwrap();

    let rows = OutboxEntry::all().exec(&mut db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].job_name, PurgeExpiredIdempotency::NAME);
    assert_eq!(rows[0].queue, DEFAULT_QUEUE);
    assert_eq!(rows[0].state, OutboxState::Done);
    let remaining = IdempotencyEntry::all().exec(&mut db).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].scope_key, "live");
}

#[tokio::test]
async fn ten_year_calendar_outage_counts_ticks_in_bounded_time() {
    let start: Timestamp = "2010-01-01T00:00:00Z".parse().unwrap();
    let end: Timestamp = "2020-01-01T00:00:00Z".parse().unwrap();
    let days = end.duration_since(start).as_secs() as usize / 86400;
    let clock = TestClock::new(end);
    for (expr, count) in [
        (
            ScheduleExpr::daily_at(12, 0, 0, "America/New_York").unwrap(),
            days,
        ),
        (ScheduleExpr::cron("* * * * *", "UTC").unwrap(), days * 1440),
    ] {
        for policy in [MissedTickPolicy::RunLatest, MissedTickPolicy::Skip] {
            let schedule = CronSchedule::new("outage", expr.clone(), |t| ScheduledPing {
                scheduled_for: t.to_string(),
            })
            .missed_policy(policy);
            let scheduler = CronScheduler::new(
                fresh_memory_db().await,
                clock.clone(),
                registry(),
                vec![schedule],
                CronConfig::default(),
            )
            .unwrap();
            scheduler.seed_cursor("outage", start).await.unwrap();
            let begin = std::time::Instant::now();
            let report = scheduler.tick_once().await.unwrap();
            assert!(begin.elapsed() < Duration::from_millis(50));
            assert_eq!(report.skipped_count + report.committed.len(), count);
            assert_eq!(
                report.committed.len(),
                usize::from(policy == MissedTickPolicy::RunLatest)
            );
        }
    }
}

#[tokio::test]
async fn scheduler_and_worker_reject_zero_poll_intervals() {
    let config = CronConfig {
        poll_interval: Duration::ZERO,
        ..CronConfig::default()
    };
    assert!(
        CronScheduler::new(
            fresh_memory_db().await,
            TestClock::new(Timestamp::UNIX_EPOCH),
            registry(),
            vec![],
            config
        )
        .is_err()
    );
    let config = cadre_jobs::WorkerConfig {
        poll_interval: Duration::ZERO,
        ..Default::default()
    };
    assert!(config.validate().is_err());
}

#[tokio::test]
async fn latest_calendar_summary_matches_distinct_scheduled_instants() {
    for (spec, start, end) in [
        (
            "*/15 1-3 * * *",
            "2026-03-08T05:01:00Z",
            "2026-03-08T07:00:00Z",
        ),
        (
            "*/15 1-3 * * *",
            "2026-10-31T23:00:00Z",
            "2026-11-01T06:35:00Z",
        ),
        (
            "30 12 1,29 2,3 5",
            "2023-02-01T17:00:00Z",
            "2024-03-31T04:30:00Z",
        ),
    ] {
        let start = start.parse().unwrap();
        let end = end.parse().unwrap();
        let expr = ScheduleExpr::cron(spec, "America/New_York").unwrap();
        let expected = expr.due_instants_between(start, end).unwrap();
        let schedule = CronSchedule::new("latest", expr, |t| ScheduledPing {
            scheduled_for: t.to_string(),
        });
        let scheduler = CronScheduler::new(
            fresh_memory_db().await,
            TestClock::new(end),
            registry(),
            vec![schedule],
            CronConfig::default(),
        )
        .unwrap();
        scheduler.seed_cursor("latest", start).await.unwrap();
        let report = scheduler.tick_once().await.unwrap();
        assert_eq!(report.committed[0].1, *expected.last().unwrap());
        assert_eq!(report.skipped_count + 1, expected.len());
    }
}
