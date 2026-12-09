//! Unified [`AuthLayer`] at `Some("/")`, [`Auth<B>`] facade, raw `Cookie` header parsing,
//! constant-time CSRF enforcement with bounded URL-encoded `_csrf` stripping, commit-first
//! session lifecycle (`login`, `rotate`, `logout`), and fail-closed handler accessors.

use std::{
    fmt,
    future::Future,
    panic::Location,
    sync::{Arc, OnceLock},
};

use cadre_core::{Clock, Profile, RequestRecipient, SystemClock, TxTracker};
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
    backend::{AuthBackend, AuthRecheck, AuthSessionTx, NewSession, Resource, RotateOutcome},
    policy::{Access, Guard, PolicyErrors, RoutePolicy, verify_router_policies},
    token::{BearerHash, constant_time_eq, generate_csrf_token, generate_token, token_hash_hex},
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
    recipient: RequestRecipient,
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

    // --- Commit-first-then-stage session lifecycle (1-line defaults + transactional `*_in_tx`) ---

    fn ensure_no_active_tx(
        cx: &Cx,
        api_name: &str,
        tx_alternative: &str,
        caller: &'static Location<'static>,
    ) -> Result<()> {
        if let Some(started_at) = try_context::<TxTracker>(cx).and_then(TxTracker::active_location)
        {
            return Err(Error::msg(format!(
                "cannot call `{api_name}` at {caller} while database transaction started at {started_at} is active; {tx_alternative}"
            )));
        }
        Ok(())
    }

    fn resolve_expiry(
        frame: &AuthFrame<B>,
        now: Timestamp,
        ttl_override: Option<SignedDuration>,
    ) -> Result<Timestamp> {
        let ttl = match ttl_override {
            Some(custom) => {
                if custom <= SignedDuration::ZERO {
                    return Err(Error::msg(format!(
                        "session TTL must be positive (got {custom})"
                    )));
                }
                custom
            }
            None => frame.inner.session_ttl,
        };
        now.checked_add(ttl)
            .map_err(|e| Error::msg(format!("session expires_at overflow: {e}")))
    }

    fn active_session_for_transition<'a>(
        frame: &'a AuthFrame<B>,
        api_name: &str,
    ) -> Result<(&'a B::User, &'a TokenHash)> {
        if frame.transition.get().is_some() {
            return Err(Error::msg(
                "session lifecycle (login/rotate/logout) may only run once per request",
            ));
        }
        let resolved = frame.current_resolved().ok_or_else(unauthorized)?;
        let token_hash = match &resolved.credential {
            ResolvedCredential::Session { token_hash, .. } => token_hash,
            ResolvedCredential::Bearer { .. } => {
                return Err(Error::msg(format!(
                    "{api_name} is only valid on Guard::Session requests"
                )));
            }
        };
        Ok((resolved.user(), token_hash))
    }

    /// Issues a fresh session (1-line default path when `B::SessionMeta: Default` and no outer
    /// database transaction is open).
    ///
    /// Fails fast with `500` if a `cadre-data` transaction is active on `cx` — use
    /// [`Auth::login_in_tx`] / [`Auth::login_in_tx_with`] inside open transactions instead.
    #[track_caller]
    pub fn login<'a>(cx: &'a Cx, user: &'a B::User) -> impl Future<Output = Result<()>> + Send + 'a
    where
        B::SessionMeta: Default,
    {
        let caller = Location::caller();
        async move { Self::login_with_at(cx, user, LoginOptions::default(), caller).await }
    }

    /// Issues a fresh session with explicit [`LoginOptions`] (custom `SessionMeta` and/or per-login
    /// TTL such as 30-day `remember_me`) when no outer database transaction is open.
    #[track_caller]
    pub fn login_with<'a>(
        cx: &'a Cx,
        user: &'a B::User,
        options: LoginOptions<B::SessionMeta>,
    ) -> impl Future<Output = Result<()>> + Send + 'a {
        let caller = Location::caller();
        async move { Self::login_with_at(cx, user, options, caller).await }
    }

    async fn login_with_at(
        cx: &Cx,
        user: &B::User,
        options: LoginOptions<B::SessionMeta>,
        caller: &'static Location<'static>,
    ) -> Result<()> {
        Self::ensure_no_active_tx(
            cx,
            "Auth::login",
            "use `Auth::login_in_tx` / `Auth::login_in_tx_with` instead",
            caller,
        )?;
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
        let expires_at = Self::resolve_expiry(frame, created_at, options.ttl)?;

        frame
            .inner
            .backend
            .create_session(NewSession {
                user,
                token_hash: &token_hash,
                csrf_token: &csrf_token,
                expires_at,
                created_at,
                meta: &options.meta,
            })
            .await?;

        SessionCookie {
            cx,
            frame,
            action: CookieAction::Set {
                token,
                resolved: ResolvedAuth {
                    user: user.clone(),
                    credential: ResolvedCredential::Session {
                        token_hash,
                        csrf_token,
                    },
                },
            },
        }
        .stage()
    }

    /// Persists a fresh session inside the caller's open write transaction `tx` (default metadata
    /// and TTL) and returns a [`SessionCookie`] handle.
    ///
    /// Call `cookie.stage()?` **only after** `tx.commit().await?` succeeds. Calling `stage()`
    /// while `tx` is still open fails fast (`500`); dropping `cookie` on rollback stages nothing.
    pub async fn login_in_tx<'cx, Tx: ?Sized>(
        cx: &'cx Cx,
        tx: &mut Tx,
        user: &B::User,
    ) -> Result<SessionCookie<'cx, B>>
    where
        B: AuthSessionTx<Tx>,
        B::SessionMeta: Default,
    {
        Self::login_in_tx_with(cx, tx, user, LoginOptions::default()).await
    }

    /// Persists a fresh session with explicit [`LoginOptions`] (custom `SessionMeta` and/or TTL)
    /// inside the caller's open write transaction `tx`, returning a [`SessionCookie`] handle to
    /// call `.stage()?` on **after** `tx.commit().await?`.
    pub async fn login_in_tx_with<'cx, Tx: ?Sized>(
        cx: &'cx Cx,
        tx: &mut Tx,
        user: &B::User,
        options: LoginOptions<B::SessionMeta>,
    ) -> Result<SessionCookie<'cx, B>>
    where
        B: AuthSessionTx<Tx>,
    {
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
        let expires_at = Self::resolve_expiry(frame, created_at, options.ttl)?;

        frame
            .inner
            .backend
            .create_session_in_tx(
                tx,
                NewSession {
                    user,
                    token_hash: &token_hash,
                    csrf_token: &csrf_token,
                    expires_at,
                    created_at,
                    meta: &options.meta,
                },
            )
            .await?;

        Ok(SessionCookie {
            cx,
            frame,
            action: CookieAction::Set {
                token,
                resolved: ResolvedAuth {
                    user: user.clone(),
                    credential: ResolvedCredential::Session {
                        token_hash,
                        csrf_token,
                    },
                },
            },
        })
    }

    /// Rotates the active session (1-line default path when `B::SessionMeta: Default` and no outer
    /// database transaction is open).
    #[track_caller]
    pub fn rotate<'a>(cx: &'a Cx) -> impl Future<Output = Result<()>> + Send + 'a
    where
        B::SessionMeta: Default,
    {
        let caller = Location::caller();
        async move { Self::rotate_with_at(cx, LoginOptions::default(), caller).await }
    }

    /// Rotates the active session with explicit [`LoginOptions`] when no outer database transaction
    /// is open.
    #[track_caller]
    pub fn rotate_with<'a>(
        cx: &'a Cx,
        options: LoginOptions<B::SessionMeta>,
    ) -> impl Future<Output = Result<()>> + Send + 'a {
        let caller = Location::caller();
        async move { Self::rotate_with_at(cx, options, caller).await }
    }

    async fn rotate_with_at(
        cx: &Cx,
        options: LoginOptions<B::SessionMeta>,
        caller: &'static Location<'static>,
    ) -> Result<()> {
        Self::ensure_no_active_tx(
            cx,
            "Auth::rotate",
            "use `Auth::rotate_in_tx` / `Auth::rotate_in_tx_with` instead",
            caller,
        )?;
        let frame = Self::frame(cx)?;
        let (user, old_hash) = Self::active_session_for_transition(frame, "Auth::rotate")?;
        let token = generate_token()?;
        let new_hash = token.hash();
        let csrf_token = generate_csrf_token()?;
        let now = frame.inner.clock.now_utc();
        let expires_at = Self::resolve_expiry(frame, now, options.ttl)?;

        let outcome = frame
            .inner
            .backend
            .rotate_session(
                old_hash,
                NewSession {
                    user,
                    token_hash: &new_hash,
                    csrf_token: &csrf_token,
                    expires_at,
                    created_at: now,
                    meta: &options.meta,
                },
                now,
            )
            .await?;

        match outcome {
            RotateOutcome::Rotated => SessionCookie {
                cx,
                frame,
                action: CookieAction::Set {
                    token,
                    resolved: ResolvedAuth {
                        user: user.clone(),
                        credential: ResolvedCredential::Session {
                            token_hash: new_hash,
                            csrf_token,
                        },
                    },
                },
            }
            .stage(),
            RotateOutcome::StaleOrRevoked => Err(unauthorized().into()),
        }
    }

    /// Atomically rotates the active session inside the caller's open write transaction `tx`,
    /// returning a [`SessionCookie`] handle to call `.stage()?` on **after** `tx.commit().await?`.
    pub async fn rotate_in_tx<'cx, Tx: ?Sized>(
        cx: &'cx Cx,
        tx: &mut Tx,
    ) -> Result<SessionCookie<'cx, B>>
    where
        B: AuthSessionTx<Tx>,
        B::SessionMeta: Default,
    {
        Self::rotate_in_tx_with(cx, tx, LoginOptions::default()).await
    }

    /// Atomically rotates the active session with explicit [`LoginOptions`] inside `tx`, returning
    /// a [`SessionCookie`] handle to call `.stage()?` on **after** `tx.commit().await?`.
    pub async fn rotate_in_tx_with<'cx, Tx: ?Sized>(
        cx: &'cx Cx,
        tx: &mut Tx,
        options: LoginOptions<B::SessionMeta>,
    ) -> Result<SessionCookie<'cx, B>>
    where
        B: AuthSessionTx<Tx>,
    {
        let frame = Self::frame(cx)?;
        let (user, old_hash) = Self::active_session_for_transition(frame, "Auth::rotate_in_tx")?;
        let token = generate_token()?;
        let new_hash = token.hash();
        let csrf_token = generate_csrf_token()?;
        let now = frame.inner.clock.now_utc();
        let expires_at = Self::resolve_expiry(frame, now, options.ttl)?;

        let outcome = frame
            .inner
            .backend
            .rotate_session_in_tx(
                tx,
                old_hash,
                NewSession {
                    user,
                    token_hash: &new_hash,
                    csrf_token: &csrf_token,
                    expires_at,
                    created_at: now,
                    meta: &options.meta,
                },
                now,
            )
            .await?;

        match outcome {
            RotateOutcome::Rotated => Ok(SessionCookie {
                cx,
                frame,
                action: CookieAction::Set {
                    token,
                    resolved: ResolvedAuth {
                        user: user.clone(),
                        credential: ResolvedCredential::Session {
                            token_hash: new_hash,
                            csrf_token,
                        },
                    },
                },
            }),
            RotateOutcome::StaleOrRevoked => Err(unauthorized().into()),
        }
    }

    /// Revokes the active session **first** (1-line default path when no outer transaction is open),
    /// fails closed with `401` if already revoked, and stages `Max-Age=0`.
    #[track_caller]
    pub fn logout<'a>(cx: &'a Cx) -> impl Future<Output = Result<()>> + Send + 'a {
        let caller = Location::caller();
        async move {
            Self::ensure_no_active_tx(
                cx,
                "Auth::logout",
                "use `Auth::logout_in_tx` instead",
                caller,
            )?;
            let frame = Self::frame(cx)?;
            let (_, token_hash) = Self::active_session_for_transition(frame, "Auth::logout")?;
            let now = frame.inner.clock.now_utc();
            let revoked = frame.inner.backend.revoke_session(token_hash, now).await?;
            if !revoked {
                return Err(unauthorized().into());
            }
            SessionCookie {
                cx,
                frame,
                action: CookieAction::Clear,
            }
            .stage()
        }
    }

    /// Revokes the active session inside the caller's open write transaction `tx` (failing closed
    /// with `401` if already revoked), returning a [`SessionCookie`] handle to call `.stage()?` on
    /// **after** `tx.commit().await?`.
    pub async fn logout_in_tx<'cx, Tx: ?Sized>(
        cx: &'cx Cx,
        tx: &mut Tx,
    ) -> Result<SessionCookie<'cx, B>>
    where
        B: AuthSessionTx<Tx>,
    {
        let frame = Self::frame(cx)?;
        let (_, token_hash) = Self::active_session_for_transition(frame, "Auth::logout_in_tx")?;
        let now = frame.inner.clock.now_utc();
        let revoked = frame
            .inner
            .backend
            .revoke_session_in_tx(tx, token_hash, now)
            .await?;
        if !revoked {
            return Err(unauthorized().into());
        }
        Ok(SessionCookie {
            cx,
            frame,
            action: CookieAction::Clear,
        })
    }
}

