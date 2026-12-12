//! Coordinated graceful shutdown ([`Supervisor`]), explicit `/livez` and `/readyz` health
//! handlers (`K09`), tracked upgraded WebSockets, and managed HTTP serving over `topcoat 0.12.1`
//! (`docs/5-system.md` §5.5).

use std::{
    convert::Infallible,
    future::Future,
    io,
    net::SocketAddr,
    pin::{Pin, pin},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use cadre_core::Profile;
use cadre_http::{HstsPolicy, finalize_response_with_hsts};
use http::{HeaderValue, StatusCode, header};
use hyper::{body::Incoming, service::Service};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto,
};
use tokio::{sync::watch, task::JoinSet};
use tokio_util::sync::CancellationToken;
use topcoat::{
    Error, Result,
    context::{Cx, try_context},
    router::{
        Body, Listener, RemoteAddr, Router,
        content::websocket::{Message, WebSocket, WebSocketUpgrade},
        request::{Request, try_extensions},
        response::Response,
    },
};
use tracing::{debug, info, warn};

use crate::{Background, BackgroundConfig, RoutineRunner, cron::CronScheduler, engine::WorkerPool};

/// Default bounded SQL probe timeout for [`readyz`].
pub const DEFAULT_READINESS_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Default graceful drain timeout for [`Supervisor`] (shorter than typical 30s orchestrator SIGKILL).
pub const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(25);

/// Hook executed by [`Supervisor`]'s managed HTTP adapter on every response leaving `Router::handle`
/// (including early pre-layer error responses).
pub type ResponseFinalizer = Arc<dyn Fn(&mut Response) + Send + Sync>;

/// Finalizes responses using the production profile with HSTS left to the TLS edge.
#[must_use]
pub fn default_response_finalizer() -> ResponseFinalizer {
    Arc::new(|response| finalize_response(response, Profile::Production, HstsPolicy::Disabled))
}

fn finalize_response(response: &mut Response, profile: Profile, hsts: HstsPolicy) {
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    finalize_response_with_hsts(response, profile, hsts);
}

/// Tracks active upgraded WebSocket connections so [`Supervisor`] actively closes and joins both
/// active and idle upgraded sockets during graceful shutdown drain.
#[derive(Clone)]
pub(crate) struct SocketTracker {
    active_count: Arc<AtomicUsize>,
    done_tx: Arc<watch::Sender<()>>,
    // Held only while registered permits exist (Wait: `watch::Sender::closed()` resolves once ALL
    // `Receiver` clones are dropped! We keep an initial receiver in `Supervisor` and drop it at
    // drain start, while each live socket holds a cloned receiver via `SocketPermit`.)
    template_rx: watch::Receiver<()>,
}

impl std::fmt::Debug for SocketTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SocketTracker")
            .field("active", &self.active_count.load(Ordering::SeqCst))
            .finish()
    }
}

struct SocketPermit {
    active_count: Arc<AtomicUsize>,
    _rx: watch::Receiver<()>,
}

impl Drop for SocketPermit {
    fn drop(&mut self) {
        self.active_count.fetch_sub(1, Ordering::SeqCst);
    }
}

impl SocketTracker {
    fn new() -> Self {
        let (done_tx, template_rx) = watch::channel(());
        Self {
            active_count: Arc::new(AtomicUsize::new(0)),
            done_tx: Arc::new(done_tx),
            template_rx,
        }
    }

    fn acquire(&self) -> SocketPermit {
        self.active_count.fetch_add(1, Ordering::SeqCst);
        SocketPermit {
            active_count: Arc::clone(&self.active_count),
            _rx: self.template_rx.clone(),
        }
    }

    /// Returns the current number of open tracked upgraded sockets.
    pub(crate) fn active(&self) -> usize {
        self.active_count.load(Ordering::SeqCst)
    }

    /// Resolves once all currently tracked sockets have closed (when no new sockets are accepted).
    async fn wait_until_zero(&self) {
        while self.active_count.load(Ordering::SeqCst) > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let _ = &self.done_tx;
    }
}

