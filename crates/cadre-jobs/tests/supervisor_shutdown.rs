//! Coordinated graceful shutdown (`Supervisor`), explicit `/livez` & `/readyz`, tracked idle
//! WebSockets, continuous job lease renewal during drain, and cutoff fence recovery (`docs/5-system.md` §5.5).

use std::{
    collections::HashSet,
    io,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use cadre_core::{Profile, SystemClock};
use cadre_data::{CadreApp, OutboxEntry, OutboxState, Tx, with_framework_models};
use cadre_jobs::{
    CadreAppJobsExt, CronConfig, CronScheduler, Delivery, Job, JobCx, JobEnqueueOptions,
    JobRegistry, Supervisor, SupervisorHandle, WorkerConfig, WorkerPool, livez, readyz,
    tracked_upgrade,
};
use cadre_route::{Mountable, RouteTree, RouterBuilderExt, Scope};
use futures_util::StreamExt;
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
    sync::{Notify, mpsc, oneshot},
};
use topcoat::{
    Result,
    context::{Cx, context},
    router::{
        Body, Listener, Method, RouteFn, RouteFuture, RouterBuilder,
        content::websocket::WebSocketUpgrade,
        request::FromRequest,
        response::{IntoResponse, Response},
    },
};

#[derive(Clone)]
struct AppTestRoutes {
    root: Scope,
    livez: cadre_route::Endpoint<cadre_route::Get>,
    readyz: cadre_route::Endpoint<cadre_route::Get>,
    slow: cadre_route::Endpoint<cadre_route::Get>,
    slow_entered: Arc<Notify>,
    slow_release: Arc<Notify>,
    ws_connected: Arc<Notify>,
}

impl AppTestRoutes {
    fn new(
        slow_entered: Arc<Notify>,
        slow_release: Arc<Notify>,
        ws_connected: Arc<Notify>,
    ) -> Self {
        let root = Scope::root();
        Self {
            livez: root.lit("livez").get(),
            readyz: root.lit("readyz").get(),
            slow: root.lit("slow").get(),
            root,
            slow_entered,
            slow_release,
            ws_connected,
        }
    }
}

impl RouteTree for AppTestRoutes {
    fn root_scope(&self) -> &Scope<()> {
        &self.root
    }
}

async fn slow_handler(cx: &Cx, state: (Arc<Notify>, Arc<Notify>)) -> Result<Response> {
    let (entered, release) = state;
    entered.notify_one();
    release.notified().await;
    "slow-finished".into_response(cx)
}

fn ws_handler(cx: &Cx, body: Body) -> RouteFuture<'_> {
    Box::pin(async move {
        let connected = Arc::clone(context::<Arc<Notify>>(cx));
        let upgrade = WebSocketUpgrade::from_request(cx, body).await?;
        tracked_upgrade(cx, upgrade, move |mut socket| async move {
            connected.notify_one();
            // Idle socket waiting purely on `recv()` — TrackedWebSocket must close cleanly on drain!
            while let Some(Ok(_msg)) = socket.recv().await {}
        })
    })
}

impl Mountable for AppTestRoutes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        use cadre_forms::BindingFormatExt;
        builder
            .mount(self.livez.route(livez).format(cadre_core::Format::Json))
            .mount(self.readyz.route(readyz).format(cadre_core::Format::Json))
            .mount(
                self.slow
                    .route_with((self.slow_entered, self.slow_release), slow_handler)
                    .format(cadre_core::Format::Html),
            )
            .route(
                RouteFn::new(Method::GET, "/ws", ws_handler)
                    .with(self.ws_connected)
                    .with(cadre_core::Format::Html),
            )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DrainTestJob {
    kind: String, // "finish_in_drain" | "hang_past_cutoff" | "should_not_claim"
}

#[derive(Clone, Default)]
struct JobSignals {
    finish_job_started: Arc<Notify>,
    hang_job_started: Arc<Notify>,
    finish_job_release: Arc<Notify>,
    hang_job_allow_finish: Arc<std::sync::atomic::AtomicBool>,
    effects: Arc<Mutex<HashSet<String>>>,
    should_not_claim_runs: Arc<AtomicUsize>,
}

impl Job for DrainTestJob {
    const NAME: &'static str = "test.drain_job";
    const MAX_ATTEMPTS: u32 = 3;

