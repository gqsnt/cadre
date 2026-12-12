//! Request dependencies for checked route trees.

use std::{
    marker::PhantomData,
    ops::{Deref, DerefMut},
};

use jiff::SignedDuration;
use topcoat::{cookie::Cookie, router::response::Response, view::BoxView};

use crate::{
    Action, ActorId, Auth, AuthBackend, AuthKey, AuthRecheck, AuthSessionTx, Cons, CredentialGrant,
    Cx, CxUntypedExt, Database, DatabaseHandle, DbKey, FromCx, Get, Head, Identity, IdentityLoader,
    Job, JobEnqueueOptions, JobId, JobKey, JobProducer, ManagedAuth, Nil, PrimaryDb, Proof, Read,
    ReadProof, Resource, Result, RouteUrl, SessionCookie, SignedHref, SvcKey, Tx, Write,
    auth::{LoginOptions, TenantAction, TenantProof, TenantReadProof},
};

/// A database handle carrying the request's transaction guard.
///
/// A named database must be registered before finalizing the tree.
///
/// ```compile_fail,E0277
/// use cadre::prelude::*;
/// struct AnalyticsDb;
/// impl Database for AnalyticsDb { const NAME: &'static str = "analytics"; }
/// fn missing<R: TypedRouteTree<Needs = RouteNeeds<Conn<AnalyticsDb>>> + Default + 'static>() {
///     cadre::app!().routes::<R>();
/// }
/// ```
pub struct Conn<D: Database = PrimaryDb>(DatabaseHandle<D>);

impl<D: Database> FromCx for Conn<D> {
    type Needs = Cons<DbKey<D>, Nil>;

    fn from_cx(cx: &Cx) -> Result<Self> {
        cx.database::<D>().map(Self)
    }
}

impl<D: Database> Deref for Conn<D> {
    type Target = DatabaseHandle<D>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<D: Database> DerefMut for Conn<D> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<D: Database> Conn<D> {
    pub fn begin(&mut self) -> impl Future<Output = Result<Tx<'_, D>>> + Send {
        self.0.begin()
    }

    pub fn into_inner(self) -> DatabaseHandle<D> {
        self.0
    }
}

/// A clone of a service registered with the application.
///
/// ```compile_fail,E0277
/// use cadre::prelude::*;
/// #[derive(Clone)]
/// struct Brand;
/// impl Service for Brand {
///     type Inputs = ();
///     fn boot(_: ()) -> Result<Self> { Ok(Self) }
/// }
/// fn missing<R: TypedRouteTree<Needs = RouteNeeds<Svc<Brand>>> + Default + 'static>() {
///     cadre::app!().routes::<R>();
/// }
/// ```
///
/// The tree itself must also declare the service used by its handler.
///
/// ```compile_fail,E0277
/// use cadre::prelude::*;
/// struct AppRoutes(Scope);
/// async fn index(_: &Cx, service: Svc<String>) -> Result<String> {
///     Ok(service.into_inner())
/// }
/// impl TypedRouteTree for AppRoutes {
///     type Needs = RouteNeeds<Conn>;
///     fn root_scope(&self) -> &Scope { &self.0 }
///     fn mount_typed(self, router: CheckedRouter<Self::Needs>) -> CheckedRouter<Self::Needs> {
///         router.mount(self.0.get().route_deps(index))
///     }
/// }
/// ```
pub struct Svc<S: Clone + Send + Sync + 'static>(S);

impl<S: Clone + Send + Sync + 'static> FromCx for Svc<S> {
    type Needs = Cons<SvcKey<S>, Nil>;

    fn from_cx(cx: &Cx) -> Result<Self> {
        cx.service::<S>().cloned().map(Self)
    }
}

impl<S: Clone + Send + Sync + 'static> Deref for Svc<S> {
    type Target = S;

    fn deref(&self) -> &S {
        &self.0
    }
}

impl<S: Clone + Send + Sync + 'static> Svc<S> {
    pub fn into_inner(self) -> S {
        self.0
    }
}

