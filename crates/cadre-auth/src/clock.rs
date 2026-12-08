//! Injected UTC wall-clock abstraction for expiry checks and deterministic tests.
//!
//! Expiry everywhere in `cadre-auth` uses `clock.now_utc() >= expires_at`.

use std::sync::{Arc, Mutex};

use jiff::{SignedDuration, Timestamp};

/// UTC wall clock injected into [`Auth`](crate::Auth) so expiry checks never depend on global time.
pub trait Clock: Send + Sync + 'static {
    /// Returns the current UTC timestamp.
    fn now_utc(&self) -> Timestamp;
}

/// Production clock backed by `jiff::Timestamp::now()`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_utc(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// Deterministic controllable clock for tests (cheaply cloneable handle to shared time).
#[derive(Debug, Clone)]
pub struct TestClock {
    now: Arc<Mutex<Timestamp>>,
}

impl TestClock {
    /// Creates a test clock frozen at `initial`.
    #[must_use]
    pub fn new(initial: Timestamp) -> Self {
        Self {
            now: Arc::new(Mutex::new(initial)),
        }
    }

    /// Sets the clock to an exact UTC timestamp.
    pub fn set(&self, ts: Timestamp) {
        *self.now.lock().expect("test clock mutex poisoned") = ts;
    }

    /// Advances (or rewinds) the clock by `delta`.
    pub fn advance(&self, delta: SignedDuration) {
        let mut guard = self.now.lock().expect("test clock mutex poisoned");
        *guard += delta;
    }
}

impl Clock for TestClock {
    fn now_utc(&self) -> Timestamp {
        *self.now.lock().expect("test clock mutex poisoned")
    }
}
