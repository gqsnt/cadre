//! Request-scoped flash recipient identity shared between `cadre-auth` and `cadre-forms`
//! without coupling the two crates.
//!
//! `AuthLayer` installs a [`RequestRecipient`] slot into `Cx` initialized with the active
//! session's hash (if signed in), and `SessionCookie::stage()` updates the slot on same-request
//! `login`/`rotate`/`logout` so a flash message staged right after `login_in_tx` + `stage()`
//! binds cleanly to the newly issued session!

use std::sync::{Arc, Mutex};

/// Shared per-request slot holding the active authenticated session recipient identifier, if any.
#[derive(Clone, Default)]
pub struct RequestRecipient {
    slot: Arc<Mutex<Option<String>>>,
}

impl std::fmt::Debug for RequestRecipient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let present = self.get().is_some();
        f.debug_struct("RequestRecipient")
            .field("authenticated", &present)
            .finish()
    }
}

impl RequestRecipient {
    /// Creates a recipient slot optionally initialized with an authenticated session identifier.
    #[must_use]
    pub fn new(initial: Option<String>) -> Self {
        Self {
            slot: Arc::new(Mutex::new(initial)),
        }
    }

    /// Reads the current authenticated recipient identifier, if signed in.
    #[must_use]
    pub fn get(&self) -> Option<String> {
        self.slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Updates the recipient identifier (called by `cadre-auth` when a session transitions).
    pub fn set(&self, next: Option<String>) {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = next;
    }
}
