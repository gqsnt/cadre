//! Compact application plans and named fragments of typed registrations.

use std::{any::type_name, marker::PhantomData};

use super::{
    App, AppBuilder, Boot, JobGroup, WithAuth, WithDatabase, WithGroupJob, WithInputs, WithJob,
    WithProvided, WithRoutes, WithService,
};
use crate::{
    Database, Db, HttpExtension, IdentityLoader, IntoProblem, Limit, ManagedAuth, Priority, Result,
    RouteSet, Schema, Service, TypedRouteTree, define,
    env::{Env, Full, InputNeeds, JobKey, MountNeeds, Nil, Satisfies, Store, TagNeeds},
};

/// A named fragment whose registrations are applied in tuple order.
pub trait Module {
    /// Nest tuples for more than ten registrations.
    type Registrations: sealed::Registration<true>;
}

pub use crate::{Auth, Job};

/// Register a recurring routine in a module or plan.
pub struct Routine<T>(PhantomData<T>);

/// Share up to `MAX` concurrent executions among a module's jobs.
///
/// Use [`High`], [`Normal`] or [`Low`] for each member and [`Capped`] to
/// limit a single job. Each tuple accepts up to ten entries. Nest tuples
/// for larger groups, preserving declaration order.
///
/// ```
/// use cadre::{Capped, Concurrency, High, Low, PurgeExpiredFlash, PurgeExpiredIdempotency, define};
///
/// struct Cleanup;
/// impl define::Limit for Cleanup { const NAME: &'static str = "cleanup"; }
/// struct Maintenance;
/// impl define::Module for Maintenance {
///     type Registrations = Concurrency<Cleanup, 3, (
///         High<PurgeExpiredFlash>,
///         (Capped<Low<PurgeExpiredIdempotency>, 1>,),
///     )>;
/// }
/// ```
pub struct Concurrency<L, const MAX: usize, Members>(PhantomData<(L, Members)>);

/// Give job `J` high priority within a [`Concurrency`] group.
pub struct High<J>(PhantomData<J>);

/// Give job `J` normal priority within a [`Concurrency`] group.
pub struct Normal<J>(PhantomData<J>);

/// Give job `J` low priority within a [`Concurrency`] group.
pub struct Low<J>(PhantomData<J>);

/// Set an explicit cap on one standalone or grouped job. A cap of zero pauses that job.
pub struct Capped<Member, const MAX: usize>(PhantomData<Member>);

// Keep the application machinery unnameable downstream. Only Cadre's
// registrations can advance a builder or contribute a dependency proof.
mod sealed {
    use super::{AppBuilder, Nil, Store};

    // Keep declaration and builder errors consistent without listing internal Apply impls.
    macro_rules! registration_diagnostic {
        ($item:item) => {
            #[diagnostic::on_unimplemented(
                message = "`{Self}` is not a valid registration",
                label = "use Service<S>, Job<J>, Capped<Job<J>, N> or Concurrency<L, N, Members>",
                note = "implement define::Service, define::Job or define::Limit. Use High<J>, Normal<J> or Low<J> in Concurrency. Above 10 entries, nest tuples. For Routine<R>, use .routine::<R>() instead of .register"
            )]
            $item
        };
    }

    registration_diagnostic! {
        pub trait Registration<const ALLOW_ROUTINES: bool> {}
    }

    #[diagnostic::on_unimplemented(
        message = "`{Self}` is not a valid Concurrency member",
        label = "use High<J>, Normal<J> or Low<J> with J: define::Job",
        note = "use Capped<High<J>, N> for a cap. Nest tuples above 10 members"
    )]
    pub trait Member {}

    registration_diagnostic! {
        pub trait Apply<B> {
            type Out;
            fn apply(builder: B) -> Self::Out;
        }
    }

    pub struct Group<T>(super::PhantomData<fn() -> T>);

    pub struct Domain<M>(super::PhantomData<M>);

    pub trait Step {
        type Value;
    }

    pub trait LastJob: Step {
        fn set_cap(values: &mut Self::Value, max: usize);
    }

    pub trait Push<T: Step>: Step {
        type Out: Step;
        fn push(values: Self::Value, step: T::Value) -> <Self::Out as Step>::Value;
    }

    pub trait Replay<B>: Step {
        type Out;
        fn replay(value: Self::Value, builder: B) -> Self::Out;
    }

    pub trait Lower {
        type P;
        type Req: Store;
        fn lower(self) -> AppBuilder<Self::P, Self::Req, Nil>;
    }
}

