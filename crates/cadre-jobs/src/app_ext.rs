//! Ergonomic [`CadreApp`] integration wiring [`JobRegistry`] and [`SupervisorHandle`] cleanly
//! into Topcoat's router context without circular crate dependencies.

use cadre_core::Clock;
use cadre_data::CadreApp;

use crate::{job::JobRegistry, supervisor::SupervisorHandle};

/// Extension methods attaching [`JobRegistry`] and [`SupervisorHandle`] onto [`CadreApp`].
pub trait CadreAppJobsExt<C: Clock + Clone>: Sized {
    /// Installs `registry` into the application's router context so HTTP handlers can call
    /// [`crate::enqueue_in`] with compile-time and transaction-time registration checks.
    #[must_use]
    fn with_jobs(self, registry: JobRegistry) -> Self;

    /// Installs a shared [`SupervisorHandle`] into the application's router context so
    /// [`crate::readyz`], [`crate::tracked_upgrade`], and [`crate::shutdown_token`] work
    /// identically both under `Supervisor::serve_until` and in direct `router.handle(...)` tests.
    #[must_use]
    fn with_supervisor(self, handle: SupervisorHandle) -> Self;
}

impl<C: Clock + Clone> CadreAppJobsExt<C> for CadreApp<C> {
    fn with_jobs(self, registry: JobRegistry) -> Self {
        self.with(registry)
    }

    fn with_supervisor(self, handle: SupervisorHandle) -> Self {
        self.with(handle)
    }
}
