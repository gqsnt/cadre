//! Unified [`AuthLayer`] at `Some("/")`, [`Auth<B>`] facade, raw `Cookie` header parsing,
//! constant-time CSRF enforcement with bounded URL-encoded `_csrf` stripping, commit-first
//! session lifecycle (`login`, `rotate`, `logout`), and fail-closed handler accessors.

use std::{
    fmt,
    sync::{Arc, OnceLock},
};

use cadre_core::{Clock, Profile, SystemClock};
use cadre_route::Mountable;
use http::header;
use jiff::{SignedDuration, Timestamp};
use topcoat::{
    Error, Result,
    context::{Cx, try_context},
    cookie::{Cookie, CookieLayer, Cookies, SameSite, cookies},
    router::{
        Body, Layer, LayerFuture, Next, Path, Router, RouterBuilder,
        error::{forbidden, not_found, unauthorized},
        request::{Bytes, FromRequest, content_type, headers},
        try_route,
    },
    session::{Token, TokenHash},
    view::{BoxView, ViewExt, view},
};

use crate::{
    action::{
        Action, CredentialGrant, Decision, Proof, ReadProof, TenantAction, TenantProof,
        TenantReadProof, check_read_only_action, check_write_on_safe_method, decision_to_result,
    },
    backend::{AuthBackend, AuthRecheck, NewSession, Resource, RotateOutcome},
    policy::{Access, Guard, PolicyErrors, RoutePolicy, verify_router_policies},
    token::{BearerHash, constant_time_eq, generate_csrf_token, generate_token},
};

const DEFAULT_SESSION_TTL_HOURS: i64 = 24;

struct AuthInner<B: AuthBackend> {
    backend: B,
    clock: Arc<dyn Clock>,
    profile: Profile,
    cookie_name: String,
    session_ttl: SignedDuration,
}

impl<B: AuthBackend> AuthInner<B> {
    fn build_session_cookie(&self, raw_token: String) -> Cookie<'static> {
        Cookie::build((self.cookie_name.clone(), raw_token))
            .path("/")
            .http_only(true)
            .secure(self.profile.secure_cookies())
            .same_site(SameSite::Lax)
            .build()
    }

    fn build_expired_cookie(&self) -> Cookie<'static> {
        Cookie::build((self.cookie_name.clone(), String::new()))
            .path("/")
            .http_only(true)
            .secure(self.profile.secure_cookies())
            .same_site(SameSite::Lax)
            .max_age(topcoat::cookie::time::Duration::ZERO)
            .build()
    }
}

enum ResolvedCredential<B: AuthBackend> {
    Session {
        token_hash: TokenHash,
        csrf_token: String,
    },
    Bearer {
        token_hash: BearerHash,
        grant: B::BearerGrant,
    },
}

struct ResolvedAuth<B: AuthBackend> {
    user: B::User,
    credential: ResolvedCredential<B>,
}

impl<B: AuthBackend> ResolvedAuth<B> {
    fn user(&self) -> &B::User {
        &self.user
    }

    fn grant(&self) -> CredentialGrant<'_, B::BearerGrant> {
        match &self.credential {
            ResolvedCredential::Session { .. } => CredentialGrant::Session,
            ResolvedCredential::Bearer { grant, .. } => CredentialGrant::Bearer(grant),
        }
    }
}

enum LiveGrant<G> {
    Session,
    Bearer(G),
}

enum SessionTransition<B: AuthBackend> {
    Active(ResolvedAuth<B>),
    LoggedOut,
}

/// Private request-scoped admission frame installed exclusively by [`AuthLayer`].
struct AuthFrame<B: AuthBackend> {
    inner: Arc<AuthInner<B>>,
    is_safe: bool,
    resolved: Option<ResolvedAuth<B>>,
    transition: OnceLock<SessionTransition<B>>,
    tenant_id: Option<B::TenantId>,
    membership: Option<B::Membership>,
}

impl<B: AuthBackend> AuthFrame<B> {
    fn current_resolved(&self) -> Option<&ResolvedAuth<B>> {
        match self.transition.get() {
            Some(SessionTransition::Active(resolved)) => Some(resolved),
            Some(SessionTransition::LoggedOut) => None,
            None => self.resolved.as_ref(),
        }
    }

    fn current_membership(&self) -> Option<&B::Membership> {
        if matches!(self.transition.get(), Some(SessionTransition::LoggedOut)) {
            return None;
        }
        self.membership.as_ref()
    }
}

/// Application-level authentication & authorization handle.
///
/// Create a concrete type alias in your app (e.g. `pub type AppAuth = Auth<BackroomAuth>;`)
/// so handlers call `AppAuth::user(cx)?`, `AppAuth::authorize(cx, RefundOrder, &order)?`,
/// `AppAuth::can(cx, RefundOrder, &order)?`, `AppAuth::csrf_field(cx)?`, and
/// `AppAuth::login(cx, &user).await?` with **zero turbofish**.
///
/// Mount `&auth` onto `RouterBuilder` with `.mount(&auth)` (via `cadre_route::RouterBuilderExt`)
/// — this automatically installs `AuthLayer` inside Topcoat's `CookieLayer` in the exact
/// right order so apps cannot mis-order cookies vs. auth.
pub struct Auth<B: AuthBackend> {
    inner: Arc<AuthInner<B>>,
}

impl<B: AuthBackend> Clone for Auth<B> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<B: AuthBackend> Auth<B> {
    /// Creates a new [`Auth`] instance with an explicit [`Profile`] (no `Default`)
    /// and bare session cookie base name (e.g. `"backroom_session"`).
    ///
    /// Uses [`SystemClock`] and a 24-hour session TTL by default; override with
    /// [`with_clock`](Self::with_clock) and [`with_session_ttl`](Self::with_session_ttl).
    #[must_use]
    #[track_caller]
    pub fn new(backend: B, profile: Profile, cookie_base_name: &str) -> Self {
        let cookie_name = profile.cookie_name(cookie_base_name);
        Self {
            inner: Arc::new(AuthInner {
                backend,
                clock: Arc::new(SystemClock),
                profile,
                cookie_name,
                session_ttl: SignedDuration::from_hours(DEFAULT_SESSION_TTL_HOURS),
            }),
        }
    }

