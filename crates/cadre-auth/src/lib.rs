//! Plain-Rust authentication, multi-tenancy, constant-time CSRF, deny-by-default
//! route policies (`PolicyGroup` & `.protected`), unforgeable single-step
//! transactional authorization proofs, and transactional commit-first session
//! lifecycle (`login_in_tx`, `rotate_in_tx`, `logout_in_tx`, `SessionCookie`)
//! over `cadre-route` + Topcoat `0.12.1` — with zero proc macros and zero ORM dependency.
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
//! use cadre_auth::{Action, AuthBackend, BearerHash, BearerRecord, CredentialGrant, Decision, NewSession, Proof, Resource, RotateOutcome, SessionRecord, Write};
//! use jiff::Timestamp;
//! use topcoat::{Result, session::TokenHash};
//!
//! struct DummyBackend;
//! impl AuthBackend for DummyBackend {
//!     type User = u64;
//!     type TenantId = u64;
//!     type Membership = ();
//!     type BearerGrant = ();
//!     type SessionMeta = ();
//!     async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> { Ok(None) }
//!     async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<u64, (), u64>>> { Ok(None) }
//!     async fn load_membership(&self, _: &u64, _: &u64) -> Result<Option<()>> { Ok(None) }
//!     async fn create_session(&self, _: NewSession<'_, u64, ()>) -> Result<()> { Ok(()) }
//!     async fn rotate_session(&self, _: &TokenHash, _: NewSession<'_, u64, ()>, _: Timestamp) -> Result<RotateOutcome> { Ok(RotateOutcome::Rotated) }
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
//!     type Kind = Write;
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
//! use cadre_auth::{Action, Auth, AuthBackend, AuthRecheck, BearerHash, BearerRecord, CredentialGrant, Decision, NewSession, Resource, RotateOutcome, SessionRecord, Write};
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
//!     type SessionMeta = ();
//!     async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> { Ok(None) }
//!     async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<u64, (), u64>>> { Ok(None) }
//!     async fn load_membership(&self, _: &u64, _: &u64) -> Result<Option<()>> { Ok(None) }
//!     async fn create_session(&self, _: NewSession<'_, u64, ()>) -> Result<()> { Ok(()) }
//!     async fn rotate_session(&self, _: &TokenHash, _: NewSession<'_, u64, ()>, _: Timestamp) -> Result<RotateOutcome> { Ok(RotateOutcome::Rotated) }
//!     async fn revoke_session(&self, _: &TokenHash, _: Timestamp) -> Result<bool> { Ok(true) }
//! }
//! impl AuthRecheck<RealTx<'_>> for Backend {
//!     async fn recheck_session_in_tx(&self, _: &mut RealTx<'_>, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> { Ok(None) }
//!     async fn recheck_bearer_in_tx(&self, _: &mut RealTx<'_>, _: &BearerHash) -> Result<Option<BearerRecord<u64, (), u64>>> { Ok(None) }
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
//!     type Kind = Write;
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
//! use cadre_auth::{Action, AuthBackend, BearerHash, BearerRecord, CredentialGrant, Decision, NewSession, Proof, Read, ReadProof, Resource, RotateOutcome, SessionRecord, Write};
//! use jiff::Timestamp;
//! use topcoat::{Result, session::TokenHash};
//!
//! struct Backend;
//! impl AuthBackend for Backend {
//!     type User = u64;
//!     type TenantId = u64;
//!     type Membership = ();
//!     type BearerGrant = ();
//!     type SessionMeta = ();
//!     async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> { Ok(None) }
//!     async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<u64, (), u64>>> { Ok(None) }
//!     async fn load_membership(&self, _: &u64, _: &u64) -> Result<Option<()>> { Ok(None) }
//!     async fn create_session(&self, _: NewSession<'_, u64, ()>) -> Result<()> { Ok(()) }
//!     async fn rotate_session(&self, _: &TokenHash, _: NewSession<'_, u64, ()>, _: Timestamp) -> Result<RotateOutcome> { Ok(RotateOutcome::Rotated) }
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
//!     type Kind = Read;
//!     fn decide(self, _: &u64, _: Option<&()>, _: CredentialGrant<'_, ()>, _: &Item) -> Decision { Decision::Allow }
//! }
//! #[derive(Clone, Copy)]
//! struct EditItem;
//! impl Action<Backend, Item> for EditItem {
//!     type Kind = Write;
//!     fn decide(self, _: &u64, _: Option<&()>, _: CredentialGrant<'_, ()>, _: &Item) -> Decision { Decision::Allow }
//! }
//! fn requires_tx_proof(_proof: Proof<'_, Backend, Item, EditItem>) {}
//! fn pass_read_proof(read: ReadProof<'_, Backend, Item, ViewItem>) {
//!     requires_tx_proof(read);
//! }
//! ```
//!
//! 5. `SessionCookie<'cx, B>` is lifetime-bound to `cx` (cannot escape its request):
//!
//! ```compile_fail
//! use cadre_auth::{Auth, AuthBackend, AuthSessionTx, BearerHash, BearerRecord, NewSession, RotateOutcome, SessionCookie, SessionRecord};
//! use jiff::Timestamp;
//! use topcoat::{Result, context::Cx, session::TokenHash};
//!
//! struct Backend;
//! impl AuthBackend for Backend {
//!     type User = u64;
//!     type TenantId = u64;
//!     type Membership = ();
//!     type BearerGrant = ();
//!     type SessionMeta = ();
//!     async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> { Ok(None) }
//!     async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<u64, (), u64>>> { Ok(None) }
//!     async fn load_membership(&self, _: &u64, _: &u64) -> Result<Option<()>> { Ok(None) }
//!     async fn create_session(&self, _: NewSession<'_, u64, ()>) -> Result<()> { Ok(()) }
//!     async fn rotate_session(&self, _: &TokenHash, _: NewSession<'_, u64, ()>, _: Timestamp) -> Result<RotateOutcome> { Ok(RotateOutcome::Rotated) }
//!     async fn revoke_session(&self, _: &TokenHash, _: Timestamp) -> Result<bool> { Ok(true) }
//! }
//! struct FakeTx;
//! impl AuthSessionTx<FakeTx> for Backend {
//!     async fn create_session_in_tx(&self, _: &mut FakeTx, _: NewSession<'_, u64, ()>) -> Result<()> { Ok(()) }
//!     async fn rotate_session_in_tx(&self, _: &mut FakeTx, _: &TokenHash, _: NewSession<'_, u64, ()>, _: Timestamp) -> Result<RotateOutcome> { Ok(RotateOutcome::Rotated) }
//!     async fn revoke_session_in_tx(&self, _: &mut FakeTx, _: &TokenHash, _: Timestamp) -> Result<bool> { Ok(true) }
//! }
//! async fn escape(cx: &Cx, tx: &mut FakeTx) -> Result<SessionCookie<'static, Backend>> {
//!     Auth::<Backend>::login_in_tx(cx, tx, &1).await
//! }
//! ```
//!
//! 6. Passing a raw pool instead of a transaction to `login_in_tx` fails at compile time:
//!
//! ```compile_fail
//! use cadre_auth::{Auth, AuthBackend, BearerHash, BearerRecord, NewSession, RotateOutcome, SessionRecord};
//! use jiff::Timestamp;
//! use topcoat::{Result, context::Cx, session::TokenHash};
//!
//! struct Backend;
//! impl AuthBackend for Backend {
//!     type User = u64;
//!     type TenantId = u64;
//!     type Membership = ();
//!     type BearerGrant = ();
//!     type SessionMeta = ();
//!     async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> { Ok(None) }
//!     async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<u64, (), u64>>> { Ok(None) }
//!     async fn load_membership(&self, _: &u64, _: &u64) -> Result<Option<()>> { Ok(None) }
//!     async fn create_session(&self, _: NewSession<'_, u64, ()>) -> Result<()> { Ok(()) }
//!     async fn rotate_session(&self, _: &TokenHash, _: NewSession<'_, u64, ()>, _: Timestamp) -> Result<RotateOutcome> { Ok(RotateOutcome::Rotated) }
//!     async fn revoke_session(&self, _: &TokenHash, _: Timestamp) -> Result<bool> { Ok(true) }
//! }
//! struct RawPool;
//! async fn bad(cx: &Cx, pool: &mut RawPool) {
//!     let _ = Auth::<Backend>::login_in_tx(cx, pool, &1).await;
//! }
//! ```
//!
//! 7. When `SessionMeta` does not implement `Default`, calling `Auth::login` without metadata fails at compile time:
//!
//! ```compile_fail
//! use cadre_auth::{Auth, AuthBackend, BearerHash, BearerRecord, NewSession, RotateOutcome, SessionRecord};
//! use jiff::Timestamp;
//! use topcoat::{Result, context::Cx, session::TokenHash};
//!
//! struct RequiredMeta { user_agent: String }
//! struct Backend;
//! impl AuthBackend for Backend {
//!     type User = u64;
//!     type TenantId = u64;
//!     type Membership = ();
//!     type BearerGrant = ();
//!     type SessionMeta = RequiredMeta;
//!     async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> { Ok(None) }
//!     async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<u64, (), u64>>> { Ok(None) }
//!     async fn load_membership(&self, _: &u64, _: &u64) -> Result<Option<()>> { Ok(None) }
//!     async fn create_session(&self, _: NewSession<'_, u64, RequiredMeta>) -> Result<()> { Ok(()) }
//!     async fn rotate_session(&self, _: &TokenHash, _: NewSession<'_, u64, RequiredMeta>, _: Timestamp) -> Result<RotateOutcome> { Ok(RotateOutcome::Rotated) }
//!     async fn revoke_session(&self, _: &TokenHash, _: Timestamp) -> Result<bool> { Ok(true) }
//! }
//! async fn forgot_meta(cx: &Cx) {
//!     let _ = Auth::<Backend>::login(cx, &1).await;
//! }
//! ```
//!
//! 8. A read-only action (`type Kind = Read;`) cannot mint a write `Proof` via `authorize_in_tx` (caught immediately by `cargo check` and `rust-analyzer`):
//!
//! ```compile_fail
//! use cadre_auth::{Action, Auth, AuthBackend, AuthRecheck, BearerHash, BearerRecord, CredentialGrant, Decision, NewSession, Read, Resource, RotateOutcome, SessionRecord};
//! use jiff::Timestamp;
//! use topcoat::{Result, context::Cx, session::TokenHash};
//!
//! struct FakeTx;
//! struct Backend;
//! impl AuthBackend for Backend {
//!     type User = u64;
//!     type TenantId = u64;
//!     type Membership = ();
//!     type BearerGrant = ();
//!     type SessionMeta = ();
//!     async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> { Ok(None) }
//!     async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<u64, (), u64>>> { Ok(None) }
//!     async fn load_membership(&self, _: &u64, _: &u64) -> Result<Option<()>> { Ok(None) }
//!     async fn create_session(&self, _: NewSession<'_, u64, ()>) -> Result<()> { Ok(()) }
//!     async fn rotate_session(&self, _: &TokenHash, _: NewSession<'_, u64, ()>, _: Timestamp) -> Result<RotateOutcome> { Ok(RotateOutcome::Rotated) }
//!     async fn revoke_session(&self, _: &TokenHash, _: Timestamp) -> Result<bool> { Ok(true) }
//! }
//! impl AuthRecheck<FakeTx> for Backend {
//!     async fn recheck_session_in_tx(&self, _: &mut FakeTx, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> { Ok(None) }
//!     async fn recheck_bearer_in_tx(&self, _: &mut FakeTx, _: &BearerHash) -> Result<Option<BearerRecord<u64, (), u64>>> { Ok(None) }
//!     async fn load_membership_in_tx(&self, _: &mut FakeTx, _: &u64, _: &u64) -> Result<Option<()>> { Ok(None) }
//! }
//! struct Item(u64);
//! impl Resource for Item {
//!     type TenantId = u64;
//!     fn tenant_id(&self) -> Option<&u64> { Some(&self.0) }
//! }
//! #[derive(Clone, Copy)]
//! struct ViewItem;
//! impl Action<Backend, Item> for ViewItem {
//!     type Kind = Read;
//!     fn decide(self, _: &u64, _: Option<&()>, _: CredentialGrant<'_, ()>, _: &Item) -> Decision { Decision::Allow }
//! }
//! async fn bad_write_proof(cx: &Cx, tx: &mut FakeTx, item: &Item) {
//!     let _ = Auth::<Backend>::authorize_in_tx(cx, tx, ViewItem, item).await;
//! }
//! ```
//!
//! 9. A mutating action (`type Kind = Write;`) cannot use `authorize_read`:
//!
//! ```compile_fail
//! use cadre_auth::{Action, Auth, AuthBackend, BearerHash, BearerRecord, CredentialGrant, Decision, NewSession, Resource, RotateOutcome, SessionRecord, Write};
//! use jiff::Timestamp;
//! use topcoat::{Result, context::Cx, session::TokenHash};
//!
//! struct Backend;
//! impl AuthBackend for Backend {
//!     type User = u64;
//!     type TenantId = u64;
//!     type Membership = ();
//!     type BearerGrant = ();
//!     type SessionMeta = ();
//!     async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> { Ok(None) }
//!     async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<u64, (), u64>>> { Ok(None) }
//!     async fn load_membership(&self, _: &u64, _: &u64) -> Result<Option<()>> { Ok(None) }
//!     async fn create_session(&self, _: NewSession<'_, u64, ()>) -> Result<()> { Ok(()) }
//!     async fn rotate_session(&self, _: &TokenHash, _: NewSession<'_, u64, ()>, _: Timestamp) -> Result<RotateOutcome> { Ok(RotateOutcome::Rotated) }
//!     async fn revoke_session(&self, _: &TokenHash, _: Timestamp) -> Result<bool> { Ok(true) }
//! }
//! struct Item(u64);
//! impl Resource for Item {
//!     type TenantId = u64;
//!     fn tenant_id(&self) -> Option<&u64> { Some(&self.0) }
//! }
//! #[derive(Clone, Copy)]
//! struct EditItem;
//! impl Action<Backend, Item> for EditItem {
//!     type Kind = Write;
//!     fn decide(self, _: &u64, _: Option<&()>, _: CredentialGrant<'_, ()>, _: &Item) -> Decision { Decision::Allow }
//! }
//! fn bad_read_proof(cx: &Cx, item: &Item) {
//!     let _ = Auth::<Backend>::authorize_read(cx, EditItem, item);
//! }
//! ```
//!
//! 10. `SessionCookie` has no bare `.stage()` method — it must be committed via `tx.commit_and(cookie)`:
//!
//! ```compile_fail
//! use cadre_auth::{AuthBackend, BearerHash, BearerRecord, NewSession, RotateOutcome, SessionCookie, SessionRecord};
//! use jiff::Timestamp;
//! use topcoat::{Result, session::TokenHash};
//!
//! struct Backend;
//! impl AuthBackend for Backend {
//!     type User = u64;
//!     type TenantId = u64;
//!     type Membership = ();
//!     type BearerGrant = ();
//!     type SessionMeta = ();
//!     async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> { Ok(None) }
//!     async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<u64, (), u64>>> { Ok(None) }
//!     async fn load_membership(&self, _: &u64, _: &u64) -> Result<Option<()>> { Ok(None) }
//!     async fn create_session(&self, _: NewSession<'_, u64, ()>) -> Result<()> { Ok(()) }
//!     async fn rotate_session(&self, _: &TokenHash, _: NewSession<'_, u64, ()>, _: Timestamp) -> Result<RotateOutcome> { Ok(RotateOutcome::Rotated) }
//!     async fn revoke_session(&self, _: &TokenHash, _: Timestamp) -> Result<bool> { Ok(true) }
//! }
//! fn stage_after_rollback(cookie: SessionCookie<'_, Backend>) {
//!     let _ = cookie.stage();
//! }
//! ```

