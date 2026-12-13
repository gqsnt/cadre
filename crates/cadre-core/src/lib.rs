//! Shared minimal core primitives for Cadre crates:
//! - [`Clock`], [`SystemClock`], [`TestClock`] (injected UTC wall time)
//! - [`Profile`] (explicit deployment profile with no `Default`)
//! - [`PublicOrigin`] (canonical deployment origin)
//! - [`LeafSecurityClass`], [`RateLimitSubject`] (shared request security metadata)
//! - [`Format`] (explicit wire format: HTML vs. JSON / RFC 9457 Problem Details)
//! - [`TxTracker`], [`CommitWitness`], [`AfterCommit`] (ORM-free commit-coupled hooks)
//! - [`RequestRecipient`] (session-to-flash recipient handoff & pending-transition guard)
//! - [`WwwAuthenticate`] (RFC 9110 `WWW-Authenticate` challenge metadata shared between auth & errors)
//!
//! `cadre-core` has zero HTTP or ORM dependencies.
//!
//! # Compile-time guarantees
//!
//! `Profile` deliberately does not implement `Default`, so an app cannot silently boot into
//! relaxed development cookie or detailed-error mode:
//!
//! ```compile_fail
//! use cadre_core::Profile;
//! let _: Profile = Profile::default();
//! ```
//!
//! `Secret<String>` cannot be serialized:
//!
//! ```compile_fail
//! use cadre_core::Secret;
//! fn serializable<T: serde::Serialize>() {}
//! serializable::<Secret<String>>();
//! ```

mod clock;
pub mod env;
mod format;
mod origin;
mod profile;
mod recipient;
mod request_id;
mod secret;
mod signed_query;
mod tx_tracker;

pub use clock::{Clock, SharedClock, SystemClock, TestClock};
pub use env::*;
pub use format::Format;
pub use jiff;
pub use origin::{PublicOrigin, PublicOriginError};
pub use profile::Profile;
pub use recipient::RequestRecipient;
pub use request_id::RequestId;
pub use secret::{SECRET_SERDE_NEWTYPE, Secret, redact_diagnostic, with_secret_serde_check};
pub use signed_query::{SignedQueryDecodeError, VerifiedSignedQuery};
pub use tx_tracker::{
    AfterCommit, AfterCommitError, CommitWitness, QueryGuard, SavepointGuard, TxTracker,
    TxTrackerGuard,
};

/// Security classification used by response policy for a route leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LeafSecurityClass {
    Public,
    Authenticated,
    Signed,
}

/// Authenticated identifiers available to request rate limiting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct RateLimitSubject {
    pub user_id: Option<String>,
    pub api_token_hash: Option<String>,
}

/// RFC 9110 `WWW-Authenticate` challenge header value attached to route metadata (e.g., `"Bearer"`
/// on `Guard::Bearer` routes) so `ErrorLayer` emits the challenge on `401 Unauthorized` responses
/// without coupling `cadre-forms` to `cadre-auth`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WwwAuthenticate(pub &'static str);

impl WwwAuthenticate {
    /// Standard RFC 6750 Bearer token authentication challenge (`WWW-Authenticate: Bearer`).
    pub const BEARER: Self = Self("Bearer");

    /// Returns the raw header value string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}
