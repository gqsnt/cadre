//! Type-level dependency lists. Each lookup has its own inferred position,
//! so declarations can appear in any order and consumers can reuse a key.

use std::{any::type_name, marker::PhantomData};

#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq)]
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

/// Builder state grows by one page per sixteen registrations. Each requirement
/// entry holds one owner's small tagged list, including empty lists.
#[doc(hidden)]
pub struct Page<Entries, Older>(PhantomData<(Entries, Older)>);

#[doc(hidden)]
pub trait Store {
    type Push<X>: Store;
    type AppendTo<Base: Store>: Store;
}
impl Store for Nil {
    type Push<X> = Page<(X,), Nil>;
    type AppendTo<Base: Store> = Base;
}

#[doc(hidden)]
pub struct At<const INDEX: usize>;

macro_rules! pages {
    ([$($entry:tt)+] $next:tt $($rest:tt)*) => {
        pages!(@page [$($entry)+] partial);
        pages!([$($entry)+ $next] $($rest)*);
    };
    ([$($entry:tt)+]) => {
        pages!(@page [$($entry)+] full);
    };
    (@push partial $($key:ident)+) => { Page<($($key,)* X,), T> };
    (@push full $($key:ident)+) => { Page<(X,), Self> };

    // Fold one group page at a time onto the builder's existing store.
    (@append $base:ty;) => { $base };
    (@append $base:ty; $head:ident $($rest:ident)*) => {
        pages!(@append <$base as Store>::Push<$head>; $($rest)*)
    };

    // A singleton must preserve even an opaque M::Needs exactly. For multiple
    // mounts, flatten only when the join is bounded by the page width.
    (@needs $head:ident) => { $head };
    (@needs $head:ident $($rest:ident)+) => {
        pages!(@select [pages!(@join $head $($rest)+)] $head $($rest)+)
    };
    (@select [$flat:ty]) => { $flat };
    (@select [$flat:ty] $head:ident $($rest:ident)*) => {
        <$head as List>::IfSimpleMount<pages!(@select [$flat] $($rest)*), Self>
    };

    (@join $head:ident) => { $head };
    (@join $head:ident $($rest:ident)+) => {
        <$head as List>::Join<pages!(@join $($rest)+)>
    };

    (@page [$(($key:ident, $proof:ident, $index:literal))+] $state:ident) => {
        impl<T: Store, $($key),*> Store for Page<($($key,)*), T> {
            type Push<X> = pages!(@push $state $($key)+);
            type AppendTo<Base: Store> = pages!(@append T::AppendTo<Base>; $($key)+);
        }

        // Each entry is one mount's list (possibly another paged set).
        impl<T: List, $($key: List),*> List for Page<($($key,)*), T> {
            type Tagged<Owner> = Page<($($key::Tagged<Owner>,)*), T::Tagged<Owner>>;
            type Join<U: List> = Page<(Self, U), Nil>;
            type IfEmpty<Empty: List, Other: List> = Other;
            type IfSimpleMount<Flat: List, Grouped: List> = Grouped;
        }

        impl<$($key: List),*> MountNeeds for Page<($($key,)*), Nil> {
            type Needs = pages!(@needs $($key)+);
        }

        impl<P: List, T, W, $($key, $proof),*>
            Covers<Page<($($key,)*), T>, Page<($($proof,)*), W>> for P
        where
            P: Covers<T, W> $(+ Covers<$key, $proof>)*,
        {}

        pages!(@lookup [$($key),+] $(($key, $index))*);
        impl<Dbs, Svcs, Jobs, Auths, T, W, $($key, $proof),*>
            Has<Page<($($key,)*), T>, Page<($($proof,)*), W>>
            for Env<Dbs, Svcs, Jobs, Auths>
        where
            Self: Has<T, W> $(+ Has<$key, $proof>)*,
        {
            fn visit_need(visit: &mut DependencyVisitor<'_>) {
                <Self as Has<T, W>>::visit_need(visit);
                $(<Self as Has<$key, $proof>>::visit_need(visit);)*
            }
        }
    };
    (@lookup $keys:tt $(($key:ident, $index:literal))*) => {
        $(pages!(@slot $keys $key $index);)*
    };
    (@slot [$($all:ident),+] $key:ident $index:literal) => {
        impl<T, Owner, $($all),*> Has<Need<$key, Owner>, At<$index>>
            for Page<($($all,)*), T> {}
    };
}