/// Explicit per-login/rotation customization options carrying app-defined `SessionMeta` and an
/// optional session TTL override (e.g. 30-day "Remember me").
#[derive(Debug, Clone)]
pub struct LoginOptions<M = ()> {
    pub meta: M,
    pub ttl: Option<SignedDuration>,
}

impl<M: Default> Default for LoginOptions<M> {
    fn default() -> Self {
        Self {
            meta: M::default(),
            ttl: None,
        }
    }
}

impl<M: Default> LoginOptions<M> {
    /// Creates options with default metadata and the `Auth` default session TTL.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl<M> LoginOptions<M> {
    /// Creates options carrying explicit app-defined session metadata `meta` (works even when
    /// `M` deliberately does not implement `Default`).
    #[must_use]
    pub fn with_meta(meta: M) -> Self {
        Self { meta, ttl: None }
    }

    /// Overrides the session lifetime for this login or rotation (must be positive).
    #[must_use]
    pub fn with_ttl(mut self, ttl: SignedDuration) -> Self {
        self.ttl = Some(ttl);
        self
    }
}

enum CookieAction<B: AuthBackend> {
    Set {
        token: Token,
        resolved: ResolvedAuth<B>,
    },
    Clear,
}

/// Unforgeable post-commit session cookie handle returned exclusively by
/// [`Auth::login_in_tx`], [`Auth::login_in_tx_with`], [`Auth::rotate_in_tx`],
/// [`Auth::rotate_in_tx_with`], and [`Auth::logout_in_tx`] **after** the session DB write
/// succeeded inside `tx`.
///
/// - Lifetime-bound to `&'cx Cx` (cannot outlive or cross into another request).
/// - Calling [`stage`](Self::stage) while a `cadre-data` transaction is still open on `cx` fails
///   fast with `500` naming both call sites — call `tx.commit().await?` first!
/// - Dropping `SessionCookie` without calling [`stage`](Self::stage) (e.g., on `tx` rollback or
///   early `?`) stages **zero** cookies.
#[must_use = "call cookie.stage()? after tx.commit().await? so the browser receives the session cookie"]
pub struct SessionCookie<'cx, B: AuthBackend> {
    cx: &'cx Cx,
    frame: &'cx AuthFrame<B>,
    action: CookieAction<B>,
}

