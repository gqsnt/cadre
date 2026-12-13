//! Declarative application assembly on top of the Cadre runtime.

#[doc(hidden)]
pub mod modules;

use std::{
    any::{TypeId, type_name},
    collections::{BTreeMap, BTreeSet},
    marker::PhantomData,
    path::Path,
    sync::Arc,
};

use crate::{RouterBuilderExt, Scope, TypedMountable, TypedRouteTree};
use cadre_jobs::{JobInputs, JobSchedules};
use jiff::SignedDuration;
use topcoat::router::{RouterBuilder, TrustedProxies};

use crate::{
    AuthBackend, Clock, ConfigDocument, ConfigRuntimeBuilder, Database, DefaultQueue,
    DelegatedAuthBackend, Error, ErrorMapper, ErrorObserver, Get, HtmlErrorRenderer,
    IdentityLoader, IntoProblem, JobRegistryBuilder, PrimaryDb, Profile, PurgeExpiredFlash,
    PurgeExpiredIdempotency, Queue, RateLimiter, ResolvedConfig, Result, RouteTree, RouteUrl,
    Router, Runtime, ServiceGraph, ServiceInputs, ServiceOverrides, ServiceResolver, StartupErrors,
    SystemClock,
    app::DatabaseDeclaration,
    define,
    define::Job,
    forms::FlashErrorObserver,
    jobs::{Catalog, CatalogVisitor, Housekeeping},
    service::{ScopedDatabases, ServiceConfig},
    toasty::Db as RawDb,
};

use crate::composition::{Domain, Graph, Kind};
use crate::env::{
    AuthKey, DbKey, Env, Full, InputNeeds, JobKey, MountNeeds, Nil, Satisfies, Store, SvcKey,
    TagNeeds,
};
use cadre_jobs::{Limit, Priority, RoutineRegistry, WorkPlan};

type Mount = Box<dyn FnOnce(RouterBuilder) -> RouterBuilder>;

/// Owned typed mounts in declaration order. The compiler infers the combined
/// requirements from each binding or subtree passed to [`Self::mount`].
#[must_use]
pub struct RouteSet<N = Nil> {
    root: Scope,
    mounts: Vec<Mount>,
    needs: PhantomData<fn() -> N>,
}

impl RouteSet {
    pub fn new(root: &Scope) -> Self {
        Self {
            root: root.clone(),
            mounts: Vec::new(),
            needs: PhantomData,
        }
    }
}

impl<N: Store> RouteSet<N> {
    pub fn mount<M: TypedMountable + 'static>(mut self, item: M) -> RouteSet<N::Push<M::Needs>> {
        self.mounts
            .push(Box::new(move |builder| item.mount_into_builder(builder)));
        RouteSet {
            root: self.root,
            mounts: self.mounts,
            needs: PhantomData,
        }
    }
}

impl<N: MountNeeds> TypedMountable for RouteSet<N> {
    type Needs = N::Needs;

    fn mount_into_builder(self, builder: RouterBuilder) -> RouterBuilder {
        self.mounts
            .into_iter()
            .fold(builder, |builder, mount| mount(builder))
    }
}

/// The third parameter is inferred from the final dependency proof and the
/// result of each shared group. This keeps the turbofish free for user types.
#[must_use]
pub struct AppBuilder<Provided = Env, Required = Nil, Proof = Nil, Slot = ()> {
    slot: Slot,
    app: App,
    state: PhantomData<(Provided, Required, Proof)>,
}

/// The exact registration eligible for a one-shot concurrency override.
#[doc(hidden)]
pub struct JobSlot {
    queue: usize,
    job: usize,
}

impl<I> AppBuilder<Env, Nil, I> {
    #[doc(hidden)]
    pub fn with_debug_fallback_dir(dir: Option<&'static str>) -> Self {
        Self::wrap(App::with_debug_fallback_dir(dir))
    }

    #[doc(hidden)]
    pub fn with_caller_package(mut self, package: &'static str) -> Self {
        self.app.caller_package = Some(package);
        self
    }
}
type WithRoutes<Q, R> = Full<<Q as Store>::Push<TagNeeds<<R as TypedRouteTree>::Needs, R>>>;
type WithInputs<R, T, Owner> = <R as Store>::Push<TagNeeds<<T as InputNeeds>::Needs, Owner>>;
type WithDatabase<Dbs, Svcs, Jobs, Auths, R, I, D> =
    AppBuilder<Env<<Dbs as Store>::Push<DbKey<D>>, Svcs, Jobs, Auths>, R, I>;
type WithProvided<Dbs, Svcs, Jobs, Auths, R, I, S> =
    AppBuilder<Env<Dbs, <Svcs as Store>::Push<SvcKey<S>>, Jobs, Auths>, R, I>;
type WithService<Dbs, Svcs, Jobs, Auths, R, I, S> =
    WithProvided<Dbs, Svcs, Jobs, Auths, WithInputs<R, <S as define::Service>::Inputs, S>, I, S>;
type WithJob<Dbs, Svcs, Jobs, Auths, R, I, J> = AppBuilder<
    Env<Dbs, Svcs, <Jobs as Store>::Push<JobKey<J>>, Auths>,
    WithInputs<R, <J as Job>::Inputs, J>,
    I,
    JobSlot,
>;
type WithAuth<Dbs, Svcs, Jobs, Auths, R, I, L> =
    AppBuilder<Env<Dbs, Svcs, Jobs, <Auths as Store>::Push<AuthKey<crate::ManagedAuth<L>>>>, R, I>;

impl<Dbs: Store, Svcs: Store, Jobs: Store, Auths: Store, R: Store, I, Slot>
    AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>
{
    pub fn database<D: Database>(
        self,
        schema: crate::Schema,
    ) -> WithDatabase<Dbs, Svcs, Jobs, Auths, R, I, D> {
        AppBuilder::wrap(self.app.database::<D>(schema))
    }
    pub fn service<S: define::Service>(self) -> WithService<Dbs, Svcs, Jobs, Auths, R, I, S>
    where
        S::Inputs: InputNeeds,
    {
        AppBuilder::wrap(self.app.register_service::<S>(false))
    }
    pub fn provide<S: Clone + Send + Sync + 'static>(
        mut self,
        fake: S,
    ) -> WithProvided<Dbs, Svcs, Jobs, Auths, R, I, S> {
        self.app.graph.add::<S>(Kind::Provided, None);
        self.app
            .services
            .provide(fake, self.app.graph.domain.name());
        AppBuilder::wrap(self.app)
    }
    pub fn auth_managed<L: IdentityLoader>(self) -> WithAuth<Dbs, Svcs, Jobs, Auths, R, I, L> {
        AppBuilder::wrap(self.app.auth_managed::<L>())
    }
    pub fn job<J: Job>(mut self) -> WithJob<Dbs, Svcs, Jobs, Auths, R, I, J>
    where
        J::Inputs: InputNeeds,
    {
        let slot = self.app.record_job::<J>(None, Priority::Normal, Some(1));
        AppBuilder {
            app: self.app,
            slot,
            state: PhantomData,
        }
    }
}

impl<P, R: Store, I> AppBuilder<P, R, I, JobSlot> {
    /// Override this job's per-process default of one. Zero pauses it.
    pub fn max_concurrent(mut self, max: usize) -> AppBuilder<P, R, I> {
        self.app.queues[self.slot.queue].jobs[self.slot.job].cap = Some(max);
        AppBuilder::wrap(self.app)
    }
}

impl<P, R: Store, I> AppBuilder<P, R, I> {
    fn wrap(app: App) -> Self {
        Self {
            app,
            slot: (),
            state: PhantomData,
        }
    }
}

impl<P, R: Store, I, Slot> AppBuilder<P, R, I, Slot> {
    /// Label a private registration fragment. Both boundaries consume any pending job slot.
    #[doc(hidden)]
    pub fn domain<Q, N: Store, J, End>(
        self,
        name: &'static str,
        install: impl FnOnce(AppBuilder<P, R, I>) -> AppBuilder<Q, N, J, End>,
    ) -> AppBuilder<Q, N, J> {
        self.install_domain(Domain::Explicit(name), install)
    }

