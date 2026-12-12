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
