//! Request dependencies for checked route trees.

use std::{
    marker::PhantomData,
    ops::{Deref, DerefMut},
};

use crate::{
    ActorId, Cons, Cx, CxExt, Database, DatabaseHandle, DbKey, FromCx, Job, JobEnqueueOptions,
    JobId, JobKey, JobProducer, Nil, PrimaryDb, Result, SvcKey, Tx,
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
///     cadre::app!().routes_typed::<R, _>();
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
///     cadre::app!().routes_typed::<R, _>();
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
///     cadre::app!().routes_typed::<R, _>();
/// }
/// ```
///
/// A shared limit only provides the jobs added to the group.
///
/// ```compile_fail,E0277
/// use cadre::prelude::*;
/// fn missing<L: Limit, R: TypedRouteTree<Needs = RouteNeeds<Enqueue<cadre::PurgeExpiredFlash>>> + Default + 'static>() {
///     cadre::app!()
///         .share::<L>(1, |g| g.job::<cadre::PurgeExpiredIdempotency>(Priority::Low))
///         .routes_typed::<R, _>();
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
///         .share::<L>(1, |g| g.job::<J>(Priority::High))
///         .routes_typed::<R, _>();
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