    fn install_domain<Q, N: Store, J, End>(
        mut self,
        domain: Domain,
        install: impl FnOnce(AppBuilder<P, R, I>) -> AppBuilder<Q, N, J, End>,
    ) -> AppBuilder<Q, N, J> {
        let previous = std::mem::replace(&mut self.app.graph.domain, domain);
        let mut app = install(AppBuilder::wrap(self.app)).app;
        app.graph.domain = previous;
        AppBuilder::wrap(app)
    }

    pub fn extend<E: HttpExtension>(self) -> AppBuilder<P, WithInputs<R, E::Inputs, E>, I>
    where
        E::Inputs: InputNeeds,
    {
        AppBuilder::wrap(self.app.register_extend::<E>(false))
    }
    pub fn error_type<E: IntoProblem>(self) -> AppBuilder<P, R, I> {
        AppBuilder::wrap(self.app.error_type::<E>())
    }
    /// Legacy catalogs supply their own housekeeping jobs and schedules.
    pub fn work<C: Catalog>(mut self, housekeeping: Housekeeping) -> AppBuilder<P, R, I> {
        self.app
            .routine_housekeeping
            .get_or_insert(Housekeeping::Disabled);
        AppBuilder::wrap(self.app.work::<C>(housekeeping))
    }
    pub fn housekeeping(mut self, setting: Housekeeping) -> AppBuilder<P, R, I> {
        self.app.housekeeping = false;
        self.app.routine_housekeeping = Some(setting);
        AppBuilder::wrap(self.app)
    }
    pub fn routine<T: cadre_jobs::Routine>(
        mut self,
        cadence: crate::Cadence,
    ) -> AppBuilder<P, WithInputs<R, T::Inputs, T>, I>
    where
        T::Inputs: InputNeeds,
    {
        self.app.add_routine::<T>(cadence, false);
        AppBuilder::wrap(self.app)
    }
    fn finish<T: RouteTree + 'static, Needs, Proof>(
        mut self,
        make: impl FnOnce(&Boot<'_>) -> Result<T> + 'static,
        opaque: bool,
    ) -> App
    where
        P: Satisfies<Needs, Proof>,
    {
        self.app.graph.collect::<P, Needs, Proof>();
        self.finish_routes::<T>(route_factory(make), opaque)
    }

    fn finish_bindings<Owner, N, AppProof, RouteProof>(
        mut self,
        bind: impl FnOnce(Owner) -> RouteSet<N> + 'static,
    ) -> App
    where
        Owner: Default + 'static,
        N: MountNeeds + 'static,
        P: Satisfies<Full<R>, AppProof>,
        P: Satisfies<TagNeeds<N, Owner>, RouteProof>,
    {
        self.app.graph.collect::<P, Full<R>, AppProof>();
        self.app
            .graph
            .collect_bindings::<P, TagNeeds<N, Owner>, RouteProof>();
        self.finish_routes::<Owner>(
            Box::new(move |_| {
                let set = bind(Owner::default());
                Ok(DeclaredRoutes {
                    root: set.root.clone(),
                    mount: Box::new(move |builder| set.mount_into_builder(builder)),
                })
            }),
            false,
        )
    }

    fn finish_routes<Owner>(mut self, make: RouteFactory, opaque: bool) -> App {
        self.app.graph.add::<Owner>(Kind::Routes, None).opaque = opaque;
        if self.app.routine_housekeeping != Some(Housekeeping::Disabled) {
            self.app
                .add_routine::<PurgeExpiredFlash>(crate::Cadence::every_hours(1), true);
            self.app
                .add_routine::<PurgeExpiredIdempotency>(crate::Cadence::every_hours(1), true);
        }
        self.app.register_routes::<Owner>(make)
    }
}

impl<P, Req: Store, I, Slot> AppBuilder<P, Req, I, Slot> {
    /// Build routes lazily from `R::default()`, checking every mount and application input.
    pub fn bind_routes<R, N, J>(self, bind: impl FnOnce(R) -> RouteSet<N> + 'static) -> App
    where
        R: Default + 'static,
        N: MountNeeds + 'static,
        P: Satisfies<Full<Req>, I>,
        P: Satisfies<TagNeeds<N, R>, J>,
    {
        self.finish_bindings::<R, N, I, J>(bind)
    }

    /// Check both application inputs and the route tree's dependencies.
    /// Legacy trees can still be built with [`Self::routes_unchecked_with`].
    ///
    /// ```compile_fail,E0277
    /// use cadre::prelude::*;
    /// fn legacy<R: RouteTree + Default + 'static>(schema: Schema) {
    ///     cadre::app!().database::<PrimaryDb>(schema).routes::<R>();
    /// }
    /// ```
    pub fn routes<R>(self) -> App
    where
        R: TypedRouteTree + Default + 'static,
        P: Satisfies<WithRoutes<Req, R>, I>,
    {
        self.finish::<R, WithRoutes<Req, R>, I>(|_| Ok(R::default()), false)
    }
}

impl<P, Req: Store, Slot> AppBuilder<P, Req, Nil, Slot> {
    /// Build a checked route tree using boot-time state.
    pub fn routes_typed_with<R, I>(self, f: impl FnOnce(&Boot<'_>) -> Result<R> + 'static) -> App
    where
        R: TypedRouteTree + 'static,
        P: Satisfies<WithRoutes<Req, R>, I>,
    {
        self.finish::<R, WithRoutes<Req, R>, I>(f, false)
    }
}

impl<P, R: Store, I, Slot> AppBuilder<P, R, I, Slot> {
    /// Check all accumulated inputs while leaving the route tree opaque.
    pub fn routes_unchecked_with<T: RouteTree + 'static>(
        self,
        make: impl FnOnce(&Boot<'_>) -> Result<T> + 'static,
    ) -> App
    where
        P: Satisfies<Full<R>, I>,
    {
        self.finish::<T, Full<R>, I>(make, true)
    }
    pub fn debug_fallback_dir(&self) -> Option<&Path>
    where
        P: Satisfies<R, I>,
    {
        self.app.debug_fallback_dir()
    }
}

struct GroupStep {
    register: fn(&mut App, Option<&'static str>, Priority, Option<usize>) -> JobSlot,
    priority: Priority,
    cap: Option<usize>,
}
type WithGroupJob<R, P, J> =
    JobGroup<WithInputs<R, <J as Job>::Inputs, J>, <P as Store>::Push<JobKey<J>>, usize>;
/// Return the completed group so both its inputs and registered jobs are checked.
#[must_use]
pub struct JobGroup<R, P = Nil, Slot = ()> {
    steps: Vec<GroupStep>,
    slot: Slot,
    state: PhantomData<(R, P)>,
}
impl<R: Store, P: Store, Slot> JobGroup<R, P, Slot> {
    /// Register a job that inherits the group's concurrency limit.
    pub fn job<J: Job>(mut self, priority: Priority) -> WithGroupJob<R, P, J>
    where
        J::Inputs: InputNeeds,
    {
        let slot = self.steps.len();
        self.steps.push(GroupStep {
            register: App::record_job::<J>,
            priority,
            cap: None,
        });
        JobGroup {
            steps: self.steps,
            slot,
            state: PhantomData,
        }
    }
}
impl<R, P> JobGroup<R, P, usize> {
    /// Cap this job within the shared limit. Zero pauses it.
    pub fn max_concurrent(self, max: usize) -> JobGroup<R, P> {
        self.finish_member(Some(max))
    }

