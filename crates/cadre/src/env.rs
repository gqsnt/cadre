//! Type-level dependency lists. Each lookup has its own inferred position,
//! so declarations can appear in any order and consumers can reuse a key.
//!
//! ```
//! use cadre::prelude::*;
//! fn wired<J: Job<Inputs = Shared<String>>, L: Limit, R: RouteTree + Default + 'static>() -> App {
//!     cadre::app!()
//!         .share::<L>(2, |g| g.job::<J>(Priority::High))
//!         .provide(String::new())
//!         .routes::<R>()
//! }
//! ```
//!
//! ```compile_fail
//! use cadre::prelude::*;
//! #[derive(Clone)]
//! struct Client;
//! impl Service for Client {
//!     type Inputs = Shared<String>;
//!     fn boot(_: String) -> Result<Self> { Ok(Self) }
//! }
//! fn missing<R: RouteTree + 'static>(routes: R) {
//!     let _ = cadre::app!().service::<Client>().routes_with(move |_| Ok(routes));
//! }
//! ```
//!
//! ```compile_fail
//! use cadre::prelude::*;
//! #[derive(Clone)]
//! struct Client;
//! impl Service for Client {
//!     type Inputs = DatabaseInput<PrimaryDb>;
//!     fn boot(_: DatabaseHandle<PrimaryDb>) -> Result<Self> { Ok(Self) }
//! }
//! fn missing<R: RouteTree + Default + 'static>() {
//!     let _ = cadre::app!().service::<Client>().routes::<R>();
//! }
//! ```
//!
//! ```compile_fail
//! use cadre::prelude::*;
//! fn standalone<R: RouteTree + Default + 'static>() {
//!     let _ = cadre::app!().job::<cadre::PurgeExpiredFlash>(Priority::High).routes::<R>();
//! }
//! ```
//!
//! ```compile_fail
//! use cadre::prelude::*;
//! fn invalid<B: cadre::AuthBackend>() {
//!     fn routine_inputs<I: RoutineInputs>() {}
//!     routine_inputs::<((), Delegated<B>)>();
//! }
//! ```
//!
//! ```compile_fail
//! use cadre::prelude::*;
//! fn missing<J: Job<Inputs = Shared<String>>, L: Limit, R: RouteTree + Default + 'static>() {
//!     let _ = cadre::app!().share::<L>(2, |g| g.job::<J>(Priority::High)).routes::<R>();
//! }
//! ```
use crate::{AppClock, ConfigSection, DatabaseInput, Delegated, OptionalSection, Section, Shared};
use std::marker::PhantomData;

pub struct Nil;
pub struct Cons<H, T>(PhantomData<(H, T)>);
pub struct Here;
pub struct There<I>(PhantomData<I>);
pub struct DbKey<D>(PhantomData<D>);
pub struct SvcKey<S>(PhantomData<S>);
pub struct AuthKey<B>(PhantomData<B>);

#[diagnostic::on_unimplemented(
    message = "missing application dependency `{K}`",
    note = "declare the required database, service or authentication backend before finalizing routes"
)]
pub trait Has<K, I> {}
impl<K, T> Has<K, Here> for Cons<K, T> {}
impl<K, H, T: Has<K, I>, I> Has<K, There<I>> for Cons<H, T> {}

pub trait Satisfies<Req, I> {}
impl<P> Satisfies<Nil, Nil> for P {}
impl<P, K, T, I, J> Satisfies<Cons<K, T>, Cons<I, J>> for P where P: Has<K, I> + Satisfies<T, J> {}

pub trait List {
    type Join<T: List>: List;
}
impl List for Nil {
    type Join<T: List> = T;
}
impl<H, T: List> List for Cons<H, T> {
    type Join<U: List> = Cons<H, T::Join<U>>;
}
pub trait Append<T: List> {
    type Output: List;
}
impl<L: List, T: List> Append<T> for L {
    type Output = L::Join<T>;
}
pub type Concat<L, T> = <L as Append<T>>::Output;

/// Common mapping for service, HTTP, job and routine inputs. Custom input
/// implementations can opt in without changing their runtime traits.
pub trait InputNeeds {
    type Needs: List;
}
impl InputNeeds for () {
    type Needs = Nil;
}
impl InputNeeds for AppClock {
    type Needs = Nil;
}
impl<C: ConfigSection> InputNeeds for Section<C> {
    type Needs = Nil;
}
impl<C: ConfigSection> InputNeeds for OptionalSection<C> {
    type Needs = Nil;
}
impl<S> InputNeeds for Shared<S> {
    type Needs = Cons<SvcKey<S>, Nil>;
}
impl<D> InputNeeds for DatabaseInput<D> {
    type Needs = Cons<DbKey<D>, Nil>;
}
impl<B> InputNeeds for Delegated<B> {
    type Needs = Cons<AuthKey<B>, Nil>;
}

macro_rules! inputs {
    () => { Nil };
    ($first:ident $(,$rest:ident)*) => {Concat<$first::Needs,inputs!($($rest),*)>};
}
macro_rules! tuple {
    ($($t:ident),+) => {
        impl<$($t:InputNeeds),+> InputNeeds for ($($t,)+) {
            type Needs=inputs!($($t),+);
        }
    }
}
tuple!(A);
tuple!(A, B);
tuple!(A, B, C);
tuple!(A, B, C, D);
tuple!(A, B, C, D, E);
tuple!(A, B, C, D, E, F);