use sealed::{Apply, Lower, Member, Push, Registration, Replay, Step};

// Check only the declaration here. Providers may arrive later in the plan.
#[diagnostic::do_not_recommend]
impl<const ALLOW: bool, S: define::Service<Inputs: InputNeeds>> Registration<ALLOW> for Service<S> {}
#[diagnostic::do_not_recommend]
impl<const ALLOW: bool, J: define::Job<Inputs: InputNeeds>> Registration<ALLOW> for Job<J> {}
#[diagnostic::do_not_recommend]
impl<const ALLOW: bool, J: define::Job<Inputs: InputNeeds>, const MAX: usize> Registration<ALLOW>
    for Capped<Job<J>, MAX>
{
}
#[diagnostic::do_not_recommend]
impl<T: define::Routine<Inputs: InputNeeds>> Registration<true> for Routine<T> {}
impl<const ALLOW: bool, L: Limit, const MAX: usize, M: Member> Registration<ALLOW>
    for Concurrency<L, MAX, M>
{
}

#[diagnostic::do_not_recommend]
impl<const ALLOW: bool> Registration<ALLOW> for () {}
#[diagnostic::do_not_recommend]
impl Member for () {}

impl<P, R: Store, I, Slot> AppBuilder<P, R, I, Slot> {
    // Inline groups on the low-level builder consume a proof parameter.
    // Replayed groups already know their member types and can supply it here.
    fn with_proof<J>(self) -> AppBuilder<P, R, J, Slot> {
        AppBuilder {
            app: self.app,
            slot: self.slot,
            state: PhantomData,
        }
    }

    /// Apply registrations in order without changing the current domain.
    pub fn register<T>(self) -> <sealed::Group<T> as Apply<Self>>::Out
    where
        sealed::Group<T>: Apply<Self>,
    {
        sealed::Group::<T>::apply(self)
    }

    /// Install a named module, closing any pending standalone job slot.
    #[doc(hidden)]
    pub fn module<M: Module>(self) -> <sealed::Domain<M> as Apply<Self>>::Out
    where
        sealed::Domain<M>: Apply<Self>,
    {
        sealed::Domain::<M>::apply(self)
    }
}

#[diagnostic::do_not_recommend]
impl<T, P, R: Store, I, Slot, Q, N: Store, J, End> Apply<AppBuilder<P, R, I, Slot>>
    for sealed::Group<T>
where
    T: Registration<false> + Apply<AppBuilder<P, R, I>, Out = AppBuilder<Q, N, J, End>>,
{
    type Out = AppBuilder<Q, N, J>;

    fn apply(builder: AppBuilder<P, R, I, Slot>) -> Self::Out {
        // Close both job slots even for an empty group or a trailing job.
        AppBuilder::wrap(T::apply(AppBuilder::wrap(builder.app)).app)
    }
}

#[diagnostic::do_not_recommend]
impl<M, P, R, I, Slot, Q, N, J, End> Apply<AppBuilder<P, R, I, Slot>> for sealed::Domain<M>
where
    M: Module,
    R: Store,
    N: Store,
    M::Registrations: Apply<AppBuilder<P, R, I>, Out = AppBuilder<Q, N, J, End>>,
{
    type Out = AppBuilder<Q, N, J>;

    fn apply(builder: AppBuilder<P, R, I, Slot>) -> Self::Out {
        builder.install_domain(
            super::Domain::Module(type_name::<M>()),
            M::Registrations::apply,
        )
    }
}

#[diagnostic::do_not_recommend]
impl<B> Apply<B> for () {
    type Out = B;

    fn apply(builder: B) -> B {
        builder
    }
}

