//! Unified [`AuthLayer`] at `Some("/")`, [`Auth<B>`] facade, raw `Cookie` header parsing,
//! constant-time CSRF enforcement with bounded URL-encoded `_csrf` stripping, commit-first
//! session lifecycle (`login`, `rotate`, `logout`), and fail-closed handler accessors.

use std::{
    fmt,
    future::Future,
    panic::Location,
    sync::{Arc, Mutex, OnceLock},
};

use cadre_core::{
    AfterCommit, AfterCommitError, Clock, CommitWitness, Profile, RateLimitSubject,
    RequestRecipient, SystemClock, TxTracker,
};
use cadre_route::{Get, Head, MethodMarker, Mountable, RouteUrl};
use http::header;
use jiff::{SignedDuration, Timestamp};
use topcoat::{
    Error, Result,
    context::{ContextMap, Cx, try_context},
    cookie::{Cookie, CookieLayer, Cookies, SameSite, try_cookies},
    router::{
        Body, Layer, LayerFuture, Next, Path, Router, RouterBuilder,
        error::{forbidden, not_found, unauthorized},
        request::{Bytes, FromRequest, content_type, headers, method, uri},
        try_route, try_router,
    },
    session::{Token, TokenHash},
    view::{BoxView, ViewExt, view},
};

use crate::{
    action::{
        Action, CredentialGrant, Decision, Proof, Read, TenantAction, TenantProof, Write,
        check_write_on_safe_method, decision_to_result,
    },
    backend::{AuthBackend, AuthRecheck, AuthSessionTx, NewSession, Resource, RotateOutcome},
    policy::{
        Access, AuthAdmitted, AuthLayerMounted, Guard, PolicyErrors, RoutePolicy,
        verify_router_policies,
    },
    signed::{SignedHref, SignedUrlConfig, sign_url, verify_signed_request},
    token::{BearerHash, constant_time_eq, generate_csrf_token, generate_token, token_hash_hex},
};

const DEFAULT_SESSION_TTL_HOURS: i64 = 24;

struct AuthInner<B: AuthBackend> {
    backend: B,
    clock: Arc<dyn Clock>,
    profile: Profile,
    cookie_name: String,
    session_ttl: SignedDuration,
    signed_urls: Option<Arc<SignedUrlConfig>>,
}

// Request-scoped signing state independent of the application's auth backend.
struct SignUrlService {
    config: Option<Arc<SignedUrlConfig>>,
    clock: Arc<dyn Clock>,
}

impl SignUrlService {
    fn sign<M: MethodMarker>(
        &self,
        url: &RouteUrl<M>,
        leaf_name: &str,
        ttl: SignedDuration,
    ) -> Result<SignedHref> {
        let config = self
            .config
            .as_deref()
            .ok_or_else(|| Error::msg("signed URLs require `Auth::with_signed_urls`"))?;
        Ok(sign_url(
            config,
            self.clock.as_ref(),
            M::METHOD,
            leaf_name,
            url.as_str(),
            ttl,
        )?)
    }

    fn sign_auto<M: MethodMarker>(
        cx: &Cx,
        url: &RouteUrl<M>,
        ttl: SignedDuration,
    ) -> Result<SignedHref> {
        let route_id = url.route_id().ok_or_else(|| {
            Error::msg("automatic signing requires a URL with an endpoint RouteId")
        })?;
        let service = try_context::<Self>(cx)
            .ok_or_else(|| Error::msg("signed URL service missing from request context"))?;
        let router = try_router(cx)
            .ok_or_else(|| Error::msg("automatic signing requires a router request context"))?;
        let route = router
            .routes()
            .find(|route| route.id() == route_id)
            .ok_or_else(|| {
                Error::msg(format!("signed URL target {route_id:?} is not registered"))
            })?;
        let policy = route
            .context()
            .get::<RoutePolicy>()
            .filter(|policy| policy.route_id() == route_id)
            .ok_or_else(|| {
                Error::msg(format!(
                    "missing or mismatched RoutePolicy for {route_id:?}"
                ))
            })?;
        let Access::SignedUrl { leaf_name } = policy.access() else {
            return Err(Error::msg(format!(
                "URL target {route_id:?} does not use signed URL access"
            )));
        };
        service.sign(url, leaf_name, ttl)
    }
}

/// Signs a GET URL using the target endpoint's signed URL policy.
pub fn sign_route_url_from_cx(
    cx: &Cx,
    url: &RouteUrl<Get>,
    ttl: SignedDuration,
) -> Result<SignedHref> {
    SignUrlService::sign_auto(cx, url, ttl)
}

/// Signs a HEAD URL using the target endpoint's signed URL policy.
pub fn sign_head_route_url_from_cx(
    cx: &Cx,
    url: &RouteUrl<Head>,
    ttl: SignedDuration,
) -> Result<SignedHref> {
    SignUrlService::sign_auto(cx, url, ttl)
}

impl<B: AuthBackend> AuthInner<B> {
    fn sign_url_service(&self) -> SignUrlService {
        SignUrlService {
            config: self.signed_urls.clone(),
            clock: Arc::clone(&self.clock),
        }
    }

    fn build_session_cookie(&self, raw_token: String, ttl: SignedDuration) -> Cookie<'static> {
        Cookie::build((self.cookie_name.clone(), raw_token))
            .path("/")
            .http_only(true)
            .secure(self.profile.secure_cookies())
            .same_site(SameSite::Lax)
            .max_age(topcoat::cookie::time::Duration::seconds(ttl.as_secs()))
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
        tenant: Option<B::TenantId>,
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

    fn permits_tenant(&self, target: Option<&B::TenantId>) -> bool {
        match &self.credential {
            ResolvedCredential::Bearer {
                tenant: Some(bound),
                ..
            } => Some(bound) == target,
            _ => true,
        }
    }

