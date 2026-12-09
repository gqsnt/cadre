//! Shared minimal core primitives for Cadre crates:
//! - [`Clock`], [`SystemClock`], [`TestClock`] (injected UTC wall time)
//! - [`Profile`] (explicit deployment profile with no `Default`)
//! - [`Format`] (explicit wire format: HTML vs. JSON / RFC 9457 Problem Details)
//!
//! `cadre-core` has a single dependency (`jiff`), zero proc macros, and zero HTTP or ORM dependencies.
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

mod clock;
mod format;
mod profile;
mod recipient;
mod tx_tracker;

pub use clock::{Clock, SystemClock, TestClock};
pub use format::Format;
pub use profile::Profile;
pub use recipient::RequestRecipient;
pub use tx_tracker::{TxTracker, TxTrackerGuard};