macro_rules! tuple_registrations {
    () => {};
    ($head:ident $(, $tail:ident)*) => {
        #[diagnostic::do_not_recommend]
        impl<const ALLOW: bool, $head: Registration<ALLOW>, $($tail: Registration<ALLOW>,)*> Registration<ALLOW> for ($head, $($tail,)*) {}
        #[diagnostic::do_not_recommend]
        impl<$head: Member, $($tail: Member,)*> Member for ($head, $($tail,)*) {}

        #[diagnostic::do_not_recommend]
        impl<Builder, $head, $($tail,)*> Apply<Builder> for ($head, $($tail,)*)
        where
            $head: Apply<Builder>,
            ($($tail,)*): Apply<$head::Out>,
        {
            type Out = <($($tail,)*) as Apply<$head::Out>>::Out;

            fn apply(builder: Builder) -> Self::Out {
                <($($tail,)*)>::apply($head::apply(builder))
            }
        }

        tuple_registrations!($($tail),*);
    };
}

tuple_registrations!(A, B, C, D, E, F, G, H, I, J);

#[diagnostic::do_not_recommend]
impl<Dbs: Store, Svcs: Store, Jobs: Store, Auths: Store, R: Store, I, Slot, S>
    Apply<AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>> for Service<S>
where
    S: crate::define::Service,
    S::Inputs: InputNeeds,
{
    type Out = WithService<Dbs, Svcs, Jobs, Auths, R, I, S>;

    fn apply(builder: AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>) -> Self::Out {
        builder.service::<S>()
    }
}

#[diagnostic::do_not_recommend]
impl<Dbs: Store, Svcs: Store, Jobs: Store, Auths: Store, R: Store, I, Slot, J>
    Apply<AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>> for Job<J>
where
    J: define::Job,
    J::Inputs: InputNeeds,
{
    type Out = WithJob<Dbs, Svcs, Jobs, Auths, R, I, J>;

    fn apply(builder: AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>) -> Self::Out {
        builder.job::<J>()
    }
}

#[diagnostic::do_not_recommend]
impl<Dbs: Store, Svcs: Store, Jobs: Store, Auths: Store, R: Store, I, Slot, J, const MAX: usize>
    Apply<AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>> for Capped<Job<J>, MAX>
where
    J: define::Job,
    J::Inputs: InputNeeds,
{
    type Out =
        AppBuilder<Env<Dbs, Svcs, Jobs::Push<JobKey<J>>, Auths>, WithInputs<R, J::Inputs, J>, I>;

    fn apply(builder: AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>) -> Self::Out {
        builder.job::<J>().max_concurrent(MAX)
    }
}

#[diagnostic::do_not_recommend]
impl<P, R: Store, I, Slot, T> Apply<AppBuilder<P, R, I, Slot>> for Routine<T>
where
    T: define::Routine,
    T::Inputs: InputNeeds,
{
    type Out = AppBuilder<P, WithInputs<R, T::Inputs, T>, I>;

    fn apply(builder: AppBuilder<P, R, I, Slot>) -> Self::Out {
        builder.routine::<T>()
    }
}

#[diagnostic::do_not_recommend]
impl<Dbs, Svcs, Jobs: Store, Auths, R: Store, I, Slot, L, const MAX: usize, Members, N, G, End>
    Apply<AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>> for Concurrency<L, MAX, Members>
where
    L: Limit,
    Members: Apply<JobGroup<Nil>, Out = JobGroup<N, G, End>>,
    N: Store,
    G: Store,
{
    type Out = AppBuilder<Env<Dbs, Svcs, G::AppendTo<Jobs>, Auths>, N::AppendTo<R>, I>;

    fn apply(builder: AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>) -> Self::Out {
        builder
            .with_proof::<(N, G, End, I)>()
            .concurrency::<L>(MAX, Members::apply)
    }
}