// Each triple names an entry, its proof and its zero-based slot.
pages! {
    [(A, IA, 0)] (B, IB, 1) (C, IC, 2) (D, ID, 3)
    (E, IE, 4) (F, IF, 5) (G, IG, 6) (H, IH, 7)
    (J, IJ, 8) (K, IK, 9) (L, IL, 10) (M, IM, 11)
    (N, IN, 12) (O, IO, 13) (Q, IQ, 14) (R, IR, 15)
}

// A hit matches the slot directly. A miss can only advance to the older page.
// At the end, report the key and owner without printing the entire store.
impl<K, Owner, Entries, T, I> Has<Need<K, Owner>, There<I>> for Page<Entries, T> where
    T: Has<Need<K, Owner>, I>
{
}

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

impl<D, Owner, I> Has<Need<DbKey<D>, Owner>, I> for Nil where D: RegisteredDb<Nil, Owner, I> {}

impl<Dbs, Svcs, Jobs, Auths, D, Owner, I> Has<Need<DbKey<D>, Owner>, I>
    for Env<Dbs, Svcs, Jobs, Auths>
where
    Dbs: Has<Need<DbKey<D>, Owner>, I>,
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
    note = "register it with .service::<{Self}>() or .provide(...) or Service<{Self}> in .register"
)]
pub trait RegisteredSvc<Svcs, Owner, I> {}
#[diagnostic::do_not_recommend]
impl<S, Svcs: Contains<S, I>, Owner, I> RegisteredSvc<Svcs, Owner, I> for S {}

impl<S, Owner, I> Has<Need<SvcKey<S>, Owner>, I> for Nil where S: RegisteredSvc<Nil, Owner, I> {}

impl<Dbs, Svcs, Jobs, Auths, S, Owner, I> Has<Need<SvcKey<S>, Owner>, I>
    for Env<Dbs, Svcs, Jobs, Auths>
where
    Svcs: Has<Need<SvcKey<S>, Owner>, I>,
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
    note = "register it with .job::<{Self}>() or inside .concurrency::<_>(...) or Job<{Self}> in .register"
)]
pub trait RegisteredJob<Jobs, Owner, I> {}
#[diagnostic::do_not_recommend]
impl<J, Jobs: Contains<J, I>, Owner, I> RegisteredJob<Jobs, Owner, I> for J {}

impl<J, Owner, I> Has<Need<JobKey<J>, Owner>, I> for Nil where J: RegisteredJob<Nil, Owner, I> {}

impl<Dbs, Svcs, Jobs, Auths, J, Owner, I> Has<Need<JobKey<J>, Owner>, I>
    for Env<Dbs, Svcs, Jobs, Auths>
where
    Jobs: Has<Need<JobKey<J>, Owner>, I>,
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

impl<B, Owner, I> Has<Need<AuthKey<B>, Owner>, I> for Nil where B: RegisteredAuth<Nil, Owner, I> {}

impl<Dbs, Svcs, Jobs, Auths, B, Owner, I> Has<Need<AuthKey<B>, Owner>, I>
    for Env<Dbs, Svcs, Jobs, Auths>
where
    Auths: Has<Need<AuthKey<B>, Owner>, I>,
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