    fn finish_member(mut self, cap: Option<usize>) -> JobGroup<R, P> {
        self.steps[self.slot].cap = cap;
        JobGroup {
            steps: self.steps,
            slot: (),
            state: PhantomData,
        }
    }
}
impl<Dbs, Svcs, Jobs: Store, Auths, R: Store, N: Store, G: Store, I, Slot, End>
    AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, (N, G, End, I), Slot>
{
    /// Share a per-process limit across jobs, with weighted priority within the group.
    #[expect(
        clippy::type_complexity,
        reason = "show both stores in the group proof"
    )]
    pub fn concurrency<L: Limit>(
        mut self,
        max: usize,
        configure: impl FnOnce(JobGroup<Nil>) -> JobGroup<N, G, End>,
    ) -> AppBuilder<Env<Dbs, Svcs, G::AppendTo<Jobs>, Auths>, N::AppendTo<R>, I> {
        let group = configure(JobGroup {
            steps: vec![],
            slot: (),
            state: PhantomData,
        });
        self.app.graph.add::<L>(Kind::Limit, Some(L::NAME));
        self.app.limits.push(LimitDecl {
            name: L::NAME,
            max,
            install: |plan, max, jobs| {
                plan.share::<L>(max, |group| {
                    for job in jobs {
                        (job.shared)(group, job.priority, job.cap);
                    }
                })
            },
        });
        for step in group.steps {
            (step.register)(&mut self.app, Some(L::NAME), step.priority, step.cap);
        }
        AppBuilder::wrap(self.app)
    }
}

trait AuthSetup {
    fn full(self: Box<Self>, builder: ConfigRuntimeBuilder, db: RawDb) -> ConfigRuntimeBuilder;
    fn jobs(self: Box<Self>, jobs: JobRegistryBuilder, db: RawDb) -> JobRegistryBuilder;
    fn delegated_backend(&self) -> Option<TypeId>;
}

type RouteFactory = Box<dyn FnOnce(&Boot<'_>) -> Result<DeclaredRoutes>>;
fn route_factory<R: RouteTree + 'static>(
    make: impl FnOnce(&Boot<'_>) -> Result<R> + 'static,
) -> RouteFactory {
    Box::new(move |boot| {
        let routes = make(boot)?;
        Ok(DeclaredRoutes {
            root: routes.root_scope().clone(),
            mount: Box::new(move |builder| builder.mount(routes)),
        })
    })
}

struct DeclaredRoutes {
    root: crate::Scope,
    mount: Mount,
}
impl crate::Mountable for DeclaredRoutes {
    fn mount_into(self, builder: topcoat::router::RouterBuilder) -> topcoat::router::RouterBuilder {
        (self.mount)(builder)
    }
}
impl RouteTree for DeclaredRoutes {
    fn root_scope(&self) -> &crate::Scope {
        &self.root
    }
}
#[derive(Debug)]
struct RuntimeServiceRequired;
impl std::fmt::Display for RuntimeServiceRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("route factory requires a runtime service")
    }
}
impl std::error::Error for RuntimeServiceRequired {}