    /// Injects a custom [`Clock`] (e.g. [`TestClock`](crate::TestClock)) for expiry checks.
    #[must_use]
    pub fn with_clock<C: Clock>(mut self, clock: C) -> Self {
        let inner = Arc::get_mut(&mut self.inner)
            .expect("with_clock must be called before cloning or mounting Auth");
        inner.clock = Arc::new(clock);
        self
    }

    /// Configures the session lifetime used by [`Auth::login`] and [`Auth::rotate`].
    ///
    /// # Panics
    ///
    /// Panics if `ttl` is zero or negative.
    #[must_use]
    #[track_caller]
    pub fn with_session_ttl(mut self, ttl: SignedDuration) -> Self {
        assert!(
            ttl > SignedDuration::ZERO,
            "session TTL must be positive (got {ttl})"
        );
        let inner = Arc::get_mut(&mut self.inner)
            .expect("with_session_ttl must be called before cloning or mounting Auth");
        inner.session_ttl = ttl;
        self
    }

    /// The resolved cookie name for the active [`Profile`] (e.g. `"__Host-backroom_session"`).
    #[must_use]
    pub fn cookie_name(&self) -> &str {
        &self.inner.cookie_name
    }

    /// The active [`Profile`].
    #[must_use]
    pub fn profile(&self) -> Profile {
        self.inner.profile
    }

    /// Returns the underlying [`AuthLayer`] for manual mounting if you install `CookieLayer` yourself.
    #[must_use]
    pub fn layer(&self) -> AuthLayer<B> {
        AuthLayer {
            inner: Arc::clone(&self.inner),
        }
    }

    /// Verifies that every route registered on `router` carries a valid [`RoutePolicy`],
    /// has no `Guard::None` + non-public mismatch, and binds `B::TenantId` on tenant scopes.
    pub fn verify_policies(&self, router: &Router) -> std::result::Result<(), PolicyErrors> {
        verify_router_policies::<B::TenantId>(router)
    }

    /// Panics at startup if any route on `router` violates deny-by-default policy rules.
    ///
    /// # Panics
    ///
    /// Panics listing every offending route path and policy error.
    #[track_caller]
    pub fn assert_policies_valid(&self, router: &Router) {
        if let Err(err) = self.verify_policies(router) {
            panic!("{err}");
        }
    }

    // --- Fail-closed request accessors ---

    fn frame(cx: &Cx) -> Result<&AuthFrame<B>> {
        try_context::<AuthFrame<B>>(cx).ok_or_else(|| {
            Error::msg(
                "cadre-auth frame missing from request context (did you mount `&auth` on RouterBuilder?)",
            )
        })
    }

    /// Returns the authenticated user, failing closed with `401` if guest or `500` if `AuthLayer` is absent.
    pub fn user(cx: &Cx) -> Result<&B::User> {
        let frame = Self::frame(cx)?;
        frame
            .current_resolved()
            .map(ResolvedAuth::user)
            .ok_or_else(|| unauthorized().into())
    }

    /// Lossy display accessor returning `Some(&User)` when signed in and `None` otherwise.
    ///
    /// Use only for UI decoration (e.g. nav greeting); never use to gate data access.
    #[must_use]
    pub fn try_user(cx: &Cx) -> Option<&B::User> {
        try_context::<AuthFrame<B>>(cx)
            .and_then(AuthFrame::current_resolved)
            .map(ResolvedAuth::user)
    }

