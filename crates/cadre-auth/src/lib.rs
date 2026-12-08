//! Plain-Rust authentication, multi-tenancy, constant-time CSRF, deny-by-default
//! route policies, and unforgeable transactional authorization proofs over
//! `cadre-route` + Topcoat `0.12.1` — with zero proc macros and zero ORM dependency.
//!
//! # Compile-time guarantees
//!
//! 1. `Profile` deliberately has no `Default` (cannot silently boot into dev cookie mode):
//!
//! ```compile_fail
//! use cadre_auth::Profile;
//! let _: Profile = Profile::default();
//! ```
//!
//! 2. `Proof` has a private constructor — application code cannot forge an authorization proof:
//!
//! ```compile_fail
//! use cadre_auth::{Action, AuthBackend, BearerHash, BearerRecord, CredentialGrant, Decision, NewSession, Proof, Resource, RotateOutcome, SessionRecord};
//! use jiff::Timestamp;
//! use topcoat::{Result, session::TokenHash};
//!
//! struct DummyBackend;
//! impl AuthBackend for DummyBackend {
//!     type User = u64;
//!     type TenantId = u64;
//!     type Membership = ();
//!     type BearerGrant = ();
//!     async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> { Ok(None) }
//!     async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<u64, ()>>> { Ok(None) }
//!     async fn load_membership(&self, _: &u64, _: &u64) -> Result<Option<()>> { Ok(None) }
//!     async fn create_session(&self, _: NewSession<'_, u64>) -> Result<()> { Ok(()) }
//!     async fn rotate_session(&self, _: &TokenHash, _: NewSession<'_, u64>, _: Timestamp) -> Result<RotateOutcome> { Ok(RotateOutcome::Rotated) }
//!     async fn revoke_session(&self, _: &TokenHash, _: Timestamp) -> Result<bool> { Ok(true) }
//! }
//!
//! struct Item(u64);
//! impl Resource for Item {
//!     type TenantId = u64;
//!     fn tenant_id(&self) -> Option<&u64> { Some(&self.0) }
//! }
//!
//! #[derive(Clone, Copy)]
//! struct EditItem;
//! impl Action<DummyBackend, Item> for EditItem {
//!     fn decide(self, _: &u64, _: Option<&()>, _: CredentialGrant<'_, ()>, _: &Item) -> Decision { Decision::Allow }
//! }
//!
//! fn forge<'a>() -> Proof<'a, DummyBackend, Item, EditItem> {
//!     Proof {}
//! }
//! ```
//!
//! 3. Calling `proof.recheck(&mut wrong_type)` outside a valid `AuthRecheck<Tx>` transaction fails to compile:
//!
//! ```compile_fail
//! use cadre_auth::{Action, AuthBackend, AuthRecheck, BearerHash, BearerRecord, CredentialGrant, Decision, NewSession, Proof, Resource, RotateOutcome, SessionRecord};
//! use jiff::Timestamp;
//! use topcoat::{Result, session::TokenHash};
//!
//! struct RealTx<'t>(&'t mut u64);
//! struct NotATx;
//! struct Backend;
//! impl AuthBackend for Backend {
//!     type User = u64;
//!     type TenantId = u64;
//!     type Membership = ();
//!     type BearerGrant = ();
//!     async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> { Ok(None) }
//!     async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<u64, ()>>> { Ok(None) }
//!     async fn load_membership(&self, _: &u64, _: &u64) -> Result<Option<()>> { Ok(None) }
//!     async fn create_session(&self, _: NewSession<'_, u64>) -> Result<()> { Ok(()) }
//!     async fn rotate_session(&self, _: &TokenHash, _: NewSession<'_, u64>, _: Timestamp) -> Result<RotateOutcome> { Ok(RotateOutcome::Rotated) }
//!     async fn revoke_session(&self, _: &TokenHash, _: Timestamp) -> Result<bool> { Ok(true) }
//! }
//! impl AuthRecheck<RealTx<'_>> for Backend {
//!     async fn recheck_session_in_tx(&self, _: &mut RealTx<'_>, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> { Ok(None) }
//!     async fn recheck_bearer_in_tx(&self, _: &mut RealTx<'_>, _: &BearerHash) -> Result<Option<BearerRecord<u64, ()>>> { Ok(None) }
//!     async fn load_membership_in_tx(&self, _: &mut RealTx<'_>, _: &u64, _: &u64) -> Result<Option<()>> { Ok(None) }
//! }
//!
//! struct Item(u64);
//! impl Resource for Item {
//!     type TenantId = u64;
//!     fn tenant_id(&self) -> Option<&u64> { Some(&self.0) }
//! }
//!
//! #[derive(Clone, Copy)]
//! struct EditItem;
//! impl Action<Backend, Item> for EditItem {
//!     fn decide(self, _: &u64, _: Option<&()>, _: CredentialGrant<'_, ()>, _: &Item) -> Decision { Decision::Allow }
//! }
//!
//! async fn wrong_executor(proof: Proof<'_, Backend, Item, EditItem>) -> Result<()> {
//!     let mut bad = NotATx;
//!     proof.recheck(&mut bad).await
//! }
//! ```

mod action;
mod backend;
mod clock;
mod layer;
mod policy;
mod profile;
mod token;

pub use action::{Action, CredentialGrant, Decision, Proof, TenantAction, TenantProof};
pub use backend::{
    AuthBackend, AuthRecheck, BearerRecord, NewSession, Resource, RotateOutcome, SessionRecord,
};
pub use clock::{Clock, SystemClock, TestClock};
pub use layer::{Auth, AuthLayer};
pub use policy::{
    Access, BindingPolicyExt, Guard, PolicyError, PolicyErrors, RoutePolicy, TenantScope,
};
pub use profile::Profile;
pub use token::{
    BearerHash, constant_time_eq, generate_csrf_token, generate_token, token_hash_hex,
};