macro_rules! group_member {
    ($member:ident) => {
        #[diagnostic::do_not_recommend]
        impl<J: define::Job<Inputs: InputNeeds>> Member for $member<J> {}
        #[diagnostic::do_not_recommend]
        impl<J: define::Job<Inputs: InputNeeds>, const MAX: usize> Member
            for Capped<$member<J>, MAX>
        {
        }

        #[diagnostic::do_not_recommend]
        impl<R: Store, P: Store, Slot, J> Apply<JobGroup<R, P, Slot>> for $member<J>
        where
            J: define::Job,
            J::Inputs: InputNeeds,
        {
            type Out = WithGroupJob<R, P, J>;

            fn apply(group: JobGroup<R, P, Slot>) -> Self::Out {
                group.job::<J>(Priority::$member)
            }
        }

        #[diagnostic::do_not_recommend]
        impl<R: Store, P: Store, Slot, J, const MAX: usize> Apply<JobGroup<R, P, Slot>>
            for Capped<$member<J>, MAX>
        where
            J: define::Job,
            J::Inputs: InputNeeds,
        {
            type Out = JobGroup<WithInputs<R, J::Inputs, J>, P::Push<JobKey<J>>>;

            fn apply(group: JobGroup<R, P, Slot>) -> Self::Out {
                $member::<J>::apply(group).max_concurrent(MAX)
            }
        }
    };
}

group_member!(High);
group_member!(Normal);
group_member!(Low);

/// An ordered description of registrations. Only finalization builds the dependency stores.
#[must_use]
pub struct AppPlan<Steps: Step = (), const CAN_CAP: bool = false> {
    app: App,
    steps: Steps::Value,
}

impl<D: Database> Step for Db<D> {
    type Value = Schema;
}

impl<L: IdentityLoader> Step for Auth<ManagedAuth<L>> {
    type Value = PhantomData<fn() -> L>;
}

pub struct Extend<E>(PhantomData<E>);
pub struct ErrorType<E>(PhantomData<E>);
pub struct Provide<S>(S);

// A module is only a type-level instruction. Its marker neither constructs
// nor owns M, so the plan inherits no auto-trait requirements from it.
impl<M: Module> Step for M {
    type Value = PhantomData<fn() -> M>;
}

impl<T> Step for sealed::Group<T> {
    type Value = PhantomData<fn() -> T>;
}

impl<T> Step for Service<T> {
    type Value = PhantomData<fn() -> T>;
}

impl<J> Step for Job<J> {
    type Value = (Priority, Option<usize>);
}

impl<T> Step for Routine<T> {
    type Value = PhantomData<fn() -> T>;
}

impl Step for () {
    type Value = ();
}

macro_rules! stored_steps {
    ($($step:ident),*) => {
        $(impl<T> Step for $step<T> {
            type Value = Self;
        })*
    };
}

stored_steps!(Provide, Extend, ErrorType);

#[doc(hidden)]
impl AppBuilder<Env, Nil, Nil> {
    /// Start a compact plan that replays registrations at route finalization.
    pub fn plan(self) -> AppPlan {
        AppPlan {
            app: self.app,
            steps: (),
        }
    }
}

impl<S: Step, const CAN_CAP: bool> AppPlan<S, CAN_CAP> {
    fn append<T: Step>(self, step: T::Value) -> AppPlan<S::Out>
    where
        S: Push<T>,
    {
        AppPlan {
            app: self.app,
            steps: S::push(self.steps, step),
        }
    }

    /// Register a standalone job with an optional adjacent concurrency cap.
    pub fn job<J: define::Job>(self) -> AppPlan<S::Out, true>
    where
        S: Push<Job<J>>,
        J::Inputs: InputNeeds,
    {
        AppPlan {
            app: self.app,
            steps: S::push(self.steps, (Priority::Normal, None)),
        }
    }

    /// Register a routine and check its inputs when routes are finalized.
    pub fn routine<T: define::Routine>(self) -> AppPlan<S::Out>
    where
        S: Push<Routine<T>>,
        T::Inputs: InputNeeds,
    {
        self.append::<Routine<T>>(PhantomData)
    }

    pub fn database<D: Database>(self, schema: Schema) -> AppPlan<S::Out>
    where
        S: Push<Db<D>>,
    {
        self.append::<Db<D>>(schema)
    }