    fn grant(&self) -> CredentialGrant<'_, B::BearerGrant> {
        match &self.credential {
            ResolvedCredential::Session { .. } => CredentialGrant::Session,
            ResolvedCredential::Bearer { grant, .. } => CredentialGrant::Bearer(grant),
        }
    }

    fn rate_limit_subject(&self, backend: &B) -> RateLimitSubject {
        let user_id = backend.rate_limit_user_key(self.user());
        match &self.credential {
            ResolvedCredential::Session { token_hash, .. } => RateLimitSubject {
                user_id: user_id.or_else(|| Some(token_hash_hex(token_hash))),
                api_token_hash: None,
            },
            ResolvedCredential::Bearer { token_hash, .. } => RateLimitSubject {
                user_id,
                api_token_hash: Some(token_hash.to_hex()),
            },
        }
    }
}

enum LiveGrant<G> {
    Session,
    Bearer(G),
}

enum SessionTransition<B: AuthBackend> {
    LoggedIn(ResolvedAuth<B>),
    Rotated(ResolvedAuth<B>),
    LoggedOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReservationState {
    Idle,
    Reserved { tx_id: Option<u64> },
    Committed,
}

/// Private request-scoped admission frame installed exclusively by [`AuthLayer`].
struct AuthFrame<B: AuthBackend> {
    inner: Arc<AuthInner<B>>,
    is_safe: bool,
    resolved: Option<ResolvedAuth<B>>,
    reservation: Mutex<ReservationState>,
    transition: OnceLock<SessionTransition<B>>,
    recipient: RequestRecipient,
    tenant_id: Option<B::TenantId>,
    membership: Option<B::Membership>,
}

impl<B: AuthBackend> AuthFrame<B> {
    fn current_resolved(&self) -> Option<&ResolvedAuth<B>> {
        match self.transition.get() {
            Some(SessionTransition::LoggedIn(resolved) | SessionTransition::Rotated(resolved)) => {
                Some(resolved)
            }
            Some(SessionTransition::LoggedOut) => None,
            None => self.resolved.as_ref(),
        }
    }

    fn current_membership(&self) -> Option<&B::Membership> {
        // Logging in as a (potentially different) user or logging out invalidates the
        // pre-transition admission membership snapshot so a new user never inherits the old role.
        if matches!(
            self.transition.get(),
            Some(SessionTransition::LoggedIn(_) | SessionTransition::LoggedOut)
        ) {
            return None;
        }
        self.membership.as_ref()
    }

    fn reserve_transition(&self, tx_id: Option<u64>) -> Result<ReservationGuard<'_, B>> {
        let mut slot = self
            .reservation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *slot != ReservationState::Idle {
            return Err(Error::msg(
                "session lifecycle (login/rotate/logout) may only run once per request",
            ));
        }
        *slot = ReservationState::Reserved { tx_id };
        drop(slot);
        self.recipient.set_pending_transition(true);
        Ok(ReservationGuard {
            frame: self,
            tx_id,
            active: true,
        })
    }

    fn abort_reservation(&self, expected_tx_id: Option<u64>) {
        let mut slot = self
            .reservation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *slot
            == (ReservationState::Reserved {
                tx_id: expected_tx_id,
            })
        {
            *slot = ReservationState::Idle;
            drop(slot);
            self.recipient.set_pending_transition(false);
        }
    }

    fn commit_transition(
        &self,
        expected_tx_id: Option<u64>,
        next: SessionTransition<B>,
    ) -> std::result::Result<(), AfterCommitError> {
        let mut slot = self
            .reservation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *slot
            != (ReservationState::Reserved {
                tx_id: expected_tx_id,
            })
        {
            return Err(AfterCommitError::new(
                "session lifecycle (login/rotate/logout) may only run once per request",
            ));
        }
        *slot = ReservationState::Committed;
        drop(slot);
        self.transition.set(next).map_err(|_| {
            AfterCommitError::new(
                "session lifecycle (login/rotate/logout) may only run once per request",
            )
        })?;
        Ok(())
    }
}

struct ReservationGuard<'a, B: AuthBackend> {
    frame: &'a AuthFrame<B>,
    tx_id: Option<u64>,
    active: bool,
}

impl<B: AuthBackend> ReservationGuard<'_, B> {
    fn disarm(mut self) {
        self.active = false;
    }
}

