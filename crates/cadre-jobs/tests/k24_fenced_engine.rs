//! K24 fenced claim engine, pre-send deadline guard, idempotency replay, diagnostic redaction,
//! registered-only enqueue, and sealed `JobAuth` (Service + Delegated) integration tests.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use cadre_auth::{
    AuthBackend, BearerHash, BearerRecord, Decision, NewSession, RotateOutcome, SessionRecord,
    rules::{Action, AllowJobs, Check, MemberOf, ScopedResource, Write},
};
use cadre_core::{Clock, TestClock};
use cadre_data::{
    DatabaseHandle, OutboxEntry, OutboxState, PrimaryDb, SharedClock, with_framework_models,
};
use cadre_jobs::{
    ActorId, BackoffPolicy, ClaimOutcome, DefaultQueue, DelegatedAuthBackend, DelegatedGrant,
    Delivery, FailOutcome, FencedOutcome, Job, JobAuthKind, JobCx, JobEnqueueOptions, JobError,
    JobRegistry, OutboxEngine, ProcessOutcome, WorkerConfig, WorkerPool,
};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use topcoat::{Error, Result, session::TokenHash};

async fn fresh_db() -> toasty::Db {
    let models = with_framework_models(toasty::models!()).expect("framework models");
    let db = toasty::Db::builder()
        .models(models)
        .connect("sqlite::memory:")
        .await
        .expect("connect sqlite");
    db.push_schema().await.expect("push schema");
    db
}

