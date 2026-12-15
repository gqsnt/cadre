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
//! impl Action for EditItem {
//!     type Backend = DummyBackend;
//!     type Resource = Item;
//!     type Kind = Write;
//!     fn decide(self, _: &u64, _: Option<&()>, _: CredentialGrant<'_, ()>, _: &Item) -> Decision { Decision::Allow }
//! }
//!
//! fn forge<'a>() -> Proof<'a, EditItem> {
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
//! impl Action for EditItem {
//!     type Backend = Backend;
//!     type Resource = Item;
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
//! 4. A mutation accepting one action rejects a different action on the same record.
//!
//! ```compile_fail,E0308
//! use cadre_auth::{Action, Proof, Read, Write};
//! fn apply<A: Action<Kind = Write>>(_: Proof<'_, A>) {}
//! fn wrong<A, V>(read: Proof<'_, V>)
//! where
//!     A: Action<Kind = Write>,
//!     V: Action<Backend = A::Backend, Resource = A::Resource, Kind = Read>,
//! {
//!     apply::<A>(read);
//! }
//! ```
//!
//! Two writes to the same resource also carry distinct permissions.
//!
//! ```compile_fail,E0308
//! use cadre_auth::{Action, Proof, Write};
//! fn wrong<A, B>(proof: Proof<'_, A>) -> Proof<'_, B>
//! where
//!     A: Action<Kind = Write>,
//!     B: Action<Backend = A::Backend, Resource = A::Resource, Kind = Write>,
//! {
//!     proof
//! }
//! ```
//!
//! A tenant grant cannot stand in for the record check, even for the same action.
//!
//! ```compile_fail,E0308
//! use cadre_auth::{Action, Proof, TenantAction, TenantProof, Write};
//! fn after_insert<A>(proof: TenantProof<'_, A>) -> Proof<'_, A>
//! where
//!     A: Action<Kind = Write> + TenantAction<Backend = <A as Action>::Backend, Kind = Write>,
//! {
//!     proof
//! }
//! ```
//!
//! Read permissions cannot carry write transaction authority.
//!
//! ```compile_fail,E0599
//! use cadre_auth::{Action, Proof, Read};
//! fn read<A: Action<Kind = Read>>(proof: Proof<'_, A>) {
//!     let _ = proof.tx_id();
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
//! 8. A read action cannot authorize a write, even on a valid transaction.
//!
//! ```compile_fail,E0271
//! use cadre_auth::{Action, Auth, AuthRecheck, Read};
//! use topcoat::context::Cx;
//! async fn bad_write<A: Action<Kind = Read>, Tx>(
//!     cx: &Cx, tx: &mut Tx, action: A, record: &A::Resource,
//! ) where A::Backend: AuthRecheck<Tx> {
//!     let _ = Auth::<A::Backend>::authorize_in_tx(cx, tx, action, record).await;
//! }
//! ```
//!
//! 9. A write action cannot use admission state alone.
//!
//! ```compile_fail,E0271
//! use cadre_auth::{Action, Auth, Write};
//! use topcoat::context::Cx;
//! fn bad_read<A: Action<Kind = Write>>(cx: &Cx, action: A, record: &A::Resource) {
//!     let _ = Auth::<A::Backend>::authorize_read(cx, action, record);
//! }
//! ```
//!
//! A proof cannot escape the record's lifetime.
//!
//! ```compile_fail,E0515
//! use cadre_auth::{Action, Auth, Proof, Read};
//! use topcoat::context::Cx;
//! fn escape<A: Action<Kind = Read>>(cx: &Cx, action: A, record: A::Resource) -> Proof<'_, A> {
//!     Auth::<A::Backend>::authorize_read(cx, action, &record).unwrap()
//! }
//! ```
//!
//! Matching tenant IDs alone cannot substitute another backend.
//!
//! ```compile_fail,E0271
//! use cadre_auth::{Action, Auth, AuthBackend, Read};
//! use topcoat::context::Cx;
//! fn other_backend<A, B>(cx: &Cx, action: A, record: &A::Resource)
//! where
//!     A: Action<Kind = Read>,
//!     B: AuthBackend<TenantId = <A::Backend as AuthBackend>::TenantId>,
//! {
//!     let _ = Auth::<B>::authorize_read(cx, action, record);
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

pub mod rules;
#[doc(hidden)]
pub mod unified;
pub use action::{
    Action, ActionKind, CredentialGrant, Decision, Proof, Read, TenantAction, TenantProof, Write,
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