/// A transactional producer restricted to one registered job type.
///
/// ```compile_fail,E0277
/// use cadre::prelude::*;
/// fn missing<J: Job, R: TypedRouteTree<Needs = RouteNeeds<Enqueue<J>>> + Default + 'static>() {
///     cadre::app!().routes::<R>();
/// }
/// ```
///
/// A shared limit only provides the jobs added to the group.
///
/// ```compile_fail,E0277
/// use cadre::prelude::*;
/// fn missing<L: Limit, R: TypedRouteTree<Needs = RouteNeeds<Enqueue<cadre::PurgeExpiredFlash>>> + Default + 'static>() {
///     cadre::app!()
///         .concurrency::<L>(1, |g| g.job::<cadre::PurgeExpiredIdempotency>(Priority::Low))
///         .routes::<R>();
/// }
/// ```
///
/// Registering the job still requires providing its own inputs.
///
/// ```compile_fail,E0277
/// use cadre::prelude::*;
/// fn missing<J, L, R>()
/// where
///     J: Job<Inputs = Shared<String>>,
///     L: Limit,
///     R: TypedRouteTree<Needs = RouteNeeds<Enqueue<J>>> + Default + 'static,
/// {
///     cadre::app!()
///         .concurrency::<L>(1, |g| g.job::<J>(Priority::High))
///         .routes::<R>();
/// }
/// ```
pub struct Enqueue<J: Job>(JobProducer, PhantomData<fn() -> J>);

impl<J: Job> FromCx for Enqueue<J> {
    type Needs = Cons<JobKey<J>, Nil>;

    fn from_cx(cx: &Cx) -> Result<Self> {
        Ok(Self(cx.jobs()?, PhantomData))
    }
}

impl<J: Job> Enqueue<J> {
    #[must_use]
    pub fn delegated(&self, actor: ActorId) -> Self {
        Self(self.0.delegated(actor), PhantomData)
    }

    pub async fn in_tx(&self, tx: &mut Tx<'_, PrimaryDb>, job: J) -> Result<JobId> {
        self.0.enqueue_in(tx, job).await
    }

    pub async fn in_tx_with(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        job: J,
        opts: JobEnqueueOptions,
    ) -> Result<JobId> {
        self.0.enqueue_with(tx, job, opts).await
    }
}

/// Request access to a registered auth backend. Guests can extract this handle
/// too. Use [`Self::identity`] when the handler requires a signed-in user.
///
/// Register the backend with `.auth_managed::<L>()` before finalizing routes.
///
/// ```compile_fail,E0277
/// use cadre::prelude::*;
/// fn missing<L: IdentityLoader, R>()
/// where
///     R: TypedRouteTree<Needs = RouteNeeds<AuthCx<ManagedAuth<L>>>> + Default + 'static,
/// {
///     cadre::app!().routes::<R>();
/// }
/// ```
///
/// The route tree must also include the handler's backend in `RouteNeeds`.
///
/// ```compile_fail,E0277
/// use cadre::prelude::*;
/// async fn index<L: IdentityLoader>(_: &Cx, _: AuthCx<ManagedAuth<L>>) -> Result<String> {
///     Ok(String::new())
/// }
/// fn mount<L: IdentityLoader>(router: CheckedRouter<RouteNeeds<Conn>>, scope: Scope) {
///     router.mount(scope.get().route_deps(index::<L>));
/// }
/// ```
pub struct AuthCx<B: AuthBackend>(PhantomData<fn() -> B>);

impl<B: AuthBackend> Copy for AuthCx<B> {}

impl<B: AuthBackend> Clone for AuthCx<B> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<B: AuthBackend> FromCx for AuthCx<B> {
    type Needs = Cons<AuthKey<B>, Nil>;

    fn from_cx(cx: &Cx) -> Result<Self> {
        Auth::<B>::backend(cx)?;
        Ok(Self(PhantomData))
    }
}