impl<B: AuthBackend> fmt::Debug for SessionCookie<'_, B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.action {
            CookieAction::Set { .. } => "Set([REDACTED])",
            CookieAction::Clear => "Clear",
        };
        f.debug_struct("SessionCookie")
            .field("action", &kind)
            .finish()
    }
}

impl<B: AuthBackend> SessionCookie<'_, B> {
    /// Updates the request's auth frame and stages the `Set-Cookie` header.
    ///
    /// **Must be called ONLY after `tx.commit().await?` succeeds.** Fails fast with `500` naming
    /// both call sites if a `cadre-data` transaction is still open on `cx`.
    #[track_caller]
    pub fn stage(self) -> Result<()> {
        let caller = Location::caller();
        Auth::<B>::ensure_no_active_tx(
            self.cx,
            "SessionCookie::stage()",
            "call `tx.commit().await?` before staging the session cookie",
            caller,
        )?;
        match self.action {
            CookieAction::Set { token, resolved } => {
                let next_recipient = match &resolved.credential {
                    ResolvedCredential::Session { token_hash, .. } => {
                        Some(format!("sess:{}", token_hash_hex(token_hash)))
                    }
                    ResolvedCredential::Bearer { .. } => None,
                };
                self.frame
                    .transition
                    .set(SessionTransition::Active(resolved))
                    .map_err(|_| {
                        Error::msg(
                            "session lifecycle (login/rotate/logout) may only run once per request",
                        )
                    })?;
                self.frame.recipient.set(next_recipient);
                let cookie = self.frame.inner.build_session_cookie(token.encode());
                cookies(self.cx).add(cookie);
            }
            CookieAction::Clear => {
                self.frame
                    .transition
                    .set(SessionTransition::LoggedOut)
                    .map_err(|_| {
                        Error::msg(
                            "session lifecycle (login/rotate/logout) may only run once per request",
                        )
                    })?;
                self.frame.recipient.set(None);
                cookies(self.cx).add(self.frame.inner.build_expired_cookie());
            }
        }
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

            let initial_recipient = resolved.as_ref().and_then(|r| match &r.credential {
                ResolvedCredential::Session { token_hash, .. } => {
                    Some(format!("sess:{}", token_hash_hex(token_hash)))
                }
                ResolvedCredential::Bearer { .. } => None,
            });
            let recipient = RequestRecipient::new(initial_recipient);
            let frame = AuthFrame {
                inner: Arc::clone(&self.inner),
                is_safe: policy.is_safe(),
                resolved,
                transition: OnceLock::new(),
                recipient: recipient.clone(),
                tenant_id,
                membership,
            };
            let child = cx.with(frame).with(recipient);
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