    /// Register a legacy catalog at this position in the plan.
    pub fn work<C: crate::Catalog>(self, housekeeping: crate::Housekeeping) -> AppPlan<S::Out>
    where
        S: Push<CatalogWork<C>>,
    {
        self.append::<CatalogWork<C>>(housekeeping)
    }

    /// Register services, jobs and concurrency groups in tuple order.
    /// Nest tuple aliases for larger groups. Add routines with [`Self::routine`].
    /// Dependencies may be provided later, before routes are finalized.
    pub fn register<T: Registration<false>>(self) -> AppPlan<S::Out>
    where
        S: Push<sealed::Group<T>>,
    {
        self.append::<sealed::Group<T>>(PhantomData)
    }

    pub fn module<M: Module>(self) -> AppPlan<S::Out>
    where
        S: Push<M>,
    {
        self.append::<M>(PhantomData)
    }

    /// Register a service at this position without constructing it until boot.
    pub fn service<T: crate::define::Service>(self) -> AppPlan<S::Out>
    where
        S: Push<Service<T>>,
        T::Inputs: InputNeeds,
    {
        self.append::<Service<T>>(PhantomData)
    }

    /// Register a value once. Two providers make a used service ambiguous.
    ///
    /// ```compile_fail,E0283
    /// use cadre::prelude::*;
    /// #[derive(Clone)]
    /// struct Client;
    /// impl define::Service for Client {
    ///     type Inputs = Service<String>;
    ///     fn boot(_: Self::Inputs) -> Result<Self> { Ok(Client) }
    /// }
    /// fn app<R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static>(schema: Schema) -> App {
    ///     cadre::app!().database::<PrimaryDb>(schema)
    ///         .provide(String::from("first"))
    ///         .provide(String::from("second"))
    ///         .service::<Client>()
    ///         .routes::<R>()
    /// }
    /// ```
    pub fn provide<T: Clone + Send + Sync + 'static>(self, value: T) -> AppPlan<S::Out>
    where
        S: Push<Provide<T>>,
    {
        self.append::<Provide<T>>(Provide(value))
    }

    pub fn auth_managed<L: IdentityLoader>(self) -> AppPlan<S::Out>
    where
        S: Push<Auth<ManagedAuth<L>>>,
    {
        self.append::<Auth<ManagedAuth<L>>>(PhantomData)
    }

    pub fn extend<E: HttpExtension>(self) -> AppPlan<S::Out>
    where
        S: Push<Extend<E>>,
        E::Inputs: InputNeeds,
    {
        self.append::<Extend<E>>(Extend::<E>(PhantomData))
    }

    pub fn error_type<E: IntoProblem>(self) -> AppPlan<S::Out>
    where
        S: Push<ErrorType<E>>,
    {
        self.append::<ErrorType<E>>(ErrorType::<E>(PhantomData))
    }
}

impl<S: sealed::LastJob> AppPlan<S, true> {
    /// Cap the immediately preceding job once. Zero pauses it.
    pub fn max_concurrent(mut self, max: usize) -> AppPlan<S> {
        S::set_cap(&mut self.steps, max);
        AppPlan {
            app: self.app,
            steps: self.steps,
        }
    }
}

impl<B> Replay<B> for () {
    type Out = B;
    fn replay((): (), builder: B) -> B {
        builder
    }
}

// Append into the outer tuple until full, then keep it as the first element
// of the next chunk. Replay walks the nested prefix before newer steps.
macro_rules! plan_tuple {
    () => {};
    ($head:ident $(, $tail:ident)*) => {
        impl<$head: Step, $($tail: Step,)*> Step for ($head, $($tail,)*) {
            type Value = ($head::Value, $($tail::Value,)*);
        }

        impl<T: Step, $($tail: Step,)*> Push<T> for ($($tail,)*) {
            type Out = ($($tail,)* T,);
            #[allow(non_snake_case)]
            fn push(values: Self::Value, step: T::Value) -> <Self::Out as Step>::Value {
                let ($($tail,)*) = values;
                ($($tail,)* step,)
            }
        }

        impl<Payload, $($tail: Step,)*> sealed::LastJob for ($($tail,)* Job<Payload>,) {
            fn set_cap(values: &mut Self::Value, max: usize) {
                let (.., (_, cap)) = values;
                *cap = Some(max);
            }
        }

        impl<Builder, $head, $($tail: Step,)*> Replay<Builder> for ($head, $($tail,)*)
        where
            $head: Replay<Builder>,
            ($($tail,)*): Replay<$head::Out, Value = ($($tail::Value,)*)>,
        {
            type Out = <($($tail,)*) as Replay<$head::Out>>::Out;
            #[allow(non_snake_case)]
            fn replay(values: Self::Value, builder: Builder) -> Self::Out {
                let ($head, $($tail,)*) = values;
                <($($tail,)*)>::replay(($($tail,)*), $head::replay($head, builder))
            }
        }

        plan_tuple!($($tail),*);
    };
}
plan_tuple!(A, B, C, D, E, F, G, H, I, J);

