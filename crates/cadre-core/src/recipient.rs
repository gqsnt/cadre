//! Request-scoped flash recipient identity shared between `cadre-auth` and `cadre-forms`
//! without coupling the two crates.
//!
//! `AuthLayer` installs a [`RequestRecipient`] slot into `Cx` initialized with the active
//! session's hash (if signed in). When `login_in_tx` / `rotate_in_tx` / `logout_in_tx` mints a
//! pending `SessionCookie`, it marks `pending_transition = true` so `Flash::put_redirect` fails
//! fast if called before `tx.commit_and(session_cookie).await?`, preventing flashes from silently
//! binding to the pre-login or pre-logout identity.

use std::sync::{Arc, Mutex};

#[derive(Default)]
struct RecipientState {
    recipient: Option<String>,
    pending_transition: bool,
}

/// Shared per-request slot holding the active authenticated session recipient identifier (if any)
/// and whether an uncommitted session cookie transition is pending.
#[derive(Clone, Default)]
pub struct RequestRecipient {
    state: Arc<Mutex<RecipientState>>,
}

impl std::fmt::Debug for RequestRecipient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("RequestRecipient")
            .field("authenticated", &guard.recipient.is_some())
            .field("pending_transition", &guard.pending_transition)
            .finish()
    }
}

impl RequestRecipient {
    /// Creates a recipient slot optionally initialized with an authenticated session identifier.
    #[must_use]
    pub fn new(initial: Option<String>) -> Self {
        Self {
            state: Arc::new(Mutex::new(RecipientState {
                recipient: initial,
                pending_transition: false,
            })),
        }
    }

    /// Reads the current authenticated recipient identifier, if signed in.
    #[must_use]
    pub fn get(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .recipient
            .clone()
    }

    /// Updates the recipient identifier and clears any pending transition flag.
    pub fn set(&self, next: Option<String>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.recipient = next;
        guard.pending_transition = false;
    }

    /// Marks whether an uncommitted session transition (`SessionCookie`) is currently pending.
    pub fn set_pending_transition(&self, pending: bool) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.pending_transition = pending;
    }

    /// Returns `true` if an uncommitted `SessionCookie` exists on this request.
    #[must_use]
    pub fn has_pending_transition(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pending_transition
    }
}