    /// Returns the authenticated user's active credential grant (`Session` vs `Bearer(&grant)`),
    /// failing closed with `401` if guest or `500` if `AuthLayer` is absent.
    pub fn grant(cx: &Cx) -> Result<CredentialGrant<'_, B::BearerGrant>> {
        let frame = Self::frame(cx)?;
        frame
            .current_resolved()
            .map(ResolvedAuth::grant)
            .ok_or_else(|| unauthorized().into())
    }

    /// Returns the authenticated user's membership on a tenant-bound route (`404`/`500` if absent).
    pub fn membership(cx: &Cx) -> Result<&B::Membership> {
        let frame = Self::frame(cx)?;
        frame.current_membership().ok_or_else(|| not_found().into())
    }

    /// Returns the session-bound CSRF token string (`401`/`500` if not a session-authenticated request).
    pub fn csrf_token(cx: &Cx) -> Result<&str> {
        let frame = Self::frame(cx)?;
        let resolved = frame.current_resolved().ok_or_else(unauthorized)?;
        match &resolved.credential {
            ResolvedCredential::Session { csrf_token, .. } => Ok(csrf_token.as_str()),
            ResolvedCredential::Bearer { .. } => Err(Error::msg(
                "CSRF token is only available on Guard::Session requests",
            )),
        }
    }

    /// Renders `<input type="hidden" name="_csrf" value="...">` for Topcoat `view!`.
    pub fn csrf_field(cx: &Cx) -> Result<BoxView<'_>> {
        let token = Self::csrf_token(cx)?.to_owned();
        Ok(view! { <input type="hidden" name="_csrf" value=(token)> }.boxed())
    }

    // --- Authoritative in-transaction proofs (1-step), read-only proofs, & UI previews ---

    async fn reload_live_credential<Tx: ?Sized>(
        frame: &AuthFrame<B>,
        tx: &mut Tx,
    ) -> Result<(B::User, LiveGrant<B::BearerGrant>)>
    where
        B: AuthRecheck<Tx>,
    {
        let resolved = frame.current_resolved().ok_or_else(unauthorized)?;
        let now = frame.inner.clock.now_utc();
        match &resolved.credential {
            ResolvedCredential::Session { token_hash, .. } => {
                let rec = frame
                    .inner
                    .backend
                    .recheck_session_in_tx(tx, token_hash)
                    .await?
                    .ok_or_else(unauthorized)?;
                if rec.revoked_at.is_some() || now >= rec.expires_at {
                    return Err(unauthorized().into());
                }
                Ok((rec.user, LiveGrant::Session))
            }
            ResolvedCredential::Bearer { token_hash, .. } => {
                let rec = frame
                    .inner
                    .backend
                    .recheck_bearer_in_tx(tx, token_hash)
                    .await?
                    .ok_or_else(unauthorized)?;
                if rec.revoked_at.is_some() || rec.expires_at.is_some_and(|exp| now >= exp) {
                    return Err(unauthorized().into());
                }
                Ok((rec.user, LiveGrant::Bearer(rec.grant)))
            }
        }
    }

    /// Authoritatively authorizes `action` against the **live** `resource` inside an open
    /// write transaction `tx`, returning an unforgeable [`Proof`] in one step:
    ///
    /// 1. Enforces `A::WRITES` guard (`500` if minting a write proof during `GET`/`HEAD`/`OPTIONS`).
    /// 2. Enforces the One-Target Rule (`404` if `resource.tenant_id()` does not match the route's bound tenant).
    /// 3. Reloads the live credential (session or bearer, checking expiry + revocation) inside `tx` (`401`).
    /// 4. Reloads route-bound tenant membership inside `tx` (`404` if missing on tenant routes; `None` on non-tenant routes).
    /// 5. Evaluates `action.decide(&live_user, live_membership, live_grant, resource)` against the live state.
    ///
    /// Because `B: AuthRecheck<Tx>` is implemented only for your database transaction type
    /// (e.g. `toasty::Transaction<'_>`), passing a pool/handle like `&mut db` fails at compile time.
    /// The returned [`Proof`] releases `&mut tx` immediately once awaited.
    pub async fn authorize_in_tx<'r, Tx, R, A>(
        cx: &'r Cx,
        tx: &mut Tx,
        action: A,
        resource: &'r R,
    ) -> Result<Proof<'r, B, R, A>>
    where
        Tx: ?Sized,
        B: AuthRecheck<Tx>,
        R: Resource<TenantId = B::TenantId>,
        A: Action<B, R>,
    {
        let frame = Self::frame(cx)?;
        check_write_on_safe_method(A::WRITES, frame.is_safe)?;
        if let Some(route_tenant) = &frame.tenant_id
            && resource.tenant_id() != Some(route_tenant)
        {
            return Err(not_found().into());
        }

        let (live_user, live_grant) = Self::reload_live_credential(frame, tx).await?;
        let live_membership = match &frame.tenant_id {
            Some(tid) => {
                let m = frame
                    .inner
                    .backend
                    .load_membership_in_tx(tx, tid, &live_user)
                    .await?
                    .ok_or_else(not_found)?;
                Some(m)
            }
            None => None,
        };

        let grant_ref = match &live_grant {
            LiveGrant::Session => CredentialGrant::Session,
            LiveGrant::Bearer(g) => CredentialGrant::Bearer(g),
        };
        decision_to_result(action.decide(
            &live_user,
            live_membership.as_ref(),
            grant_ref,
            resource,
        ))?;

        Ok(Proof::new(cx, live_user, live_membership, resource))
    }

    /// Authoritatively authorizes a [`TenantAction`] inside an open write transaction `tx`
    /// on a tenant-bound route (e.g. `CreateOrder` where no individual record exists yet),
    /// returning an unforgeable [`TenantProof`].
    pub async fn authorize_tenant_in_tx<'r, Tx, A>(
        cx: &'r Cx,
        tx: &mut Tx,
        action: A,
    ) -> Result<TenantProof<'r, B, A>>
    where
        Tx: ?Sized,
        B: AuthRecheck<Tx>,
        A: TenantAction<B>,
    {
        let frame = Self::frame(cx)?;
        check_write_on_safe_method(A::WRITES, frame.is_safe)?;
        let tenant_id = frame.tenant_id.as_ref().ok_or_else(|| {
            Error::msg("authorize_tenant_in_tx called on a route that is not tenant-bound")
        })?;

        let (live_user, live_grant) = Self::reload_live_credential(frame, tx).await?;
        let live_membership = frame
            .inner
            .backend
            .load_membership_in_tx(tx, tenant_id, &live_user)
            .await?
            .ok_or_else(not_found)?;

        let grant_ref = match &live_grant {
            LiveGrant::Session => CredentialGrant::Session,
            LiveGrant::Bearer(g) => CredentialGrant::Bearer(g),
        };
        decision_to_result(action.decide(&live_user, &live_membership, grant_ref))?;

        Ok(TenantProof::new(cx, live_user, live_membership, tenant_id))
    }

    /// Evaluates a read-only (`A::WRITES == false`) [`Action`] against `resource` using
    /// the request-admission frame and mints a [`ReadProof`].
    ///
    /// Fails closed (`500`) if `A::WRITES == true` — mutating actions must use
    /// [`Auth::authorize_in_tx`] inside a write transaction.
    pub fn authorize_read<'r, R, A>(
        cx: &'r Cx,
        action: A,
        resource: &'r R,
    ) -> Result<ReadProof<'r, B, R, A>>
    where
        R: Resource<TenantId = B::TenantId>,
        A: Action<B, R>,
    {
        let frame = Self::frame(cx)?;
        check_read_only_action(A::WRITES)?;
        let resolved = frame.current_resolved().ok_or_else(unauthorized)?;
        if let Some(route_tenant) = &frame.tenant_id
            && resource.tenant_id() != Some(route_tenant)
        {
            return Err(not_found().into());
        }
        let membership = frame.current_membership();
        decision_to_result(action.decide(resolved.user(), membership, resolved.grant(), resource))?;
        Ok(ReadProof::new(cx, resolved.user(), membership, resource))
    }

    /// Evaluates a read-only (`A::WRITES == false`) [`TenantAction`] on a tenant-bound
    /// route using the request-admission frame and mints a [`TenantReadProof`].
    ///
    /// Fails closed (`500`) if `A::WRITES == true` — mutating tenant actions must use
    /// [`Auth::authorize_tenant_in_tx`] inside a write transaction.
    pub fn authorize_tenant_read<'r, A>(cx: &'r Cx, action: A) -> Result<TenantReadProof<'r, B, A>>
    where
        A: TenantAction<B>,
    {
        let frame = Self::frame(cx)?;
        check_read_only_action(A::WRITES)?;
        let resolved = frame.current_resolved().ok_or_else(unauthorized)?;
        let tenant_id = frame.tenant_id.as_ref().ok_or_else(|| {
            Error::msg("authorize_tenant_read called on a route that is not tenant-bound")
        })?;
        let membership = frame.current_membership().ok_or_else(not_found)?;
        decision_to_result(action.decide(resolved.user(), membership, resolved.grant()))?;
        Ok(TenantReadProof::new(
            cx,
            resolved.user(),
            membership,
            tenant_id,
        ))
    }

    /// Preview check using the exact same decision path as [`Auth::authorize_in_tx`],
    /// without tripping `A::WRITES` so `GET` pages can preview mutating controls.
    ///
    /// Maps unauthenticated, cross-tenant, `Deny`, and `Hide` to `Ok(false)`,
    /// while propagating missing-frame configuration errors as `Err`.
    pub fn can<R, A>(cx: &Cx, action: A, resource: &R) -> Result<bool>
    where
        R: Resource<TenantId = B::TenantId>,
        A: Action<B, R>,
    {
        let frame = Self::frame(cx)?;
        let Some(resolved) = frame.current_resolved() else {
            return Ok(false);
        };
        if let Some(route_tenant) = &frame.tenant_id
            && resource.tenant_id() != Some(route_tenant)
        {
            return Ok(false);
        }
        Ok(matches!(
            action.decide(
                resolved.user(),
                frame.current_membership(),
                resolved.grant(),
                resource,
            ),
            Decision::Allow
        ))
    }

    /// Preview check for a [`TenantAction`] on a tenant-bound route (e.g. showing a
    /// "New Order" button on an index page using the same `CreateOrder` rule),
    /// without tripping `A::WRITES`.
    pub fn can_tenant<A>(cx: &Cx, action: A) -> Result<bool>
    where
        A: TenantAction<B>,
    {
        let frame = Self::frame(cx)?;
        let Some(resolved) = frame.current_resolved() else {
            return Ok(false);
        };
        let Some(membership) = frame.current_membership() else {
            return Ok(false);
        };
        Ok(matches!(
            action.decide(resolved.user(), membership, resolved.grant()),
            Decision::Allow
        ))
    }

    // --- Commit-first-then-stage session lifecycle (1-line defaults + custom transactional escape hatches) ---

    /// Prepares a new session for custom transactional persistence (e.g., atomic `signup` creating
    /// `User + Org + Membership + SessionRow + AuditEvent + Outbox` in one DB transaction, or custom
    /// session metadata like `user_agent` / `ip_hash` / `remember_me` TTL).
    ///
    /// Cadre generates the CSPRNG cookie secret (kept private inside [`PendingLogin`]), hashes it
    /// to [`TokenHash`], generates the CSRF token, and stamps `created_at` / `expires_at` from the
    /// injected `Clock`. Persist `pending.token_hash()` inside your own transaction, call
    /// `tx.commit().await?`, and **only after commit succeeds** call `pending.commit_cookie(cx)?`.
    /// Dropping `PendingLogin` without calling `commit_cookie(cx)` stages **no** cookie.
    pub fn prepare_login(cx: &Cx, user: &B::User) -> Result<PendingLogin<B>> {
        let frame = Self::frame(cx)?;
        if frame.transition.get().is_some() {
            return Err(Error::msg(
                "session lifecycle (login/rotate/logout) may only run once per request",
            ));
        }
        let token = generate_token()?;
        let token_hash = token.hash();
        let csrf_token = generate_csrf_token()?;
        let created_at = frame.inner.clock.now_utc();
        let expires_at = created_at + frame.inner.session_ttl;
        Ok(PendingLogin {
            frame_id: std::ptr::from_ref(frame) as usize,
            user: user.clone(),
            token,
            token_hash,
            csrf_token,
            created_at,
            expires_at,
        })
    }

    /// Prepares an atomic session rotation inside your own database transaction.
    ///
    /// Inspect [`PendingRotation::old_token_hash`] and [`PendingRotation::new_token_hash`] to
    /// atomically revoke the old row and insert the replacement (with any custom columns/audit rows)
    /// inside your transaction. Call `pending.commit_cookie(cx)?` **only after** `tx.commit().await?`
    /// succeeds and confirms the old row was live and revoked.
    pub fn prepare_rotate(cx: &Cx) -> Result<PendingRotation<B>> {
        let frame = Self::frame(cx)?;
        if frame.transition.get().is_some() {
            return Err(Error::msg(
                "session lifecycle (login/rotate/logout) may only run once per request",
            ));
        }
        let resolved = frame.current_resolved().ok_or_else(unauthorized)?;
        let old_token_hash = match &resolved.credential {
            ResolvedCredential::Session { token_hash, .. } => token_hash.clone(),
            ResolvedCredential::Bearer { .. } => {
                return Err(Error::msg(
                    "Auth::rotate is only valid on Guard::Session requests",
                ));
            }
        };
        let token = generate_token()?;
        let new_token_hash = token.hash();
        let csrf_token = generate_csrf_token()?;
        let now = frame.inner.clock.now_utc();
        let expires_at = now + frame.inner.session_ttl;
        Ok(PendingRotation {
            frame_id: std::ptr::from_ref(frame) as usize,
            user: resolved.user().clone(),
            old_token_hash,
            token,
            new_token_hash,
            csrf_token,
            now,
            expires_at,
        })
    }

    /// Prepares an atomic session logout inside your own database transaction (e.g., revoking the
    /// session row + writing an audit event or revoking device tokens atomically in one `Tx`).
    ///
    /// Call `pending.commit_cookie(cx)?` **only after** `tx.commit().await?` succeeds and confirms
    /// the session row was revoked; otherwise fail closed with `401` and drop `PendingLogout`
    /// without staging any cookie.
    pub fn prepare_logout(cx: &Cx) -> Result<PendingLogout<B>> {
        let frame = Self::frame(cx)?;
        if frame.transition.get().is_some() {
            return Err(Error::msg(
                "session lifecycle (login/rotate/logout) may only run once per request",
            ));
        }
        let resolved = frame.current_resolved().ok_or_else(unauthorized)?;
        let token_hash = match &resolved.credential {
            ResolvedCredential::Session { token_hash, .. } => token_hash.clone(),
            ResolvedCredential::Bearer { .. } => {
                return Err(Error::msg(
                    "Auth::logout is only valid on Guard::Session requests",
                ));
            }
        };
        let now = frame.inner.clock.now_utc();
        Ok(PendingLogout {
            frame_id: std::ptr::from_ref(frame) as usize,
            user: resolved.user().clone(),
            token_hash,
            now,
        })
    }

    /// Issues a fresh session (default 1-line path): generates fallible CSPRNG tokens, persists the
    /// hashed session via `AuthBackend::create_session` **first**, updates the request's auth frame
    /// so subsequent same-request reads (e.g. `csrf_field`) see the new session, and only after
    /// success stages the profile-appropriate `Set-Cookie`.
    ///
    /// Need custom session columns, per-login TTL (`remember_me`), audit logs, or atomic multi-table
    /// `signup` in one `Tx`? Use [`Auth::prepare_login`] instead.
    pub async fn login(cx: &Cx, user: &B::User) -> Result<()> {
        let frame = Self::frame(cx)?;
        let pending = Self::prepare_login(cx, user)?;

        frame
            .inner
            .backend
            .create_session(NewSession {
                user: pending.user(),
                token_hash: pending.token_hash(),
                csrf_token: pending.csrf_token(),
                expires_at: pending.expires_at(),
                created_at: pending.created_at(),
            })
            .await?;

        pending.commit_cookie(cx)
    }

    /// Rotates the active session (default 1-line path): atomically revokes the old session and
    /// persists the replacement **first**, updates the request's auth frame, and fails closed with
    /// `401` (staging NO cookie) if the old session was already revoked or lost a race.
    ///
    /// Need custom columns or audit writes in your own transaction? Use [`Auth::prepare_rotate`].
    pub async fn rotate(cx: &Cx) -> Result<()> {
        let frame = Self::frame(cx)?;
        let pending = Self::prepare_rotate(cx)?;

        let outcome = frame
            .inner
            .backend
            .rotate_session(
                pending.old_token_hash(),
                NewSession {
                    user: pending.user(),
                    token_hash: pending.new_token_hash(),
                    csrf_token: pending.csrf_token(),
                    expires_at: pending.expires_at(),
                    created_at: pending.now(),
                },
                pending.now(),
            )
            .await?;

        match outcome {
            RotateOutcome::Rotated => pending.commit_cookie(cx),
            RotateOutcome::StaleOrRevoked => Err(unauthorized().into()),
        }
    }

    /// Revokes the active session **first** (default 1-line path), clears the request's auth frame,
    /// fails closed with `401` (staging NO cookie) if the session was already revoked, and stages
    /// an explicit `Max-Age=0` expiry cookie only after the backend confirms revocation.
    ///
    /// Need to write audit rows or revoke devices atomically in your own transaction? Use
    /// [`Auth::prepare_logout`].
    pub async fn logout(cx: &Cx) -> Result<()> {
        let frame = Self::frame(cx)?;
        let pending = Self::prepare_logout(cx)?;

        let revoked = frame
            .inner
            .backend
            .revoke_session(pending.token_hash(), pending.now())
            .await?;
        if !revoked {
            return Err(unauthorized().into());
        }

        pending.commit_cookie(cx)
    }
}