enum HttpDeclaration {
    Install(BootStep),
    Routes(&'static str, RouteFactory),
}

type BuilderStep = Box<dyn FnOnce(ConfigRuntimeBuilder) -> ConfigRuntimeBuilder>;
type BootStep = Box<dyn FnOnce(&Boot<'_>) -> Result<BuilderStep>>;

/// Low-level composition for custom authentication and dynamic registrations.
pub mod advanced {
    use super::*;

    /// Builds an application without compile-time dependency checks.
    /// Runtime validation still applies when the application starts.
    #[must_use]
    pub struct UncheckedAppBuilder(App);

    impl Default for UncheckedAppBuilder {
        fn default() -> Self {
            Self::new()
        }
    }

    impl UncheckedAppBuilder {
        pub fn new() -> Self {
            Self(App::with_debug_fallback_dir(None))
        }

        pub fn database<D: Database>(self, schema: crate::Schema) -> Self {
            Self(self.0.database::<D>(schema))
        }

        pub fn service<S: define::Service>(self) -> Self {
            Self(self.0.register_service::<S>(true))
        }

        pub fn work<C: Catalog>(self, housekeeping: Housekeeping) -> Self {
            Self(self.0.work::<C>(housekeeping))
        }

        pub fn auth_managed<L: IdentityLoader>(self) -> Self {
            Self(self.0.auth_managed::<L>())
        }

        /// Configure a custom backend, including optional delegated job authentication.
        pub fn auth<B: AuthBackend>(mut self, auth: AuthSpec<B>) -> Self {
            self.0.graph.add::<B>(Kind::Auth, Some("custom")).opaque = true;
            Self(self.0.with_auth("custom", Box::new(auth)))
        }

        pub fn error_type<E: IntoProblem>(self) -> Self {
            Self(self.0.error_type::<E>())
        }

        pub fn extend<X: HttpExtension>(self) -> Self {
            Self(self.0.register_extend::<X>(true))
        }

        /// Register a route factory whose dependencies are resolved at startup.
        pub fn routes_with<R: RouteTree + 'static>(
            mut self,
            routes: impl FnOnce(&Boot<'_>) -> Result<R> + 'static,
        ) -> Self {
            self.0.graph.add::<R>(Kind::Routes, None).opaque = true;
            Self(self.0.register_routes::<R>(route_factory(routes)))
        }

        /// Seal the registrations for testing, inspection, or execution.
        pub fn finish(self) -> App {
            self.0
        }
    }
}

/// A finalized application declaration. Register components before binding routes.
///
/// ```compile_fail,E0599
/// use cadre::{RouteSet, Scope, define};
/// #[derive(Clone)]
/// struct Down;
/// impl define::Service for Down {
///     type Inputs = cadre::Service<String>;
///     fn boot(_: Self::Inputs) -> cadre::Result<Self> { Ok(Self) }
/// }
/// let schema = cadre::Schema::sqlite(cadre::toasty::ModelSet::new, Default::default());
/// let app: cadre::App = cadre::app!().database::<cadre::PrimaryDb>(schema)
///     .bind_routes(|(): ()| RouteSet::new(&Scope::root()));
/// let _ = app.service::<Down>();
/// ```
#[must_use]
pub struct App {
    graph: Graph,
    caller_package: Option<&'static str>,
    debug_fallback_dir: Option<&'static str>,
    pub(crate) databases: Vec<DatabaseDeclaration>,
    pub(crate) services: ServiceGraph,
    registry: JobRegistryBuilder,
    limits: Vec<LimitDecl>,
    routine_decls: Vec<RoutineDecl>,
    routines: BTreeMap<u64, RoutineRegistry>,
    plans: Vec<AdmissionPlan>,
    inventory: crate::describe::Metadata,
    routine_housekeeping: Option<Housekeeping>,
    queues: Vec<QueueDeclaration>,
    housekeeping: bool,
    schedules: Vec<crate::CronSchedule>,
    schedule_errors: Vec<String>,
    auth: Option<Box<dyn AuthSetup>>,
    auth_mode: Option<&'static str>,
    extensions: Vec<&'static str>,
    pub(crate) read_only: bool,
    duplicate_auth: bool,
    http: Vec<HttpDeclaration>,
    extension_services: Vec<(&'static str, TypeId, &'static str)>,
    extension_databases: Vec<(&'static str, TypeId, &'static str)>,
    http_sections: Vec<&'static str>,
}

impl App {
    fn with_debug_fallback_dir(debug_fallback_dir: Option<&'static str>) -> Self {
        Self {
            graph: Default::default(),
            caller_package: None,
            debug_fallback_dir,
            databases: Vec::new(),
            services: Default::default(),
            registry: Default::default(),
            limits: Vec::new(),
            routine_decls: Vec::new(),
            routines: BTreeMap::new(),
            plans: Vec::new(),
            inventory: Default::default(),
            routine_housekeeping: None,
            queues: Vec::new(),
            housekeeping: false,
            schedules: Vec::new(),
            schedule_errors: Vec::new(),
            auth: None,
            auth_mode: None,
            extensions: Vec::new(),
            read_only: false,
            duplicate_auth: false,
            http: Vec::new(),
            extension_services: Vec::new(),
            extension_databases: Vec::new(),
            http_sections: Vec::new(),
        }
    }

    /// The declaring crate's manifest directory when captured in a debug build.
    pub fn debug_fallback_dir(&self) -> Option<&Path> {
        self.debug_fallback_dir.map(Path::new)
    }

    /// Declares the models, migrations and driver for database D.
    fn database<D: Database>(mut self, schema: crate::Schema) -> Self {
        self.graph.add::<D>(Kind::Database, Some(D::NAME));
        let declaration = DatabaseDeclaration::new::<D>(schema);
        if declaration.is_primary {
            self.databases.insert(0, declaration);
        } else {
            self.databases.push(declaration);
        }
        self
    }

    fn register_service<S: define::Service>(mut self, opaque: bool) -> Self {
        self.graph.add::<S>(Kind::Service, None).opaque = opaque;
        let method = match self.graph.domain {
            Domain::Module(_) => "Registrations",
            _ => ".service()",
        };
        self.services
            .register_in::<S>(self.graph.domain.name(), method);
        self
    }

    fn add_routine<T: crate::define::Routine>(
        &mut self,
        cadence: crate::Cadence,
        housekeeping: bool,
    ) {
        if housekeeping
            && self
                .routine_decls
                .iter()
                .any(|r| r.marker == TypeId::of::<T>())
        {
            return;
        }
        self.graph.add::<T>(Kind::Routine, Some(T::NAME)).opaque = housekeeping;
        self.routine_decls.push(RoutineDecl {
            marker: TypeId::of::<T>(),
            name: T::NAME,
            lease: T::LEASE,
            cursor: T::CURSOR,
            cadence,
            housekeeping,
            install: RoutineRegistry::register::<T>,
        });
    }

    fn record_job<J: Job>(
        &mut self,
        limit: Option<&'static str>,
        priority: Priority,
        cap: Option<usize>,
    ) -> JobSlot {
        let mut job = JobDeclaration::new::<J>();
        self.graph.add::<J>(Kind::Job, Some(J::NAME));
        job.v2 = true;
        job.limit = limit;
        job.priority = priority;
        job.cap = cap;
        self.register_default::<J>(job)
    }

    fn register_default<J: Job>(&mut self, job: JobDeclaration) -> JobSlot {
        self.registry = std::mem::take(&mut self.registry).register_on::<DefaultQueue, J>();
        let queue = self
            .queues
            .iter()
            .position(|q| q.marker == TypeId::of::<DefaultQueue>())
            .unwrap_or_else(|| {
                let mut queue = QueueDeclaration::new::<DefaultQueue>();
                queue.implicit = true;
                self.queues.push(queue);
                self.queues.len() - 1
            });
        let jobs = &mut self.queues[queue].jobs;
        let slot = JobSlot {
            queue,
            job: jobs.len(),
        };
        jobs.push(job);
        let (entries, errors) = JobSchedules::<J>::collect();
        self.schedules.extend(entries);
        self.schedule_errors.extend(errors);
        slot
    }

    fn legacy_housekeeping(&mut self, flash: bool) {
        fn add<J: Job>(app: &mut App) {
            if !app
                .queues
                .iter()
                .filter(|q| q.marker == TypeId::of::<DefaultQueue>())
                .flat_map(|q| &q.jobs)
                .any(|job| job.marker == TypeId::of::<J>())
            {
                app.register_default::<J>(JobDeclaration::new::<J>());
            }
        }
        if self.housekeeping {
            if flash {
                add::<PurgeExpiredFlash>(self);
            }
            add::<PurgeExpiredIdempotency>(self);
        }
    }

    /// Registers the queues, handlers, producers and schedules of a work catalog.
    fn work<C: Catalog>(mut self, housekeeping: Housekeeping) -> Self {
        self.graph.add::<C>(Kind::Catalog, None).opaque = true;
        let registry = std::mem::take(&mut self.registry);
        let jobs = registry.register_catalog::<C>(&mut WorkVisitor(&mut self));
        self.registry = jobs;
        if housekeeping == Housekeeping::Enabled {
            self.housekeeping = true;
        }
        self
    }

    /// Configures managed HTTP and delegated job authentication.
    fn auth_managed<L: IdentityLoader>(mut self) -> Self {
        self.graph
            .add::<crate::ManagedAuth<L>>(Kind::Auth, Some("managed"));
        let backend = |db| crate::ManagedAuth::<L>::new(db, L::default());
        self.with_auth(
            "managed",
            Box::new(AuthSpec::custom(backend).delegated_with(backend)),
        )
    }

    fn with_auth(mut self, mode: &'static str, auth: Box<dyn AuthSetup>) -> Self {
        self.auth_mode = Some(mode);
        self.duplicate_auth |= self.auth.replace(auth).is_some();
        self
    }

    /// Installs the problem mapping for an application error type.
    fn error_type<E: IntoProblem>(mut self) -> Self {
        self.http.push(HttpDeclaration::Install(Box::new(|_| {
            Ok(Box::new(ConfigRuntimeBuilder::error_type::<E>))
        })));
        self
    }

    fn register_extend<X: HttpExtension>(mut self, opaque: bool) -> Self {
        self.graph.add::<X>(Kind::HttpExtension, None).opaque = opaque;
        let owner = type_name::<X>();
        self.extensions.push(owner);
        self.extension_services.extend(
            X::Inputs::named_dependencies()
                .into_iter()
                .map(|(id, name)| (owner, id, name)),
        );
        self.extension_databases.extend(
            X::Inputs::database_dependencies()
                .into_iter()
                .map(|(id, name)| (owner, id, name)),
        );
        self.http_sections.extend(X::Inputs::sections());
        self.http.push(HttpDeclaration::Install(Box::new(|boot| {
            let mut policies = HttpPolicies::default();
            X::Inputs::resolve(boot.services.as_ref().expect("runtime service resolver"))
                .and_then(|inputs| X::install(inputs, &mut policies))
                .map_err(|error| {
                    Error::msg(format!("HTTP extension `{}`: {error}", type_name::<X>()))
                })?;
            Ok(Box::new(move |builder| {
                policies
                    .apply(builder.with_policy_owner(type_name::<X>()))
                    .with_policy_owner("RuntimeBuilder")
            }))
        })));
        self
    }

    fn register_routes<Owner>(mut self, make: RouteFactory) -> Self {
        self.http
            .push(HttpDeclaration::Routes(type_name::<Owner>(), make));
        self
    }

    /// Assembles a runtime from already resolved configuration.
    pub async fn build_with_config(
        self,
        config: ResolvedConfig,
        overrides: ServiceOverrides,
    ) -> std::result::Result<Runtime, StartupErrors> {
        self.build(config, overrides, Arc::new(SystemClock)).await
    }

    /// Assembles a runtime with a supplied clock and all declared services.
    pub async fn build_with_document(
        self,
        document: &ConfigDocument<'_>,
        overrides: ServiceOverrides,
        clock: Arc<dyn Clock>,
    ) -> std::result::Result<Runtime, StartupErrors> {
        let names = document.database_names().map_err(startup_error)?;
        let unknown: Vec<_> = names
            .iter()
            .filter(|name| !self.databases.iter().any(|db| db.name == *name))
            .map(|name| format!("database `{name}` in config.databases has no matching Rust declaration via .database::<D>(schema)"))
            .collect();
        if !unknown.is_empty() {
            return Err(unknown.into());
        }
        let config = self
            .resolve_config(document, &overrides)
            .map_err(startup_error)?;
        self.build(config, overrides, clock).await
    }

    pub(crate) fn resolve_config(
        &self,
        document: &ConfigDocument<'_>,
        overrides: &ServiceOverrides,
    ) -> std::result::Result<ResolvedConfig, crate::ConfigError> {
        let (active, skipped) = self.services.section_usage(overrides, &self.http_sections);
        document.framework_config(&active, &skipped)
    }

    pub(crate) fn validate_inputs(
        &self,
        overrides: &ServiceOverrides,
    ) -> std::result::Result<(), StartupErrors> {
        let mut errors = self
            .services
            .validate(overrides)
            .err()
            .map_or_else(Vec::new, |error| error.errors().to_vec());
        for &(owner, id, name) in &self.extension_services {
            if !self.services.contains(id, overrides) {
                errors.push(format!(
                    "HTTP extension `{owner}` requires undeclared service `{name}`"
                ));
            }
        }
        for (owner, id, name) in self
            .services
            .database_inputs(overrides)
            .chain(self.extension_databases.iter().copied())
        {
            if !self.databases.iter().any(|db| db.marker == id) {
                errors.push(format!(
                    "`{owner}` requires undeclared database input `{name}`"
                ));
            }
        }
        if self.duplicate_auth {
            errors.push("duplicate App authentication declaration".into());
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.into())
        }
    }

    fn configure_limits(&mut self, limits: &BTreeMap<String, crate::LimitConfig>) -> Result<()> {
        let mut known = BTreeSet::new();
        for l in &mut self.limits {
            if l.name.trim().is_empty() || !known.insert(l.name) {
                return Err(Error::msg(format!(
                    "empty or duplicate limit name: {}",
                    l.name
                )));
            }
            if let Some(cfg) = limits.get(l.name) {
                l.max = cfg.max;
            }
            self.inventory.limits.push(crate::LimitDescription {
                name: l.name,
                max: l.max,
                scope: "process",
            });
        }
        for name in limits.keys() {
            if !known.contains(name.as_str()) {
                return Err(Error::msg(format!("unknown limit in limits.{name}")));
            }
        }
        self.inventory.limits.sort_by_key(|l| l.name);
        Ok(())
    }

    fn configure_routines(
        &mut self,
        routines: &crate::RoutinesConfig,
        cron_lease_secs: u64,
        only: &[String],
    ) -> Result<()> {
        let mut known = BTreeSet::new();
        for r in std::mem::take(&mut self.routine_decls) {
            if r.name.trim().is_empty() || !known.insert(r.name) {
                return Err(Error::msg(format!(
                    "empty or duplicate routine name: {}",
                    r.name
                )));
            }
            let cfg = routines.entries.get(r.name);
            let enabled = cfg.and_then(|c| c.enabled).unwrap_or(true);
            let lease = cfg
                .and_then(|c| c.lease_duration_secs)
                .or(routines.lease_duration_secs)
                .unwrap_or(cron_lease_secs);
            let cadence = format!("{:?}", r.cadence);
            if enabled && matches_only(only, "routine", r.name) {
                let registry = self.routines.entry(lease).or_default();
                *registry = (r.install)(std::mem::take(registry), r.cadence);
            }
            self.inventory.routines.push(crate::RoutineDescription {
                name: r.name,
                lease: match r.lease {
                    crate::Lease::PerReplica => "per_replica",
                    crate::Lease::Exclusive => "exclusive",
                },
                cursor: format!("{:?}", r.cursor).to_lowercase(),
                cadence,
                housekeeping: r.housekeeping,
                lease_duration_secs: lease,
                enabled,
            });
        }
        for name in routines.entries.keys() {
            if !known.contains(name.as_str()) {
                return Err(Error::msg(format!("unknown routine in routines.{name}")));
            }
        }
        self.inventory.routines.sort_by_key(|r| r.name);
        Ok(())
    }

    fn configure_work(
        &mut self,
        settings: &crate::JobsConfig,
        limits: &BTreeMap<String, crate::LimitConfig>,
        routines: &crate::RoutinesConfig,
        cron_lease_secs: u64,
        only: &[String],
        select_default: bool,
    ) -> Result<()> {
        settings.validate_work(limits, routines)?;
        self.configure_limits(limits)?;
        self.configure_routines(routines, cron_lease_secs, only)?;
        let mut known = BTreeSet::new();
        let jobs = self
            .queues
            .iter_mut()
            .filter(|q| q.name == DefaultQueue::NAME)
            .flat_map(|q| &mut q.jobs)
            .collect::<Vec<_>>();
        for name in settings.policy.keys() {
            if !jobs.iter().any(|j| j.name == name) {
                return Err(Error::msg(format!("unknown job in jobs.policy.{name}")));
            }
        }
        for selector in only {
            let one = std::slice::from_ref(selector);
            if !jobs.iter().any(|j| j.selected(one))
                && !self
                    .inventory
                    .routines
                    .iter()
                    .any(|r| matches_only(one, "routine", r.name))
            {
                return Err(Error::msg(format!(
                    "unknown job, limit or routine `{selector}`"
                )));
            }
        }
        if !select_default {
            return Ok(());
        }
        if !jobs.iter().any(|j| j.v2)
            && only.is_empty()
            && settings.policy.is_empty()
            && settings.lease_duration_secs.is_none()
        {
            return Ok(());
        }
        let base = settings
            .queues
            .get(DefaultQueue::NAME)
            .cloned()
            .unwrap_or_default();
        let mut timed = Vec::new();
        for job in jobs {
            if !known.insert(job.name) {
                return Err(Error::msg(format!(
                    "duplicate admission job name: {}",
                    job.name
                )));
            }
            let policy = settings.policy.get(job.name).cloned().unwrap_or_default();
            job.cap = policy.concurrency.or(job.cap);
            let mut queue = base.clone();
            let lease = policy.lease_duration_secs.or(settings.lease_duration_secs);
            if let Some(lease) = lease {
                queue.lease_duration_secs = lease;
            }
            queue.backoff_base_secs = policy.backoff_base_secs.or(queue.backoff_base_secs);
            queue.backoff_max_secs = policy.backoff_max_secs.or(queue.backoff_max_secs);
            let mut worker = queue.to_worker_config(DefaultQueue::NAME)?;
            if lease.is_some() {
                worker.renew_interval =
                    std::time::Duration::from_secs(queue.lease_duration_secs) / 3;
            }
            worker.validate()?;
            let default_cap = job.limit.map_or(worker.concurrency, |name| {
                self.limits.iter().find(|l| l.name == name).unwrap().max
            });
            job.cap = Some(job.cap.unwrap_or(default_cap));
            self.inventory.jobs.push(crate::JobDescription {
                name: job.name.into(),
                version: job.version,
                queue: DefaultQueue::NAME.into(),
                cap: job.cap,
                limit: job.limit,
                priority: match job.priority {
                    Priority::High => "high",
                    Priority::Normal => "normal",
                    Priority::Low => "low",
                },
                execution: match job.execution {
                    crate::Execution::Async => "async",
                    crate::Execution::Blocking => "blocking",
                },
            });
            timed.push((&*job, worker));
        }
        self.plans = AdmissionPlan::partition(&timed, &self.limits, only);
        Ok(())
    }

    fn prepare_jobs(
        &mut self,
        settings: &mut crate::JobsConfig,
        flash_enabled: bool,
        selected: impl Fn(&str) -> bool,
        only: &[String],
    ) -> std::result::Result<PreparedJobs, StartupErrors> {
        let mut errors = Vec::new();
        let housekeeping = self.housekeeping;
        let flash = housekeeping && flash_enabled;
        let jobs = std::mem::take(&mut self.registry);
        let mut entries = std::mem::take(&mut self.schedules);
        let mut schedule_errors = std::mem::take(&mut self.schedule_errors);
        let interval =
            crate::ScheduleExpr::every(SignedDuration::from_secs(900)).expect("positive interval");
        if flash {
            entries.push(crate::CronSchedule::new(
                PurgeExpiredFlash::NAME,
                interval.clone(),
                |_| PurgeExpiredFlash,
            ));
        }
        if housekeeping {
            entries.push(crate::CronSchedule::new(
                PurgeExpiredIdempotency::NAME,
                interval,
                |_| PurgeExpiredIdempotency,
            ));
        }
        let mut schedule_ids = BTreeSet::new();
        for schedule in &entries {
            if !schedule_ids.insert(schedule.id()) {
                errors.push(format!("duplicate cron schedule id `{}`", schedule.id()));
            }
        }
        errors.append(&mut schedule_errors);

        let mut needs = crate::JobNeeds::default();
        let mut worker_steps = Vec::new();
        let mut names = BTreeSet::new();
        for queue in &self.queues {
            if !names.insert(queue.name) {
                errors.push(format!("duplicate queue name `{}`", queue.name));
            }
            if !selected(queue.name) {
                continue;
            }
            for job in &queue.jobs {
                if job.selected(only) {
                    (job.needs)(&mut needs);
                }
            }
            let settings = settings.queues.entry(queue.name.to_owned()).or_default();
            match settings.to_worker_config(queue.name) {
                Ok(worker) => {
                    if let Err(error) = worker.validate() {
                        errors.push(format!("queue `{}`: {error}", queue.name));
                    }
                    worker_steps.push((queue.install, worker));
                }
                Err(error) => errors.push(error.to_string()),
            }
        }
        for (id, name) in &needs.delegated_auth {
            if self.auth.as_ref().and_then(|auth| auth.delegated_backend()) != Some(*id) {
                errors.push(format!(
                    "selected jobs require delegated authentication for backend `{name}`"
                ));
            }
        }
        for name in settings.queues.keys() {
            if !names.contains(name.as_str()) {
                errors.push(format!(
                    "queue `{name}` in jobs.queues has no matching Rust declaration"
                ));
            }
        }
        let cron = entries
            .into_iter()
            .fold(crate::CronScheduleBuilder::new(), |builder, schedule| {
                builder.schedule(schedule)
            });
        if let Err(error) = cron.validate_targets(&jobs) {
            errors.push(error.to_string());
        }
        if let Err(error) = jobs.validate() {
            errors.push(error.to_string());
        }
        if !errors.is_empty() {
            return Err(errors.into());
        }

        Ok(PreparedJobs {
            jobs,
            cron,
            workers: worker_steps,
            needs,
        })
    }

    fn metadata(&self) -> crate::describe::Metadata {
        let mut extensions = self.extensions.clone();
        extensions.sort_unstable();
        crate::describe::Metadata {
            services: self.services.descriptions(),
            auth: crate::AuthDescription {
                mode: self.auth_mode.unwrap_or("none"),
                delegated: self
                    .auth
                    .as_ref()
                    .is_some_and(|auth| auth.delegated_backend().is_some()),
            },
            extensions,
            ..self.inventory.clone()
        }
    }

    fn document_jobs(
        &mut self,
        document: &ConfigDocument<'_>,
        selected: impl Fn(&str) -> bool,
        only: &[String],
    ) -> Result<PreparedJobs> {
        let flash = self.housekeeping && document.flash_enabled()?;
        self.legacy_housekeeping(flash);
        let mut settings = document.jobs_config(&selected)?;
        self.configure_work(
            &settings,
            &document.setting("limits", BTreeMap::new())?,
            &document.setting("routines", crate::RoutinesConfig::default())?,
            document.setting(
                "cron.lease_duration_secs",
                crate::CronSectionConfig::default().lease_duration_secs,
            )?,
            only,
            selected(DefaultQueue::NAME),
        )?;
        Ok(self.prepare_jobs(&mut settings, flash, selected, only)?)
    }

    pub(crate) fn write_plan(
        mut self,
        document: &ConfigDocument<'_>,
        tree: bool,
        models: bool,
        json: bool,
        out: impl std::io::Write,
    ) -> Result<()> {
        self.validate_inputs(&ServiceOverrides::new())?;
        self.validate_database_declarations()?;
        let plan = self.document_jobs(document, |_| true, &[])?;
        let metadata = self.metadata();
        let boot = Boot {
            profile: document.profile(),
            clock: Arc::new(SystemClock),
            services: None,
        };
        let mut router = Router::builder();
        let mut runtime_route_trees = Vec::new();
        for declaration in self.http {
            if let HttpDeclaration::Routes(name, make) = declaration {
                match make(&boot) {
                    Ok(routes) => router = router.mount(routes),
                    Err(error) if error.downcast_ref::<RuntimeServiceRequired>().is_some() => {
                        runtime_route_trees.push(name)
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        let (mut schedules, jobs) = plan.cron.build_with_registry(plan.jobs)?;
        if !document.setting("cron.enabled", true)? {
            schedules.clear();
        }
        let mut description = crate::AppDescription::assemble(
            document.profile(),
            metadata,
            &router.build(),
            self.databases.iter().map(|db| db.name.to_owned()).collect(),
            plan.workers
                .into_iter()
                .map(|(_, config)| crate::QueueDescription {
                    name: config.queue,
                    concurrency: config.concurrency,
                })
                .collect(),
            &jobs,
            &schedules,
        );
        runtime_route_trees.sort_unstable();
        description.runtime_route_trees = runtime_route_trees;
        if models {
            crate::model_inventory::write_to(&self.databases, self.caller_package, json, out)
        } else if tree {
            self.graph.write_to(&description, json, out)
        } else {
            description.write_to(json, out)
        }
    }

    pub(crate) async fn background(
        mut self,
        document: &ConfigDocument<'_>,
        queues: Option<&[String]>,
        only: &[String],
        signal: impl Future<Output = ()>,
    ) -> Result<()> {
        use std::{collections::HashMap, time::Duration};
        let selected = |name: &str| {
            (only.is_empty() || name == DefaultQueue::NAME)
                && queues.is_some_and(|filter| {
                    filter.is_empty() || filter.iter().any(|queue| queue == name)
                })
        };
        let plan = self.document_jobs(document, selected, only)?;
        let mut needs = plan.needs;
        let run_routines = queues.is_none() || !only.is_empty();
        if run_routines {
            for registry in self.routines.values() {
                registry.describe_inputs(&mut needs);
            }
        }
        if !only.is_empty() && self.plans.is_empty() && self.routines.is_empty() {
            return Err(Error::msg("no enabled work matches --only"));
        }
        needs.database::<PrimaryDb>();
        if let Some(filter) = queues {
            for name in filter {
                if !self.queues.iter().any(|q| q.name == name) {
                    return Err(Error::msg(format!("undeclared queue `{name}`")));
                }
            }
            if self.queues.is_empty() && only.is_empty() {
                return Err(Error::msg("no worker queues configured"));
            }
        }
        self.validate_database_declarations()?;
        let overrides = ServiceOverrides::new();
        let mut required: HashMap<_, _> = needs.databases.into_iter().collect();
        required.extend(
            self.services
                .requested_databases(&needs.services, &overrides)?,
        );
        for (marker, name) in &required {
            if !self.databases.iter().any(|d| d.marker == *marker) {
                return Err(Error::msg(format!("undeclared database `{name}`")));
            }
        }
        let mut opened = ScopedDatabases::default();
        for (declaration, database) in self
            .open_selected(document, Some(document.profile()), |d| {
                required.contains_key(&d.marker)
            })
            .await?
        {
            opened.register(declaration, database.db);
        }
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let resolver = ServiceResolver::from_source(
            &self.services,
            ServiceConfig::Document(document),
            opened,
            clock.clone(),
            &overrides,
        );
        for (id, name) in needs.services {
            resolver.value(id, name)?;
        }
        let (databases, services) = resolver.into_scope();
        let databases = databases.primary_map()?;
        let db = databases.primary();
        let mut jobs = plan
            .jobs
            .with_databases(databases.clone())
            .with_shared_services(Arc::new(services));
        if !needs.delegated_auth.is_empty() {
            jobs = self
                .auth
                .expect("validated delegated authentication")
                .jobs(jobs, db.clone());
        }
        let (schedules, registry) = plan.cron.build_with_registry(jobs)?;
        let drain = document.setting(
            "server.drain_timeout_secs",
            crate::ServerConfig::default().drain_timeout_secs,
        )?;
        let mut supervisor = crate::Supervisor::background_only(crate::SupervisorHandle::new())
            .drain(Duration::from_secs(drain));
        let mut admissions = crate::app::Admissions::default();
        if queues.is_some() {
            let has_admission = !self.plans.is_empty();
            (admissions, _) = crate::app::Admissions::bind(self.plans, &db, &clock, &registry)?;
            for (_, worker) in plan.workers {
                if !only.is_empty() || (worker.queue == DefaultQueue::NAME && has_admission) {
                    continue;
                }
                supervisor = supervisor.workers(crate::WorkerPool::from_shared_clock(
                    db.clone(),
                    clock.clone(),
                    registry.clone(),
                    worker,
                )?);
            }
        }
        if queues.is_none() || !self.routines.is_empty() && run_routines {
            let config = document.setting("cron", crate::CronSectionConfig::default())?;
            if only.is_empty()
                && (!config.enabled || schedules.is_empty())
                && self.routines.is_empty()
            {
                return Err(Error::msg("no cron schedules configured"));
            }
            let run_cron = config.enabled && only.is_empty();
            let lease = i64::try_from(config.lease_duration_secs)
                .map_err(|_| Error::msg("cron lease duration out of range"))?;
            let config = crate::CronConfig {
                lease_duration: SignedDuration::from_secs(lease),
                poll_interval: Duration::from_millis(config.poll_interval_ms),
                ..Default::default()
            };
            for (lease, routines) in self.routines {
                supervisor = supervisor.routines(cadre_jobs::RoutineRunner::from_shared_clock(
                    db.clone(),
                    clock.clone(),
                    registry.clone(),
                    routines,
                    crate::CronConfig {
                        lease_duration: SignedDuration::from_secs(lease as i64),
                        ..config.clone()
                    },
                )?);
            }
            if run_cron && !schedules.is_empty() {
                supervisor = supervisor.cron(crate::CronScheduler::from_shared_clock(
                    db, clock, registry, schedules, config,
                )?);
            }
        }
        admissions.install(supervisor)?.run_until(signal).await;
        Ok(())
    }

    pub(crate) fn prepare_scope_jobs(
        &mut self,
        document: &ConfigDocument<'_>,
    ) -> Result<JobRegistryBuilder> {
        Ok(self.document_jobs(document, |_| true, &[])?.jobs)
    }

    async fn build(
        mut self,
        mut config: ResolvedConfig,
        overrides: ServiceOverrides,
        clock: Arc<dyn Clock>,
    ) -> std::result::Result<Runtime, StartupErrors> {
        let plan = self.prepare_build(&mut config, &overrides)?;
        self.build_prepared(config, overrides, clock, plan).await
    }

    pub(crate) fn prepare_build(
        &mut self,
        config: &mut ResolvedConfig,
        overrides: &ServiceOverrides,
    ) -> std::result::Result<PreparedJobs, StartupErrors> {
        self.validate_inputs(overrides)?;
        self.legacy_housekeeping(config.flash.enabled);
        self.configure_work(
            &config.jobs,
            &config.limits,
            &config.routines,
            config.cron.lease_duration_secs,
            &[],
            true,
        )
        .map_err(startup_error)?;
        self.prepare_jobs(&mut config.jobs, config.flash.enabled, |_| true, &[])
    }

    pub(crate) async fn build_prepared(
        self,
        config: ResolvedConfig,
        overrides: ServiceOverrides,
        clock: Arc<dyn Clock>,
        plan: PreparedJobs,
    ) -> std::result::Result<Runtime, StartupErrors> {
        let metadata = self.metadata();
        let Self {
            read_only,
            databases,
            services,
            auth,
            http,
            ..
        } = self;
        let profile = config.profile();
        let service_config = config.clone();
        let mut builder = Runtime::from_config(config).shared_clock(Arc::clone(&clock));
        for declare in databases {
            builder = builder.register_database(declare);
        }
        for (install, worker) in plan.workers {
            builder = install(builder, worker);
        }
        builder.work_plans = Some(self.plans);
        builder.routines = self.routines;
        builder = builder.jobs(|_| plan.jobs).cron(|_| plan.cron);
        let mut runtime = builder
            .build_with_setup(read_only, move |mut builder, databases| {
                if let Some(auth) = auth {
                    builder = auth.full(builder, databases.primary());
                }
                let resolver = ServiceResolver::from_source(
                    &services,
                    ServiceConfig::Resolved(&service_config),
                    ScopedDatabases::full(databases),
                    Arc::clone(&clock),
                    &overrides,
                );
                resolver.resolve_all()?;
                let boot = Boot {
                    profile,
                    clock,
                    services: Some(resolver),
                };
                let mut errors = Vec::new();
                for declaration in http {
                    match declaration {
                        HttpDeclaration::Routes(_, make) => match make(&boot) {
                            Ok(routes) => builder = builder.routes(routes),
                            Err(error) => errors.push(error.to_string()),
                        },
                        HttpDeclaration::Install(step) => match step(&boot) {
                            Ok(apply) => builder = apply(builder),
                            Err(error) => errors.push(error.to_string()),
                        },
                    }
                }
                if !errors.is_empty() {
                    return Err(errors.into());
                }
                Ok(boot
                    .services
                    .expect("runtime service resolver")
                    .install(builder))
            })
            .await?;
        runtime.metadata = metadata;
        Ok(runtime)
    }

    pub(crate) fn default_queue_configs(&self, config: &mut ResolvedConfig) {
        for queue in &self.queues {
            config.jobs.queues.entry(queue.name.into()).or_default();
        }
        if self.housekeeping {
            config
                .jobs
                .queues
                .entry(DefaultQueue::NAME.into())
                .or_default();
        }
    }
}

fn startup_error(error: impl std::fmt::Display) -> StartupErrors {
    vec![error.to_string()].into()
}

/// Start a compact [`AppPlan`](crate::AppPlan) in the calling package.
/// Debug builds also retain its manifest directory for configuration discovery.
/// Import `cadre::prelude::*` for direct concurrency groups and `.routes::<R>()`.
///
/// ```
/// let bp = cadre::app!();
/// if cfg!(debug_assertions) {
///     assert_eq!(
///         bp.debug_fallback_dir(),
///         Some(std::path::Path::new(
///             &std::env::var_os("CARGO_MANIFEST_DIR").unwrap()
///         ))
///     );
/// } else {
///     assert!(bp.debug_fallback_dir().is_none());
/// }
/// ```
#[macro_export]
macro_rules! app {
    () => {{
        #[cfg(debug_assertions)]
        let dir = ::core::option::Option::Some(::core::env!("CARGO_MANIFEST_DIR"));
        #[cfg(not(debug_assertions))]
        let dir = ::core::option::Option::None;
        $crate::AppBuilder::with_debug_fallback_dir(dir)
            .with_caller_package(::core::env!("CARGO_PKG_NAME"))
            .plan()
    }};
}

/// Startup context for route factories.
pub struct Boot<'a> {
    profile: Profile,
    clock: Arc<dyn Clock>,
    services: Option<ServiceResolver<'a>>,
}

impl Boot<'_> {
    pub fn profile(&self) -> Profile {
        self.profile
    }

    pub fn clock(&self) -> Arc<dyn Clock> {
        Arc::clone(&self.clock)
    }

    pub fn service<S: Clone + Send + Sync + 'static>(&self) -> Result<S> {
        self.services
            .as_ref()
            .ok_or(RuntimeServiceRequired)?
            .service()
    }
}

struct WorkVisitor<'a>(&'a mut App);

impl CatalogVisitor for WorkVisitor<'_> {
    fn queue<Q: Queue<Db = PrimaryDb>>(&mut self) {
        // An earlier standalone job may have already created this queue.
        if let Some(queue) = self
            .0
            .queues
            .iter_mut()
            .find(|q| q.implicit && q.marker == TypeId::of::<Q>())
        {
            queue.implicit = false;
        } else {
            self.0.queues.push(QueueDeclaration::new::<Q>());
        }
    }

