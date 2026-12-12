use std::{
    io,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use cadre::define::Job as _;
use cadre::{
    CancellationToken, DefaultQueue, Profile, PurgeExpiredFlash, PurgeExpiredIdempotency, Queue,
    Runtime, RuntimeBuilder, ScheduleExpr, TestClock, WorkerConfig,
    data::{FlashEntry, OutboxEntry, OutboxState},
    db, enqueue_in,
    jiff::{SignedDuration, Timestamp},
    jobs::ProcessOutcome,
    prelude::*,
    toasty::Db as RawDb,
    topcoat::{
        context::context,
        router::{Body, Listener, StatusCode, request::Request},
    },
    with_framework_models,
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
    sync::{Notify, mpsc, oneshot},
    time::timeout,
};

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

async fn fixture_db() -> RawDb {
    let db = RawDb::builder()
        .models(with_framework_models(cadre::toasty::models!()).unwrap())
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db.push_schema().await.unwrap();
    db
}

struct MailQueue;

impl Queue for MailQueue {
    type Db = PrimaryDb;

    const NAME: &'static str = "mail";
}

#[derive(Default)]
struct Activity {
    http_calls: AtomicUsize,
    default_calls: AtomicUsize,
    mail_calls: AtomicUsize,
    default_started: Notify,
    mail_started: Notify,
    default_release: Notify,
    mail_release: Notify,
}

#[derive(Serialize, Deserialize)]
struct RecordDefault {
    wait: bool,
}

impl define::Job for RecordDefault {
    type Inputs = cadre::Service<Arc<Activity>>;
    const NAME: &'static str = "test.record_default";

    async fn run(self, _: &JobCx, _: Delivery, activity: Self::Inputs) -> Result<()> {
        activity.default_calls.fetch_add(1, Ordering::SeqCst);
        activity.default_started.notify_one();
        if self.wait {
            activity.default_release.notified().await;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct RecordMail {
    wait: bool,
}

impl define::Job for RecordMail {
    type Inputs = cadre::Service<Arc<Activity>>;
    const NAME: &'static str = "test.record_mail";

    async fn run(self, _: &JobCx, _: Delivery, activity: Self::Inputs) -> Result<()> {
        activity.mail_calls.fetch_add(1, Ordering::SeqCst);
        activity.mail_started.notify_one();
        if self.wait {
            activity.mail_release.notified().await;
        }
        Ok(())
    }
}

async fn enqueue_from_http(cx: &Cx) -> Result<&'static str> {
    let activity = context::<Arc<Activity>>(cx);
    activity.http_calls.fetch_add(1, Ordering::SeqCst);
    let mut db = db(cx)?;
    let mut tx = db.begin().await?;
    enqueue_in(
        cx,
        &mut tx,
        RecordDefault { wait: false },
        Default::default(),
    )
    .await?;
    tx.commit().await?;
    Ok("queued")
}

#[tokio::test]
async fn http_and_jobs_share_the_service_and_registry() {
    let activity = Arc::new(Activity::default());
    let app = Runtime::builder(fixture_db().await, Profile::Test)
        .service(activity.clone())
        .queue::<DefaultQueue>()
        .jobs(|jobs| jobs.register_on::<DefaultQueue, RecordDefault>())
        .mount(
            Scope::root()
                .lit("enqueue")
                .get()
                .route(enqueue_from_http)
                .format(Format::Html),
        )
        .build_or_panic();

    let response = app
        .router()
        .handle(
            Request::builder()
                .uri("/enqueue")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let processed = app
        .worker_pool_for::<DefaultQueue>()
        .unwrap()
        .process_one(CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(processed, ProcessOutcome::Acked { .. }));
    assert_eq!(activity.http_calls.load(Ordering::SeqCst), 1);
    assert_eq!(activity.default_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn duplicate_services_and_queue_names_fail_startup() {
    struct AlsoMail;
    impl Queue for AlsoMail {
        type Db = PrimaryDb;

        const NAME: &'static str = MailQueue::NAME;
    }

    let errors = Runtime::builder(fixture_db().await, Profile::Test)
        .service(1_u32)
        .service(2_u32)
        .queue::<MailQueue>()
        .queue::<AlsoMail>()
        .build()
        .unwrap_err();
    assert!(
        errors
            .errors()
            .iter()
            .any(|e| e.contains("duplicate application service") && e.contains("u32"))
    );
    assert!(
        errors
            .errors()
            .iter()
            .any(|e| e.contains("duplicate queue name") && e.contains("mail"))
    );
}

#[tokio::test]
async fn registered_jobs_require_an_explicit_queue() {
    let errors = Runtime::builder(fixture_db().await, Profile::Test)
        .queue::<DefaultQueue>()
        .jobs(|jobs| jobs.register_on::<MailQueue, RecordMail>())
        .build()
        .unwrap_err();
    assert!(
        errors
            .errors()
            .iter()
            .any(|e| e.contains(RecordMail::NAME) && e.contains("undeclared queue `mail`"))
    );
}

fn with_two_queues(db: RawDb, activity: Arc<Activity>) -> RuntimeBuilder {
    Runtime::builder(db, Profile::Test)
        .service(activity)
        .queue::<DefaultQueue>()
        .queue_with::<MailQueue>(WorkerConfig {
            concurrency: 1,
            ..WorkerConfig::default()
        })
        .jobs(|jobs| {
            jobs.register_on::<DefaultQueue, RecordDefault>()
                .register_on::<MailQueue, RecordMail>()
        })
}

async fn enqueue<J: define::Job>(app: &Runtime, job: J) -> cadre::JobId {
    let mut db = app.db();
    let mut tx = db.begin().await.unwrap();
    let id = app
        .jobs()
        .enqueue_in(&mut tx, job, Default::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id
}

#[tokio::test]
async fn typed_pools_claim_only_their_own_queue() {
    let activity = Arc::new(Activity::default());
    let app = with_two_queues(fixture_db().await, activity.clone()).build_or_panic();
    let default_id = enqueue(&app, RecordDefault { wait: false }).await;
    let mail_id = enqueue(&app, RecordMail { wait: false }).await;

    assert_eq!(app.queue_names(), [DefaultQueue::NAME, MailQueue::NAME]);
    assert!(app.worker_pool("missing").is_none());
    let default = app.worker_pool(DefaultQueue::NAME).unwrap();
    assert_eq!(
        default.process_one(CancellationToken::new()).await.unwrap(),
        ProcessOutcome::Acked { id: default_id }
    );
    assert_eq!(
        default.process_one(CancellationToken::new()).await.unwrap(),
        ProcessOutcome::Idle
    );
    assert_eq!(activity.mail_calls.load(Ordering::SeqCst), 0);

    let mail = app.worker_pool_for::<MailQueue>().unwrap();
    assert_eq!(
        mail.process_one(CancellationToken::new()).await.unwrap(),
        ProcessOutcome::Acked { id: mail_id }
    );
    assert_eq!(activity.default_calls.load(Ordering::SeqCst), 1);
    assert_eq!(activity.mail_calls.load(Ordering::SeqCst), 1);
}

struct DuplexListener(mpsc::Receiver<DuplexStream>);

impl Listener for DuplexListener {
    type Io = DuplexStream;

    async fn accept(&mut self) -> io::Result<(Self::Io, Option<SocketAddr>)> {
        self.0
            .recv()
            .await
            .map(|stream| (stream, None))
            .ok_or_else(|| io::ErrorKind::BrokenPipe.into())
    }
}

async fn ready_request(connections: &mpsc::Sender<DuplexStream>) -> String {
    let (mut client, server) = duplex(4096);
    connections.send(server).await.unwrap();
    client
        .write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test]
async fn serve_until_drains_both_worker_pools() {
    let activity = Arc::new(Activity::default());
    let mut db = fixture_db().await;
    let app = with_two_queues(db.clone(), activity.clone())
        .mount(
            Scope::root()
                .lit("readyz")
                .get()
                .route(cadre::readyz)
                .format(Format::Json),
        )
        .drain_timeout(TEST_TIMEOUT)
        .build_or_panic();
    let default_id = enqueue(&app, RecordDefault { wait: true }).await;
    let mail_id = enqueue(&app, RecordMail { wait: true }).await;
    let handle = app.supervisor_handle();
    let (connections, incoming) = mpsc::channel(1);
    let (signal, shutdown) = oneshot::channel();
    let serving = tokio::spawn(app.serve_until(DuplexListener(incoming), async {
        shutdown.await.unwrap();
    }));

    timeout(TEST_TIMEOUT, async {
        let response = ready_request(&connections).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        tokio::join!(
            activity.default_started.notified(),
            activity.mail_started.notified()
        );
        signal.send(()).unwrap();
        handle.drain_token().cancelled().await;
        assert!(handle.is_draining());
        assert!(!serving.is_finished());
        activity.default_release.notify_one();
        activity.mail_release.notify_one();

        let report = serving.await.unwrap().unwrap();
        assert_eq!(report.outcome, cadre::DrainOutcome::Drained);
        assert_eq!(report.failed_background_tasks, 0);
        assert!(report.drained_cleanly());
        assert!(!report.hit_cutoff());
    })
    .await
    .unwrap();

    for id in [default_id, mail_id] {
        let row = OutboxEntry::filter(OutboxEntry::fields().id().eq(id))
            .get(&mut db)
            .await
            .unwrap();
        assert_eq!(row.state, OutboxState::Done);
    }
}

#[tokio::test]
async fn flash_purge_requires_the_default_queue_and_runs_on_the_shared_clock() {
    let mut db = fixture_db().await;
    let start: Timestamp = "2026-06-01T12:00:00Z".parse().unwrap();
    let clock = TestClock::new(start);
    let interval = SignedDuration::from_secs(60);
    let expr = ScheduleExpr::every_from(interval, start).unwrap();

    let no_cron = Runtime::builder(db.clone(), Profile::Test).build_or_panic();
    assert!(no_cron.cron_scheduler().is_none());
    assert!(!no_cron.jobs().is_registered::<PurgeExpiredFlash>());
    let errors = Runtime::builder(db.clone(), Profile::Test)
        .cron(|cron| cron.flash_purge(expr.clone()))
        .build()
        .unwrap_err();
    assert!(
        errors.errors().iter().any(
            |e| e.contains(PurgeExpiredFlash::NAME) && e.contains("undeclared queue `default`")
        )
    );

    let app = Runtime::builder(db.clone(), Profile::Test)
        .cron(|cron| cron.flash_purge(expr))
        .queue::<DefaultQueue>()
        .clock(clock.clone())
        .build_or_panic();
    assert!(app.jobs().is_registered::<PurgeExpiredFlash>());
    let scheduler = app.cron_scheduler().unwrap();
    scheduler
        .seed_cursor(PurgeExpiredFlash::NAME, start)
        .await
        .unwrap();

    for (nonce, expiry) in [
        ("expired", start + interval),
        ("fresh", start + interval * 2),
    ] {
        FlashEntry::create()
            .nonce_hash(nonce)
            .recipient_hash("recipient")
            .destination("/")
            .payload_json("{}")
            .expires_at(expiry)
            .created_at(start)
            .exec(&mut db)
            .await
            .unwrap();
    }

    assert!(scheduler.tick_once().await.unwrap().committed.is_empty());
    clock.advance(interval);
    assert_eq!(app.clock().now_utc(), start + interval);
    let report = scheduler.tick_once().await.unwrap();
    let [(schedule, scheduled_at, id)] = report.committed.as_slice() else {
        panic!("expected one flash purge tick, got {report:?}");
    };
    assert_eq!(schedule, PurgeExpiredFlash::NAME);
    assert_eq!(*scheduled_at, start + interval);
    assert_eq!(
        app.worker_pool_for::<DefaultQueue>()
            .unwrap()
            .process_one(CancellationToken::new())
            .await
            .unwrap(),
        ProcessOutcome::Acked { id: *id }
    );
    let remaining = FlashEntry::all().exec(&mut db).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].nonce_hash, "fresh");
}

#[tokio::test]
async fn idempotency_purge_requires_the_default_queue_and_registers_its_job() {
    let db = fixture_db().await;
    let expr = ScheduleExpr::every(SignedDuration::from_secs(60)).unwrap();
    let errors = Runtime::builder(db.clone(), Profile::Test)
        .cron(|cron| cron.idempotency_purge(expr.clone()))
        .build()
        .unwrap_err();
    assert!(errors.errors().iter().any(|e| {
        e.contains(PurgeExpiredIdempotency::NAME) && e.contains("undeclared queue `default`")
    }));

    let app = Runtime::builder(db, Profile::Test)
        .cron(|cron| cron.idempotency_purge(expr))
        .queue::<DefaultQueue>()
        .build_or_panic();
    assert!(app.jobs().is_registered::<PurgeExpiredIdempotency>());
    assert_eq!(
        app.cron_scheduler().unwrap().schedules()[0].id(),
        PurgeExpiredIdempotency::NAME
    );
}