/// Prepared login handle returned by [`Auth::prepare_login`] for custom transactional session
/// persistence (e.g. atomic `signup`, custom `SessionRow` columns, or per-login TTL).
///
/// The raw cookie secret stays private inside `PendingLogin`; application code only ever sees
/// [`token_hash`](Self::token_hash). Dropping `PendingLogin` without calling
/// [`commit_cookie`](Self::commit_cookie) stages zero cookies.
#[must_use = "call commit_cookie(cx) only after your DB transaction commits"]
pub struct PendingLogin<B: AuthBackend> {
    frame_id: usize,
    user: B::User,
    token: Token,
    token_hash: TokenHash,
    csrf_token: String,
    created_at: Timestamp,
    expires_at: Timestamp,
}

impl<B: AuthBackend> fmt::Debug for PendingLogin<B>
where
    B::User: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingLogin")
            .field("user", &self.user)
            .field("token", &"[REDACTED]")
            .field("token_hash", &"[REDACTED]")
            .field("csrf_token", &"[REDACTED]")
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl<B: AuthBackend> PendingLogin<B> {
    /// Overrides the session lifetime for this login (e.g. 30-day "Remember me" or short elevated session).
    pub fn with_ttl(mut self, ttl: SignedDuration) -> Result<Self> {
        if ttl <= SignedDuration::ZERO {
            return Err(Error::msg(format!(
                "session TTL must be positive (got {ttl})"
            )));
        }
        self.expires_at = self
            .created_at
            .checked_add(ttl)
            .map_err(|e| Error::msg(format!("session expires_at overflow: {e}")))?;
        Ok(self)
    }

    /// The SHA-256 [`TokenHash`] to persist in your sessions table (never the raw cookie secret).
    #[must_use]
    pub fn token_hash(&self) -> &TokenHash {
        &self.token_hash
    }

    /// The session-bound CSRF token to persist alongside the session row.
    #[must_use]
    pub fn csrf_token(&self) -> &str {
        &self.csrf_token
    }

    /// The user being signed in.
    #[must_use]
    pub fn user(&self) -> &B::User {
        &self.user
    }

    /// UTC creation timestamp sampled from the injected `Clock`.
    #[must_use]
    pub const fn created_at(&self) -> Timestamp {
        self.created_at
    }

    /// UTC expiry timestamp (`created_at + ttl`).
    #[must_use]
    pub const fn expires_at(&self) -> Timestamp {
        self.expires_at
    }

    /// Stages the session `Set-Cookie` and updates the request's auth frame.
    ///
    /// **Call ONLY after your database transaction has committed!**
    pub fn commit_cookie(self, cx: &Cx) -> Result<()> {
        let frame = Auth::<B>::frame(cx)?;
        if std::ptr::from_ref(frame) as usize != self.frame_id {
            return Err(Error::msg(
                "PendingLogin::commit_cookie called with a different request Cx",
            ));
        }
        frame
            .transition
            .set(SessionTransition::Active(ResolvedAuth {
                user: self.user,
                credential: ResolvedCredential::Session {
                    token_hash: self.token_hash,
                    csrf_token: self.csrf_token,
                },
            }))
            .map_err(|_| {
                Error::msg("session lifecycle (login/rotate/logout) may only run once per request")
            })?;
        let cookie = frame.inner.build_session_cookie(self.token.encode());
        cookies(cx).add(cookie);
        Ok(())
    }
}