impl<B: AuthBackend> AuthCx<B> {
    pub fn backend<'cx>(&self, cx: &'cx Cx) -> Result<&'cx B> {
        Auth::<B>::backend(cx)
    }

    pub fn identity<'cx>(&self, cx: &'cx Cx) -> Result<Identity<'cx, B>> {
        Auth::<B>::identity(cx)
    }

    pub fn try_identity<'cx>(&self, cx: &'cx Cx) -> Result<Option<Identity<'cx, B>>> {
        Auth::<B>::try_identity(cx)
    }

    pub fn raw_session_cookies<'cx>(
        &self,
        cx: &'cx Cx,
    ) -> Result<impl Iterator<Item = &'cx [u8]> + use<'cx, B>> {
        Auth::<B>::raw_session_cookies(cx)
    }

    pub fn expired_session_cookie(&self, cx: &Cx) -> Result<Cookie<'static>> {
        Auth::<B>::expired_session_cookie(cx)
    }

    pub fn user<'cx>(&self, cx: &'cx Cx) -> Result<&'cx B::User> {
        Auth::<B>::user(cx)
    }

    /// For display only. Use `identity` for access checks.
    #[must_use]
    pub fn try_user<'cx>(&self, cx: &'cx Cx) -> Option<&'cx B::User> {
        Auth::<B>::try_user(cx)
    }

    pub fn grant<'cx>(&self, cx: &'cx Cx) -> Result<CredentialGrant<'cx, B::BearerGrant>> {
        Auth::<B>::grant(cx)
    }

    pub fn membership<'cx>(&self, cx: &'cx Cx) -> Result<&'cx B::Membership> {
        Auth::<B>::membership(cx)
    }

    pub fn csrf_token<'cx>(&self, cx: &'cx Cx) -> Result<&'cx str> {
        Auth::<B>::csrf_token(cx)
    }

    pub fn csrf_field<'cx>(&self, cx: &'cx Cx) -> Result<BoxView<'cx>> {
        Auth::<B>::csrf_field(cx)
    }

    pub fn authorize_read<'r, R, A>(
        &self,
        cx: &'r Cx,
        action: A,
        resource: &'r R,
    ) -> Result<ReadProof<'r, B, R, A>>
    where
        R: Resource<TenantId = B::TenantId>,
        A: Action<B, R, Kind = Read>,
    {
        Auth::<B>::authorize_read(cx, action, resource)
    }

    pub async fn authorize_in_tx<'r, Tx, R, A>(
        &self,
        cx: &'r Cx,
        tx: &mut Tx,
        action: A,
        resource: &'r R,
    ) -> Result<Proof<'r, B, R, A>>
    where
        Tx: ?Sized,
        B: AuthRecheck<Tx>,
        R: Resource<TenantId = B::TenantId>,
        A: Action<B, R, Kind = Write>,
    {
        Auth::<B>::authorize_in_tx(cx, tx, action, resource).await
    }

    pub fn authorize_tenant_read<'r, A>(
        &self,
        cx: &'r Cx,
        action: A,
    ) -> Result<TenantReadProof<'r, B, A>>
    where
        A: TenantAction<B, Kind = Read>,
    {
        Auth::<B>::authorize_tenant_read(cx, action)
    }

    pub async fn authorize_tenant_in_tx<'r, Tx, A>(
        &self,
        cx: &'r Cx,
        tx: &mut Tx,
        action: A,
    ) -> Result<TenantProof<'r, B, A>>
    where
        Tx: ?Sized,
        B: AuthRecheck<Tx>,
        A: TenantAction<B, Kind = Write>,
    {
        Auth::<B>::authorize_tenant_in_tx(cx, tx, action).await
    }

    pub fn can<R, A>(&self, cx: &Cx, action: A, resource: &R) -> Result<bool>
    where
        R: Resource<TenantId = B::TenantId>,
        A: Action<B, R>,
    {
        Auth::<B>::can(cx, action, resource)
    }

    pub fn can_tenant<A>(&self, cx: &Cx, action: A) -> Result<bool>
    where
        A: TenantAction<B>,
    {
        Auth::<B>::can_tenant(cx, action)
    }

    #[track_caller]
    pub fn login<'a>(
        &self,
        cx: &'a Cx,
        user: &'a B::User,
    ) -> impl Future<Output = Result<()>> + Send + 'a + use<'a, B>
    where
        B::SessionMeta: Default,
    {
        Auth::<B>::login(cx, user)
    }

    #[track_caller]
    pub fn login_with<'a>(
        &self,
        cx: &'a Cx,
        user: &'a B::User,
        options: LoginOptions<B::SessionMeta>,
    ) -> impl Future<Output = Result<()>> + Send + 'a + use<'a, B> {
        Auth::<B>::login_with(cx, user, options)
    }

    pub async fn login_in_tx<'cx, Tx: ?Sized>(
        &self,
        cx: &'cx Cx,
        tx: &mut Tx,
        user: &B::User,
    ) -> Result<SessionCookie<'cx, B>>
    where
        B: AuthSessionTx<Tx>,
        B::SessionMeta: Default,
    {
        Auth::<B>::login_in_tx(cx, tx, user).await
    }

    pub async fn login_in_tx_with<'cx, Tx: ?Sized>(
        &self,
        cx: &'cx Cx,
        tx: &mut Tx,
        user: &B::User,
        options: LoginOptions<B::SessionMeta>,
    ) -> Result<SessionCookie<'cx, B>>
    where
        B: AuthSessionTx<Tx>,
    {
        Auth::<B>::login_in_tx_with(cx, tx, user, options).await
    }

    #[track_caller]
    pub fn rotate<'a>(
        &self,
        cx: &'a Cx,
    ) -> impl Future<Output = Result<()>> + Send + 'a + use<'a, B>
    where
        B::SessionMeta: Default,
    {
        Auth::<B>::rotate(cx)
    }

    #[track_caller]
    pub fn rotate_with<'a>(
        &self,
        cx: &'a Cx,
        options: LoginOptions<B::SessionMeta>,
    ) -> impl Future<Output = Result<()>> + Send + 'a + use<'a, B> {
        Auth::<B>::rotate_with(cx, options)
    }

    pub async fn rotate_in_tx<'cx, Tx: ?Sized>(
        &self,
        cx: &'cx Cx,
        tx: &mut Tx,
    ) -> Result<SessionCookie<'cx, B>>
    where
        B: AuthSessionTx<Tx>,
        B::SessionMeta: Default,
    {
        Auth::<B>::rotate_in_tx(cx, tx).await
    }

    pub async fn rotate_in_tx_with<'cx, Tx: ?Sized>(
        &self,
        cx: &'cx Cx,
        tx: &mut Tx,
        options: LoginOptions<B::SessionMeta>,
    ) -> Result<SessionCookie<'cx, B>>
    where
        B: AuthSessionTx<Tx>,
    {
        Auth::<B>::rotate_in_tx_with(cx, tx, options).await
    }

    #[track_caller]
    pub fn logout<'a>(
        &self,
        cx: &'a Cx,
    ) -> impl Future<Output = Result<()>> + Send + 'a + use<'a, B> {
        Auth::<B>::logout(cx)
    }

    pub async fn logout_in_tx<'cx, Tx: ?Sized>(
        &self,
        cx: &'cx Cx,
        tx: &mut Tx,
    ) -> Result<SessionCookie<'cx, B>>
    where
        B: AuthSessionTx<Tx>,
    {
        Auth::<B>::logout_in_tx(cx, tx).await
    }

    pub fn sign_url(
        &self,
        cx: &Cx,
        url: &RouteUrl<Get>,
        leaf_name: &'static str,
        ttl: SignedDuration,
    ) -> Result<SignedHref> {
        Auth::<B>::sign_url(cx, url, leaf_name, ttl)
    }

    pub fn sign_head_url(
        &self,
        cx: &Cx,
        url: &RouteUrl<Head>,
        leaf_name: &'static str,
        ttl: SignedDuration,
    ) -> Result<SignedHref> {
        Auth::<B>::sign_head_url(cx, url, leaf_name, ttl)
    }

    pub fn sign_route_auto(
        &self,
        cx: &Cx,
        url: &RouteUrl<Get>,
        ttl: SignedDuration,
    ) -> Result<SignedHref> {
        Auth::<B>::sign_route_auto(cx, url, ttl)
    }

    pub fn sign_head_route_auto(
        &self,
        cx: &Cx,
        url: &RouteUrl<Head>,
        ttl: SignedDuration,
    ) -> Result<SignedHref> {
        Auth::<B>::sign_head_route_auto(cx, url, ttl)
    }
}

impl<L: IdentityLoader> AuthCx<ManagedAuth<L>> {
    /// Clears a stale managed session on a same-origin recovery request.
    pub async fn clear_stale_session_response(
        &self,
        cx: &Cx,
        redirect_to: RouteUrl<Get>,
    ) -> Result<Response> {
        crate::clear_stale_session_response::<L>(cx, redirect_to).await
    }
}