/// Shared handle connecting [`Supervisor`], `/readyz`, [`tracked_upgrade`], and `live!` regions
/// to one authoritative drain state and `CancellationToken` hierarchy.
#[derive(Clone)]
pub struct SupervisorHandle {
    draining: Arc<AtomicBool>,
    drain_token: CancellationToken,
    cutoff_token: CancellationToken,
    sockets: SocketTracker,
    readiness_probe_timeout: Duration,
}

impl std::fmt::Debug for SupervisorHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SupervisorHandle")
            .field("draining", &self.is_draining())
            .field("drain_cancelled", &self.drain_token.is_cancelled())
            .field("cutoff_cancelled", &self.cutoff_token.is_cancelled())
            .field("active_sockets", &self.sockets.active())
            .finish()
    }
}

impl Default for SupervisorHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl SupervisorHandle {
    /// Creates a fresh [`SupervisorHandle`] with default readiness probe timeout (`2s`).
    #[must_use]
    pub fn new() -> Self {
        Self {
            draining: Arc::new(AtomicBool::new(false)),
            drain_token: CancellationToken::new(),
            cutoff_token: CancellationToken::new(),
            sockets: SocketTracker::new(),
            readiness_probe_timeout: DEFAULT_READINESS_PROBE_TIMEOUT,
        }
    }

    /// Overrides the bounded SQL probe timeout used by [`readyz`].
    #[must_use]
    pub fn with_readiness_probe_timeout(mut self, timeout: Duration) -> Self {
        self.readiness_probe_timeout = timeout;
        self
    }

    /// Returns `true` once shutdown readiness failure / drain has started.
    #[must_use]
    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::SeqCst)
    }

    /// Returns the drain [`CancellationToken`] (cancelled at Step 2 of shutdown).
    #[must_use]
    pub fn drain_token(&self) -> CancellationToken {
        self.drain_token.clone()
    }

    /// Returns the cutoff [`CancellationToken`] (cancelled at Step 4 of shutdown when drain window expires).
    #[must_use]
    pub fn cutoff_token(&self) -> CancellationToken {
        self.cutoff_token.clone()
    }

    /// Returns the number of currently tracked open upgraded WebSockets.
    #[must_use]
    pub fn active_sockets(&self) -> usize {
        self.sockets.active()
    }

    /// Returns the configured bounded SQL probe timeout for [`readyz`].
    #[must_use]
    pub const fn readiness_probe_timeout(&self) -> Duration {
        self.readiness_probe_timeout
    }

    /// Marks the process as draining (flips [`readyz`] to `503` immediately).
    pub fn mark_draining(&self) {
        self.draining.store(true, Ordering::SeqCst);
    }

    /// Begins Step 2 (cancels `drain_token`: stops new claims/ticks and closes tracked sockets).
    pub(crate) fn cancel_drain(&self) {
        self.drain_token.cancel();
    }

    /// Begins Step 4 (cancels `cutoff_token`: aborts remaining hung work so fences recover it).
    pub(crate) fn cancel_cutoff(&self) {
        self.cutoff_token.cancel();
    }
}

/// Extracts the [`SupervisorHandle`] installed on `cx` (either via `CadreApp::with_supervisor`
/// or stamped per-request by [`Supervisor`]'s managed HTTP adapter).
#[must_use]
pub fn try_supervisor_handle(cx: &Cx) -> Option<SupervisorHandle> {
    try_extensions(cx)
        .and_then(|extensions| extensions.get::<SupervisorHandle>())
        .or_else(|| try_context::<SupervisorHandle>(cx))
        .cloned()
}

/// Returns the shared drain [`CancellationToken`] for `live!` regions and long-lived handlers.
#[must_use]
pub fn shutdown_token(cx: &Cx) -> Option<CancellationToken> {
    try_supervisor_handle(cx).map(|h| h.drain_token())
}