/// Prepared rotation handle returned by [`Auth::prepare_rotate`] for custom transactional session
/// rotation. Dropping without calling [`commit_cookie`](Self::commit_cookie) stages zero cookies.
#[must_use = "call commit_cookie(cx) only after your DB transaction commits"]
pub struct PendingRotation<B: AuthBackend> {
    frame_id: usize,
    user: B::User,
    old_token_hash: TokenHash,
    token: Token,
    new_token_hash: TokenHash,
    csrf_token: String,
    now: Timestamp,
    expires_at: Timestamp,
}

impl<B: AuthBackend> fmt::Debug for PendingRotation<B>
where
    B::User: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingRotation")
            .field("user", &self.user)
            .field("old_token_hash", &"[REDACTED]")
            .field("token", &"[REDACTED]")
            .field("new_token_hash", &"[REDACTED]")
            .field("csrf_token", &"[REDACTED]")
            .field("now", &self.now)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl<B: AuthBackend> PendingRotation<B> {
    /// Overrides the replacement session lifetime.
    pub fn with_ttl(mut self, ttl: SignedDuration) -> Result<Self> {
        if ttl <= SignedDuration::ZERO {
            return Err(Error::msg(format!(
                "session TTL must be positive (got {ttl})"
            )));
        }
        self.expires_at = self
            .now
            .checked_add(ttl)
            .map_err(|e| Error::msg(format!("session expires_at overflow: {e}")))?;
        Ok(self)
    }

    /// SHA-256 hash of the active session row that must be atomically revoked (`revoked_at IS NULL AND expires_at > now`).
    #[must_use]
    pub fn old_token_hash(&self) -> &TokenHash {
        &self.old_token_hash
    }

    /// SHA-256 hash of the replacement session row to persist.
    #[must_use]
    pub fn new_token_hash(&self) -> &TokenHash {
        &self.new_token_hash
    }

    /// Fresh CSRF token for the replacement session row.
    #[must_use]
    pub fn csrf_token(&self) -> &str {
        &self.csrf_token
    }

    /// The authenticated user whose session is being rotated.
    #[must_use]
    pub fn user(&self) -> &B::User {
        &self.user
    }

    /// Current UTC timestamp sampled from the injected `Clock`.
    #[must_use]
    pub const fn now(&self) -> Timestamp {
        self.now
    }

    /// UTC expiry timestamp for the replacement session (`now + ttl`).
    #[must_use]
    pub const fn expires_at(&self) -> Timestamp {
        self.expires_at
    }

    /// Stages the replacement session `Set-Cookie` and updates the request's auth frame.
    ///
    /// **Call ONLY after your database transaction has atomically revoked the old row, inserted the
    /// replacement, and committed!**
    pub fn commit_cookie(self, cx: &Cx) -> Result<()> {
        let frame = Auth::<B>::frame(cx)?;
        if std::ptr::from_ref(frame) as usize != self.frame_id {
            return Err(Error::msg(
                "PendingRotation::commit_cookie called with a different request Cx",
            ));
        }
        frame
            .transition
            .set(SessionTransition::Active(ResolvedAuth {
                user: self.user,
                credential: ResolvedCredential::Session {
                    token_hash: self.new_token_hash,
                    csrf_token: self.csrf_token,
                },
            }))
            .map_err(|_| {
                Error::msg("session lifecycle (login/rotate/logout) may only run once per request")
            })?;
        let cookie = frame.inner.build_session_cookie(self.token.encode());
        cookies(cx).add(cookie);
        Ok(())
    }
}