impl<B: AuthBackend> Drop for ReservationGuard<'_, B> {
    fn drop(&mut self) {
        if self.active {
            self.frame.abort_reservation(self.tx_id);
        }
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
                signed_urls: None,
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

    /// Enables signed URL access using the same clock as session expiry.
    ///
    /// Configure this before cloning or mounting the Auth instance.
    #[must_use]
    pub fn with_signed_urls(mut self, config: SignedUrlConfig) -> Self {
        let inner = Arc::get_mut(&mut self.inner)
            .expect("with_signed_urls must be called before cloning or mounting Auth");
        inner.signed_urls = Some(Arc::new(config));
        self
    }

    /// Signs a typed GET URL for a leaf that requires signed URL access.
    pub fn sign_url(
        cx: &Cx,
        url: &RouteUrl<Get>,
        leaf_name: &'static str,
        ttl: SignedDuration,
    ) -> Result<SignedHref> {
        Self::sign_route_url(cx, url, leaf_name, ttl)
    }

    /// Signs a typed HEAD URL for a leaf that requires signed URL access.
    pub fn sign_head_url(
        cx: &Cx,
        url: &RouteUrl<Head>,
        leaf_name: &'static str,
        ttl: SignedDuration,
    ) -> Result<SignedHref> {
        Self::sign_route_url(cx, url, leaf_name, ttl)
    }

    /// Signs a GET URL using the target endpoint's signed URL policy.
    pub fn sign_route_auto(
        cx: &Cx,
        url: &RouteUrl<Get>,
        ttl: SignedDuration,
    ) -> Result<SignedHref> {
        Self::frame(cx)?;
        sign_route_url_from_cx(cx, url, ttl)
    }

    /// Signs a HEAD URL using the target endpoint's signed URL policy.
    pub fn sign_head_route_auto(
        cx: &Cx,
        url: &RouteUrl<Head>,
        ttl: SignedDuration,
    ) -> Result<SignedHref> {
        Self::frame(cx)?;
        sign_head_route_url_from_cx(cx, url, ttl)
    }

    fn sign_route_url<M: MethodMarker>(
        cx: &Cx,
        url: &RouteUrl<M>,
        leaf_name: &'static str,
        ttl: SignedDuration,
    ) -> Result<SignedHref> {
        Self::frame(cx)?
            .inner
            .sign_url_service()
            .sign(url, leaf_name, ttl)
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

    /// Verifies that every route registered on `router` carries a valid [`RoutePolicy`].
    pub fn verify_policies(&self, router: &Router) -> std::result::Result<(), PolicyErrors> {
        verify_router_policies::<B::TenantId>(router, self.inner.signed_urls.is_some())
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

    /// Borrows the configured backend, including on public routes.
    pub fn backend(cx: &Cx) -> Result<&B> {
        Ok(&Self::frame(cx)?.inner.backend)
    }

    /// Returns the authenticated identity or fails with `401` for a guest.
    pub fn identity(cx: &Cx) -> Result<Identity<'_, B>> {
        Self::try_identity(cx)?.ok_or_else(|| unauthorized().into())
    }

    /// Returns the authenticated identity, if present. A missing auth layer is an error.
    pub fn try_identity(cx: &Cx) -> Result<Option<Identity<'_, B>>> {
        let frame = Self::frame(cx)?;
        Ok(frame.current_resolved().map(|resolved| Identity {
            cx,
            frame,
            resolved,
        }))
    }

    /// Iterates raw occurrences of the configured session cookie, including entries without `=`.
    /// Recovery handlers can check every decodable value before clearing the cookie.
    pub fn raw_session_cookies(cx: &Cx) -> Result<impl Iterator<Item = &[u8]>> {
        let name = Self::frame(cx)?.inner.cookie_name.as_str();
        Ok(headers(cx)
            .get_all(header::COOKIE)
            .into_iter()
            .flat_map(|header| header.as_bytes().split(|&byte| byte == b';'))
            .filter_map(move |segment| {
                let segment = segment.trim_ascii();
                let key = segment.split(|&byte| byte == b'=').next()?;
                (key.trim_ascii() == name.as_bytes()).then_some(segment)
            }))
    }

    /// Builds the configured session cookie's explicit expiry for a recovery response.
    pub fn expired_session_cookie(cx: &Cx) -> Result<Cookie<'static>> {
        Ok(Self::frame(cx)?.inner.build_expired_cookie())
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
        target: Option<&B::TenantId>,
    ) -> Result<(B::User, LiveGrant<B::BearerGrant>)>
    where
        B: AuthRecheck<Tx>,
    {
        let resolved = frame.current_resolved().ok_or_else(unauthorized)?;
        match &resolved.credential {
            ResolvedCredential::Session { token_hash, .. } => {
                let rec = frame
                    .inner
                    .backend
                    .recheck_session_in_tx(tx, token_hash)
                    .await?
                    .ok_or_else(unauthorized)?;
                let now = frame.inner.clock.now_utc();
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
                let now = frame.inner.clock.now_utc();
                if rec.revoked_at.is_some() || rec.expires_at.is_some_and(|exp| now >= exp) {
                    return Err(unauthorized().into());
                }
                if rec
                    .binding
                    .tenant
                    .as_ref()
                    .is_some_and(|bound| Some(bound) != target)
                    || !resolved.permits_tenant(target)
                {
                    return Err(forbidden().into());
                }
                Ok((rec.user, LiveGrant::Bearer(rec.grant)))
            }
        }
    }

    fn require_tracked_tx_id_if_present(cx: &Cx, api_name: &str) -> Result<Option<u64>> {
        let Some(tracker) = try_context::<TxTracker>(cx) else {
            return Ok(None);
        };
        let tx_id = tracker.active_tx_id().ok_or_else(|| {
            Error::msg(format!(
                "`{api_name}` requires an active guarded `cadre_data::Tx` (begin one with `let mut db = cx.db()?; let mut tx = db.begin().await?;`)"
            ))
        })?;
        Ok(Some(tx_id))
    }

    /// Authoritatively authorizes a mutating (`Kind = Write`) `action` against the **live**
    /// `resource` inside an open write transaction `tx`, returning an unforgeable [`Proof`] in one step:
    ///
    /// 1. Enforces `Kind = Write` **at compile time** (read-only actions cannot mint write proofs).
    /// 2. Rejects safe HTTP methods (`GET`, `HEAD`, `OPTIONS`) with `500`.
    /// 3. Enforces the One-Target Rule (`404` if `resource.tenant_id()` does not match the route's bound tenant).
    /// 4. Reloads the live credential (session or bearer, checking expiry + revocation) inside `tx` (`401`).
    /// 5. Reloads route-bound tenant membership inside `tx` (`404` if missing on tenant routes; `None` on non-tenant routes).
    /// 6. Evaluates `action.decide(&live_user, live_membership, live_grant, resource)` against the live state.
    /// 7. Binds the returned [`Proof`] to the active `Tx` ID so `cadre_data::sql` rejects proofs
    ///    used after commit/rollback or on another transaction.
    ///
    /// Because `B: AuthRecheck<Tx>` is implemented only for your database transaction type
    /// (e.g. `toasty::Transaction<'_>`), passing a pool/handle like `&mut db` fails at compile time.
    /// The returned [`Proof`] releases `&mut tx` immediately once awaited.
    pub async fn authorize_in_tx<'r, Tx, A>(
        cx: &'r Cx,
        tx: &mut Tx,
        action: A,
        resource: &'r A::Resource,
    ) -> Result<Proof<'r, A>>
    where
        Tx: ?Sized,
        B: AuthRecheck<Tx>,
        A: Action<Backend = B, Kind = Write>,
    {
        let frame = Self::frame(cx)?;
        check_write_on_safe_method(frame.is_safe)?;
        let tx_id = Self::require_tracked_tx_id_if_present(cx, "Auth::authorize_in_tx")?;
        if let Some(route_tenant) = &frame.tenant_id
            && resource.tenant_id() != Some(route_tenant)
        {
            return Err(not_found().into());
        }

        let (live_user, live_grant) =
            Self::reload_live_credential(frame, tx, resource.tenant_id()).await?;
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

        Ok(Proof::write(
            cx,
            live_user,
            live_membership,
            resource,
            frame.tenant_id.as_ref(),
            tx_id,
        ))
    }

    /// Authoritatively authorizes a mutating (`Kind = Write`) [`TenantAction`] inside an open
    /// write transaction `tx` on a tenant-bound route (e.g. `CreateOrder` where no individual
    /// record exists yet), returning an unforgeable [`TenantProof`].
    pub async fn authorize_tenant_in_tx<'r, Tx, A>(
        cx: &'r Cx,
        tx: &mut Tx,
        action: A,
    ) -> Result<TenantProof<'r, A>>
    where
        Tx: ?Sized,
        B: AuthRecheck<Tx>,
        A: TenantAction<Backend = B, Kind = Write>,
    {
        let frame = Self::frame(cx)?;
        check_write_on_safe_method(frame.is_safe)?;
        let tx_id = Self::require_tracked_tx_id_if_present(cx, "Auth::authorize_tenant_in_tx")?;
        let tenant_id = frame.tenant_id.as_ref().ok_or_else(|| {
            Error::msg("authorize_tenant_in_tx called on a route that is not tenant-bound")
        })?;

        let (live_user, live_grant) =
            Self::reload_live_credential(frame, tx, Some(tenant_id)).await?;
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
        if !A::matches_tenant(&live_user, &live_membership, tenant_id) {
            return Err(not_found().into());
        }
        decision_to_result(action.decide(&live_user, &live_membership, grant_ref))?;

        Ok(TenantProof::write(
            cx,
            live_user,
            live_membership,
            tenant_id,
            tx_id,
        ))
    }

    /// Evaluates a read-only (`Kind = Read`) [`Action`] against `resource` using
    /// the request-admission frame and mints a [`Proof`].
    ///
    /// Fails **at type-check time** (`cargo check` & `rust-analyzer`) if handed a [`Write`] action.
    pub fn authorize_read<'r, A>(
        cx: &'r Cx,
        action: A,
        resource: &'r A::Resource,
    ) -> Result<Proof<'r, A>>
    where
        A: Action<Backend = B, Kind = Read>,
    {
        let frame = Self::frame(cx)?;
        let resolved = frame.current_resolved().ok_or_else(unauthorized)?;
        if let Some(route_tenant) = &frame.tenant_id
            && resource.tenant_id() != Some(route_tenant)
        {
            return Err(not_found().into());
        }
        if !resolved.permits_tenant(resource.tenant_id()) {
            return Err(forbidden().into());
        }
        let membership = frame.current_membership();
        decision_to_result(action.decide(resolved.user(), membership, resolved.grant(), resource))?;
        Ok(Proof::read(
            cx,
            resolved.user(),
            membership,
            resource,
            frame.tenant_id.as_ref(),
        ))
    }

    /// Evaluates a read-only (`Kind = Read`) [`TenantAction`] on a tenant-bound
    /// route using the request-admission frame and mints a [`TenantProof`].
    ///
    /// Fails **at type-check time** (`cargo check` & `rust-analyzer`) if handed a [`Write`] action.
    pub fn authorize_tenant_read<'r, A>(cx: &'r Cx, action: A) -> Result<TenantProof<'r, A>>
    where
        A: TenantAction<Backend = B, Kind = Read>,
    {
        let frame = Self::frame(cx)?;
        let resolved = frame.current_resolved().ok_or_else(unauthorized)?;
        let tenant_id = frame.tenant_id.as_ref().ok_or_else(|| {
            Error::msg("authorize_tenant_read called on a route that is not tenant-bound")
        })?;
        let membership = frame.current_membership().ok_or_else(not_found)?;
        if !A::matches_tenant(resolved.user(), membership, tenant_id) {
            return Err(not_found().into());
        }
        decision_to_result(action.decide(resolved.user(), membership, resolved.grant()))?;
        Ok(TenantProof::read(
            cx,
            resolved.user(),
            membership,
            tenant_id,
        ))
    }

    /// Preview check using the exact same decision path as [`Auth::authorize_in_tx`],
    /// without minting a write proof so `GET` pages can preview mutating controls.
    ///
    /// Maps unauthenticated, cross-tenant, `Deny`, and `Hide` to `Ok(false)`,
    /// while propagating missing-frame configuration errors as `Err`.
    pub fn can<A>(cx: &Cx, action: A, resource: &A::Resource) -> Result<bool>
    where
        A: Action<Backend = B>,
    {
        let frame = Self::frame(cx)?;
        if try_context::<RoutePolicy>(cx)
            .is_some_and(|p| matches!(p.access(), Access::SignedUrl { .. }))
        {
            return Ok(false);
        }
        let Some(resolved) = frame.current_resolved() else {
            return Ok(false);
        };
        if let Some(route_tenant) = &frame.tenant_id
            && resource.tenant_id() != Some(route_tenant)
        {
            return Ok(false);
        }
        if !resolved.permits_tenant(resource.tenant_id()) {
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
    /// without minting a write proof.
    pub fn can_tenant<A>(cx: &Cx, action: A) -> Result<bool>
    where
        A: TenantAction<Backend = B>,
    {
        let frame = Self::frame(cx)?;
        let Some(resolved) = frame.current_resolved() else {
            return Ok(false);
        };
        let Some(membership) = frame.current_membership() else {
            return Ok(false);
        };
        if !frame
            .tenant_id
            .as_ref()
            .is_some_and(|t| A::matches_tenant(resolved.user(), membership, t))
        {
            return Ok(false);
        }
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
    ) -> Result<(SignedDuration, Timestamp)> {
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
        let expires_at = now
            .checked_add(ttl)
            .map_err(|e| Error::msg(format!("session expires_at overflow: {e}")))?;
        Ok((ttl, expires_at))
    }

    fn ensure_unsafe_method_for_session(frame: &AuthFrame<B>, api_name: &str) -> Result<()> {
        if frame.is_safe {
            return Err(Error::msg(format!(
                "`{api_name}` is forbidden on safe HTTP methods (GET/HEAD/OPTIONS); mutate session state only on POST/PUT/PATCH/DELETE"
            )));
        }
        Ok(())
    }

    fn ensure_cookie_jar_mounted(cx: &Cx, api_name: &str) -> Result<()> {
        if try_cookies(cx).is_none() {
            return Err(Error::msg(format!(
                "`{api_name}` requires CookieLayer — mount `&auth` on RouterBuilder (or install `CookieLayer` outside `AuthLayer`)"
            )));
        }
        Ok(())
    }

    fn require_outer_tx_id_for_session(cx: &Cx, api_name: &str) -> Result<Option<u64>> {
        let Some(tracker) = try_context::<TxTracker>(cx) else {
            return Ok(None);
        };
        if tracker.in_savepoint() {
            return Err(Error::msg(format!(
                "`{api_name}` cannot run inside a nested savepoint because savepoint rollback cannot be distinguished from outer commit; call `{api_name}` on the outer `Tx`"
            )));
        }
        let tx_id = tracker.active_tx_id().ok_or_else(|| {
            Error::msg(format!(
                "`{api_name}` requires an active guarded `cadre_data::Tx` (open with `let mut db = cx.db()?; let mut tx = db.begin().await?;`)"
            ))
        })?;
        Ok(Some(tx_id))
    }

    fn active_session_for_transition<'a>(
        frame: &'a AuthFrame<B>,
        api_name: &str,
    ) -> Result<(&'a B::User, &'a TokenHash)> {
        Self::ensure_unsafe_method_for_session(frame, api_name)?;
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
    /// Automatically revokes any well-formed prior session cookie presented on the request,
    /// fails closed on safe HTTP methods (`GET`/`HEAD`/`OPTIONS`), and fails fast with `500`
    /// if a `cadre-data` transaction is active on `cx` — use [`Auth::login_in_tx`] /
    /// [`Auth::login_in_tx_with`] inside open transactions instead.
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
        Self::ensure_unsafe_method_for_session(frame, "Auth::login")?;
        Self::ensure_cookie_jar_mounted(cx, "Auth::login")?;
        let reservation = frame.reserve_transition(None)?;

        let token = generate_token()?;
        let token_hash = token.hash();
        let csrf_token = generate_csrf_token()?;
        let created_at = frame.inner.clock.now_utc();
        let (ttl, expires_at) = Self::resolve_expiry(frame, created_at, options.ttl)?;

        // Best-effort revoke any well-formed prior session cookie on re-login so old sessions
        // cannot linger after a fresh login. Malformed cookies are ignored so users can recover.
        if let Ok(Some(prev_token)) = extract_raw_session_token(cx, &frame.inner.cookie_name) {
            let prev_hash = prev_token.hash();
            let _ = frame
                .inner
                .backend
                .revoke_session(&prev_hash, created_at)
                .await?;
        }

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

        reservation.disarm();
        let cookie = SessionCookie {
            cx,
            frame,
            tx_id: None,
            staged: false,
            action: CookieAction::Set {
                token,
                ttl,
                kind: SetKind::Login,
                resolved: ResolvedAuth {
                    user: user.clone(),
                    credential: ResolvedCredential::Session {
                        token_hash,
                        csrf_token,
                    },
                },
            },
        };
        cookie
            .run_after_commit(CommitWitness::for_external_commit())
            .map_err(Into::into)
    }

    /// Persists a fresh session inside the caller's open outer write transaction `tx` (default
    /// metadata and TTL) and returns a [`SessionCookie`] handle.
    ///
    /// Pass the returned handle to `tx.commit_and(session_cookie).await?` so the cookie is staged
    /// **only** after `tx` commits successfully. Dropping `session_cookie` on rollback or early `?`
    /// stages nothing and releases the per-request session transition slot.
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
    /// inside the caller's open outer write transaction `tx`, returning a [`SessionCookie`] handle
    /// to pass into `tx.commit_and(session_cookie).await?`.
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
        Self::ensure_unsafe_method_for_session(frame, "Auth::login_in_tx")?;
        Self::ensure_cookie_jar_mounted(cx, "Auth::login_in_tx")?;
        let tx_id = Self::require_outer_tx_id_for_session(cx, "Auth::login_in_tx")?;
        let reservation = frame.reserve_transition(tx_id)?;

        let token = generate_token()?;
        let token_hash = token.hash();
        let csrf_token = generate_csrf_token()?;
        let created_at = frame.inner.clock.now_utc();
        let (ttl, expires_at) = Self::resolve_expiry(frame, created_at, options.ttl)?;

        // Atomically revoke any well-formed prior session cookie inside the same write tx.
        if let Ok(Some(prev_token)) = extract_raw_session_token(cx, &frame.inner.cookie_name) {
            let prev_hash = prev_token.hash();
            let _ = frame
                .inner
                .backend
                .revoke_session_in_tx(tx, &prev_hash, created_at)
                .await?;
        }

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

        reservation.disarm();
        Ok(SessionCookie {
            cx,
            frame,
            tx_id,
            staged: false,
            action: CookieAction::Set {
                token,
                ttl,
                kind: SetKind::Login,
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
        Self::ensure_cookie_jar_mounted(cx, "Auth::rotate")?;
        let (user, old_hash) = Self::active_session_for_transition(frame, "Auth::rotate")?;
        let reservation = frame.reserve_transition(None)?;

        let token = generate_token()?;
        let new_hash = token.hash();
        let csrf_token = generate_csrf_token()?;
        let now = frame.inner.clock.now_utc();
        let (ttl, expires_at) = Self::resolve_expiry(frame, now, options.ttl)?;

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
            RotateOutcome::Rotated => {
                reservation.disarm();
                let cookie = SessionCookie {
                    cx,
                    frame,
                    tx_id: None,
                    staged: false,
                    action: CookieAction::Set {
                        token,
                        ttl,
                        kind: SetKind::Rotate,
                        resolved: ResolvedAuth {
                            user: user.clone(),
                            credential: ResolvedCredential::Session {
                                token_hash: new_hash,
                                csrf_token,
                            },
                        },
                    },
                };
                cookie
                    .run_after_commit(CommitWitness::for_external_commit())
                    .map_err(Into::into)
            }
            RotateOutcome::StaleOrRevoked => Err(unauthorized().into()),
        }
    }

    /// Atomically rotates the active session inside the caller's open outer write transaction `tx`,
    /// returning a [`SessionCookie`] handle to pass into `tx.commit_and(session_cookie).await?`.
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
    /// a [`SessionCookie`] handle to pass into `tx.commit_and(session_cookie).await?`.
    pub async fn rotate_in_tx_with<'cx, Tx: ?Sized>(
        cx: &'cx Cx,
        tx: &mut Tx,
        options: LoginOptions<B::SessionMeta>,
    ) -> Result<SessionCookie<'cx, B>>
    where
        B: AuthSessionTx<Tx>,
    {
        let frame = Self::frame(cx)?;
        Self::ensure_cookie_jar_mounted(cx, "Auth::rotate_in_tx")?;
        let (user, old_hash) = Self::active_session_for_transition(frame, "Auth::rotate_in_tx")?;
        let tx_id = Self::require_outer_tx_id_for_session(cx, "Auth::rotate_in_tx")?;
        let reservation = frame.reserve_transition(tx_id)?;

        let token = generate_token()?;
        let new_hash = token.hash();
        let csrf_token = generate_csrf_token()?;
        let now = frame.inner.clock.now_utc();
        let (ttl, expires_at) = Self::resolve_expiry(frame, now, options.ttl)?;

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
            RotateOutcome::Rotated => {
                reservation.disarm();
                Ok(SessionCookie {
                    cx,
                    frame,
                    tx_id,
                    staged: false,
                    action: CookieAction::Set {
                        token,
                        ttl,
                        kind: SetKind::Rotate,
                        resolved: ResolvedAuth {
                            user: user.clone(),
                            credential: ResolvedCredential::Session {
                                token_hash: new_hash,
                                csrf_token,
                            },
                        },
                    },
                })
            }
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
            Self::ensure_cookie_jar_mounted(cx, "Auth::logout")?;
            let (_, token_hash) = Self::active_session_for_transition(frame, "Auth::logout")?;
            let reservation = frame.reserve_transition(None)?;

            let now = frame.inner.clock.now_utc();
            let revoked = frame.inner.backend.revoke_session(token_hash, now).await?;
            if !revoked {
                return Err(unauthorized().into());
            }

            reservation.disarm();
            let cookie = SessionCookie {
                cx,
                frame,
                tx_id: None,
                staged: false,
                action: CookieAction::Clear,
            };
            cookie
                .run_after_commit(CommitWitness::for_external_commit())
                .map_err(Into::into)
        }
    }

    /// Revokes the active session inside the caller's open outer write transaction `tx` (failing
    /// closed with `401` if already revoked), returning a [`SessionCookie`] handle to pass into
    /// `tx.commit_and(session_cookie).await?`.
    pub async fn logout_in_tx<'cx, Tx: ?Sized>(
        cx: &'cx Cx,
        tx: &mut Tx,
    ) -> Result<SessionCookie<'cx, B>>
    where
        B: AuthSessionTx<Tx>,
    {
        let frame = Self::frame(cx)?;
        Self::ensure_cookie_jar_mounted(cx, "Auth::logout_in_tx")?;
        let (_, token_hash) = Self::active_session_for_transition(frame, "Auth::logout_in_tx")?;
        let tx_id = Self::require_outer_tx_id_for_session(cx, "Auth::logout_in_tx")?;
        let reservation = frame.reserve_transition(tx_id)?;

        let now = frame.inner.clock.now_utc();
        let revoked = frame
            .inner
            .backend
            .revoke_session_in_tx(tx, token_hash, now)
            .await?;
        if !revoked {
            return Err(unauthorized().into());
        }

        reservation.disarm();
        Ok(SessionCookie {
            cx,
            frame,
            tx_id,
            staged: false,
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

#[derive(Clone, Copy)]
enum SetKind {
    Login,
    Rotate,
}

enum CookieAction<B: AuthBackend> {
    Set {
        token: Token,
        ttl: SignedDuration,
        kind: SetKind,
        resolved: ResolvedAuth<B>,
    },
    Clear,
    Consumed,
}

/// Unforgeable commit-coupled session cookie handle returned exclusively by
/// [`Auth::login_in_tx`], [`Auth::login_in_tx_with`], [`Auth::rotate_in_tx`],
/// [`Auth::rotate_in_tx_with`], and [`Auth::logout_in_tx`] **after** the session DB write
/// succeeded inside `tx`.
///
/// - Pass to `tx.commit_and(session_cookie).await?` (via [`AfterCommit`]) so the `Set-Cookie`
///   header and request auth state are published **only** after the outer DB transaction commits.
/// - Cannot be staged after `tx.rollback()` or against a different transaction (`tx_id` checked).
/// - Dropping `SessionCookie` without committing stages **zero** cookies and cleanly releases the
///   per-request transition reservation and `Flash` pending-transition guard.
#[must_use = "pass session_cookie to tx.commit_and(session_cookie).await? so the browser receives the session cookie after commit"]
pub struct SessionCookie<'cx, B: AuthBackend> {
    cx: &'cx Cx,
    frame: &'cx AuthFrame<B>,
    tx_id: Option<u64>,
    staged: bool,
    action: CookieAction<B>,
}

impl<B: AuthBackend> Drop for SessionCookie<'_, B> {
    fn drop(&mut self) {
        if !self.staged {
            self.frame.abort_reservation(self.tx_id);
        }
    }
}

impl<B: AuthBackend> fmt::Debug for SessionCookie<'_, B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.action {
            CookieAction::Set { .. } => "Set([REDACTED])",
            CookieAction::Clear => "Clear",
            CookieAction::Consumed => "Consumed",
        };
        f.debug_struct("SessionCookie")
            .field("action", &kind)
            .field("tx_id", &self.tx_id)
            .finish()
    }
}