/// Explicit `/livez` handler (K09 — mount explicitly on your `AppRoutes`, never auto-mounted).
///
/// Answers strictly from process liveness with **zero** external or database probes, and remains
/// `200 OK` even during shutdown drain or database outages so orchestrators do not restart
/// healthy processes into a shared DB outage (`docs/5-system.md` §5.5).
pub async fn livez(_cx: &Cx) -> Result<Response> {
    json_health_response(StatusCode::OK, r#"{"status":"ok"}"#)
}

/// Explicit `/readyz` handler (K09 — mount explicitly on your `AppRoutes`, never auto-mounted).
///
/// 1. Returns `503 Service Unavailable` immediately if [`SupervisorHandle::is_draining`] is `true`.
/// 2. Otherwise runs a bounded `SELECT 1` SQL probe through the application's `toasty::Db`
///    (from `cadre_data::db(cx)`), returning `200 OK` on success and `503 Service Unavailable`
///    on error, probe timeout, or if draining began during the probe.
pub async fn readyz(cx: &Cx) -> Result<Response> {
    let handle = try_supervisor_handle(cx);
    if handle.as_ref().is_some_and(SupervisorHandle::is_draining) {
        return json_health_response(StatusCode::SERVICE_UNAVAILABLE, r#"{"status":"draining"}"#);
    }

    let timeout = handle.as_ref().map_or(
        DEFAULT_READINESS_PROBE_TIMEOUT,
        SupervisorHandle::readiness_probe_timeout,
    );

    let Ok(mut db) = cadre_data::db(cx) else {
        return json_health_response(
            StatusCode::SERVICE_UNAVAILABLE,
            r#"{"status":"unavailable"}"#,
        );
    };

    let probe = toasty::sql::query("SELECT 1").exec(&mut db);
    let result = tokio::time::timeout(timeout, probe).await;
    if handle.as_ref().is_some_and(SupervisorHandle::is_draining) {
        return json_health_response(StatusCode::SERVICE_UNAVAILABLE, r#"{"status":"draining"}"#);
    }

    match result {
        Ok(Ok(_)) => json_health_response(StatusCode::OK, r#"{"status":"ready"}"#),
        Ok(Err(_)) | Err(_) => json_health_response(
            StatusCode::SERVICE_UNAVAILABLE,
            r#"{"status":"unavailable"}"#,
        ),
    }
}

fn json_health_response(status: StatusCode, body: &'static str) -> Result<Response> {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

/// Supervisor-tracked wrapper around Topcoat's [`WebSocket`].
///
/// Automatically wakes up on shutdown drain inside [`recv`](Self::recv), sending a clean RFC 6455
/// close frame and returning `None` so even an **idle** upgraded WebSocket closes and joins
/// cleanly during graceful shutdown without hanging until cutoff.
pub struct TrackedWebSocket {
    inner: Option<WebSocket>,
    drain_token: CancellationToken,
}

impl TrackedWebSocket {
    /// Receives the next WebSocket message, returning `None` cleanly (after sending a close frame)
    /// once [`Supervisor`] starts draining.
    pub async fn recv(&mut self) -> Option<Result<Message>> {
        let ws = self.inner.as_mut()?;
        tokio::select! {
            biased;
            () = self.drain_token.cancelled() => {
                if let Some(ws) = self.inner.take() {
                    let _ = ws.close().await;
                }
                None
            }
            msg = ws.recv() => msg,
        }
    }

    /// Sends a message over the WebSocket, failing if already closed during drain.
    pub async fn send(&mut self, message: Message) -> Result<()> {
        let Some(ws) = self.inner.as_mut() else {
            return Err(Error::msg("websocket closed for shutdown"));
        };
        ws.send(message).await
    }

    /// Explicitly performs the WebSocket closing handshake.
    pub async fn close(mut self) -> Result<()> {
        if let Some(ws) = self.inner.take() {
            ws.close().await?;
        }
        Ok(())
    }

    /// Returns the negotiated subprotocol, if any.
    #[must_use]
    pub fn protocol(&self) -> Option<&HeaderValue> {
        self.inner.as_ref().and_then(WebSocket::protocol)
    }

    /// Returns the drain [`CancellationToken`] for custom `tokio::select!` arms.
    #[must_use]
    pub fn drain_token(&self) -> &CancellationToken {
        &self.drain_token
    }
}

/// Upgrades a WebSocket connection through [`SupervisorHandle`]'s [`SocketTracker`], registering
/// the upgraded task BEFORE returning `101 Switching Protocols` so shutdown actively closes and
/// joins both active and idle upgraded sockets (`docs/5-system.md` §5.5).
pub fn tracked_upgrade<C, F>(cx: &Cx, upgrade: WebSocketUpgrade, callback: C) -> Result<Response>
where
    C: FnOnce(TrackedWebSocket) -> F + Send + 'static,
    F: Future<Output = ()> + Send + 'static,
{
    let handle = try_supervisor_handle(cx).ok_or_else(|| {
        Error::msg(
            "tracked_upgrade requires a SupervisorHandle in Cx (serve via Supervisor or mount via CadreApp::with_supervisor)",
        )
    })?;
    if handle.is_draining() {
        return json_health_response(StatusCode::SERVICE_UNAVAILABLE, r#"{"status":"draining"}"#);
    }

    let permit = handle.sockets.acquire();
    let drain_token = handle.drain_token();
    let cutoff_token = handle.cutoff_token();

    upgrade.on_upgrade(move |socket| async move {
        let _permit = permit;
        let tracked = TrackedWebSocket {
            inner: Some(socket),
            drain_token,
        };
        tokio::select! {
            biased;
            () = cutoff_token.cancelled() => {
                debug!("tracked websocket forcefully terminated at shutdown cutoff");
            }
            () = callback(tracked) => {}
        }
    })
}

/// Whether the supervisor finished draining before forced cancellation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainOutcome {
    Drained,
    Cutoff,
}

/// Result and duration of the coordinated shutdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutdownReport {
    pub outcome: DrainOutcome,
    pub elapsed: Duration,
    pub failed_background_tasks: usize,
}

impl ShutdownReport {
    pub fn drained_cleanly(&self) -> bool {
        self.outcome == DrainOutcome::Drained && self.failed_background_tasks == 0
    }

    pub fn hit_cutoff(&self) -> bool {
        self.outcome == DrainOutcome::Cutoff
    }
}

/// Internal hyper `Service` adapter wrapping `Router::handle` + `RemoteAddr` + `SupervisorHandle`
/// + post-handle [`ResponseFinalizer`].
#[derive(Clone)]
struct SupervisedService {
    router: Arc<Router>,
    handle: SupervisorHandle,
    custom_finalizer: Option<ResponseFinalizer>,
    profile: Profile,
    hsts_policy: HstsPolicy,
    remote_addr: Option<SocketAddr>,
}

impl SupervisedService {
    fn for_connection(&self, remote_addr: Option<SocketAddr>) -> Self {
        Self {
            remote_addr,
            ..self.clone()
        }
    }
}

impl Service<Request<Incoming>> for SupervisedService {
    type Response = Response;
    type Error = Infallible;
    type Future =
        Pin<Box<dyn Future<Output = std::result::Result<Self::Response, Self::Error>> + Send>>;

    fn call(&self, mut request: Request<Incoming>) -> Self::Future {
        let router = Arc::clone(&self.router);
        let handle = self.handle.clone();
        let custom_finalizer = self.custom_finalizer.clone();
        let profile = self.profile;
        let hsts_policy = self.hsts_policy;
        if let Some(addr) = self.remote_addr {
            request.extensions_mut().insert(RemoteAddr(addr));
        }
        request.extensions_mut().insert(handle);
        Box::pin(async move {
            let mut response = router.handle(request.map(Body::new)).await;
            if let Some(finalizer) = custom_finalizer {
                // Preserve the router's security metadata even if the hook replaces the response
                // or runs its own finalizer before making further changes.
                let router_extensions = response.extensions().clone();
                finalizer(&mut response);
                response.extensions_mut().extend(router_extensions);
            }
            finalize_response(&mut response, profile, hsts_policy);
            Ok(response)
        })
    }
}

/// Coordinated production supervisor owning HTTP serving, tracked upgraded sockets, background
/// [`WorkerPool`], and [`CronScheduler`] under one shared shutdown sequence (`docs/5-system.md` §5.5).
pub struct Supervisor {
    router: Option<Arc<Router>>,
    handle: SupervisorHandle,
    worker_pools: Vec<WorkerPool>,
    arbiters: Vec<crate::AdmissionArbiter>,
    background: Background,
    routines: Vec<RoutineRunner>,
    cron: Option<CronScheduler>,
    drain_timeout: Duration,
    readiness_grace: Duration,
    custom_finalizer: Option<ResponseFinalizer>,
    profile: Profile,
    hsts_policy: HstsPolicy,
}

impl std::fmt::Debug for Supervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Supervisor")
            .field("has_router", &self.router.is_some())
            .field("worker_pools", &self.worker_pools.len())
            .field("has_cron", &self.cron.is_some())
            .field("drain_timeout", &self.drain_timeout)
            .field("readiness_grace", &self.readiness_grace)
            .finish()
    }
}

impl Supervisor {
    /// Creates a [`Supervisor`] managing `router` with a fresh [`SupervisorHandle`].
    #[must_use]
    pub fn new(router: Router) -> Self {
        Self::with_handle(router, SupervisorHandle::new())
    }

    /// Creates a [`Supervisor`] managing `router` wired to an existing [`SupervisorHandle`]
    /// (for example one already installed onto `CadreApp` via `CadreApp::with`).
    #[must_use]
    pub fn with_handle(router: Router, handle: SupervisorHandle) -> Self {
        Self {
            router: Some(Arc::new(router)),
            background: Background::new(handle.clone(), BackgroundConfig::default()),
            routines: Vec::new(),
            handle,
            worker_pools: Vec::new(),
            arbiters: Vec::new(),
            cron: None,
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
            readiness_grace: Duration::ZERO,
            custom_finalizer: None,
            profile: Profile::Production,
            hsts_policy: HstsPolicy::Disabled,
        }
    }

    /// Creates a worker/cron-only [`Supervisor`] (no HTTP listener) sharing `handle`.
    #[must_use]
    pub fn background_only(handle: SupervisorHandle) -> Self {
        Self {
            router: None,
            background: Background::new(handle.clone(), BackgroundConfig::default()),
            routines: Vec::new(),
            handle,
            worker_pools: Vec::new(),
            arbiters: Vec::new(),
            cron: None,
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
            readiness_grace: Duration::ZERO,
            custom_finalizer: None,
            profile: Profile::Production,
            hsts_policy: HstsPolicy::Disabled,
        }
    }

    /// Returns a clone of the shared [`SupervisorHandle`].
    #[must_use]
    pub fn handle(&self) -> SupervisorHandle {
        self.handle.clone()
    }

    pub fn background(&self) -> Background {
        self.background.clone()
    }

    /// Set limits before distributing background handles.
    #[must_use]
    pub fn with_background_config(mut self, config: BackgroundConfig) -> Self {
        self.background.configure(config);
        self
    }

    #[must_use]
    pub fn routines(mut self, runner: RoutineRunner) -> Self {
        self.routines.push(runner);
        self
    }

    /// Runs admission under the same drain and cutoff tokens as worker pools.
    #[must_use]
    pub fn admission(mut self, arbiter: crate::AdmissionArbiter) -> Self {
        self.arbiters.push(arbiter);
        self
    }

    /// Attaches a [`WorkerPool`] coordinated with this supervisor's drain & cutoff tokens.
    #[must_use]
    pub fn workers(mut self, pool: WorkerPool) -> Self {
        self.worker_pools.push(pool);
        self
    }

    /// Appends worker pools to coordinate under the shared drain and cutoff tokens.
    #[must_use]
    pub fn worker_pools(mut self, pools: impl IntoIterator<Item = WorkerPool>) -> Self {
        self.worker_pools.extend(pools);
        self
    }

    /// Attaches a [`CronScheduler`] coordinated with this supervisor's drain & cutoff tokens.
    #[must_use]
    pub fn cron(mut self, scheduler: CronScheduler) -> Self {
        self.cron = Some(scheduler);
        self
    }

    /// Sets the drain window before forced cutoff cancellation (default `25s`).
    #[must_use]
    pub fn drain(mut self, timeout: Duration) -> Self {
        self.drain_timeout = timeout;
        self
    }

    /// Sets an optional pre-stop readiness propagation delay after flipping `/readyz` to `503`
    /// and before stopping the HTTP accept loop (default `Duration::ZERO`).
    #[must_use]
    pub fn readiness_grace(mut self, grace: Duration) -> Self {
        self.readiness_grace = grace;
        self
    }

    /// Sets the profile used for response finalization (default [`Profile::Production`]).
    #[must_use]
    pub fn with_profile(mut self, profile: Profile) -> Self {
        self.profile = profile;
        self
    }

    /// Configures optional production HSTS (default [`HstsPolicy::Disabled`]).
    #[must_use]
    pub fn with_hsts_policy(mut self, hsts: HstsPolicy) -> Self {
        self.hsts_policy = hsts;
        self
    }

    /// Runs a custom hook before mandatory header finalization on every served response.
    #[must_use]
    pub fn with_response_finalizer(mut self, finalizer: ResponseFinalizer) -> Self {
        self.custom_finalizer = Some(finalizer);
        self
    }

    /// Installs a custom hook via [`Self::with_response_finalizer`].
    #[must_use]
    pub fn response_finalizer(self, finalizer: ResponseFinalizer) -> Self {
        self.with_response_finalizer(finalizer)
    }

    /// Runs HTTP serving on `listener`, attached workers, and attached cron scheduler until
    /// `signal` resolves, then executes the 4-phase graceful shutdown sequence:
    ///
    /// 1. **Fail readiness** (`/readyz` -> `503`, `/livez` stays `200`; optional `readiness_grace`).
    /// 2. **Stop accepting HTTP & stop claiming jobs / starting cron ticks** (`drain_token` cancelled).
    /// 3. **Drain** in-flight HTTP requests, tracked WebSockets, in-flight cron commits, and in-flight
    ///    jobs (continuing lease renewal throughout the drain window) up to `drain_timeout`.
    /// 4. **Cutoff** at `drain_timeout` (`cutoff_token` cancelled) so un-acked jobs recover via the
    ///    persisted fence.
    pub async fn serve_until(
        self,
        mut listener: impl Listener,
        signal: impl Future<Output = ()>,
    ) -> io::Result<ShutdownReport> {
        let router = self.router.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Supervisor::serve_until requires a Router",
            )
        })?;

        let service = SupervisedService {
            router,
            handle: self.handle.clone(),
            custom_finalizer: self.custom_finalizer,
            profile: self.profile,
            hsts_policy: self.hsts_policy,
            remote_addr: None,
        };

        let mut background = spawn_background(
            &self.handle,
            self.worker_pools,
            self.arbiters,
            self.cron,
            self.routines,
            self.background,
        );

        // HTTP connection lifecycle channels (mirroring pinned topcoat-router 0.12.1).
        let (http_drain_tx, http_drain_rx) = watch::channel(());
        let (http_cutoff_tx, http_cutoff_rx) = watch::channel(());
        let (http_done_tx, http_done_rx) = watch::channel(());

        let mut signal = pin!(signal);
        let mut accept_err: Option<io::Error> = None;

        // Serve until `signal` resolves.
        let mut started = None;
        let mut grace_sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;

        loop {
            if started.is_none() {
                tokio::select! {
                    accepted = accept_with_retry(&mut listener) => {
                        match accepted {
                            Ok((stream, remote_addr)) => {
                                spawn_http_connection(
                                    stream,
                                    service.for_connection(remote_addr),
                                    http_drain_rx.clone(),
                                    http_cutoff_rx.clone(),
                                    http_done_rx.clone(),
                                );
                            }
                            Err(err) => {
                                accept_err = Some(err);
                                break;
                            }
                        }
                    }
                    () = &mut signal => {
                        // Phase 1: Fail readiness immediately (`/readyz` -> 503, `/livez` -> 200).
                        info!("shutdown signal received: failing readiness");
                        self.handle.mark_draining();
                        started = Some(std::time::Instant::now());
                        if self.readiness_grace.is_zero() {
                            break;
                        }
                        grace_sleep = Some(Box::pin(tokio::time::sleep(self.readiness_grace)));
                    }
                }
            } else {
                // During readiness_grace, keep accepting/serving so LB observes `/readyz` 503
                // while in-flight requests continue seamlessly.
                let sleep = grace_sleep.as_mut().expect("grace sleep set");
                tokio::select! {
                    biased;
                    () = sleep.as_mut() => {
                        break;
                    }
                    accepted = accept_with_retry(&mut listener) => {
                        match accepted {
                            Ok((stream, remote_addr)) => {
                                spawn_http_connection(
                                    stream,
                                    service.for_connection(remote_addr),
                                    http_drain_rx.clone(),
                                    http_cutoff_rx.clone(),
                                    http_done_rx.clone(),
                                );
                            }
                            Err(err) => {
                                accept_err = Some(err);
                                break;
                            }
                        }
                    }
                }
            }
        }

        let started = started.unwrap_or_else(std::time::Instant::now);
        let mut failed_background_tasks = 0;

        // Ensure draining flag is set even if we exited due to accept error.
        self.handle.mark_draining();

        // Phase 2: Stop accepting HTTP + stop claiming jobs + stop starting cron ticks.
        drop(listener);
        self.handle.cancel_drain();
        drop(http_drain_rx);
        drop(http_drain_tx);
        drop(http_done_rx);

        // Phase 3: Drain HTTP, tracked sockets, workers (with active lease renewal!), and cron.
        let drain_all = async {
            let http_and_sockets = async {
                // In-flight HTTP upgrades can still register tracked sockets.
                http_done_tx.closed().await;
                self.handle.sockets.wait_until_zero().await;
            };
            tokio::join!(
                http_and_sockets,
                join_background(&mut background, &mut failed_background_tasks)
            );
        };

        let outcome = tokio::select! {
            biased;
            () = drain_all => DrainOutcome::Drained,
            () = tokio::time::sleep(self.drain_timeout) => DrainOutcome::Cutoff,
        };

        // Phase 4: Cutoff if drain window elapsed.
        if outcome == DrainOutcome::Cutoff {
            warn!(
                drain_timeout = ?self.drain_timeout,
                "shutdown drain cutoff reached; cancelling remaining work for persisted fence recovery"
            );
            self.handle.cancel_cutoff();
            drop(http_cutoff_rx);
            drop(http_cutoff_tx);
            http_done_tx.closed().await;
            self.handle.sockets.wait_until_zero().await;
            join_background(&mut background, &mut failed_background_tasks).await;
        } else {
            drop(http_cutoff_rx);
            drop(http_cutoff_tx);
        }

        if let Some(err) = accept_err {
            return Err(err);
        }

        Ok(ShutdownReport {
            outcome,
            elapsed: started.elapsed(),
            failed_background_tasks,
        })
    }

    /// Runs background workers and/or cron without an HTTP listener until `signal` resolves,
    /// executing the same readiness/drain/cutoff coordination.
    pub async fn run_until(self, signal: impl Future<Output = ()>) -> ShutdownReport {
        let mut background = spawn_background(
            &self.handle,
            self.worker_pools,
            self.arbiters,
            self.cron,
            self.routines,
            self.background,
        );

        signal.await;
        let started = std::time::Instant::now();
        let mut failed_background_tasks = 0;
        self.handle.mark_draining();
        self.handle.cancel_drain();

        let outcome = tokio::select! {
            biased;
            () = join_background(&mut background, &mut failed_background_tasks) => DrainOutcome::Drained,
            () = tokio::time::sleep(self.drain_timeout) => DrainOutcome::Cutoff,
        };

        if outcome == DrainOutcome::Cutoff {
            self.handle.cancel_cutoff();
            join_background(&mut background, &mut failed_background_tasks).await;
        }

        ShutdownReport {
            outcome,
            elapsed: started.elapsed(),
            failed_background_tasks,
        }
    }

    /// Runs background work until shutdown. See [`Self::run_until`].
    pub async fn run_background_until(self, signal: impl Future<Output = ()>) -> ShutdownReport {
        self.run_until(signal).await
    }
}