/// Prepared logout handle returned by [`Auth::prepare_logout`] for custom transactional session
/// revocation (e.g. writing an audit row or revoking push tokens atomically in the same `Tx`).
#[must_use = "call commit_cookie(cx) only after your DB transaction commits"]
pub struct PendingLogout<B: AuthBackend> {
    frame_id: usize,
    user: B::User,
    token_hash: TokenHash,
    now: Timestamp,
}

impl<B: AuthBackend> fmt::Debug for PendingLogout<B>
where
    B::User: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingLogout")
            .field("user", &self.user)
            .field("token_hash", &"[REDACTED]")
            .field("now", &self.now)
            .finish()
    }
}

impl<B: AuthBackend> PendingLogout<B> {
    /// SHA-256 hash of the active session row to revoke.
    #[must_use]
    pub fn token_hash(&self) -> &TokenHash {
        &self.token_hash
    }

    /// The authenticated user signing out.
    #[must_use]
    pub fn user(&self) -> &B::User {
        &self.user
    }

    /// Current UTC timestamp sampled from the injected `Clock`.
    #[must_use]
    pub const fn now(&self) -> Timestamp {
        self.now
    }

    /// Clears the request's auth frame and stages the explicit `Max-Age=0` expiry `Set-Cookie`.
    ///
    /// **Call ONLY after your database transaction has confirmed revocation and committed!**
    pub fn commit_cookie(self, cx: &Cx) -> Result<()> {
        let frame = Auth::<B>::frame(cx)?;
        if std::ptr::from_ref(frame) as usize != self.frame_id {
            return Err(Error::msg(
                "PendingLogout::commit_cookie called with a different request Cx",
            ));
        }
        frame
            .transition
            .set(SessionTransition::LoggedOut)
            .map_err(|_| {
                Error::msg("session lifecycle (login/rotate/logout) may only run once per request")
            })?;
        cookies(cx).add(frame.inner.build_expired_cookie());
        Ok(())
    }
}