impl<B: AuthBackend> SessionCookie<'_, B> {
    /// Escape hatch for custom non-`cadre-data` transaction adapters after their own commit
    /// succeeds. Fails closed if this `SessionCookie` was minted inside a `cadre-data` `Tx`
    /// (which must use `tx.commit_and(session_cookie).await?`).
    pub fn stage_after_external_commit(self, witness: CommitWitness) -> Result<()> {
        self.run_after_commit(witness).map_err(Into::into)
    }
}

impl<B: AuthBackend> AfterCommit for SessionCookie<'_, B> {
    fn run_after_commit(
        mut self,
        witness: CommitWitness,
    ) -> std::result::Result<(), AfterCommitError> {
        if self.tx_id != witness.tx_id() {
            return Err(AfterCommitError::new(format!(
                "SessionCookie commit witness mismatch (minted in tx {:?}, committed tx {:?}); pass this cookie directly to `tx.commit_and(session_cookie).await?` on the same outer Tx",
                self.tx_id,
                witness.tx_id(),
            )));
        }
        if let Some(started_at) =
            try_context::<TxTracker>(self.cx).and_then(TxTracker::active_location)
        {
            return Err(AfterCommitError::new(format!(
                "cannot publish SessionCookie while database transaction started at {started_at} is still active; commit via `tx.commit_and(session_cookie).await?`"
            )));
        }
        let jar = try_cookies(self.cx).ok_or_else(|| {
            AfterCommitError::new(
                "cannot stage SessionCookie without CookieLayer mounted on RouterBuilder",
            )
        })?;

        let action = std::mem::replace(&mut self.action, CookieAction::Consumed);
        match action {
            CookieAction::Set {
                token,
                ttl,
                kind,
                resolved,
            } => {
                let next_recipient = match &resolved.credential {
                    ResolvedCredential::Session { token_hash, .. } => {
                        Some(format!("sess:{}", token_hash_hex(token_hash)))
                    }
                    ResolvedCredential::Bearer { .. } => None,
                };
                let transition = match kind {
                    SetKind::Login => SessionTransition::LoggedIn(resolved),
                    SetKind::Rotate => SessionTransition::Rotated(resolved),
                };
                self.frame.commit_transition(self.tx_id, transition)?;
                self.staged = true;
                self.frame.recipient.set(next_recipient);
                let cookie = self.frame.inner.build_session_cookie(token.encode(), ttl);
                jar.add(cookie);
            }
            CookieAction::Clear => {
                self.frame
                    .commit_transition(self.tx_id, SessionTransition::LoggedOut)?;
                self.staged = true;
                self.frame.recipient.set(None);
                jar.add(self.frame.inner.build_expired_cookie());
            }
            CookieAction::Consumed => {
                return Err(AfterCommitError::new("SessionCookie was already consumed"));
            }
        }
        Ok(())
    }
}

