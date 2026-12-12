//! Experimental named fragments of typed application registrations.

use std::{any::type_name, marker::PhantomData};

use super::{AppBuilder, JobGroup, WithGroupJob, WithInputs, WithJob, WithService};
use crate::{
    Job, Limit, Priority, Routine, Service,
    env::{Env, InputNeeds, JobKey, Nil, Store},
};

/// A named fragment whose registrations are applied in tuple order.
pub trait Module {
    /// A registration or a tuple of registrations. Tuples can be nested.
    type Registrations;
}

pub struct ServiceOf<S>(PhantomData<S>);
pub struct JobOf<J>(PhantomData<J>);
pub struct RoutineOf<T>(PhantomData<T>);
pub struct Concurrency<L, const MAX: usize, Members>(PhantomData<(L, Members)>);
pub struct High<J>(PhantomData<J>);
pub struct Normal<J>(PhantomData<J>);
pub struct Low<J>(PhantomData<J>);

/// Set an explicit cap on one standalone or grouped job. A cap of zero pauses that job.
pub struct Capped<Member, const MAX: usize>(PhantomData<Member>);

// Keep the application machinery unnameable downstream. Only Cadre's
// registrations can advance a builder or contribute a dependency proof.
mod sealed {
    use std::marker::PhantomData;

    pub trait Apply<B> {
        type Out;
        fn apply(builder: B) -> Self::Out;
    }

    pub struct Domain<M>(PhantomData<M>);
}

use sealed::{Apply, Domain};

impl<P, R: Store, I, Slot> AppBuilder<P, R, I, Slot> {
    /// Install a named module, closing any pending standalone job slot.
    #[doc(hidden)]
    pub fn module<M: Module>(self) -> <Domain<M> as Apply<Self>>::Out
    where
        Domain<M>: Apply<Self>,
    {
        Domain::<M>::apply(self)
    }
}

impl<M, P, R, I, Slot, Q, N, J, End> Apply<AppBuilder<P, R, I, Slot>> for Domain<M>
where
    M: Module,
    R: Store,
    N: Store,
    M::Registrations: Apply<AppBuilder<P, R, I>, Out = AppBuilder<Q, N, J, End>>,
{
    type Out = AppBuilder<Q, N, J>;

    fn apply(builder: AppBuilder<P, R, I, Slot>) -> Self::Out {
        let name = type_name::<M>();
        let label = if name.contains('<') {
            name
        } else {
            name.rsplit("::").next().unwrap_or(name)
        };
        builder.domain(label, M::Registrations::apply)
    }
}

impl<B> Apply<B> for () {
    type Out = B;

    fn apply(builder: B) -> B {
        builder
    }
}

macro_rules! tuple_registrations {
    () => {};
    ($head:ident $(, $tail:ident)*) => {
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

impl<Dbs: Store, Svcs: Store, Jobs: Store, Auths: Store, R: Store, I, Slot, S>
    Apply<AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>> for ServiceOf<S>
where
    S: Service,
    S::Inputs: InputNeeds,
{
    type Out = WithService<Dbs, Svcs, Jobs, Auths, R, I, S>;

    fn apply(builder: AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>) -> Self::Out {
        builder.service::<S>()
    }
}

impl<Dbs: Store, Svcs: Store, Jobs: Store, Auths: Store, R: Store, I, Slot, J>
    Apply<AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>> for JobOf<J>
where
    J: Job,
    J::Inputs: InputNeeds,
{
    type Out = WithJob<Dbs, Svcs, Jobs, Auths, R, I, J>;

    fn apply(builder: AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>) -> Self::Out {
        builder.job::<J>()
    }
}

impl<Dbs: Store, Svcs: Store, Jobs: Store, Auths: Store, R: Store, I, Slot, J, const MAX: usize>
    Apply<AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>> for Capped<JobOf<J>, MAX>
where
    J: Job,
    J::Inputs: InputNeeds,
{
    type Out =
        AppBuilder<Env<Dbs, Svcs, Jobs::Push<JobKey<J>>, Auths>, WithInputs<R, J::Inputs, J>, I>;

    fn apply(builder: AppBuilder<Env<Dbs, Svcs, Jobs, Auths>, R, I, Slot>) -> Self::Out {
        builder.job::<J>().max_concurrent(MAX)
    }
}

impl<P, R: Store, I, Slot, T> Apply<AppBuilder<P, R, I, Slot>> for RoutineOf<T>
where
    T: Routine,
    T::Inputs: InputNeeds,
{
    type Out = AppBuilder<P, WithInputs<R, T::Inputs, T>, I>;

    fn apply(builder: AppBuilder<P, R, I, Slot>) -> Self::Out {
        builder.routine::<T>()
    }
}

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
        // The group fixes its own stores and slot. The incoming proof is
        // reserved for the remaining inline groups and route finalization.
        AppBuilder {
            app: builder.app,
            slot: builder.slot,
            state: PhantomData::<(Env<Dbs, Svcs, Jobs, Auths>, R, (N, G, End, I))>,
        }
        .concurrency::<L>(MAX, Members::apply)
    }
}

macro_rules! group_member {
    ($member:ident) => {
        impl<R: Store, P: Store, Slot, J> Apply<JobGroup<R, P, Slot>> for $member<J>
        where
            J: Job,
            J::Inputs: InputNeeds,
        {
            type Out = WithGroupJob<R, P, J>;

            fn apply(group: JobGroup<R, P, Slot>) -> Self::Out {
                group.job::<J>(Priority::$member)
            }
        }

        impl<R: Store, P: Store, Slot, J, const MAX: usize> Apply<JobGroup<R, P, Slot>>
            for Capped<$member<J>, MAX>
        where
            J: Job,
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