async fn accept_with_retry<L: Listener>(
    listener: &mut L,
) -> io::Result<(L::Io, Option<SocketAddr>)> {
    loop {
        match listener.accept().await {
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                ) =>
            {
                tokio::task::yield_now().await;
            }
            Err(err) if accept_resources_exhausted(&err) => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            result => return result,
        }
    }
}

fn accept_resources_exhausted(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::OutOfMemory {
        return true;
    }
    match err.raw_os_error() {
        #[cfg(unix)]
        Some(23 | 24) => true, // ENFILE, EMFILE
        #[cfg(any(target_os = "linux", target_os = "android"))]
        Some(105) => true, // ENOBUFS
        #[cfg(any(
            target_vendor = "apple",
            target_os = "freebsd",
            target_os = "dragonfly",
            target_os = "netbsd",
            target_os = "openbsd"
        ))]
        Some(55) => true, // ENOBUFS
        #[cfg(windows)]
        Some(10024 | 10055) => true, // WSAEMFILE, WSAENOBUFS
        _ => false,
    }
}

fn spawn_background(
    handle: &SupervisorHandle,
    pools: Vec<WorkerPool>,
    arbiters: Vec<crate::AdmissionArbiter>,
    cron: Option<CronScheduler>,
    routines: Vec<RoutineRunner>,
    background: Background,
) -> JoinSet<usize> {
    let mut tasks = JoinSet::new();
    let stop = handle.drain_token();
    tasks.spawn(async move {
        stop.cancelled().await;
        background.drain().await;
        0
    });
    for runner in routines {
        let stop = handle.drain_token();
        let cutoff = handle.cutoff_token();
        tasks.spawn(async move {
            if let Err(err) = runner.run(stop, cutoff).await {
                warn!("routine runner exited with error: {err}");
                return 1;
            }
            0
        });
    }
    for arbiter in arbiters {
        let stop = handle.drain_token();
        let cutoff = handle.cutoff_token();
        tasks.spawn(async move { arbiter.run_supervised(stop, cutoff).await });
    }
    for pool in pools {
        let stop = handle.drain_token();
        let cutoff = handle.cutoff_token();
        tasks.spawn(async move {
            pool.run_supervised(stop, cutoff)
                .await
                .unwrap_or_else(|err| {
                    warn!("worker pool exited with error: {err}");
                    1
                })
        });
    }
    if let Some(scheduler) = cron {
        let stop = handle.drain_token();
        let cutoff = handle.cutoff_token();
        tasks.spawn(async move {
            if let Err(err) = scheduler.run(stop, cutoff).await {
                warn!("cron scheduler exited with error: {err}");
                return 1;
            }
            0
        });
    }
    tasks
}