    async fn run(self, cx: &JobCx, delivery: Delivery) -> Result<()> {
        let sig = cx.service::<JobSignals>()?;
        match self.kind.as_str() {
            "finish_in_drain" => {
                sig.finish_job_started.notify_one();
                // Wait until test confirms shutdown started AND lease renewed at least once!
                sig.finish_job_release.notified().await;
                sig.effects
                    .lock()
                    .unwrap()
                    .insert(delivery.idempotency_key());
                Ok(())
            }
            "hang_past_cutoff" => {
                sig.hang_job_started.notify_one();
                if !sig.hang_job_allow_finish.load(Ordering::SeqCst) {
                    // Hang past drain cutoff so Supervisor cancels us WITHOUT ack!
                    std::future::pending::<()>().await;
                }
                sig.effects
                    .lock()
                    .unwrap()
                    .insert(delivery.idempotency_key());
                Ok(())
            }
            "should_not_claim" => {
                sig.should_not_claim_runs.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

struct DuplexListener(mpsc::Receiver<DuplexStream>);

impl Listener for DuplexListener {
    type Io = DuplexStream;

    async fn accept(&mut self) -> io::Result<(Self::Io, Option<SocketAddr>)> {
        let stream = self
            .0
            .recv()
            .await
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok((stream, None))
    }
}

async fn connect(connections: &mpsc::Sender<DuplexStream>) -> DuplexStream {
    let (client, server) = duplex(4096);
    connections.send(server).await.unwrap();
    client
}

async fn http_get(connections: mpsc::Sender<DuplexStream>, path: &str) -> String {
    let mut stream = connect(&connections).await;
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test]
async fn serving_supervisor_overrides_app_handle_and_joins_cron_before_worker_cutoff() {
    let mut db = toasty::Db::builder()
        .models(with_framework_models(toasty::models!()).unwrap())
        .max_pool_size(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db.push_schema().await.unwrap();

    let signals = JobSignals::default();
    let registry = JobRegistry::builder()
        .register::<DrainTestJob>()
        .with_service(signals.clone())
        .build()
        .unwrap();
    let mut tx = Tx::begin_immediate_detached(&mut db, SystemClock)
        .await
        .unwrap();
    registry
        .enqueue_in(
            &mut tx,
            DrainTestJob {
                kind: "hang_past_cutoff".into(),
            },
            JobEnqueueOptions::default(),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let app_handle = SupervisorHandle::new();
    app_handle.mark_draining();
    let router = CadreApp::new(db.clone(), Profile::Test)
        .without_flash()
        .with_supervisor(app_handle)
        .routes(AppTestRoutes::new(
            Arc::default(),
            Arc::default(),
            Arc::default(),
        ))
        .build_or_panic();
    let cron = CronScheduler::new(
        db.clone(),
        SystemClock,
        registry.clone(),
        vec![],
        CronConfig::default(),
    )
    .unwrap();
    let workers = WorkerPool::new(
        db,
        SystemClock,
        registry,
        WorkerConfig {
            concurrency: 1,
            ..WorkerConfig::default()
        },
    )
    .unwrap();
    let supervisor = Supervisor::new(router)
        .workers(workers)
        .cron(cron)
        .drain(Duration::from_millis(100));
    let (connections, incoming) = mpsc::channel(1);
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let serving = tokio::spawn(supervisor.serve_until(DuplexListener(incoming), async {
        shutdown_rx.await.unwrap()
    }));

    let timeout = Duration::from_secs(5);
    let ready = tokio::time::timeout(timeout, http_get(connections.clone(), "/readyz"))
        .await
        .unwrap();
    assert!(ready.contains("200 OK"), "{ready}");
    tokio::time::timeout(timeout, signals.hang_job_started.notified())
        .await
        .expect("worker should start the job before shutdown");
    shutdown_tx.send(()).unwrap();
    let report = tokio::time::timeout(timeout, serving)
        .await
        .unwrap()
        .expect("cutoff must not poll the completed cron handle again")
        .unwrap();
    assert!(report.hit_cutoff);
}

#[tokio::test]
async fn supervisor_sigterm_drains_http_idle_socket_renews_leases_and_recovers_cutoff_job() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("supervisor.db");
    let models = with_framework_models(toasty::models!()).unwrap();
    let mut db = toasty::Db::builder()
        .models(models)
        // Serialize SQLite transactions on the current-thread test runtime.
        .max_pool_size(1)
        .connect(&format!("sqlite://{}", db_path.display()))
        .await
        .unwrap();
    db.push_schema().await.unwrap();

    let sig = JobSignals::default();
    let registry = JobRegistry::builder()
        .register::<DrainTestJob>()
        .with_service(sig.clone())
        .build()
        .unwrap();

    // Enqueue Job A (finishes inside drain window after lease renewal) and Job B (hangs past cutoff).
    let (job_a_id, job_b_id) = {
        let mut tx = Tx::begin_immediate_detached(&mut db, SystemClock)
            .await
            .unwrap();
        let a = registry
            .enqueue_in(
                &mut tx,
                DrainTestJob {
                    kind: "finish_in_drain".into(),
                },
                JobEnqueueOptions::default(),
            )
            .await
            .unwrap();
        let b = registry
            .enqueue_in(
                &mut tx,
                DrainTestJob {
                    kind: "hang_past_cutoff".into(),
                },
                JobEnqueueOptions::default(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (a, b)
    };

    let slow_entered = Arc::new(Notify::new());
    let slow_release = Arc::new(Notify::new());
    let ws_connected = Arc::new(Notify::new());

    let handle = SupervisorHandle::new();
    let routes = AppTestRoutes::new(
        Arc::clone(&slow_entered),
        Arc::clone(&slow_release),
        Arc::clone(&ws_connected),
    );
    let router = CadreApp::new(db.clone(), Profile::Test)
        .without_flash()
        .with_jobs(registry.clone())
        .with_supervisor(handle.clone())
        .routes(routes)
        .build_or_panic();

    let worker_pool = WorkerPool::new(
        db.clone(),
        SystemClock,
        registry.clone(),
        WorkerConfig {
            concurrency: 2,
            lease_duration: SignedDuration::from_millis(250),
            renew_interval: Duration::from_millis(60),
            poll_interval: Duration::from_millis(15),
            ..WorkerConfig::default()
        },
    )
    .unwrap();

    let (connections, incoming) = mpsc::channel(1);
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    let supervisor_task = tokio::spawn(
        Supervisor::with_handle(router, handle.clone())
            .workers(worker_pool)
            .readiness_grace(Duration::from_millis(120))
            .drain(Duration::from_millis(450))
            .serve_until(DuplexListener(incoming), async move {
                let _ = shutdown_rx.await;
            }),
    );

    // 1. Before shutdown: `/livez` -> 200, `/readyz` -> 200, nosniff header attached.
    let live = http_get(connections.clone(), "/livez").await;
    assert!(live.contains("200 OK"), "{live}");
    assert!(
        live.to_ascii_lowercase()
            .contains("x-content-type-options: nosniff")
    );
    let ready = http_get(connections.clone(), "/readyz").await;
    assert!(ready.contains("200 OK"), "{ready}");

    // 2. Wait for Job A & Job B to be claimed and running.
    sig.finish_job_started.notified().await;
    sig.hang_job_started.notified().await;

    // 3. Connect an idle WebSocket over the in-memory HTTP transport.
    let stream = connect(&connections).await;
    let (mut ws_client, ws_resp) = tokio_tungstenite::client_async("ws://localhost/ws", stream)
        .await
        .expect("websocket handshake");
    assert_eq!(ws_resp.status(), http::StatusCode::SWITCHING_PROTOCOLS);
    ws_connected.notified().await;
    assert_eq!(handle.active_sockets(), 1);

    // 4. Start an in-flight slow HTTP request.
    let slow_http_task = tokio::spawn(http_get(connections.clone(), "/slow"));
    slow_entered.notified().await;

    // 5. Fire SIGTERM/shutdown signal!
    shutdown_tx.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(25)).await;

    // During readiness_grace: `/readyz` is 503 while `/livez` stays 200!
    let ready_draining = http_get(connections.clone(), "/readyz").await;
    assert!(
        ready_draining.contains("503 Service Unavailable"),
        "expected 503 during drain, got: {ready_draining}"
    );
    let live_draining = http_get(connections, "/livez").await;
    assert!(
        live_draining.contains("200 OK"),
        "expected /livez 200 during drain, got: {live_draining}"
    );

    // Enqueue Job C after readiness_grace ends (drain_token cancelled) — workers MUST NOT claim it!
    tokio::time::timeout(Duration::from_secs(2), handle.drain_token().cancelled())
        .await
        .expect("drain should start after readiness grace");
    assert!(!handle.cutoff_token().is_cancelled());
    let initial_a_lease = OutboxEntry::filter(OutboxEntry::fields().id().eq(job_a_id))
        .exec(&mut db)
        .await
        .unwrap()[0]
        .lease_until
        .unwrap();
    let job_c_id = {
        let mut tx = Tx::begin_immediate_detached(&mut db, SystemClock)
            .await
            .unwrap();
        let c = registry
            .enqueue_in(
                &mut tx,
                DrainTestJob {
                    kind: "should_not_claim".into(),
                },
                JobEnqueueOptions::default(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        c
    };

    // Wait > 1 renew_interval during drain and verify Job A's lease was actively renewed!
    tokio::time::sleep(Duration::from_millis(120)).await;
    let renewed_a_lease = OutboxEntry::filter(OutboxEntry::fields().id().eq(job_a_id))
        .exec(&mut db)
        .await
        .unwrap()[0]
        .lease_until
        .unwrap();
    assert!(
        renewed_a_lease > initial_a_lease,
        "Job A lease must continue renewing during shutdown drain ({renewed_a_lease} > {initial_a_lease})"
    );

    // Release slow HTTP request and Job A so both finish cleanly INSIDE the drain window.
    slow_release.notify_one();
    sig.finish_job_release.notify_one();

    // Idle WebSocket should receive a Close frame during drain.
    let ws_frame = tokio::time::timeout(Duration::from_secs(2), ws_client.next())
        .await
        .expect("idle websocket should close on drain");
    assert!(
        matches!(
            ws_frame,
            Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_)))
        ),
        "expected clean close frame on idle ws, got {ws_frame:?}"
    );

    // Slow HTTP request completes 200 OK.
    let slow_resp = slow_http_task.await.unwrap();
    assert!(slow_resp.contains("200 OK"), "{slow_resp}");
    assert!(slow_resp.ends_with("slow-finished"), "{slow_resp}");

    // Wait for Supervisor to hit drain cutoff (because Job B is hung) and return cleanly.
    let report = tokio::time::timeout(Duration::from_secs(5), supervisor_task)
        .await
        .expect("supervisor must return within bounded drain timeout")
        .unwrap()
        .unwrap();
    assert!(report.hit_cutoff, "Job B should trigger cutoff");
    assert!(handle.cutoff_token().is_cancelled());
    assert_eq!(handle.active_sockets(), 0, "all tracked sockets joined");

    // Verify Job A acked `done`, Job B was NOT acked (still `running`), Job C was NOT claimed (`ready`).
    let row_a = OutboxEntry::filter(OutboxEntry::fields().id().eq(job_a_id))
        .exec(&mut db)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let row_b = OutboxEntry::filter(OutboxEntry::fields().id().eq(job_b_id))
        .exec(&mut db)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let row_c = OutboxEntry::filter(OutboxEntry::fields().id().eq(job_c_id))
        .exec(&mut db)
        .await
        .unwrap()
        .pop()
        .unwrap();

    assert_eq!(row_a.state, OutboxState::Done);
    assert_eq!(
        row_b.state,
        OutboxState::Running,
        "cancelled job must never ack"
    );
    assert_eq!(row_b.generation, 1);
    assert_eq!(
        row_c.state,
        OutboxState::Ready,
        "no new claims after drain starts"
    );
    assert_eq!(sig.should_not_claim_runs.load(Ordering::SeqCst), 0);

    // --- Recovery after restart: wait for Job B's lease to expire, then fresh WorkerPool reclaims
    //     Job B with generation + 1 (attempt 2) and completes it cleanly! ---
    sig.hang_job_allow_finish.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(300)).await;

    let recovery_pool = WorkerPool::new(
        db.clone(),
        SystemClock,
        registry,
        WorkerConfig {
            lease_duration: SignedDuration::from_secs(10),
            renew_interval: Duration::from_secs(3),
            ..WorkerConfig::default()
        },
    )
    .unwrap();
    // Claim & execute both remaining rows (Job B reclaimed with gen 2 attempt 2, Job C first run).
    let mut processed = Vec::new();
    for _ in 0..2 {
        processed.push(
            recovery_pool
                .process_one(tokio_util::sync::CancellationToken::new())
                .await
                .unwrap(),
        );
    }
    assert!(processed.contains(&cadre_jobs::ProcessOutcome::Acked { id: job_b_id }));
    assert!(processed.contains(&cadre_jobs::ProcessOutcome::Acked { id: job_c_id }));

    let recovered_b = OutboxEntry::filter(OutboxEntry::fields().id().eq(job_b_id))
        .exec(&mut db)
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(recovered_b.state, OutboxState::Done);
    assert_eq!(recovered_b.generation, 2);
    assert_eq!(recovered_b.attempt, 2);
    assert_eq!(
        sig.effects.lock().unwrap().len(),
        2,
        "Job A + Job B deduplicated effects"
    );
}
