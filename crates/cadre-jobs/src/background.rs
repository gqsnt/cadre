//! Bounded, process-local work. Use outbox jobs for durable delivery.
use crate::{SupervisorHandle, job::redacted_error_string};
use futures_util::FutureExt;
use std::{fmt, panic::AssertUnwindSafe, sync::Arc};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
};
use tokio_util::task::{TaskTracker, task_tracker::TaskTrackerToken};
use topcoat::Result;

#[derive(Debug, Clone, Copy)]
pub struct BackgroundConfig {
    pub max_in_flight: usize,
    pub max_blocking: usize,
}
impl Default for BackgroundConfig {
    fn default() -> Self {
        Self {
            max_in_flight: 64,
            max_blocking: 8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnRejected {
    Draining,
    Saturated,
}
impl fmt::Display for SpawnRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Draining => "background work is draining",
            Self::Saturated => "background capacity exhausted",
        })
    }
}
impl std::error::Error for SpawnRejected {}

/// Dropping the receipt detaches the waiter. The supervisor still tracks the work.
#[derive(Debug)]
pub struct Spawned(JoinHandle<()>);
impl Spawned {
    pub fn abort(&self) {
        self.0.abort()
    }
    pub async fn join(self) -> Result<(), tokio::task::JoinError> {
        self.0.await
    }
}

#[derive(Clone, Debug)]
pub struct Background {
    handle: SupervisorHandle,
    tasks: TaskTracker,
    blocking: TaskTracker,
    slots: Arc<Semaphore>,
    threads: Arc<Semaphore>,
}
impl Background {
    pub fn new(handle: SupervisorHandle, config: BackgroundConfig) -> Self {
        Self {
            handle,
            tasks: TaskTracker::new(),
            blocking: TaskTracker::new(),
            slots: Arc::new(Semaphore::new(config.max_in_flight)),
            threads: Arc::new(Semaphore::new(config.max_blocking)),
        }
    }
    pub(crate) fn configure(&mut self, config: BackgroundConfig) {
        self.slots = Arc::new(Semaphore::new(config.max_in_flight));
        self.threads = Arc::new(Semaphore::new(config.max_blocking));
    }
    fn admit(
        &self,
        slots: &Arc<Semaphore>,
        tracker: &TaskTracker,
    ) -> Result<(OwnedSemaphorePermit, TaskTrackerToken), SpawnRejected> {
        // Register before checking drain so shutdown cannot miss an accepted task.
        let token = tracker.token();
        if self.handle.is_draining()
            || self.handle.drain_token().is_cancelled()
            || self.handle.cutoff_token().is_cancelled()
        {
            return Err(SpawnRejected::Draining);
        }
        let permit = slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| SpawnRejected::Saturated)?;
        Ok((permit, token))
    }
    pub fn spawn(
        &self,
        name: &'static str,
        work: impl Future<Output = Result<()>> + Send + 'static,
    ) -> Result<Spawned, SpawnRejected> {
        let guard = self.admit(&self.slots, &self.tasks)?;
        let cutoff = self.handle.cutoff_token();
        Ok(Spawned(tokio::spawn(async move {
            let _guard = guard;
            tokio::select! {
                biased;
                ()=cutoff.cancelled()=>{},
                result=AssertUnwindSafe(work).catch_unwind()=>log_result(name,result),
            }
        })))
    }
    /// Blocking work cannot be preempted once started. Its capacity and tracking
    /// token belong to the closure even if the async waiter is aborted.
    pub fn spawn_blocking(
        &self,
        name: &'static str,
        work: impl FnOnce() -> Result<()> + Send + 'static,
    ) -> Result<Spawned, SpawnRejected> {
        let guard = self.admit(&self.threads, &self.blocking)?;
        let cutoff = self.handle.cutoff_token();
        let mut task = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            log_result(name, std::panic::catch_unwind(AssertUnwindSafe(work)));
        });
        Ok(Spawned(self.tasks.spawn(async move {
            tokio::select! {
                ()=cutoff.cancelled()=>task.abort(),
                _=&mut task=>{},
            }
        })))
    }
    pub(crate) async fn drain(&self) {
        self.tasks.close();
        self.blocking.close();
        self.tasks.wait().await;
        let cutoff = self.handle.cutoff_token();
        tokio::select! {()=cutoff.cancelled()=>{},()=self.blocking.wait()=>{}}
    }
}
fn log_result(name: &str, result: std::thread::Result<Result<()>>) {
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            tracing::warn!(name,error=%redacted_error_string(&err),"background task failed")
        }
        Err(_) => tracing::error!(name, "background task panicked"),
    }
}