async fn join_background(tasks: &mut JoinSet<usize>, failures: &mut usize) {
    while let Some(joined) = tasks.join_next().await {
        *failures += joined.unwrap_or_else(|err| {
            warn!("supervised background task failed: {err}");
            1
        });
    }
}

fn spawn_http_connection<Io>(
    stream: Io,
    service: SupervisedService,
    mut drain_rx: watch::Receiver<()>,
    mut cutoff_rx: watch::Receiver<()>,
    done_rx: watch::Receiver<()>,
) where
    Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let _done_rx = done_rx;
        let io = TokioIo::new(stream);
        let mut builder = auto::Builder::new(TokioExecutor::new());
        builder.http1().timer(TokioTimer::new());
        builder.http2().timer(TokioTimer::new());
        let mut connection = pin!(builder.serve_connection_with_upgrades(io, service));

        let result = tokio::select! {
            biased;
            _ = drain_rx.changed() => {
                connection.as_mut().graceful_shutdown();
                tokio::select! {
                    biased;
                    _ = cutoff_rx.changed() => return,
                    result = connection.as_mut() => result,
                }
            }
            result = connection.as_mut() => result,
        };

        if let Err(err) = result {
            debug!("supervised HTTP connection ended: {err}");
        }
    });
}

/// Resolves when the process receives Ctrl+C or (on Unix) `SIGTERM`.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn accept_retries_transient_errors_and_backs_off_on_resource_exhaustion() {
        struct TestListener(std::vec::IntoIter<io::ErrorKind>);

        impl Listener for TestListener {
            type Io = tokio::io::DuplexStream;

            async fn accept(&mut self) -> io::Result<(Self::Io, Option<SocketAddr>)> {
                match self.0.next() {
                    Some(kind) => Err(kind.into()),
                    None => Ok((tokio::io::duplex(64).0, None)),
                }
            }
        }

        use io::ErrorKind::*;
        let mut listener = TestListener(
            vec![
                ConnectionAborted,
                ConnectionReset,
                Interrupted,
                WouldBlock,
                TimedOut,
                OutOfMemory,
            ]
            .into_iter(),
        );
        let started = tokio::time::Instant::now();
        accept_with_retry(&mut listener).await.unwrap();
        assert!(started.elapsed() >= Duration::from_millis(10));

        let mut listener = TestListener(vec![BrokenPipe].into_iter());
        assert_eq!(
            accept_with_retry(&mut listener).await.unwrap_err().kind(),
            BrokenPipe
        );
    }
}
