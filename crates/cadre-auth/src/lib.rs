//! Plain-Rust authentication, multi-tenancy, constant-time CSRF, deny-by-default
//! route policies (`PolicyGroup` & `.protected`), and unforgeable single-step
//! transactional authorization proofs over `cadre-route` + Topcoat `0.12.1` —
//! with zero proc macros and zero ORM dependency.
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
//! 2. `Proof` has private fields — application code cannot forge an authorization proof:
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
//! 3. Calling `Auth::authorize_in_tx(cx, &mut wrong_type, ...)` outside a valid `AuthRecheck<Tx>` transaction fails to compile:
//!
//! ```compile_fail
//! use cadre_auth::{Action, Auth, AuthBackend, AuthRecheck, BearerHash, BearerRecord, CredentialGrant, Decision, NewSession, Resource, RotateOutcome, SessionRecord};
//! use jiff::Timestamp;
//! use topcoat::{Result, context::Cx, session::TokenHash};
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
//! async fn wrong_executor(cx: &Cx, item: &Item) -> Result<()> {
//!     let mut bad = NotATx;
//!     let _proof = Auth::<Backend>::authorize_in_tx(cx, &mut bad, EditItem, item).await?;
//!     Ok(())
//! }
//! ```
//!
//! 4. A mutation service accepting `Proof` rejects a non-transactional `ReadProof` at compile time:
//!
//! ```compile_fail
//! use cadre_auth::{Action, AuthBackend, BearerHash, BearerRecord, CredentialGrant, Decision, NewSession, Proof, ReadProof, Resource, RotateOutcome, SessionRecord};
//! use jiff::Timestamp;
//! use topcoat::{Result, session::TokenHash};
//!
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
//! struct Item(u64);
//! impl Resource for Item {
//!     type TenantId = u64;
//!     fn tenant_id(&self) -> Option<&u64> { Some(&self.0) }
//! }
//! #[derive(Clone, Copy)]
//! struct ViewItem;
//! impl Action<Backend, Item> for ViewItem {
//!     const WRITES: bool = false;
//!     fn decide(self, _: &u64, _: Option<&()>, _: CredentialGrant<'_, ()>, _: &Item) -> Decision { Decision::Allow }
//! }
//! fn requires_tx_proof(_proof: Proof<'_, Backend, Item, ViewItem>) {}
//! fn pass_read_proof(read: ReadProof<'_, Backend, Item, ViewItem>) {
//!     requires_tx_proof(read);
//! }
//! ```
//!
//! 5. `PendingLogin<'cx, B>` is lifetime-bound to `cx` — it cannot escape its request (`'static` fails to compile):
//!
//! ```compile_fail
//! use cadre_auth::{Auth, AuthBackend, BearerHash, BearerRecord, NewSession, PendingLogin, RotateOutcome, SessionRecord};
//! use jiff::Timestamp;
//! use topcoat::{Result, context::Cx, session::TokenHash};
//!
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
//! fn escape(cx: &Cx) -> Result<PendingLogin<'static, Backend>> {
//!     Auth::<Backend>::prepare_login(cx, &1)
//! }
//! ```

mod action;
mod backend;
mod layer;
mod policy;
mod token;

pub use action::{
    Action, CredentialGrant, Decision, Proof, ReadProof, TenantAction, TenantProof, TenantReadProof,
};
pub use backend::{
    AuthBackend, AuthRecheck, BearerRecord, NewSession, Resource, RotateOutcome, SessionRecord,
};
pub use cadre_core::{Clock, Format, Profile, SystemClock, TestClock};
pub use layer::{Auth, AuthLayer, PendingLogin, PendingLogout, PendingRotation};
pub use policy::{
    Access, BindingPolicyExt, Guard, PolicyError, PolicyErrors, PolicyGroup, RoutePolicy,
    TenantScope,
};
pub use token::{
    BearerHash, constant_time_eq, generate_csrf_token, generate_token, token_hash_hex,
};