fn t0() -> Timestamp {
    "2026-06-01T12:00:00Z".parse().unwrap()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UnregisteredJob {
    note: String,
}

impl Job for UnregisteredJob {
    type Inputs = ();
    const NAME: &'static str = "test.unregistered";
    async fn run(self, _cx: &JobCx, _delivery: Delivery, _: ()) -> Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReceiptJob {
    order_id: u64,
    #[serde(default)]
    fail_mode: String,
}

impl Job for ReceiptJob {
    type Inputs = (
        cadre_jobs::Shared<FakeProvider>,
        cadre_jobs::Shared<TestClock>,
        cadre_jobs::Shared<Arc<Notify>>,
    );
    const NAME: &'static str = "test.receipt";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 3;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(1));

    async fn run(
        self,
        cx: &JobCx,
        delivery: Delivery,
        (provider, clock, started): (FakeProvider, TestClock, Arc<Notify>),
    ) -> Result<()> {
        match self.fail_mode.as_str() {
            "advance_past_deadline_before_send" => {
                // Simulate slow DB loads/token refresh pushing clock past deadline_utc BEFORE send.

                clock.advance(SignedDuration::from_mins(70));
                provider.send(cx, &delivery, self.order_id)
            }
            "advance_past_deadline_after_confirmed_send" => {
                // Send happens strictly before deadline_utc, then clock crosses deadline_utc before ack!
                provider.send(cx, &delivery, self.order_id)?;

                // Advance past deadline_utc (1h), while keeping lease_until (e.g. 2h) still valid!
                clock.advance(SignedDuration::from_mins(70));
                Ok(())
            }
            "wait_for_fence_loss_before_send" => {
                delivery.ensure_before_deadline(cx)?;
                // Expire the lease while leaving the one-hour delivery deadline open.
                clock.advance(SignedDuration::from_secs(30));
                tokio::time::timeout(Duration::from_secs(5), async {
                    while delivery.ensure_before_deadline(cx).is_ok() {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect("pre-send guard did not observe fence loss from renewal");

                let err = provider.send(cx, &delivery, self.order_id).unwrap_err();
                let fence_error = err.downcast_ref::<JobError>().unwrap();
                assert_eq!(fence_error.reason(), "lease_fence_lost");
                assert!(!fence_error.is_terminal());

                clock.advance(SignedDuration::from_hours(1));
                let expired = delivery.ensure_before_deadline(cx).unwrap_err();
                let deadline_error = expired.downcast_ref::<JobError>().unwrap();
                assert_eq!(deadline_error.reason(), "idempotency_window_expired");
                assert!(deadline_error.is_terminal());
                Err(err)
            }
            "wait_for_cutoff" => {
                started.notify_one();
                std::future::pending().await
            }
            "fail_with_secret" => Err(Error::msg(
                r#"upstream 500 Authorization: Bearer top_secret_bearer_xyz api_key=key_999
                   https://svc:superpass99@mail.example.test/send?sig=deadbeef
                   password: spaced_password token = equals_token
                   {"user":"bob","password":"compact_password"} "token": "json_token"
                   Authorization:Bearer compact_bearer"#,
            )),
            "terminal_error" => Err(JobError::dead_letter("permanent_invalid_recipient").into()),
            _ => provider.send(cx, &delivery, self.order_id),
        }
    }
}

#[derive(Clone, Default)]
struct FakeProvider {
    unique_keys: Arc<Mutex<HashSet<String>>>,
    call_count: Arc<AtomicUsize>,
}

impl FakeProvider {
    fn send(&self, cx: &JobCx, delivery: &Delivery, _order_id: u64) -> Result<()> {
        // Final pre-send deadline guard right at provider boundary!
        delivery.ensure_before_deadline(cx)?;
        self.call_count.fetch_add(1, Ordering::SeqCst);
        self.unique_keys
            .lock()
            .unwrap()
            .insert(delivery.idempotency_key());
        Ok(())
    }

    fn calls(&self) -> usize {
        self.call_count.load(Ordering::SeqCst)
    }

    fn unique_effects(&self) -> usize {
        self.unique_keys.lock().unwrap().len()
    }
}

#[tokio::test]
async fn requeue_dead_limits_matching_jobs_in_id_order() -> Result<()> {
    let mut db = fresh_db().await;
    for name in [UnregisteredJob::NAME, ReceiptJob::NAME, ReceiptJob::NAME] {
        OutboxEntry::create()
            .queue("default")
            .state(OutboxState::Dead)
            .job_name(name)
            .job_version(1)
            .payload_json("{}")
            .auth_kind("service")
            .generation(5)
            .attempt(3)
            .max_attempts(3)
            .run_at(t0())
            .created_at(t0())
            .exec(&mut db)
            .await?;
    }

    let filter = cadre_jobs::DeadFilter {
        job_name: Some(ReceiptJob::NAME.to_owned()),
        limit: 1.try_into()?,
    };
    let report = cadre_jobs::requeue_dead(&mut db, filter, t0()).await?;
    assert_eq!(report.requeued, 1);
    let rows = OutboxEntry::all()
        .order_by(OutboxEntry::fields().id().asc())
        .exec(&mut db)
        .await?;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].state, OutboxState::Dead);
    assert_eq!(rows[1].state, OutboxState::Ready);
    assert_eq!(rows[2].state, OutboxState::Dead);
    Ok(())
}

#[tokio::test]
async fn unregistered_job_fails_in_tx_and_options_enforce_max_age_and_rollback() {
    let mut db = fresh_db().await;
    let clock = TestClock::new(t0());
    let provider = FakeProvider::default();
    let registry = JobRegistry::builder()
        .register_on::<DefaultQueue, ReceiptJob>()
        .with_service(provider)
        .with_service(clock.clone())
        .with_service(Arc::new(Notify::new()))
        .build()
        .unwrap();

    let mut handle =
        DatabaseHandle::<PrimaryDb>::new(db.clone(), SharedClock(Arc::new(clock.clone())));
    // 1. Unregistered job fails inside tx and leaves zero rows.
    {
        let mut tx = handle.begin().await.unwrap();
        let err = registry
            .enqueue_in(
                &mut tx,
                UnregisteredJob { note: "bad".into() },
                JobEnqueueOptions::default(),
            )
            .await
            .expect_err("unregistered job must fail inside business tx");
        assert!(err.to_string().contains("not registered"), "{err}");
        tx.rollback().await.unwrap();
    }
    let rows = OutboxEntry::all().exec(&mut db).await.unwrap();
    assert!(rows.is_empty());

    // 2. Lengthening MAX_AGE fails inside tx; shortening succeeds; rollback leaves zero rows.
    {
        let mut tx = handle.begin().await.unwrap();
        let err = registry
            .enqueue_in(
                &mut tx,
                ReceiptJob {
                    order_id: 1,
                    fail_mode: String::new(),
                },
                JobEnqueueOptions::default().max_age(SignedDuration::from_hours(2)),
            )
            .await
            .expect_err("cannot lengthen Job::MAX_AGE");
        assert!(err.to_string().contains("cannot lengthen"), "{err}");

        // Shortening MAX_AGE succeeds, but rolling back leaves zero rows!
        let _id = registry
            .enqueue_in(
                &mut tx,
                ReceiptJob {
                    order_id: 1,
                    fail_mode: String::new(),
                },
                JobEnqueueOptions::default().max_age(SignedDuration::from_mins(30)),
            )
            .await
            .unwrap();
        tx.rollback().await.unwrap();
    }
    let rows = OutboxEntry::all().exec(&mut db).await.unwrap();
    assert!(
        rows.is_empty(),
        "rolled-back tx must leave zero outbox rows"
    );
}

#[tokio::test]
async fn lease_expiry_without_reclaim_rejects_all_five_worker_transitions() {
    let mut db = fresh_db().await;
    let clock = TestClock::new(t0());
    let registry = JobRegistry::builder()
        .register_on::<DefaultQueue, ReceiptJob>()
        .with_service(FakeProvider::default())
        .with_service(clock.clone())
        .with_service(Arc::new(Notify::new()))
        .build()
        .unwrap();
    let engine = OutboxEngine::new(db.clone(), clock.clone());

    // Enqueue 5 jobs, claim each (gen 1, lease = 30s), advance clock 30s WITHOUT reclaiming,
    // and verify every single worker transition (renew, ack, retry, dead_letter_exhausted,
    // dead_letter_terminal) matches 0 rows (FenceLost).
    let lease = SignedDuration::from_secs(30);
    let mut ids = Vec::new();
    for i in 0..5 {
        let mut handle =
            DatabaseHandle::<PrimaryDb>::new(db.clone(), SharedClock(Arc::new(clock.clone())));
        let mut tx = handle.begin().await.unwrap();
        let id = registry
            .enqueue_in(
                &mut tx,
                ReceiptJob {
                    order_id: i,
                    fail_mode: String::new(),
                },
                JobEnqueueOptions::default().max_attempts(1),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        ids.push(id);
    }

    clock.advance_monotonic(Duration::from_secs(3));
    let mut claimed = Vec::new();
    for _ in 0..5 {
        let ClaimOutcome::Claimed(job) = engine.claim_next("default", lease).await.unwrap() else {
            panic!("expected claimed job");
        };
        assert_eq!(job.generation, 1);
        assert_eq!(job.attempt, 1);
        assert_eq!(
            (job.claimed_at, job.claimed_monotonic),
            (clock.now_utc(), clock.monotonic())
        );
        claimed.push(*job);
    }

    clock.advance_monotonic(Duration::from_secs(2));
    assert_eq!(
        engine.renew(claimed[0].id, 1, lease).await.unwrap(),
        FencedOutcome::Applied((clock.now_utc(), clock.monotonic()))
    );

    // Expire leases WITHOUT any peer reclaiming them (`now == lease_until`).
    clock.advance(lease);
    let next_run = clock
        .now_utc()
        .checked_add(SignedDuration::from_secs(5))
        .unwrap();

    // Transition 5: renew -> FenceLost
    assert_eq!(
        engine.renew(claimed[0].id, 1, lease).await.unwrap(),
        FencedOutcome::FenceLost
    );
    // Transition 6: ack -> FenceLost
    assert_eq!(
        engine.ack(claimed[1].id, 1).await.unwrap(),
        FencedOutcome::FenceLost
    );
    // Transition 7: retry -> FenceLost
    assert_eq!(
        engine
            .retry(claimed[2].id, 1, next_run, "err")
            .await
            .unwrap(),
        FencedOutcome::FenceLost
    );
    // Transition 8: dead-letter (exhausted/deadline) -> FenceLost
    assert_eq!(
        engine
            .dead_letter_exhausted_or_past_deadline(claimed[3].id, 1, next_run, "err")
            .await
            .unwrap(),
        FencedOutcome::FenceLost
    );
    // Transition 9: dead-letter (fenced terminal) -> FenceLost
    assert_eq!(
        engine
            .dead_letter_terminal(claimed[4].id, 1, "err")
            .await
            .unwrap(),
        FencedOutcome::FenceLost
    );

    // Every row remained untouched (`running`, `generation = 1`).
    for id in ids {
        let row = OutboxEntry::filter(OutboxEntry::fields().id().eq(id))
            .exec(&mut db)
            .await
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(row.state, OutboxState::Running);
        assert_eq!(row.generation, 1);
    }
}

#[tokio::test]
async fn exhausted_expired_lease_goes_straight_to_dead_at_claim() {
    let mut db = fresh_db().await;
    let clock = TestClock::new(t0());
    let provider = FakeProvider::default();
    let registry = JobRegistry::builder()
        .register_on::<DefaultQueue, ReceiptJob>()
        .with_service(provider.clone())
        .with_service(clock.clone())
        .with_service(Arc::new(Notify::new()))
        .build()
        .unwrap();
    let engine = OutboxEngine::new(db.clone(), clock.clone());
    let lease = SignedDuration::from_secs(30);

    // max_attempts = 2
    let mut handle =
        DatabaseHandle::<PrimaryDb>::new(db.clone(), SharedClock(Arc::new(clock.clone())));
    let mut tx = handle.begin().await.unwrap();
    let id = registry
        .enqueue_in(
            &mut tx,
            ReceiptJob {
                order_id: 99,
                fail_mode: String::new(),
            },
            JobEnqueueOptions::default().max_attempts(2),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    // Claim attempt 1 (gen 1), then let lease expire -> Transition 3 reclaims to attempt 2 (gen 2).
    let ClaimOutcome::Claimed(c1) = engine.claim_next("default", lease).await.unwrap() else {
        panic!("expected first claim");
    };
    assert_eq!(c1.attempt, 1);
    assert_eq!(c1.generation, 1);

    clock.advance(lease);
    let ClaimOutcome::Claimed(c2) = engine.claim_next("default", lease).await.unwrap() else {
        panic!("expected reclaim for attempt 2");
    };
    assert_eq!(c2.attempt, 2);
    assert_eq!(c2.generation, 2);

    // Stale worker 1 holding gen 1 cannot ack even while gen 2 has a valid lease!
    assert_eq!(engine.ack(id, 1).await.unwrap(), FencedOutcome::FenceLost);

    // Attempt 2 also crashes and its lease expires (attempt == max_attempts == 2).
    // Next claim MUST execute Transition 4 -> dead directly (never dispatched to worker!).
    clock.advance(lease);
    let outcome = engine.claim_next("default", lease).await.unwrap();
    assert!(
        matches!(
            outcome,
            ClaimOutcome::DeadLetteredAtClaim {
                id: dead_id,
                generation: 3,
                ..
            } if dead_id == id
        ),
        "expected DeadLetteredAtClaim gen=3, got {outcome:?}"
    );
    assert_eq!(provider.calls(), 0);

    let row = OutboxEntry::filter(OutboxEntry::fields().id().eq(id))
        .exec(&mut db)
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(row.state, OutboxState::Dead);
    assert_eq!(row.generation, 3);
}

#[tokio::test]
async fn all_three_deadline_utc_boundary_paths_and_retry_two_sided_check() {
    let mut db = fresh_db().await;
    let clock = TestClock::new(t0());
    let provider = FakeProvider::default();
    let registry = JobRegistry::builder()
        .register_on::<DefaultQueue, ReceiptJob>()
        .with_service(provider.clone())
        .with_service(clock.clone())
        .with_service(Arc::new(Notify::new()))
        .build()
        .unwrap();

    // Lease of 2 hours > MAX_AGE of 1 hour so we can test (b) and (c) under a VALID lease!
    let pool = WorkerPool::new(
        db.clone(),
        clock.clone(),
        registry.clone(),
        WorkerConfig {
            lease_duration: SignedDuration::from_hours(2),
            renew_interval: Duration::from_secs(600),
            backoff: BackoffPolicy::fixed(SignedDuration::from_mins(10)),
            ..WorkerConfig::default()
        },
    )
    .unwrap();

    let mut handle =
        DatabaseHandle::<PrimaryDb>::new(db.clone(), SharedClock(Arc::new(clock.clone())));
    // --- Path (a): ready row at now >= deadline_utc goes straight to dead with ZERO sends ---
    let id_a = {
        let mut tx = handle.begin().await.unwrap();
        let id = registry
            .enqueue_in(
                &mut tx,
                ReceiptJob {
                    order_id: 1,
                    fail_mode: String::new(),
                },
                JobEnqueueOptions::default(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    };
    clock.advance(SignedDuration::from_hours(1)); // now == deadline_utc
    let out_a = pool.process_one(CancellationToken::new()).await.unwrap();
    assert_eq!(out_a, ProcessOutcome::DeadLetteredAtClaim { id: id_a });
    assert_eq!(provider.calls(), 0);

    // --- Path (b): valid lease crosses deadline_utc before provider call -> fenced terminal dead ---
    let id_b = {
        let mut tx = handle.begin().await.unwrap();
        let id = registry
            .enqueue_in(
                &mut tx,
                ReceiptJob {
                    order_id: 2,
                    fail_mode: "advance_past_deadline_before_send".into(),
                },
                JobEnqueueOptions::default(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    };
    let out_b = pool.process_one(CancellationToken::new()).await.unwrap();
    assert_eq!(out_b, ProcessOutcome::DeadLettered { id: id_b });
    assert_eq!(
        provider.calls(),
        0,
        "pre-send deadline guard must emit zero sends"
    );
    let row_b = OutboxEntry::filter(OutboxEntry::fields().id().eq(id_b))
        .exec(&mut db)
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(row_b.state, OutboxState::Dead);
    assert_eq!(row_b.attempt, 1, "still had attempts remaining (1 of 3)");
    assert!(
        row_b
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("idempotency_window_expired")
    );

    // --- Path (c): send confirmed at now < deadline_utc, clock crosses deadline_utc before ack
    //               while lease_until > now -> ack STILL transitions to done! ---
    let id_c = {
        let mut tx = handle.begin().await.unwrap();
        let id = registry
            .enqueue_in(
                &mut tx,
                ReceiptJob {
                    order_id: 3,
                    fail_mode: "advance_past_deadline_after_confirmed_send".into(),
                },
                JobEnqueueOptions::default(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    };
    let out_c = pool.process_one(CancellationToken::new()).await.unwrap();
    assert_eq!(out_c, ProcessOutcome::Acked { id: id_c });
    assert_eq!(provider.calls(), 1);
    assert_eq!(provider.unique_effects(), 1);
    let row_c = OutboxEntry::filter(OutboxEntry::fields().id().eq(id_c))
        .exec(&mut db)
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(row_c.state, OutboxState::Done);

    // --- Retry checks BOTH `now < deadline_utc` AND `next_run_at < deadline_utc` ---
    let engine = pool.engine();
    // Case 1: now < deadline_utc, but next_run_at >= deadline_utc -> retry rejected, dead-lettered!
    let id_r1 = {
        let mut tx = handle.begin().await.unwrap();
        let id = registry
            .enqueue_in(
                &mut tx,
                ReceiptJob {
                    order_id: 4,
                    fail_mode: String::new(),
                },
                JobEnqueueOptions::default().max_age(SignedDuration::from_mins(5)),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    };
    let ClaimOutcome::Claimed(c_r1) = engine
        .claim_next("default", SignedDuration::from_mins(30))
        .await
        .unwrap()
    else {
        panic!("expected claim");
    };
    // Backoff of 10 mins lands past the 5-min deadline_utc -> Transition 8 dead-letters!
    assert_eq!(
        engine
            .fail_retryable(
                c_r1.id,
                c_r1.generation,
                SignedDuration::from_mins(10),
                "transient"
            )
            .await
            .unwrap(),
        FailOutcome::DeadLettered
    );
    let row_r1 = OutboxEntry::filter(OutboxEntry::fields().id().eq(id_r1))
        .exec(&mut db)
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(row_r1.state, OutboxState::Dead);

    // Case 2: now >= deadline_utc, even if next_run_at < deadline_utc -> retry rejected!
    let id_r2 = {
        let mut tx = handle.begin().await.unwrap();
        let id = registry
            .enqueue_in(
                &mut tx,
                ReceiptJob {
                    order_id: 5,
                    fail_mode: String::new(),
                },
                JobEnqueueOptions::default().max_age(SignedDuration::from_mins(5)),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    };
    let ClaimOutcome::Claimed(c_r2) = engine
        .claim_next("default", SignedDuration::from_mins(30))
        .await
        .unwrap()
    else {
        panic!("expected claim");
    };
    let earlier_than_deadline = clock.now_utc();
    clock.advance(SignedDuration::from_mins(6)); // now > deadline_utc, lease still valid (30m)
    assert_eq!(
        engine
            .retry(c_r2.id, c_r2.generation, earlier_than_deadline, "err")
            .await
            .unwrap(),
        FencedOutcome::FenceLost,
        "retry must fail when now >= deadline_utc even if next_run_at < deadline_utc"
    );
    assert_eq!(
        engine
            .dead_letter_exhausted_or_past_deadline(
                c_r2.id,
                c_r2.generation,
                earlier_than_deadline,
                "err"
            )
            .await
            .unwrap(),
        FencedOutcome::Applied(())
    );
    let row_r2 = OutboxEntry::filter(OutboxEntry::fields().id().eq(id_r2))
        .exec(&mut db)
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(row_r2.state, OutboxState::Dead);
}

#[tokio::test]
async fn crash_after_send_replays_idempotently_and_redacts_secrets_in_diagnostics() {
    let mut db = fresh_db().await;
    let clock = TestClock::new(t0());
    let provider = FakeProvider::default();
    let registry = JobRegistry::builder()
        .register_on::<DefaultQueue, ReceiptJob>()
        .with_service(provider.clone())
        .with_service(clock.clone())
        .with_service(Arc::new(Notify::new()))
        .build()
        .unwrap();
    let engine = OutboxEngine::new(db.clone(), clock.clone());
    let lease = SignedDuration::from_secs(30);

    let mut handle =
        DatabaseHandle::<PrimaryDb>::new(db.clone(), SharedClock(Arc::new(clock.clone())));
    // 1. Crash after external send, before ack -> reclaim + idempotent replay -> 1 unique effect.
    let job_id = {
        let mut tx = handle.begin().await.unwrap();
        let id = registry
            .enqueue_in(
                &mut tx,
                ReceiptJob {
                    order_id: 77,
                    fail_mode: String::new(),
                },
                JobEnqueueOptions::default(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    };

    // Worker 1 claims (gen 1) and sends externally, then crashes without calling ack.
    let ClaimOutcome::Claimed(c1) = engine.claim_next("default", lease).await.unwrap() else {
        panic!("expected claim");
    };
    let d1 = c1.delivery();
    // Simulate Worker 1 calling provider directly before crashing.
    provider
        .unique_keys
        .lock()
        .unwrap()
        .insert(d1.idempotency_key());
    provider.call_count.fetch_add(1, Ordering::SeqCst);

    // Lease expires; Worker 2 reclaims and runs normally via WorkerPool -> deduplicates!
    clock.advance(lease);
    let pool = WorkerPool::new(
        db.clone(),
        clock.clone(),
        registry.clone(),
        WorkerConfig {
            lease_duration: lease,
            renew_interval: Duration::from_secs(10),
            backoff: BackoffPolicy::fixed(SignedDuration::from_secs(5)),
            ..WorkerConfig::default()
        },
    )
    .unwrap();
    let res = pool.process_one(CancellationToken::new()).await.unwrap();
    assert_eq!(res, ProcessOutcome::Acked { id: job_id });
    assert_eq!(
        provider.calls(),
        2,
        "two attempts reached provider boundary"
    );
    assert_eq!(
        provider.unique_effects(),
        1,
        "stable Delivery::idempotency_key deduplicated to exactly 1 effect"
    );
    // Late ack from Worker 1 (gen 1) is rejected by the fence.
    assert_eq!(
        engine.ack(job_id, 1).await.unwrap(),
        FencedOutcome::FenceLost
    );

    // 2. Failure diagnostic containing secrets is redacted before storing in `cadre_outbox.last_error`.
    let secret_id = {
        let mut tx = handle.begin().await.unwrap();
        let id = registry
            .enqueue_in(
                &mut tx,
                ReceiptJob {
                    order_id: 88,
                    fail_mode: "fail_with_secret".into(),
                },
                JobEnqueueOptions::default().max_attempts(1),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    };
    let out = pool.process_one(CancellationToken::new()).await.unwrap();
    assert_eq!(out, ProcessOutcome::DeadLettered { id: secret_id });
    let row = OutboxEntry::filter(OutboxEntry::fields().id().eq(secret_id))
        .exec(&mut db)
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    let diag = row.last_error.expect("last_error persisted");
    assert!(!diag.contains("top_secret_bearer_xyz"), "{diag}");
    assert!(!diag.contains("key_999"), "{diag}");
    assert!(!diag.contains("superpass99"), "{diag}");
    assert!(!diag.contains("deadbeef"), "{diag}");
    for (secret, redacted) in [
        ("spaced_password", "password: [REDACTED]"),
        ("equals_token", "token = [REDACTED]"),
        (
            "compact_password",
            r#"{"user":"bob","password":"[REDACTED]"}"#,
        ),
        ("json_token", r#""token": "[REDACTED]""#),
        ("compact_bearer", "Authorization:[REDACTED]"),
    ] {
        assert!(!diag.contains(secret), "{diag}");
        assert!(diag.contains(redacted), "{diag}");
    }
}

#[tokio::test]
async fn handler_panic_stops_renewal_and_preserves_the_worker() {
    #[derive(Serialize, Deserialize)]
    struct PanicJob;

    impl Job for PanicJob {
        type Inputs = ();
        const NAME: &'static str = "test.panic";
        const MAX_AGE: Option<SignedDuration> = None;

        async fn run(self, _cx: &JobCx, _delivery: Delivery, _: ()) -> Result<()> {
            panic!("provider crashed with token=panic_secret");
        }
    }

    let mut db = fresh_db().await;
    let clock = TestClock::new(t0());
    let worker_clock: Arc<dyn Clock> = Arc::new(clock.clone());
    let provider = FakeProvider::default();
    let registry = JobRegistry::builder()
        .register_on::<DefaultQueue, PanicJob>()
        .register_on::<DefaultQueue, ReceiptJob>()
        .with_service(provider.clone())
        .with_service(clock.clone())
        .with_service(Arc::new(Notify::new()))
        .build()
        .unwrap();
    let mut handle = DatabaseHandle::<PrimaryDb>::new(db.clone(), SharedClock(Arc::new(clock)));
    let mut tx = handle.begin().await.unwrap();
    let panic_id = registry
        .enqueue_in(
            &mut tx,
            PanicJob,
            JobEnqueueOptions::default().max_attempts(1),
        )
        .await
        .unwrap();
    let follow_up = registry
        .enqueue_in(
            &mut tx,
            ReceiptJob {
                order_id: 1,
                fail_mode: String::new(),
            },
            JobEnqueueOptions::default(),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let stop = CancellationToken::new();
    let worker_stop = stop.clone();
    let pool = WorkerPool::from_shared_clock(
        db.clone(),
        Arc::clone(&worker_clock),
        registry,
        WorkerConfig {
            concurrency: 1,
            renew_interval: Duration::from_secs(10),
            ..WorkerConfig::default()
        },
    )
    .unwrap();
    let mut worker =
        tokio::spawn(async move { pool.run(worker_stop, CancellationToken::new()).await });
    tokio::time::timeout(Duration::from_secs(3), async {
        tokio::select! {
            result = &mut worker => panic!("worker exited before the follow-up completed: {result:?}"),
            () = async {
                loop {
                    let row = OutboxEntry::filter(OutboxEntry::fields().id().eq(follow_up))
                        .get(&mut db)
                        .await
                        .unwrap();
                    if row.state == OutboxState::Done {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            } => {}
        }
        stop.cancel();
        worker.await.unwrap().unwrap();
    })
    .await
    .expect("the sole worker must finish the follow-up and stop");

    // A detached renewer would still hold the clock until its first renewal tick.
    assert_eq!(Arc::strong_count(&worker_clock), 1);
    assert_eq!(provider.calls(), 1);
    let row = OutboxEntry::filter(OutboxEntry::fields().id().eq(panic_id))
        .get(&mut db)
        .await
        .unwrap();
    assert_eq!(row.state, OutboxState::Dead);
    assert!(row.lease_until.is_none());
    let diagnostic = row.last_error.expect("panic diagnostic persisted");
    assert!(
        diagnostic.contains("panicked: provider crashed"),
        "{diagnostic}"
    );
    assert!(diagnostic.contains("token=[REDACTED]"), "{diagnostic}");
    assert!(!diagnostic.contains("panic_secret"), "{diagnostic}");
}

#[tokio::test]
async fn renewal_fence_loss_aborts_provider_send() {
    let db = fresh_db().await;
    let clock = TestClock::new(t0());
    let provider = FakeProvider::default();
    let registry = JobRegistry::builder()
        .register_on::<DefaultQueue, ReceiptJob>()
        .with_service(provider.clone())
        .with_service(clock.clone())
        .with_service(Arc::new(Notify::new()))
        .build()
        .unwrap();
    let mut handle =
        DatabaseHandle::<PrimaryDb>::new(db.clone(), SharedClock(Arc::new(clock.clone())));
    let mut tx = handle.begin().await.unwrap();
    let id = registry
        .enqueue_in(
            &mut tx,
            ReceiptJob {
                order_id: 1,
                fail_mode: "wait_for_fence_loss_before_send".into(),
            },
            JobEnqueueOptions::default(),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let pool = WorkerPool::new(
        db,
        clock,
        registry,
        WorkerConfig {
            lease_duration: SignedDuration::from_secs(30),
            renew_interval: Duration::from_millis(5),
            ..WorkerConfig::default()
        },
    )
    .unwrap();
    let outcome = pool.process_one(CancellationToken::new()).await.unwrap();
    assert_eq!(outcome, ProcessOutcome::FenceLost { id });
    assert_eq!(provider.calls(), 0);
}

#[tokio::test]
async fn cutoff_interrupts_claim_and_renew_waiting_for_db() {
    let db = fresh_db().await;
    let clock = TestClock::new(t0());
    let started = Arc::new(Notify::new());
    let registry = JobRegistry::builder()
        .register_on::<DefaultQueue, ReceiptJob>()
        .with_service(FakeProvider::default())
        .with_service(Arc::clone(&started))
        .with_service(clock.clone())
        .build()
        .unwrap();
    let pool = WorkerPool::new(
        db.clone(),
        clock.clone(),
        registry.clone(),
        WorkerConfig {
            concurrency: 1,
            renew_interval: Duration::from_millis(10),
            ..WorkerConfig::default()
        },
    )
    .unwrap();

    let mut handle =
        DatabaseHandle::<PrimaryDb>::new(db.clone(), SharedClock(Arc::new(clock.clone())));
    // Holding the only in-memory SQLite connection stalls a claim before SQL can run.
    let mut tx = handle.begin().await.unwrap();
    let cutoff = CancellationToken::new();
    let run = pool.run(CancellationToken::new(), cutoff.clone());
    tokio::pin!(run);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut run)
            .await
            .is_err()
    );
    cutoff.cancel();
    tokio::time::timeout(Duration::from_secs(2), &mut run)
        .await
        .expect("cutoff must interrupt the blocked claim")
        .unwrap();

    let id = registry
        .enqueue_in(
            &mut tx,
            ReceiptJob {
                order_id: 1,
                fail_mode: "wait_for_cutoff".into(),
            },
            JobEnqueueOptions::default(),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let cutoff = CancellationToken::new();
    let run_job = pool.process_one(cutoff.clone());
    tokio::pin!(run_job);
    tokio::select! {
        () = tokio::time::sleep(Duration::from_secs(2)) => panic!("worker did not start"),
        result = &mut run_job => panic!("worker exited before cutoff: {result:?}"),
        () = started.notified() => {}
    }

    // Block the renewer's next transaction while the handler is still running.
    let tx = handle.begin().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    cutoff.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(2), &mut run_job)
        .await
        .expect("cutoff must interrupt the blocked renewal")
        .unwrap();
    assert_eq!(outcome, ProcessOutcome::CancelledAtCutoff { id });
    tx.rollback().await.unwrap();
}

// --- Sealed JobAuth (Service vs Delegated) tests ---

#[derive(Debug, Clone)]
struct TestUser {
    id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TestRole {
    Admin,
    Staff,
}

#[derive(Debug, Clone)]
struct TestRecord {
    tenant: u64,
}

impl ScopedResource for TestRecord {
    type Backend = MemAuthBackend;
    fn tenant(&self) -> &u64 {
        &self.tenant
    }
}
#[derive(Clone, Copy)]
struct Seat {
    tenant: u64,
    user: u64,
    role: TestRole,
}
impl MemberOf<TestUser, u64> for Seat {
    fn tenant_for(&self, user: &TestUser) -> Option<&u64> {
        (user.id == self.user).then_some(&self.tenant)
    }
}
#[derive(Clone, Default)]
struct MemAuthBackend {
    users: Arc<Mutex<HashMap<u64, TestUser>>>,
    roles: Arc<Mutex<HashMap<(u64, u64), TestRole>>>, // (tenant, user_id) -> role
}

impl AuthBackend for MemAuthBackend {
    type User = TestUser;
    type TenantId = u64;
    type Membership = Seat;
    type BearerGrant = ();
    type SessionMeta = ();

    async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<TestUser>>> {
        Ok(None)
    }
    async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<TestUser, (), u64>>> {
        Ok(None)
    }
    async fn load_membership(&self, tid: &u64, user: &TestUser) -> Result<Option<Seat>> {
        Ok(self
            .roles
            .lock()
            .unwrap()
            .get(&(*tid, user.id))
            .map(|&role| Seat {
                tenant: *tid,
                user: user.id,
                role,
            }))
    }
    async fn create_session(&self, _: NewSession<'_, TestUser, ()>) -> Result<()> {
        Ok(())
    }
    async fn rotate_session(
        &self,
        _: &TokenHash,
        _: NewSession<'_, TestUser, ()>,
        _: Timestamp,
    ) -> Result<RotateOutcome> {
        Ok(RotateOutcome::StaleOrRevoked)
    }
    async fn revoke_session(&self, _: &TokenHash, _: Timestamp) -> Result<bool> {
        Ok(false)
    }
}

impl DelegatedAuthBackend<MemAuthBackend> for MemAuthBackend {
    async fn load_delegated_actor(
        &self,
        actor_id: &ActorId,
    ) -> Result<Option<DelegatedGrant<MemAuthBackend>>> {
        let Ok(id) = actor_id.as_str().parse::<u64>() else {
            return Ok(None);
        };
        Ok(self
            .users
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
            .map(|user| DelegatedGrant { user, grant: None }))
    }

    async fn load_delegated_membership(
        &self,
        tenant_id: &u64,
        user: &TestUser,
    ) -> Result<Option<Seat>> {
        Ok(self
            .roles
            .lock()
            .unwrap()
            .get(&(*tenant_id, user.id))
            .map(|&role| Seat {
                tenant: *tenant_id,
                user: user.id,
                role,
            }))
    }
}

#[derive(Debug, Clone, Copy)]
struct ArchiveRecord;

impl Action for ArchiveRecord {
    type On = Write<TestRecord, AllowJobs>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.is_delegated_user() && cx.member.role == TestRole::Admin)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DelegatedSqlJob;

impl Job for DelegatedSqlJob {
    type Inputs = cadre_jobs::Delegated<MemAuthBackend>;
    const NAME: &'static str = "test.delegated_sql";

    async fn run(self, cx: &JobCx, _delivery: Delivery, auth: Self::Inputs) -> Result<()> {
        let record = TestRecord { tenant: 1 };
        let proof = auth.authorize_action(ArchiveRecord, &record).await?;
        let mut db = cx.db();
        let mut tx = db.begin().await?;
        let changed = cadre_data::sql(
            &proof,
            "UPDATE delegated_records SET archived = 1 WHERE org_id = {tenant}",
        )
        .exec(&mut tx)
        .await?;
        assert_eq!(changed, 1);
        tx.commit().await?;
        Ok(())
    }
}

#[tokio::test]
async fn delegated_write_proof_executes_tenant_sql_in_job_tx() {
    let mut db = fresh_db().await;
    toasty::sql::statement(
        "CREATE TABLE delegated_records (org_id INTEGER PRIMARY KEY, archived INTEGER NOT NULL)",
    )
    .exec(&mut db)
    .await
    .unwrap();
    toasty::sql::statement("INSERT INTO delegated_records VALUES (1, 0), (2, 0)")
        .exec(&mut db)
        .await
        .unwrap();

    let clock = TestClock::new(t0());
    let auth = MemAuthBackend::default();
    auth.users.lock().unwrap().insert(10, TestUser { id: 10 });
    auth.roles.lock().unwrap().insert((1, 10), TestRole::Admin);
    let registry = JobRegistry::builder()
        .register_on::<DefaultQueue, DelegatedSqlJob>()
        .with_delegated_auth::<MemAuthBackend, _>(auth)
        .build()
        .unwrap();
    let mut handle =
        DatabaseHandle::<PrimaryDb>::new(db.clone(), SharedClock(Arc::new(clock.clone())));
    let mut tx = handle.begin().await.unwrap();
    let id = registry
        .enqueue_in(
            &mut tx,
            DelegatedSqlJob,
            JobEnqueueOptions::default().delegated(ActorId::new("10")),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let pool = WorkerPool::new(db.clone(), clock, registry, WorkerConfig::default()).unwrap();
    assert_eq!(
        pool.process_one(CancellationToken::new()).await.unwrap(),
        ProcessOutcome::Acked { id }
    );
    let rows = toasty::sql::query(
        "SELECT org_id FROM delegated_records WHERE (org_id = 1 AND archived = 1) OR (org_id = 2 AND archived = 0)",
    )
    .exec(&mut db)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DelegatedArchiveJob {
    record_tenant: u64,
}

impl Job for DelegatedArchiveJob {
    type Inputs = (
        cadre_jobs::Shared<Arc<AtomicUsize>>,
        cadre_jobs::Delegated<MemAuthBackend>,
    );
    const NAME: &'static str = "test.delegated_archive";
    const MAX_ATTEMPTS: u32 = 3;

    async fn run(
        self,
        _: &JobCx,
        _delivery: Delivery,
        (executed, auth): (Arc<AtomicUsize>, cadre_jobs::Delegated<MemAuthBackend>),
    ) -> Result<()> {
        let record = TestRecord {
            tenant: self.record_tenant,
        };
        let proof = auth.authorize_action(ArchiveRecord, &record).await?;
        assert_eq!(proof.tenant_id(), Some(&self.record_tenant));
        executed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ServiceCheckJob;

impl Job for ServiceCheckJob {
    type Inputs = ();
    const NAME: &'static str = "test.service_check";
    async fn run(self, cx: &JobCx, _delivery: Delivery, _: ()) -> Result<()> {
        assert_eq!(cx.auth().kind(), JobAuthKind::Service);
        Ok(())
    }
}

#[tokio::test]
async fn jobcx_service_and_delegated_authority_reloads_fresh_grants() {
    let mut db = fresh_db().await;
    let clock = TestClock::new(t0());
    let auth = MemAuthBackend::default();
    auth.users.lock().unwrap().insert(10, TestUser { id: 10 });
    auth.roles.lock().unwrap().insert((1, 10), TestRole::Admin); // Admin in tenant 1 ONLY

    let executed = Arc::new(AtomicUsize::new(0));
    let registry = JobRegistry::builder()
        .register_on::<DefaultQueue, ServiceCheckJob>()
        .register_on::<DefaultQueue, DelegatedArchiveJob>()
        .with_delegated_auth::<MemAuthBackend, _>(auth.clone())
        .with_service(executed.clone())
        .build()
        .unwrap();

    let pool = WorkerPool::new(
        db.clone(),
        clock.clone(),
        registry.clone(),
        WorkerConfig::default(),
    )
    .unwrap();

    let mut handle =
        DatabaseHandle::<PrimaryDb>::new(db.clone(), SharedClock(Arc::new(clock.clone())));
    // 1. Service job sees JobAuthKind::Service.
    let sid = {
        let mut tx = handle.begin().await.unwrap();
        let id = registry
            .enqueue_in(&mut tx, ServiceCheckJob, JobEnqueueOptions::default())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    };
    assert_eq!(
        pool.process_one(CancellationToken::new()).await.unwrap(),
        ProcessOutcome::Acked { id: sid }
    );

    // 2. Reject new service enqueues, and fail closed for pre-existing rows.
    let mut tx = handle.begin().await.unwrap();
    let error = registry
        .enqueue_in(
            &mut tx,
            DelegatedArchiveJob { record_tenant: 1 },
            JobEnqueueOptions::default(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("delegated_authority_required"));
    tx.commit().await.unwrap();
    assert_eq!(OutboxEntry::all().exec(&mut db).await.unwrap().len(), 1);
    let bad_svc = legacy_service_row(&mut db, DelegatedArchiveJob { record_tenant: 1 })
        .await
        .id;
    assert_eq!(
        pool.process_one(CancellationToken::new()).await.unwrap(),
        ProcessOutcome::DeadLettered { id: bad_svc }
    );

    // 3. Delegated job for Admin in tenant 1 on tenant 1 record -> succeeds!
    let ok_id = {
        let mut tx = handle.begin().await.unwrap();
        let id = registry
            .enqueue_in(
                &mut tx,
                DelegatedArchiveJob { record_tenant: 1 },
                JobEnqueueOptions::default().delegated(ActorId::new("10")),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    };
    assert_eq!(
        pool.process_one(CancellationToken::new()).await.unwrap(),
        ProcessOutcome::Acked { id: ok_id }
    );

    // 4. Delegated job for Admin in tenant 1 targeting tenant 2 record -> dead-letters (Hide)!
    let cross_tenant_id = {
        let mut tx = handle.begin().await.unwrap();
        let id = registry
            .enqueue_in(
                &mut tx,
                DelegatedArchiveJob { record_tenant: 2 },
                JobEnqueueOptions::default().delegated(ActorId::new("10")),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    };
    assert_eq!(
        pool.process_one(CancellationToken::new()).await.unwrap(),
        ProcessOutcome::DeadLettered {
            id: cross_tenant_id
        }
    );

    // 5. Enqueue while Admin, then demote actor 10 -> Staff before worker runs -> fresh reload
    //    rejects and dead-letters immediately!
    let demoted_id = {
        let mut tx = handle.begin().await.unwrap();
        let id = registry
            .enqueue_in(
                &mut tx,
                DelegatedArchiveJob { record_tenant: 1 },
                JobEnqueueOptions::default().delegated(ActorId::new("10")),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    };
    auth.roles.lock().unwrap().insert((1, 10), TestRole::Staff);
    assert_eq!(
        pool.process_one(CancellationToken::new()).await.unwrap(),
        ProcessOutcome::DeadLettered { id: demoted_id }
    );
}

struct AnalyticsDb;

impl cadre_data::Database for AnalyticsDb {
    const NAME: &'static str = "analytics";
}

#[derive(Serialize, Deserialize)]
struct RecordAnalytics;

impl Job for RecordAnalytics {
    type Inputs = (DatabaseHandle<AnalyticsDb>, DatabaseHandle<AnalyticsDb>);
    const NAME: &'static str = "test.record_analytics";

    async fn run(
        self,
        _: &JobCx,
        _delivery: Delivery,
        (mut db, mut peer): Self::Inputs,
    ) -> Result<()> {
        assert!(db.raw().is_err());
        let mut tx = db.begin().await?;
        assert!(peer.begin_read().await.is_err());
        assert!(
            toasty::sql::query("SELECT 1")
                .exec(&mut peer)
                .await
                .is_err()
        );
        assert_eq!(tx.now_utc(), t0());
        toasty::sql::statement("INSERT INTO visits (id) VALUES (7)")
            .exec(&mut tx)
            .await?;
        tx.commit().await?;

        let mut tx = peer.begin().await?;
        let rows = toasty::sql::query("SELECT id FROM visits WHERE id = 7")
            .exec(&mut tx)
            .await?;
        assert_eq!(rows.len(), 1);
        toasty::sql::statement("INSERT INTO visits (id) VALUES (8)")
            .exec(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[tokio::test]
async fn worker_reads_and_writes_the_registered_secondary_database() {
    for explicit_map in [false, true] {
        let main = fresh_db().await;
        let mut analytics = toasty::Db::builder()
            .models(toasty::ModelSet::new())
            .connect("sqlite::memory:")
            .await
            .unwrap();
        toasty::sql::statement("CREATE TABLE visits (id INTEGER PRIMARY KEY)")
            .exec(&mut analytics)
            .await
            .unwrap();

        let clock = TestClock::new(t0());
        let registry = JobRegistry::builder().register_on::<DefaultQueue, RecordAnalytics>();
        let registry = if explicit_map {
            registry.with_databases(
                cadre_data::DatabaseMap::new(main.clone())
                    .with_database::<AnalyticsDb>(analytics.clone()),
            )
        } else {
            registry.with_database::<AnalyticsDb>(analytics.clone())
        }
        .build()
        .unwrap();

        let mut handle =
            DatabaseHandle::<PrimaryDb>::new(main.clone(), SharedClock(Arc::new(clock.clone())));
        let mut tx = handle.begin().await.unwrap();
        let id = registry
            .enqueue_in(&mut tx, RecordAnalytics, JobEnqueueOptions::default())
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let pool = WorkerPool::new(main, clock, registry, WorkerConfig::default()).unwrap();
        assert_eq!(
            pool.process_one(CancellationToken::new()).await.unwrap(),
            ProcessOutcome::Acked { id }
        );
        assert_eq!(
            toasty::sql::query("SELECT id FROM visits WHERE id IN (7, 8)")
                .exec(&mut analytics)
                .await
                .unwrap()
                .len(),
            2
        );
    }
}

// Simulate an older producer that persisted service authority without checking job inputs.
async fn legacy_service_row<J: Job>(db: &mut toasty::Db, job: J) -> OutboxEntry {
    OutboxEntry::create()
        .queue("default")
        .state(OutboxState::Ready)
        .job_name(J::NAME)
        .job_version(i64::from(J::VERSION))
        .payload_json(serde_json::to_string(&job).unwrap())
        .auth_kind("service")
        .generation(0)
        .attempt(1)
        .max_attempts(i64::from(J::MAX_ATTEMPTS))
        .run_at(t0())
        .created_at(t0())
        .exec(db)
        .await
        .unwrap()
}

#[derive(Serialize, Deserialize)]
struct CountRuns;

impl Job for CountRuns {
    type Inputs = (
        cadre_jobs::Shared<Arc<AtomicUsize>>,
        ((), (cadre_jobs::Delegated<MemAuthBackend>,)),
    );
    const NAME: &'static str = "test.count_runs";

    async fn run(
        self,
        _: &JobCx,
        _: Delivery,
        (calls, _): <Self::Inputs as cadre_jobs::JobInputs>::Values,
    ) -> Result<()> {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn nested_delegation_checked_at_cron_enqueue_and_before_user_code() -> Result<()> {
    use cadre_jobs::{CronConfig, CronSchedule, CronScheduler, ScheduleExpr};

    let mut db = fresh_db().await;
    let clock = TestClock::new(t0());
    let calls = Arc::new(AtomicUsize::new(0));
    let registry = JobRegistry::builder()
        .register_on::<DefaultQueue, CountRuns>()
        .with_service(calls.clone())
        .with_delegated_auth::<MemAuthBackend, _>(MemAuthBackend::default())
        .build()?;
    let pool = WorkerPool::new(
        db.clone(),
        clock.clone(),
        registry.clone(),
        WorkerConfig::default(),
    )?;

    let legacy = legacy_service_row(&mut db, CountRuns).await;
    assert_eq!(
        pool.process_one(CancellationToken::new()).await?,
        ProcessOutcome::DeadLettered { id: legacy.id }
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let dead = OutboxEntry::all().exec(&mut db).await?.remove(0);
    assert_eq!(dead.state, OutboxState::Dead);
    assert!(
        dead.last_error
            .unwrap()
            .contains("delegated_authority_required")
    );

    let schedule = CronSchedule::new_with_options(
        "count",
        ScheduleExpr::every(SignedDuration::from_mins(1))?,
        |ts| {
            let options = JobEnqueueOptions::default();
            if ts == t0() + SignedDuration::from_mins(1) {
                (CountRuns, options)
            } else {
                (CountRuns, options.delegated(ActorId::new("10")))
            }
        },
    );
    let scheduler = CronScheduler::new(
        db.clone(),
        clock.clone(),
        registry,
        vec![schedule],
        CronConfig::default(),
    )?;
    scheduler.seed_cursor("count", t0()).await?;
    clock.advance(SignedDuration::from_mins(1));
    let error = scheduler.tick_once().await.unwrap_err().to_string();
    assert!(error.contains("delegated_authority_required"), "{error}");
    assert_eq!(OutboxEntry::all().exec(&mut db).await?.len(), 1);
    assert!(cadre_data::CronTick::all().exec(&mut db).await?.is_empty());

    clock.advance(SignedDuration::from_mins(1));
    let report = scheduler.tick_once().await?;
    assert_eq!(report.committed.len(), 1);
    assert_eq!(
        pool.process_one(CancellationToken::new()).await?,
        ProcessOutcome::Acked {
            id: report.committed[0].2
        }
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}
