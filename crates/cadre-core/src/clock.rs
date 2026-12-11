//! Injected UTC wall-clock abstraction for expiry checks, jobs, and deterministic tests.
//!
//! Expiry everywhere in Cadre uses `clock.now_utc() >= expires_at`.

use std::{
    fmt,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use jiff::{SignedDuration, Timestamp};

static PROCESS_MONOTONIC_EPOCH: OnceLock<Instant> = OnceLock::new();

fn process_monotonic() -> Duration {
    PROCESS_MONOTONIC_EPOCH.get_or_init(Instant::now).elapsed()
}

/// UTC wall clock and monotonic clock injected into framework components so expiry checks,
/// lease clocks, and schedulers never depend on ambient global time.
pub trait Clock: Send + Sync + 'static {
    /// Returns the current UTC wall timestamp (for stored deadlines and scheduled instants).
    fn now_utc(&self) -> Timestamp;

    /// Returns a monotonically non-decreasing process-local duration (for elapsed lease intervals).
    fn monotonic(&self) -> Duration {
        process_monotonic()
    }
}

/// A shareable clock that preserves the underlying wall and monotonic time sources.
#[derive(Clone)]
pub struct SharedClock(pub Arc<dyn Clock>);

impl Clock for SharedClock {
    fn now_utc(&self) -> Timestamp {
        self.0.now_utc()
    }

    fn monotonic(&self) -> Duration {
        self.0.monotonic()
    }
}

impl fmt::Debug for SharedClock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedClock").finish_non_exhaustive()
    }
}

/// Production clock backed by `jiff::Timestamp::now()` and a monotonic `std::time::Instant` epoch.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_utc(&self) -> Timestamp {
        Timestamp::now()
    }

    fn monotonic(&self) -> Duration {
        process_monotonic()
    }
}

#[derive(Debug, Clone, Copy)]
struct TestClockState {
    now: Timestamp,
    monotonic: Duration,
}

/// Deterministic controllable clock for tests (cheaply cloneable handle to shared wall + monotonic time).
#[derive(Debug, Clone)]
pub struct TestClock {
    state: Arc<Mutex<TestClockState>>,
}

impl TestClock {
    /// Creates a test clock frozen at `initial` with `monotonic = Duration::ZERO`.
    #[must_use]
    pub fn new(initial: Timestamp) -> Self {
        Self {
            state: Arc::new(Mutex::new(TestClockState {
                now: initial,
                monotonic: Duration::ZERO,
            })),
        }
    }

    /// Sets the UTC wall clock to an exact timestamp (monotonic time is untouched).
    pub fn set(&self, ts: Timestamp) {
        self.state.lock().expect("test clock mutex poisoned").now = ts;
    }

    /// Advances (or rewinds) UTC wall time by `delta`. Positive deltas also advance
    /// [`Clock::monotonic`] by the same amount so lease clocks advance deterministically.
    pub fn advance(&self, delta: SignedDuration) {
        let mut guard = self.state.lock().expect("test clock mutex poisoned");
        guard.now += delta;
        if let Ok(pos) = Duration::try_from(delta) {
            guard.monotonic = guard.monotonic.saturating_add(pos);
        }
    }

    /// Advances only [`Clock::monotonic`] without changing UTC wall time (for testing clock skew).
    pub fn advance_monotonic(&self, delta: Duration) {
        let mut guard = self.state.lock().expect("test clock mutex poisoned");
        guard.monotonic = guard.monotonic.saturating_add(delta);
    }
}

impl Clock for TestClock {
    fn now_utc(&self) -> Timestamp {
        self.state.lock().expect("test clock mutex poisoned").now
    }

    fn monotonic(&self) -> Duration {
        self.state
            .lock()
            .expect("test clock mutex poisoned")
            .monotonic
    }
}