impl<T, A, B, C, D, E, F, G, H, I, J> Push<T> for (A, B, C, D, E, F, G, H, I, J)
where
    Self: Step,
    T: Step,
{
    type Out = (Self, T);
    fn push(values: Self::Value, step: T::Value) -> <Self::Out as Step>::Value {
        (values, step)
    }
}

impl<D: Store, S: Store, Jobs: Store, A: Store, R: Store, J: define::Job>
    Replay<AppBuilder<Env<D, S, Jobs, A>, R>> for Job<J>
where
    J::Inputs: InputNeeds,
{
    type Out = AppBuilder<Env<D, S, Jobs::Push<JobKey<J>>, A>, WithInputs<R, J::Inputs, J>>;

    fn replay((_, cap): Self::Value, builder: AppBuilder<Env<D, S, Jobs, A>, R>) -> Self::Out {
        let job = builder.job::<J>();
        match cap {
            Some(max) => job.max_concurrent(max),
            None => AppBuilder::wrap(job.app),
        }
    }
}

impl<B, T> Replay<B> for Routine<T>
where
    Self: Apply<B>,
{
    type Out = <Self as Apply<B>>::Out;

    fn replay(_: Self::Value, builder: B) -> Self::Out {
        Self::apply(builder)
    }
}

impl<B, T> Replay<B> for sealed::Group<T>
where
    Self: Apply<B>,
{
    type Out = <Self as Apply<B>>::Out;

    fn replay(_: Self::Value, builder: B) -> Self::Out {
        Self::apply(builder)
    }
}

impl<B, T> Replay<B> for Service<T>
where
    Self: Apply<B>,
{
    type Out = <Self as Apply<B>>::Out;

    fn replay(_: Self::Value, builder: B) -> Self::Out {
        Self::apply(builder)
    }
}

impl<B, M: Module> Replay<B> for M
where
    sealed::Domain<M>: Apply<B>,
{
    type Out = <sealed::Domain<M> as Apply<B>>::Out;
    fn replay(_: Self::Value, builder: B) -> Self::Out {
        sealed::Domain::<M>::apply(builder)
    }
}

impl<D: Store, S: Store, J: Store, A: Store, R: Store, T: Database>
    Replay<AppBuilder<Env<D, S, J, A>, R>> for Db<T>
{
    type Out = WithDatabase<D, S, J, A, R, Nil, T>;
    fn replay(value: Schema, builder: AppBuilder<Env<D, S, J, A>, R>) -> Self::Out {
        builder.database::<T>(value)
    }
}

impl<D: Store, S: Store, J: Store, A: Store, R: Store, T: Clone + Send + Sync + 'static>
    Replay<AppBuilder<Env<D, S, J, A>, R>> for Provide<T>
{
    type Out = WithProvided<D, S, J, A, R, Nil, T>;
    fn replay(value: Self, builder: AppBuilder<Env<D, S, J, A>, R>) -> Self::Out {
        builder.provide(value.0)
    }
}

impl<D: Store, S: Store, J: Store, A: Store, R: Store, L: IdentityLoader>
    Replay<AppBuilder<Env<D, S, J, A>, R>> for Auth<ManagedAuth<L>>
{
    type Out = WithAuth<D, S, J, A, R, Nil, L>;
    fn replay(_: Self::Value, builder: AppBuilder<Env<D, S, J, A>, R>) -> Self::Out {
        builder.auth_managed::<L>()
    }
}

