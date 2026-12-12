//! Type-level dependency lists. Each lookup has its own inferred position,
//! so declarations can appear in any order and consumers can reuse a key.

use std::marker::PhantomData;

pub struct Nil;
pub struct Cons<H, T>(PhantomData<(H, T)>);
pub struct Here;
pub struct There<I>(PhantomData<I>);
pub struct DbKey<D>(PhantomData<D>);
pub struct SvcKey<S>(PhantomData<S>);
pub struct JobKey<J>(PhantomData<J>);
pub struct AuthKey<B>(PhantomData<B>);

#[diagnostic::on_unimplemented(
    message = "missing application dependency `{K}`",
    note = "declare the required database, service, job or authentication backend before finalizing routes"
)]
pub trait Has<K, I> {}
impl<K, T> Has<K, Here> for Cons<K, T> {}
impl<K, H, T: Has<K, I>, I> Has<K, There<I>> for Cons<H, T> {}

/// Raw registrations, partitioned by dependency category.
pub struct Env<Dbs = Nil, Svcs = Nil, Jobs = Nil, Auths = Nil>(
    PhantomData<(Dbs, Svcs, Jobs, Auths)>,
);
/// A dependency key paired with the declaration that requires it.
pub struct Need<K, Owner>(PhantomData<(K, Owner)>);

trait Contains<K, I> {}
impl<K, T> Contains<K, Here> for Cons<K, T> {}
impl<K, H, T: Contains<K, I>, I> Contains<K, There<I>> for Cons<H, T> {}

#[diagnostic::on_unimplemented(
    message = "missing database `{Self}` required by `{Owner}`",
    note = "register it with .database::<{Self}>(...) before finalizing routes"
)]
pub trait RegisteredDb<Dbs, Owner, I> {}
#[diagnostic::do_not_recommend]
impl<D, Dbs: Contains<D, I>, Owner, I> RegisteredDb<Dbs, Owner, I> for D {}

impl<Dbs, Svcs, Jobs, Auths, D, Owner, I> Has<Need<DbKey<D>, Owner>, I>
    for Env<Dbs, Svcs, Jobs, Auths>
where
    D: RegisteredDb<Dbs, Owner, I>,
{
}

#[diagnostic::on_unimplemented(
    message = "missing service `{Self}` required by `{Owner}`",
    note = "register it with .service::<{Self}>() or .provide(...) before finalizing routes"
)]
pub trait RegisteredSvc<Svcs, Owner, I> {}
#[diagnostic::do_not_recommend]
impl<S, Svcs: Contains<S, I>, Owner, I> RegisteredSvc<Svcs, Owner, I> for S {}

impl<Dbs, Svcs, Jobs, Auths, S, Owner, I> Has<Need<SvcKey<S>, Owner>, I>
    for Env<Dbs, Svcs, Jobs, Auths>
where
    S: RegisteredSvc<Svcs, Owner, I>,
{
}

#[diagnostic::on_unimplemented(
    message = "unregistered job `{Self}` required by `{Owner}`",
    note = "register it with .job::<{Self}>() or inside .share::<_>(...) before finalizing routes"
)]
pub trait RegisteredJob<Jobs, Owner, I> {}
#[diagnostic::do_not_recommend]
impl<J, Jobs: Contains<J, I>, Owner, I> RegisteredJob<Jobs, Owner, I> for J {}

impl<Dbs, Svcs, Jobs, Auths, J, Owner, I> Has<Need<JobKey<J>, Owner>, I>
    for Env<Dbs, Svcs, Jobs, Auths>
where
    J: RegisteredJob<Jobs, Owner, I>,
{
}

#[diagnostic::on_unimplemented(
    message = "missing auth backend `{Self}` required by `{Owner}`",
    note = "register it with .auth_managed::<...>() before finalizing routes"
)]
pub trait RegisteredAuth<Auths, Owner, I> {}
#[diagnostic::do_not_recommend]
impl<B, Auths: Contains<B, I>, Owner, I> RegisteredAuth<Auths, Owner, I> for B {}

impl<Dbs, Svcs, Jobs, Auths, B, Owner, I> Has<Need<AuthKey<B>, Owner>, I>
    for Env<Dbs, Svcs, Jobs, Auths>
where
    B: RegisteredAuth<Auths, Owner, I>,
{
}

pub trait Satisfies<Req, I> {}
impl<P> Satisfies<Nil, Nil> for P {}
impl<P, K, T, I, J> Satisfies<Cons<K, T>, Cons<I, J>> for P where P: Has<K, I> + Satisfies<T, J> {}

pub trait List {
    type Tagged<Owner>: List;
    type Join<T: List>: List;
}
impl List for Nil {
    type Tagged<Owner> = Nil;
    type Join<T: List> = T;
}
impl<H, T: List> List for Cons<H, T> {
    type Tagged<Owner> = Cons<Need<H, Owner>, T::Tagged<Owner>>;
    type Join<U: List> = Cons<H, T::Join<U>>;
}
pub type TagNeeds<L, Owner> = <L as List>::Tagged<Owner>;

pub trait Append<T: List> {
    type Output: List;
}
impl<L: List, T: List> Append<T> for L {
    type Output = L::Join<T>;
}
pub type Concat<L, T> = <L as Append<T>>::Output;
