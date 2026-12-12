//! Type-level dependency lists. Each lookup has its own inferred position,
//! so declarations can appear in any order and consumers can reuse a key.

use std::{any::type_name, marker::PhantomData};

#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyKind {
    Database,
    Service,
    Auth,
    Enqueue,
}

#[doc(hidden)]
pub type DependencyVisitor<'a> = dyn FnMut(&'static str, DependencyKind, &'static str) + 'a;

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
pub trait Has<K, I> {
    #[doc(hidden)]
    fn visit_need(_: &mut DependencyVisitor<'_>) {}
}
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
    fn visit_need(visit: &mut DependencyVisitor<'_>) {
        visit(
            type_name::<Owner>(),
            DependencyKind::Database,
            type_name::<D>(),
        );
    }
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
    fn visit_need(visit: &mut DependencyVisitor<'_>) {
        visit(
            type_name::<Owner>(),
            DependencyKind::Service,
            type_name::<S>(),
        );
    }
}

#[diagnostic::on_unimplemented(
    message = "unregistered job `{Self}` required by `{Owner}`",
    note = "register it with .job::<{Self}>() or inside .concurrency::<_>(...) before finalizing routes"
)]
pub trait RegisteredJob<Jobs, Owner, I> {}
#[diagnostic::do_not_recommend]
impl<J, Jobs: Contains<J, I>, Owner, I> RegisteredJob<Jobs, Owner, I> for J {}

impl<Dbs, Svcs, Jobs, Auths, J, Owner, I> Has<Need<JobKey<J>, Owner>, I>
    for Env<Dbs, Svcs, Jobs, Auths>
where
    J: RegisteredJob<Jobs, Owner, I>,
{
    fn visit_need(visit: &mut DependencyVisitor<'_>) {
        visit(
            type_name::<Owner>(),
            DependencyKind::Enqueue,
            type_name::<J>(),
        );
    }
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
    fn visit_need(visit: &mut DependencyVisitor<'_>) {
        visit(type_name::<Owner>(), DependencyKind::Auth, type_name::<B>());
    }
}

pub trait Satisfies<Req, I> {
    #[doc(hidden)]
    fn visit_needs(_: &mut DependencyVisitor<'_>) {}
}
impl<P> Satisfies<Nil, Nil> for P {}
impl<P, K, T, I, J> Satisfies<Cons<K, T>, Cons<I, J>> for P
where
    P: Has<K, I> + Satisfies<T, J>,
{
    fn visit_needs(visit: &mut DependencyVisitor<'_>) {
        <P as Has<K, I>>::visit_need(visit);
        <P as Satisfies<T, J>>::visit_needs(visit);
    }
}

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

/// Check a route dependency against the tree's declared keys, reporting the inner type.
pub trait DeclaresKey<K, I> {}

#[diagnostic::on_unimplemented(
    message = "database `{Self}` is used by this route but not declared in `type Needs`",
    note = "add `Conn<{Self}>` to `type Needs = RouteNeeds<(...)>`"
)]
pub trait DeclaredDb<Declared, I> {}
#[diagnostic::do_not_recommend]
impl<D, Declared: Contains<DbKey<D>, I>, I> DeclaredDb<Declared, I> for D {}

impl<Declared: List, D, I> DeclaresKey<DbKey<D>, I> for Declared where D: DeclaredDb<Declared, I> {}

#[diagnostic::on_unimplemented(
    message = "service `{Self}` is used by this route but not declared in `type Needs`",
    note = "add `Svc<{Self}>` to `type Needs = RouteNeeds<(...)>`"
)]
pub trait DeclaredSvc<Declared, I> {}
#[diagnostic::do_not_recommend]
impl<S, Declared: Contains<SvcKey<S>, I>, I> DeclaredSvc<Declared, I> for S {}

impl<Declared: List, S, I> DeclaresKey<SvcKey<S>, I> for Declared where S: DeclaredSvc<Declared, I> {}

#[diagnostic::on_unimplemented(
    message = "job `{Self}` is used by this route but not declared in `type Needs`",
    note = "add `Enqueue<{Self}>` to `type Needs = RouteNeeds<(...)>`"
)]
pub trait DeclaredJob<Declared, I> {}
#[diagnostic::do_not_recommend]
impl<J, Declared: Contains<JobKey<J>, I>, I> DeclaredJob<Declared, I> for J {}

impl<Declared: List, J, I> DeclaresKey<JobKey<J>, I> for Declared where J: DeclaredJob<Declared, I> {}

#[diagnostic::on_unimplemented(
    message = "auth backend `{Self}` is used by this route but not declared in `type Needs`",
    note = "add `AuthCx<{Self}>` to `type Needs = RouteNeeds<(...)>`"
)]
pub trait DeclaredAuth<Declared, I> {}
#[diagnostic::do_not_recommend]
impl<B, Declared: Contains<AuthKey<B>, I>, I> DeclaredAuth<Declared, I> for B {}

impl<Declared: List, B, I> DeclaresKey<AuthKey<B>, I> for Declared where B: DeclaredAuth<Declared, I>
{}

/// Every dependency of a mounted handler or subtree is declared by the route tree.
pub trait Covers<Req, I> {}
impl<P: List> Covers<Nil, Nil> for P {}
impl<P: List, K, T, I, J> Covers<Cons<K, T>, Cons<I, J>> for P where
    P: DeclaresKey<K, I> + Covers<T, J>
{
}