    fn job<Q: Queue<Db = PrimaryDb>, J: Job>(&mut self) {
        let queue = self
            .0
            .queues
            .iter_mut()
            .rfind(|q| q.marker == TypeId::of::<Q>())
            .expect("queue visited before its members");
        queue.jobs.push(JobDeclaration::new::<J>());
        let (entries, errors) = JobSchedules::<J>::collect();
        self.0.schedules.extend(entries);
        self.0.schedule_errors.extend(errors);
    }
}

type InstallQueue = fn(ConfigRuntimeBuilder, crate::WorkerConfig) -> ConfigRuntimeBuilder;

pub(crate) struct PreparedJobs {
    jobs: JobRegistryBuilder,
    cron: crate::CronScheduleBuilder,
    workers: Vec<(InstallQueue, crate::WorkerConfig)>,
    needs: crate::JobNeeds,
}

struct QueueDeclaration {
    implicit: bool,
    name: &'static str,
    marker: TypeId,
    install: InstallQueue,
    jobs: Vec<JobDeclaration>,
}

fn matches_only(only: &[String], kind: &str, name: &str) -> bool {
    only.is_empty()
        || only
            .iter()
            .any(|s| s == name || s.split_once(':') == Some((kind, name)))
}
impl JobDeclaration {
    fn new<J: Job>() -> Self {
        Self {
            name: J::NAME,
            version: J::VERSION,
            execution: J::EXECUTION,
            priority: Priority::Normal,
            cap: None,
            limit: None,
            v2: false,
            standalone: WorkPlan::job_max::<J>,
            shared: |g, p, c| {
                if let Some(max) = c {
                    g.job_max::<J>(p, max);
                } else {
                    g.job::<J>(p);
                }
            },
            marker: TypeId::of::<J>(),
            needs: J::Inputs::describe,
        }
    }
    fn selected(&self, only: &[String]) -> bool {
        matches_only(only, "job", self.name)
            || self.limit.is_some_and(|l| matches_only(only, "limit", l))
    }
}
struct RoutineDecl {
    marker: TypeId,
    name: &'static str,
    lease: crate::Lease,
    cursor: crate::Cursor,
    cadence: crate::Cadence,
    housekeeping: bool,
    install: fn(RoutineRegistry, crate::Cadence) -> RoutineRegistry,
}
struct LimitDecl {
    name: &'static str,
    max: usize,
    install: fn(WorkPlan, usize, &[&JobDeclaration]) -> WorkPlan,
}
pub(crate) struct AdmissionPlan {
    pub work: WorkPlan,
    pub worker: crate::WorkerConfig,
    pub names: Vec<&'static str>,
    pub shared: Option<(&'static str, usize, Priority)>,
}
impl AdmissionPlan {
    fn partition(
        timed: &[(&JobDeclaration, crate::WorkerConfig)],
        limits: &[LimitDecl],
        only: &[String],
    ) -> Vec<Self> {
        let mut plans = Vec::new();
        // bind() adds all default-queue names. Explicit zero-cap lanes keep
        // each arbiter confined to the names assigned to its timing policy.
        let same = |a: &crate::WorkerConfig, b: &crate::WorkerConfig| {
            a.lease_duration == b.lease_duration
                && a.backoff == b.backoff
                && a.renew_interval == b.renew_interval
        };
        // A limit that spans timing policies needs one coordinator. Give
        // each member its own lane so the coordinator can weight priorities.
        let mut first_policy = BTreeMap::new();
        let mut mixed = BTreeSet::new();
        for (job, worker) in timed {
            if let Some(limit) = job.limit
                && job.selected(only)
                && let Some(previous) = first_policy.insert(limit, worker)
                && !same(previous, worker)
            {
                mixed.insert(limit);
            }
        }
        let mut assigned = BTreeSet::new();
        for &(first, ref worker) in timed {
            if !first.selected(only) || assigned.contains(first.name) {
                continue;
            }
            let mut work = WorkPlan::new();
            let mut names = Vec::new();
            let mut grouped = Vec::new();
            let shared = first.limit.filter(|name| mixed.contains(name)).map(|name| {
                (
                    name,
                    limits.iter().find(|l| l.name == name).unwrap().max,
                    first.priority,
                )
            });
            for &(j, ref other) in timed {
                if j.name == first.name
                    || (shared.is_none()
                        && j.selected(only)
                        && same(worker, other)
                        && !j.limit.is_some_and(|name| mixed.contains(name)))
                {
                    assigned.insert(j.name);
                    names.push(j.name);
                    if j.limit.is_some() {
                        grouped.push(j);
                    } else {
                        work = (j.standalone)(work, j.cap.unwrap());
                    }
                } else {
                    work = (j.standalone)(work, 0);
                }
            }
            for l in limits {
                let members = grouped
                    .iter()
                    .copied()
                    .filter(|j| j.limit == Some(l.name))
                    .collect::<Vec<_>>();
                if !members.is_empty() {
                    work = (l.install)(work, l.max, &members);
                }
            }
            plans.push(AdmissionPlan {
                work,
                worker: worker.clone(),
                names,
                shared,
            });
        }
        plans
    }
}
struct JobDeclaration {
    name: &'static str,
    version: u32,
    execution: crate::Execution,
    priority: Priority,
    cap: Option<usize>,
    limit: Option<&'static str>,
    v2: bool,
    standalone: fn(WorkPlan, usize) -> WorkPlan,
    shared: fn(&mut cadre_jobs::ShareGroup<'_>, Priority, Option<usize>),
    marker: TypeId,
    needs: fn(&mut crate::JobNeeds),
}

impl QueueDeclaration {
    fn new<Q: Queue<Db = PrimaryDb>>() -> Self {
        Self {
            implicit: false,
            name: Q::NAME,
            marker: TypeId::of::<Q>(),
            install: ConfigRuntimeBuilder::queue_with::<Q>,
            jobs: Vec::new(),
        }
    }
}

type FromDatabase = Box<dyn FnOnce(JobRegistryBuilder, RawDb) -> JobRegistryBuilder>;
enum Delegation<B> {
    None,
    Shared(fn(JobRegistryBuilder, &B) -> JobRegistryBuilder),
    Separate(FromDatabase),
}

/// Application-owned authentication factories for HTTP and optional delegated jobs.
#[must_use]
pub struct AuthSpec<B: AuthBackend> {
    make: Box<dyn FnOnce(RawDb) -> B>,
    delegation: Delegation<B>,
}

impl<B: AuthBackend> AuthSpec<B> {
    pub fn custom(make: impl FnOnce(RawDb) -> B + 'static) -> Self {
        Self {
            make: Box::new(make),
            delegation: Delegation::None,
        }
    }