impl<P, R: Store, E: HttpExtension> Replay<AppBuilder<P, R>> for Extend<E>
where
    E::Inputs: InputNeeds,
{
    type Out = AppBuilder<P, WithInputs<R, E::Inputs, E>>;
    fn replay(_: Self, builder: AppBuilder<P, R>) -> Self::Out {
        builder.extend::<E>()
    }
}

impl<P, R: Store, E: IntoProblem> Replay<AppBuilder<P, R>> for ErrorType<E> {
    type Out = AppBuilder<P, R>;
    fn replay(_: Self, builder: AppBuilder<P, R>) -> Self::Out {
        builder.error_type::<E>()
    }
}

impl<S, P, R: Store, const CAN_CAP: bool> Lower for AppPlan<S, CAN_CAP>
where
    S: Replay<AppBuilder, Out = AppBuilder<P, R>>,
{
    type P = P;
    type Req = R;
    fn lower(self) -> AppBuilder<P, R> {
        S::replay(self.steps, AppBuilder::wrap(self.app))
    }
}

/// A legacy catalog registration with its own housekeeping setting.
pub struct CatalogWork<C>(PhantomData<C>);

impl<C> Step for CatalogWork<C> {
    type Value = crate::Housekeeping;
}

impl<P, R: Store, C: crate::Catalog> Replay<AppBuilder<P, R>> for CatalogWork<C> {
    type Out = AppBuilder<P, R>;

    fn replay(setting: Self::Value, builder: AppBuilder<P, R>) -> Self::Out {
        builder.work::<C>(setting)
    }
}

/// A directly configured limit and its ordered group of jobs.
pub struct InlineGroup<L, Members>(PhantomData<(L, Members)>);

impl<L, M: Step> Step for InlineGroup<L, M> {
    type Value = (usize, M::Value);
}

/// A group closure records only job types, priorities and optional caps.
/// Replay builds the dependency stores when the application is finalized.
#[must_use]
pub struct PlanGroup<M: Step = (), const CAN_CAP: bool = false>(M::Value);

impl<M: Step, const CAP: bool> PlanGroup<M, CAP> {
    /// Register a member that inherits the shared limit.
    pub fn job<J: define::Job>(self, priority: Priority) -> PlanGroup<M::Out, true>
    where
        M: Push<Job<J>>,
        J::Inputs: InputNeeds,
    {
        PlanGroup(M::push(self.0, (priority, None)))
    }
}

impl<M: sealed::LastJob> PlanGroup<M, true> {
    /// Cap the immediately preceding member once. Zero pauses it.
    pub fn max_concurrent(mut self, max: usize) -> PlanGroup<M> {
        M::set_cap(&mut self.0, max);
        PlanGroup(self.0)
    }
}

/// Infer the member list and final slot from the group closure.
pub trait PlanConcurrency<M: Step, const END: bool>: Sized {
    type Steps: Step;

    /// Share a per-process limit across jobs, with weighted priority within the group.
    fn concurrency<L: Limit>(
        self,
        max: usize,
        configure: impl FnOnce(PlanGroup) -> PlanGroup<M, END>,
    ) -> AppPlan<<Self::Steps as Push<InlineGroup<L, M>>>::Out>
    where
        Self::Steps: Push<InlineGroup<L, M>>;
}

impl<S: Step, const CAP: bool, M: Step, const END: bool> PlanConcurrency<M, END>
    for AppPlan<S, CAP>
{
    type Steps = S;

    fn concurrency<L: Limit>(
        self,
        max: usize,
        configure: impl FnOnce(PlanGroup) -> PlanGroup<M, END>,
    ) -> AppPlan<<S as Push<InlineGroup<L, M>>>::Out>
    where
        S: Push<InlineGroup<L, M>>,
    {
        let group = configure(PlanGroup(()));
        self.append::<InlineGroup<L, M>>((max, group.0))
    }
}