impl<B: AuthBackend> Mountable for &Auth<B> {
    /// Installs `AuthLayer` **before** Topcoat's `CookieLayer` at `Some("/")`:
    /// Topcoat's LIFO tie-breaker executes `CookieLayer` outermost and `AuthLayer` inside it,
    /// so session cookies staged on login/rotate/logout are always flushed cleanly.
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder.layer(self.layer()).layer(CookieLayer::new())
    }
}

/// Topcoat [`Layer`] at `Some("/")` enforcing deny-by-default route policies, capture
/// prechecks, explicit guards, constant-time CSRF, and tenant membership.
pub struct AuthLayer<B: AuthBackend> {
    inner: Arc<AuthInner<B>>,
}

impl<B: AuthBackend> Clone for AuthLayer<B> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<B: AuthBackend> Layer for AuthLayer<B> {
    fn path(&self) -> Option<&Path> {
        Some(Path::ROOT)
    }

    fn handle<'a>(&'a self, cx: &'a Cx, mut body: Body, next: Next<'a>) -> LayerFuture<'a> {
        Box::pin(async move {
            // Step 1: Mandatory RoutePolicy lookup + exact RouteId match (deny-by-default -> 500).
            let matched = try_route(cx)
                .ok_or_else(|| Error::msg("AuthLayer invoked on an unmatched request"))?;
            let policy = try_context::<RoutePolicy>(cx).ok_or_else(|| {
                Error::msg(format!(
                    "missing RoutePolicy on matched route `{}` (attach `.protected(guard, access)`)",
                    display_path(matched.path())
                ))
            })?;
            if policy.route_id() != matched.id() {
                return Err(Error::msg(format!(
                    "RoutePolicy RouteId mismatch on `{}`",
                    display_path(matched.path())
                )));
            }

            // Step 2: Strict full-capture precheck (malformed URL captures -> 400 before auth).
            policy.precheck_captures(cx)?;

            // Step 3: Decode tenant key if tenant-bound (malformed tenant -> 400).
            let tenant_id = match policy.access() {
                Access::Tenant(scope) => Some(scope.extract_typed::<B::TenantId>(cx)?),
                Access::Public | Access::Authenticated => None,
            };

            // Step 4: Resolve credential strictly per Guard (no cross-transport fallback).
            let now = self.inner.clock.now_utc();
            let public_safe_session = matches!(policy.access(), Access::Public) && policy.is_safe();
            let resolved = match policy.guard() {
                Guard::None => None,
                Guard::Session => match extract_raw_session_token(cx, &self.inner.cookie_name)? {
                    None => None,
                    Some(token) => {
                        let token_hash = token.hash();
                        match self.inner.backend.load_session(&token_hash).await? {
                            Some(rec) if rec.revoked_at.is_none() && now < rec.expires_at => {
                                Some(ResolvedAuth {
                                    user: rec.user,
                                    credential: ResolvedCredential::Session {
                                        token_hash,
                                        csrf_token: rec.csrf_token,
                                    },
                                })
                            }
                            _ if public_safe_session => {
                                // Well-formed but expired/revoked/unknown session on a safe
                                // public page degrades to Guest without deleting the cookie
                                // (preserving concurrent rotation safety while keeping public
                                // pages accessible for returning users).
                                None
                            }
                            _ => return Err(unauthorized().into()),
                        }
                    }
                },
                Guard::Bearer => match extract_raw_bearer_token(cx)? {
                    None => None,
                    Some(raw_token) => {
                        let token_hash = BearerHash::from_raw(raw_token);
                        let rec = self
                            .inner
                            .backend
                            .load_bearer(&token_hash)
                            .await?
                            .ok_or_else(unauthorized)?;
                        if rec.revoked_at.is_some() || rec.expires_at.is_some_and(|exp| now >= exp)
                        {
                            return Err(unauthorized().into());
                        }
                        Some(ResolvedAuth {
                            user: rec.user,
                            credential: ResolvedCredential::Bearer {
                                token_hash,
                                grant: rec.grant,
                            },
                        })
                    }
                },
            };

            // Step 5: Enforce authentication requirement before CSRF so unauthenticated
            // POST requests return 401 rather than leaking CSRF status as 403.
            let requires_auth = !matches!(policy.access(), Access::Public);
            if requires_auth && resolved.is_none() {
                return Err(unauthorized().into());
            }

            // Step 6: Enforce session-bound CSRF on unsafe Guard::Session routes.
            if !policy.is_safe() && policy.guard() == Guard::Session {
                let expected_csrf = match resolved.as_ref().map(|r| &r.credential) {
                    Some(ResolvedCredential::Session { csrf_token, .. }) => csrf_token.as_str(),
                    _ => return Err(forbidden().into()),
                };
                body = verify_csrf_and_restore_body(cx, body, expected_csrf).await?;
            }

            // Step 7: Enforce tenant membership (missing membership -> 404 Not Found).
            let membership = match (&tenant_id, &resolved) {
                (Some(tid), Some(res)) => {
                    let m = self
                        .inner
                        .backend
                        .load_membership(tid, res.user())
                        .await?
                        .ok_or_else(not_found)?;
                    Some(m)
                }
                (Some(_), None) => return Err(unauthorized().into()),
                (None, _) => None,
            };

            let frame = AuthFrame {
                inner: Arc::clone(&self.inner),
                is_safe: policy.is_safe(),
                resolved,
                transition: OnceLock::new(),
                tenant_id,
                membership,
            };
            let child = cx.with(frame);
            next.run(&child, body).await
        })
    }
}