    pub fn delegated(mut self) -> Self
    where
        B: Clone + DelegatedAuthBackend<B>,
    {
        self.delegation =
            Delegation::Shared(|jobs, backend| jobs.with_delegated_auth::<B, B>(backend.clone()));
        self
    }

    pub fn delegated_with<D: DelegatedAuthBackend<B>>(
        mut self,
        make: impl FnOnce(RawDb) -> D + 'static,
    ) -> Self {
        self.delegation = Delegation::Separate(Box::new(move |jobs, db| {
            jobs.with_delegated_auth::<B, D>(make(db))
        }));
        self
    }
}

impl<B: AuthBackend> AuthSetup for AuthSpec<B> {
    fn full(self: Box<Self>, builder: ConfigRuntimeBuilder, db: RawDb) -> ConfigRuntimeBuilder {
        let Self { make, delegation } = *self;
        let backend = make(db.clone());
        builder
            .jobs(|jobs| match delegation {
                Delegation::None => jobs,
                Delegation::Shared(install) => install(jobs, &backend),
                Delegation::Separate(install) => install(jobs, db),
            })
            .auth_from_config(move |_| backend)
    }
    fn jobs(self: Box<Self>, jobs: JobRegistryBuilder, db: RawDb) -> JobRegistryBuilder {
        match self.delegation {
            Delegation::None => jobs,
            Delegation::Shared(install) => install(jobs, &(self.make)(db)),
            Delegation::Separate(install) => install(jobs, db),
        }
    }
    fn delegated_backend(&self) -> Option<TypeId> {
        (!matches!(self.delegation, Delegation::None)).then(TypeId::of::<B>)
    }
}

impl<E: crate::ExecAuthBackend> AuthSpec<crate::DbAuth<E>> {
    /// Adapts executor-based authentication storage to the primary database.
    pub fn exec(backend: E) -> Self {
        Self::custom(move |db| crate::DbAuth::new(db, backend))
    }
}

/// A set of HTTP policies installed with typed startup inputs.
pub trait HttpExtension {
    type Inputs: ServiceInputs;