/// The authenticated user and credential admitted for this request.
///
/// After committing a session transition, acquire a fresh handle to use the new credential.
pub struct Identity<'cx, B: AuthBackend> {
    cx: &'cx Cx,
    frame: &'cx AuthFrame<B>,
    resolved: &'cx ResolvedAuth<B>,
}

impl<'cx, B: AuthBackend> Identity<'cx, B> {
    fn is_current(&self) -> bool {
        self.frame
            .current_resolved()
            .is_some_and(|resolved| std::ptr::eq(resolved, self.resolved))
    }

    fn require_current(&self) -> Result<()> {
        self.is_current()
            .then_some(())
            .ok_or_else(|| unauthorized().into())
    }

    /// The request context, for request-scoped extensions to this handle.
    pub fn context(&self) -> &'cx Cx {
        self.cx
    }

    pub fn user(&self) -> &'cx B::User {
        self.resolved.user()
    }

    pub fn can<A>(&self, action: A, resource: &A::Resource) -> Result<bool>
    where
        A: Action<Backend = B>,
    {
        Ok(self.is_current() && Auth::<B>::can(self.cx, action, resource)?)
    }

    pub fn csrf_token(&self) -> Result<&'cx str> {
        self.require_current()?;
        Auth::<B>::csrf_token(self.cx)
    }

    pub fn csrf_field(&self) -> Result<BoxView<'cx>> {
        self.require_current()?;
        Auth::<B>::csrf_field(self.cx)
    }

    pub async fn authorize_in<'r, Tx, A>(
        &self,
        tx: &mut Tx,
        action: A,
        resource: &'r A::Resource,
    ) -> Result<Proof<'r, A>>
    where
        Tx: ?Sized,
        'cx: 'r,
        B: AuthRecheck<Tx>,
        A: Action<Backend = B, Kind = Write>,
    {
        self.require_current()?;
        Auth::<B>::authorize_in_tx(self.cx, tx, action, resource).await
    }

    pub fn authorize_read<'r, A>(
        &self,
        action: A,
        resource: &'r A::Resource,
    ) -> Result<Proof<'r, A>>
    where
        'cx: 'r,
        A: Action<Backend = B, Kind = Read>,
    {
        self.require_current()?;
        Auth::<B>::authorize_read(self.cx, action, resource)
    }

    pub async fn logout_in<Tx: ?Sized>(&self, tx: &mut Tx) -> Result<SessionCookie<'cx, B>>
    where
        B: AuthSessionTx<Tx>,
    {
        self.require_current()?;
        Auth::<B>::logout_in_tx(self.cx, tx).await
    }

    pub async fn rotate_in<Tx: ?Sized>(
        &self,
        tx: &mut Tx,
        meta: B::SessionMeta,
    ) -> Result<SessionCookie<'cx, B>>
    where
        B: AuthSessionTx<Tx>,
    {
        self.require_current()?;
        Auth::<B>::rotate_in_tx_with(self.cx, tx, LoginOptions::with_meta(meta)).await
    }

    /// Returns the active session digest, if this identity has a current session credential.
    pub fn session_token_hash(&self) -> Option<&'cx TokenHash> {
        match &self.resolved.credential {
            ResolvedCredential::Session { token_hash, .. } if self.is_current() => Some(token_hash),
            _ => None,
        }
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

    fn context(&self) -> ContextMap {
        let mut map = ContextMap::new();
        map.insert(AuthLayerMounted {
            signed_urls_configured: self.inner.signed_urls.is_some(),
        });
        map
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

            let mut context = ContextMap::new();
            if let Access::SignedUrl { leaf_name } = policy.access() {
                if policy.guard() != Guard::None {
                    return Err(forbidden().into());
                }
                let config = self.inner.signed_urls.as_ref().ok_or_else(forbidden)?;
                let target = uri(cx).path_and_query().ok_or_else(forbidden)?;
                let verified = verify_signed_request(
                    config,
                    self.inner.clock.as_ref(),
                    method(cx),
                    leaf_name,
                    target.as_str(),
                )
                .map_err(|_| forbidden())?;
                context.insert(verified);
            }

            // Step 2: Strict full-capture precheck (malformed URL captures -> 400 before auth).
            policy.precheck_captures(cx)?;

            // Step 3: Decode tenant key if tenant-bound (malformed tenant -> 400).
            let tenant_id = match policy.access() {
                Access::Tenant(scope) => Some(scope.extract_typed::<B::TenantId>(cx)?),
                Access::Public | Access::Authenticated | Access::SignedUrl { .. } => None,
            };

            // Step 4: Resolve credential strictly per Guard (no cross-transport fallback).
            // Sample clock AFTER the awaited backend lookup so expiry checks use fresh time.
            let public_safe_session = matches!(policy.access(), Access::Public) && policy.is_safe();
            let resolved = match policy.guard() {
                Guard::None => None,
                Guard::Session => match extract_raw_session_token(cx, &self.inner.cookie_name)? {
                    None => None,
                    Some(token) => {
                        let token_hash = token.hash();
                        let loaded = self.inner.backend.load_session(&token_hash).await?;
                        let now = self.inner.clock.now_utc();
                        match loaded {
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
                        let now = self.inner.clock.now_utc();
                        if rec.revoked_at.is_some() || rec.expires_at.is_some_and(|exp| now >= exp)
                        {
                            return Err(unauthorized().into());
                        }
                        Some(ResolvedAuth {
                            user: rec.user,
                            credential: ResolvedCredential::Bearer {
                                token_hash,
                                tenant: rec.binding.tenant,
                                grant: rec.grant,
                            },
                        })
                    }
                },
            };

            // Step 5: Enforce authentication requirement before CSRF so unauthenticated
            // POST requests return 401 rather than leaking CSRF status as 403.
            let requires_auth =
                matches!(policy.access(), Access::Authenticated | Access::Tenant(_));
            if requires_auth && resolved.is_none() {
                return Err(unauthorized().into());
            }

            if !policy.is_safe() && try_context::<crate::GuestCsrf>(cx).is_some() {
                let cookie = crate::guest_csrf::incoming_guest_cookie(cx)?;
                body = verify_csrf_and_restore_body(cx, body, cookie.value()).await?;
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
                    if !res.permits_tenant(Some(tid)) {
                        return Err(forbidden().into());
                    }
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
            if let Some(resolved) = &resolved {
                context.insert(resolved.rate_limit_subject(&self.inner.backend));
            }
            let frame = AuthFrame {
                inner: Arc::clone(&self.inner),
                is_safe: policy.is_safe(),
                resolved,
                reservation: Mutex::new(ReservationState::Idle),
                transition: OnceLock::new(),
                recipient: recipient.clone(),
                tenant_id,
                membership,
            };
            context.insert(frame);
            context.insert(self.inner.sign_url_service());
            context.insert(recipient);
            context.insert(AuthAdmitted(matched.id()));
            let child = cx.with_many(context);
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
    raw_request_cookie(cx, cookie_name)?
        .map(|cookie| Token::decode(cookie.value()).map_err(|_| unauthorized().into()))
        .transpose()
}

pub(crate) fn raw_request_cookie<'cx>(cx: &'cx Cx, name: &str) -> Result<Option<Cookie<'cx>>> {
    let mut found_segment: Option<&str> = None;

    for raw_header in headers(cx).get_all(header::COOKIE) {
        let header_str = raw_header.to_str().map_err(|_| unauthorized())?;
        for part in header_str.split(';') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            match trimmed.split_once('=') {
                Some((k, _)) if k.trim() == name => {
                    if found_segment.is_some() {
                        // Duplicate session cookie header -> fail closed (cookie smuggling guard).
                        return Err(unauthorized().into());
                    }
                    found_segment = Some(trimmed);
                }
                None if trimmed == name => {
                    // Present without `=` -> malformed presence, never downgrade to guest.
                    return Err(unauthorized().into());
                }
                _ => {}
            }
        }
    }

    // Topcoat's CookieLayer emits percent-encoded cookie values.
    found_segment
        .map(|segment| Cookie::parse_encoded(segment).map_err(|_| unauthorized().into()))
        .transpose()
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