fn display_path(path: &Path) -> &str {
    let s = path.as_str();
    if s.is_empty() { "/" } else { s }
}

/// Inspects raw `Cookie` request headers directly (never relying on Topcoat's lossy
/// `CookieJar::from_request` `.flatten()`).
///
/// - Absent cookie name -> `Ok(None)` (true guest).
/// - Non-UTF8 `Cookie` header, duplicate cookie name, missing `=`, or invalid
///   `Token::decode` -> `Err(401 Unauthorized)` with NO `Set-Cookie` emitted.
fn extract_raw_session_token(cx: &Cx, cookie_name: &str) -> Result<Option<Token>> {
    let mut found_segment: Option<&str> = None;

    for raw_header in headers(cx).get_all(header::COOKIE) {
        let header_str = raw_header.to_str().map_err(|_| unauthorized())?;
        for part in header_str.split(';') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            match trimmed.split_once('=') {
                Some((k, _)) if k.trim() == cookie_name => {
                    if found_segment.is_some() {
                        // Duplicate session cookie header -> fail closed (cookie smuggling guard).
                        return Err(unauthorized().into());
                    }
                    found_segment = Some(trimmed);
                }
                None if trimmed == cookie_name => {
                    // Present without `=` -> malformed presence, never downgrade to guest.
                    return Err(unauthorized().into());
                }
                _ => {}
            }
        }
    }

    match found_segment {
        None => Ok(None),
        Some(raw_segment) => {
            // Topcoat's `CookieLayer` emits `cookie.encoded()` (e.g. `%3D` for base64 `=`),
            // so parse strictly with `Cookie::parse_encoded` rather than Topcoat's lossy `.flatten()`.
            let parsed = Cookie::parse_encoded(raw_segment).map_err(|_| unauthorized())?;
            let token = Token::decode(parsed.value()).map_err(|_| unauthorized())?;
            Ok(Some(token))
        }
    }
}

/// Inspects `Authorization` headers for a single RFC 9110 `Bearer <non-empty-token>`.
///
/// - Absent `Authorization` header -> `Ok(None)`.
/// - Duplicate `Authorization` headers, wrong scheme, empty token, or internal
///   whitespace -> `Err(401 Unauthorized)`.
/// - Scheme matching is ASCII case-insensitive per RFC 9110 §11.1 (`Bearer`, `bearer`, etc.).
fn extract_raw_bearer_token(cx: &Cx) -> Result<Option<&str>> {
    let mut iter = headers(cx).get_all(header::AUTHORIZATION).iter();
    let Some(first) = iter.next() else {
        return Ok(None);
    };
    if iter.next().is_some() {
        return Err(unauthorized().into());
    }
    let val = first
        .to_str()
        .map_err(|_| unauthorized())?
        .trim_matches([' ', '\t']);
    let (scheme, rest) = val.split_once([' ', '\t']).ok_or_else(unauthorized)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err(unauthorized().into());
    }
    let token = rest.trim_start_matches([' ', '\t']);
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        return Err(unauthorized().into());
    }
    Ok(Some(token))
}

fn is_urlencoded_form(ct: Option<&str>) -> bool {
    ct.is_some_and(|raw| {
        raw.split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("application/x-www-form-urlencoded")
    })
}

fn strip_csrf_from_urlencoded(bytes: &[u8]) -> Vec<u8> {
    let mut cleaned = Vec::with_capacity(bytes.len());
    for part in bytes.split(|&b| b == b'&') {
        if part.is_empty() {
            continue;
        }
        let is_csrf_key = form_urlencoded::parse(part)
            .next()
            .is_some_and(|(k, _)| k == "_csrf");
        if !is_csrf_key {
            if !cleaned.is_empty() {
                cleaned.push(b'&');
            }
            cleaned.extend_from_slice(part);
        }
    }
    cleaned
}

/// Verifies CSRF via `X-CSRF-Token` header (zero buffering for non-urlencoded bodies;
/// strips any redundant `_csrf` from `application/x-www-form-urlencoded` bodies so
/// htmx/fetch forms keep working with `#[serde(deny_unknown_fields)]`) or bounded
/// URL-encoded `_csrf` field (honoring Topcoat's `BodyLimit` and stripping `_csrf`).
async fn verify_csrf_and_restore_body(cx: &Cx, body: Body, expected_csrf: &str) -> Result<Body> {
    let mut header_iter = headers(cx).get_all("x-csrf-token").iter();
    if let Some(first) = header_iter.next() {
        if header_iter.next().is_some() {
            return Err(forbidden().into());
        }
        let submitted = first.to_str().map_err(|_| forbidden())?;
        if !constant_time_eq(submitted, expected_csrf) {
            return Err(forbidden().into());
        }
        if is_urlencoded_form(content_type(cx)) {
            let bytes = Bytes::from_request(cx, body).await?;
            return Ok(Body::from(strip_csrf_from_urlencoded(&bytes)));
        }
        return Ok(body);
    }

    if !is_urlencoded_form(content_type(cx)) {
        return Err(forbidden().into());
    }

    // Honors Topcoat's configured `BodyLimit` (returns 413 Content Too Large if exceeded).
    let bytes = Bytes::from_request(cx, body).await?;
    let mut submitted_csrf: Option<String> = None;
    for (k, v) in form_urlencoded::parse(&bytes) {
        if k == "_csrf" {
            if submitted_csrf.is_some() {
                // Reject duplicate `_csrf` fields.
                return Err(forbidden().into());
            }
            submitted_csrf = Some(v.into_owned());
        }
    }

    let Some(submitted) = submitted_csrf else {
        return Err(forbidden().into());
    };
    if !constant_time_eq(&submitted, expected_csrf) {
        return Err(forbidden().into());
    }

    Ok(Body::from(strip_csrf_from_urlencoded(&bytes)))
}