    fn install(
        inputs: <Self::Inputs as ServiceInputs>::Values,
        policies: &mut HttpPolicies,
    ) -> Result<()>;
}

/// Collects policies exposed by the Cadre HTTP runtime.
#[derive(Default)]
pub struct HttpPolicies {
    steps: Vec<BuilderStep>,
}

impl HttpPolicies {
    pub fn rate_limiter(&mut self, limiter: Arc<dyn RateLimiter>) -> &mut Self {
        self.push(move |builder| builder.rate_limiter(limiter))
    }

    pub fn error_type<E: IntoProblem>(&mut self) -> &mut Self {
        self.push(ConfigRuntimeBuilder::error_type::<E>)
    }

    pub fn error_mapper(&mut self, mapper: impl ErrorMapper) -> &mut Self {
        self.push(move |builder| builder.error_mapper(mapper))
    }

    pub fn html_error_renderer(&mut self, renderer: impl HtmlErrorRenderer) -> &mut Self {
        self.push(move |builder| builder.html_error_renderer(renderer))
    }

    pub fn error_observer(&mut self, observer: impl ErrorObserver) -> &mut Self {
        self.push(move |builder| builder.error_observer(observer))
    }

    pub fn flash_error_observer(&mut self, observer: impl FlashErrorObserver) -> &mut Self {
        self.push(move |builder| builder.flash_error_observer(observer))
    }

    pub fn html_unauthorized_redirect(&mut self, login_url: RouteUrl<Get>) -> &mut Self {
        self.push(move |builder| builder.html_unauthorized_redirect(login_url))
    }

    pub fn trusted_proxies(&mut self, proxies: TrustedProxies) -> &mut Self {
        self.push(move |builder| builder.trusted_proxies(proxies))
    }

    pub fn startup_check(
        &mut self,
        check: impl FnOnce(&Router, &mut Vec<String>) + 'static,
    ) -> &mut Self {
        self.push(move |builder| builder.startup_check(check))
    }

    fn push(
        &mut self,
        step: impl FnOnce(ConfigRuntimeBuilder) -> ConfigRuntimeBuilder + 'static,
    ) -> &mut Self {
        self.steps.push(Box::new(step));
        self
    }

    fn apply(self, builder: ConfigRuntimeBuilder) -> ConfigRuntimeBuilder {
        self.steps
            .into_iter()
            .fold(builder, |builder, step| step(builder))
    }
}