mod action;
mod backend;
mod delegated;
mod guest_csrf;
mod layer;
mod password;
mod policy;
mod signed;
mod token;

pub use action::{
    Action, ActionKind, CredentialGrant, Decision, Proof, Read, ReadProof, TenantAction,
    TenantProof, TenantReadProof, Write,
};
pub use backend::{
    AuthBackend, AuthRecheck, AuthSessionTx, BearerBinding, BearerLabel, BearerRecord, NewSession,
    Resource, RotateOutcome, SessionRecord,
};
pub use cadre_core::{
    AfterCommit, Clock, CommitWitness, Format, Profile, SystemClock, TestClock, VerifiedSignedQuery,
};
pub use delegated::{
    ActorId, DelegatedAction, DelegatedAuthBackend, DelegatedAuthError, DelegatedGrant,
    DelegatedProof, authorize_delegated,
};
pub use guest_csrf::{guest_csrf_token, verify_guest_csrf};
pub use layer::{
    Auth, AuthLayer, Identity, LoginOptions, SessionCookie, sign_head_route_url_from_cx,
    sign_route_url_from_cx,
};
pub use password::{PasswordHashError, PasswordHasher, PasswordHasherConfig, VerifyOutcome};
pub use policy::{
    Access, BindingPolicyExt, Guard, GuestCsrf, GuestCsrfExt, PolicyError, PolicyErrors,
    PolicyGroup, RoutePolicy, TenantScope, verify_guest_csrf_routes,
};
pub use signed::{
    SignedHref, SignedUrlConfig, SignedUrlError, SignedUrlKeyRing, sign_url, verify_signed_request,
};
pub use token::{
    BearerHash, constant_time_eq, generate_csrf_token, generate_token, token_hash_hex,
};
