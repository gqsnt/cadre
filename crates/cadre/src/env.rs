//! Type-level dependency lists. Each lookup has its own inferred position,
//! so declarations can appear in any order and consumers can reuse a key.
//!
//! ```
//! use cadre::prelude::*;
//! fn wired<J: define::Job<Inputs = Service<String>>, L: Limit, R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static>(schema: Schema) -> App {
//!     cadre::app!().database::<PrimaryDb>(schema)
//!         .concurrency::<L>(2, |g| g.job::<J>(Priority::High))
//!         .provide(String::new())
//!         .routes::<R>()
//! }
//! ```
//!
//! ```compile_fail,E0277
//! use cadre::prelude::*;
//! #[derive(Clone)]
//! struct Client;
//! impl define::Service for Client {
//!     type Inputs = Service<String>;
//!     fn boot(_: Self::Inputs) -> Result<Self> { Ok(Self) }
//! }
//! fn missing<R: RouteTree + 'static>(schema: Schema, routes: R) {
//!     let _ = cadre::app!().database::<PrimaryDb>(schema).service::<Client>().routes_unchecked_with(move |_| Ok(routes));
//! }
//! ```
//!
//! ```compile_fail,E0277
//! use cadre::prelude::*;
//! #[derive(Clone)]
//! struct Client;
//! impl define::Service for Client {
//!     type Inputs = Db;
//!     fn boot(_: Self::Inputs) -> Result<Self> { Ok(Self) }
//! }
//! fn missing<R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static>() {
//!     let _ = cadre::app!().service::<Client>().routes::<R>();
//! }
//! ```
//!
//! A standalone job still needs its inputs, even when the routes need nothing.
//!
//! ```compile_fail,E0277
//! use cadre::prelude::*;
//! fn standalone<J: define::Job<Inputs = Service<String>>, R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static>(schema: Schema) {
//!     let _ = cadre::app!().database::<PrimaryDb>(schema).job::<J>().routes::<R>();
//! }
//! ```
//!
//! ```compile_fail,E0277
//! use cadre::prelude::*;
//! fn invalid<B: cadre::AuthBackend>() {
//!     fn routine_inputs<I: RoutineInputs>() {}
//!     routine_inputs::<((), Delegated<B>)>();
//! }
//! ```
//!
//! ```compile_fail,E0277
//! use cadre::prelude::*;
//! fn missing<J: define::Job<Inputs = Service<String>>, L: Limit, R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static>(schema: Schema) {
//!     let _ = cadre::app!().database::<PrimaryDb>(schema).concurrency::<L>(2, |g| g.job::<J>(Priority::High)).routes::<R>();
//! }
//! ```
use crate::{AppClock, Config, ConfigSection, Db, Delegated, Service};
pub use cadre_core::env::*;

/// Proof-only requirement for a full app. The default visitor adds no graph edge.
#[doc(hidden)]
pub struct ImplicitPrimary;

impl<D, S, J, A, I> Has<ImplicitPrimary, I> for Env<D, S, J, A> where
    Self: Has<Cons<Need<DbKey<crate::PrimaryDb>, crate::App>, Nil>, I>
{
}

// Check declared inputs first so explicit dependencies retain their owner.
pub(crate) type Full<R> = Page<(R, ImplicitPrimary), Nil>;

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
impl<C: ConfigSection> InputNeeds for Config<C> {
    type Needs = Nil;
}
impl<C: ConfigSection> InputNeeds for Option<Config<C>> {
    type Needs = Nil;
}
impl<S: Clone + Send + Sync + 'static> InputNeeds for Service<S> {
    type Needs = crate::RouteNeeds<Self>;
}
impl<D: crate::Database> InputNeeds for Db<D> {
    type Needs = crate::RouteNeeds<Self>;
}
impl<J: crate::define::Job> InputNeeds for crate::Job<J> {
    type Needs = crate::RouteNeeds<Self>;
}
impl<B: crate::AuthBackend> InputNeeds for Delegated<B> {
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