// Keep the entire builder walk under Has so rustc collapses intermediate
// pages and individual inputs into a single chain of redundant obligations.
impl<Dbs, Svcs, Jobs, Auths> Has<Nil, Nil> for Env<Dbs, Svcs, Jobs, Auths> {}
impl<Dbs, Svcs, Jobs, Auths, K, T, I, J> Has<Cons<K, T>, Cons<I, J>> for Env<Dbs, Svcs, Jobs, Auths>
where
    Self: Has<K, I> + Has<T, J>,
{
    fn visit_need(visit: &mut DependencyVisitor<'_>) {
        <Self as Has<K, I>>::visit_need(visit);
        <Self as Has<T, J>>::visit_need(visit);
    }
}

impl<P, E, T, I> Satisfies<Page<E, T>, I> for P
where
    P: Has<Page<E, T>, I>,
{
    fn visit_needs(visit: &mut DependencyVisitor<'_>) {
        P::visit_need(visit);
    }
}

pub trait List {
    type Tagged<Owner>: List;
    type Join<T: List>: List;
    #[doc(hidden)]
    type IfEmpty<Empty: List, Other: List>: List;
    #[doc(hidden)]
    type IfSimpleMount<Flat: List, Grouped: List>: List;
}
impl List for Nil {
    type Tagged<Owner> = Nil;
    type Join<T: List> = T;
    type IfEmpty<Empty: List, Other: List> = Empty;
    type IfSimpleMount<Flat: List, Grouped: List> = Flat;
}
impl<H, T: List> List for Cons<H, T> {
    type Tagged<Owner> = Cons<Need<H, Owner>, T::Tagged<Owner>>;
    type Join<U: List> = Cons<H, T::Join<U>>;
    type IfEmpty<Empty: List, Other: List> = Other;
    type IfSimpleMount<Flat: List, Grouped: List> = T::IfEmpty<Flat, Grouped>;
}
/// Preserve flat declarations for simple single-page sets and keep larger
/// proofs grouped when mounting a set in another checked tree.
#[doc(hidden)]
pub trait MountNeeds: List {
    type Needs: List;
}
impl MountNeeds for Nil {
    type Needs = Nil;
}
impl<E, F, T> MountNeeds for Page<E, Page<F, T>>
where
    Self: List,
{
    type Needs = Self;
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
    note = "add `Db<{Self}>` to `type Needs = RouteNeeds<(...)>`"
)]
pub trait DeclaredDb<Declared, I> {}
#[diagnostic::do_not_recommend]
impl<D, Declared: Contains<DbKey<D>, I>, I> DeclaredDb<Declared, I> for D {}

impl<Declared: List, D, I> DeclaresKey<DbKey<D>, I> for Declared where D: DeclaredDb<Declared, I> {}

#[diagnostic::on_unimplemented(
    message = "service `{Self}` is used by this route but not declared in `type Needs`",
    note = "add `Service<{Self}>` to `type Needs = RouteNeeds<(...)>`"
)]
pub trait DeclaredSvc<Declared, I> {}
#[diagnostic::do_not_recommend]
impl<S, Declared: Contains<SvcKey<S>, I>, I> DeclaredSvc<Declared, I> for S {}

impl<Declared: List, S, I> DeclaresKey<SvcKey<S>, I> for Declared where S: DeclaredSvc<Declared, I> {}

#[diagnostic::on_unimplemented(
    message = "job `{Self}` is used by this route but not declared in `type Needs`",
    note = "add `Job<{Self}>` to `type Needs = RouteNeeds<(...)>`"
)]
pub trait DeclaredJob<Declared, I> {}
#[diagnostic::do_not_recommend]
impl<J, Declared: Contains<JobKey<J>, I>, I> DeclaredJob<Declared, I> for J {}

impl<Declared: List, J, I> DeclaresKey<JobKey<J>, I> for Declared where J: DeclaredJob<Declared, I> {}

#[diagnostic::on_unimplemented(
    message = "auth backend `{Self}` is used by this route but not declared in `type Needs`",
    note = "add `Auth<{Self}>` to `type Needs = RouteNeeds<(...)>`"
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