impl<R: Store, P: Store, J: define::Job> Replay<JobGroup<R, P>> for Job<J>
where
    J::Inputs: InputNeeds,
{
    type Out = JobGroup<WithInputs<R, J::Inputs, J>, P::Push<JobKey<J>>>;

    fn replay((priority, cap): Self::Value, group: JobGroup<R, P>) -> Self::Out {
        group.job::<J>(priority).finish_member(cap)
    }
}

impl<D, S, Jobs: Store, A, R: Store, L: Limit, M, N: Store, G: Store>
    Replay<AppBuilder<Env<D, S, Jobs, A>, R>> for InlineGroup<L, M>
where
    M: Replay<JobGroup<Nil>, Out = JobGroup<N, G>>,
{
    type Out = AppBuilder<Env<D, S, G::AppendTo<Jobs>, A>, N::AppendTo<R>>;

    fn replay(
        (max, members): Self::Value,
        builder: AppBuilder<Env<D, S, Jobs, A>, R>,
    ) -> Self::Out {
        builder
            .with_proof::<(N, G, (), Nil)>()
            .concurrency::<L>(max, |group| M::replay(members, group))
    }
}

impl AppPlan {
    #[doc(hidden)]
    pub fn plan(self) -> Self {
        self
    }
}

impl<S: Step, const CAP: bool, P, Req: Store> AppPlan<S, CAP>
where
    Self: Lower<P = P, Req = Req>,
{
    /// Replay registrations into the low-level builder, closing any pending job slot.
    pub fn into_builder<I>(self) -> AppBuilder<P, Req, I> {
        self.lower().with_proof()
    }

    pub fn debug_fallback_dir<I>(&self) -> Option<&std::path::Path>
    where
        P: Satisfies<Req, I>,
    {
        self.app.debug_fallback_dir()
    }

    #[doc(hidden)]
    pub fn domain<I, Q, N: Store, J, End>(
        self,
        name: &'static str,
        install: impl FnOnce(AppBuilder<P, Req, I>) -> AppBuilder<Q, N, J, End>,
    ) -> AppBuilder<Q, N, J> {
        self.into_builder().domain(name, install)
    }

    pub fn housekeeping<I>(self, setting: crate::Housekeeping) -> AppBuilder<P, Req, I> {
        self.into_builder().housekeeping(setting)
    }

    /// Check all accumulated inputs while leaving the route tree opaque.
    pub fn routes_unchecked_with<T: crate::RouteTree + 'static, I>(
        self,
        make: impl FnOnce(&Boot<'_>) -> Result<T> + 'static,
    ) -> App
    where
        P: Satisfies<Full<Req>, I>,
    {
        self.lower().finish::<T, Full<Req>, I>(make, true)
    }

    /// Infer route requirements from the typed mounts after lowering the plan.
    pub fn bind_routes<R, N, I, J>(self, bind: impl FnOnce(R) -> RouteSet<N> + 'static) -> App
    where
        R: Default + 'static,
        N: MountNeeds + 'static,
        P: Satisfies<Full<Req>, I>,
        P: Satisfies<TagNeeds<N, R>, J>,
    {
        self.lower().finish_bindings::<R, N, I, J>(bind)
    }

    /// Build a checked route tree using boot-time state.
    pub fn routes_typed_with<R, I>(self, make: impl FnOnce(&Boot<'_>) -> Result<R> + 'static) -> App
    where
        R: TypedRouteTree + 'static,
        P: Satisfies<WithRoutes<Req, R>, I>,
    {
        self.lower().routes_typed_with::<R, I>(make)
    }
}

/// Check application and route inputs and construct the tree from `R::default()`.
/// Infer the dependency proof at the route call, keeping it off the plan.
pub trait PlanRoutes<I>: Lower + Sized {
    fn routes<R>(self) -> App
    where
        R: TypedRouteTree + Default + 'static,
        Self::P: Satisfies<WithRoutes<Self::Req, R>, I>,
    {
        self.lower().routes_typed_with::<R, I>(|_| Ok(R::default()))
    }
}

impl<S: Step, I, const CAN_CAP: bool> PlanRoutes<I> for AppPlan<S, CAN_CAP> where Self: Lower {}
