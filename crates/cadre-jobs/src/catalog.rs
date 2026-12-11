//! Queue-owned declarations of the work an application can produce and consume.

use std::{
    any::{TypeId, type_name},
    marker::PhantomData,
};

use cadre_core::RequestId;
use cadre_data::{PrimaryDb, Tx};
use topcoat::{
    Error, Result,
    context::{Cx, try_context},
};

use crate::{Job, JobEnqueueOptions, JobId, JobRegistry, JobRegistryBuilder, Queue};

/// Places a nonempty tuple of jobs on a queue.
pub struct On<Q, Members>(PhantomData<fn() -> (Q, Members)>);

/// Selects framework purge jobs and their schedules.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Housekeeping {
    Enabled,
    Disabled,
}

/// Receives the queue and member declarations while registering a catalog.
#[doc(hidden)]
pub trait CatalogVisitor {
    fn queue<Q: Queue<Db = PrimaryDb>>(&mut self);
    fn job<Q: Queue<Db = PrimaryDb>, J: Job>(&mut self);
}

mod sealed {
    use super::*;

    pub struct At<const N: usize>;
    pub trait Members: 'static {
        fn register<Q: Queue<Db = PrimaryDb>>(
            registry: JobRegistryBuilder,
            visitor: &mut impl CatalogVisitor,
        ) -> JobRegistryBuilder;
    }
    pub trait Entry: 'static {
        type Queue: Queue<Db = PrimaryDb>;
        type Members: Members;
    }
    impl<Q: Queue<Db = PrimaryDb>, M: Members> Entry for On<Q, M> {
        type Queue = Q;
        type Members = M;
    }
    pub trait Declaration {
        fn register(
            registry: JobRegistryBuilder,
            visitor: &mut impl CatalogVisitor,
        ) -> JobRegistryBuilder;
    }
    pub trait HasQueue<Q, P> {}
    pub trait HasJob<J, P> {}

    pub trait HasMember<J, P> {}

    // For each slot, put its member in the impl head so the concrete job
    // determines both positions during trait inference.
    macro_rules! slots {
        ([$($before:ident,)*]; $i:literal $item:ident $(, $n:literal $after:ident)*) => {
            impl<$($before,)* $item, $($after,)*> HasMember<$item, At<$i>>
                for ($($before,)* $item, $($after,)*)
            {}
            impl<$($before,)* Q, M, $($after,)*> HasQueue<Q, At<$i>>
                for ($($before,)* On<Q, M>, $($after,)*)
            {}
            impl<$($before,)* Q, M, $($after,)* J, P> HasJob<J, (At<$i>, P)>
                for ($($before,)* On<Q, M>, $($after,)*)
                where M: HasMember<J, P>
            {}
            slots!([$($before,)* $item,]; $($n $after),*);
        };
        ($before:tt;) => {};
    }
    macro_rules! tuple {
        ($($n:literal $t:ident),+) => {
            slots!([]; $($n $t),+);
            impl<$($t: Job),+> Members for ($($t,)+) {
                fn register<Q: Queue<Db = PrimaryDb>>(registry: JobRegistryBuilder, visitor: &mut impl CatalogVisitor) -> JobRegistryBuilder {
                    $(visitor.job::<Q,$t>();
                      let registry = registry.register_on::<Q,$t>();)+
                    registry
                }
            }
            impl<$($t: Entry),+> Declaration for ($($t,)+) {
                fn register(registry: JobRegistryBuilder, visitor: &mut impl CatalogVisitor) -> JobRegistryBuilder {
                    $(visitor.queue::<$t::Queue>();
                      let registry = $t::Members::register::<$t::Queue>(registry, visitor);)+
                    registry
                }
            }
        };
    }
    tuple!(0 A);
    tuple!(0 A, 1 B);
    tuple!(0 A, 1 B, 2 C);
    tuple!(0 A, 1 B, 2 C, 3 D);
    tuple!(0 A, 1 B, 2 C, 3 D, 4 E);
    tuple!(0 A, 1 B, 2 C, 3 D, 4 E, 5 F);
}

/// A tuple of queue declarations, each with a nonempty tuple of jobs.
pub trait Catalog: sealed::Declaration + Send + Sync + 'static {}
impl<C: sealed::Declaration + Send + Sync + 'static> Catalog for C {}

#[diagnostic::on_unimplemented(message = "job `{J}` is missing from work catalog `{Self}`")]
pub trait ContainsJob<J: Job, Position>: Catalog + sealed::HasJob<J, Position> {}
impl<C: Catalog + sealed::HasJob<J, P>, J: Job, P> ContainsJob<J, P> for C {}

#[diagnostic::on_unimplemented(message = "queue `{Q}` is missing from work catalog `{Self}`")]
pub trait ContainsQueue<Q: Queue, Position>: Catalog + sealed::HasQueue<Q, Position> {}
impl<C: Catalog + sealed::HasQueue<Q, P>, Q: Queue, P> ContainsQueue<Q, P> for C {}

impl JobRegistryBuilder {
    #[doc(hidden)]
    pub fn register_catalog<C: Catalog>(self, visitor: &mut impl CatalogVisitor) -> Self {
        let mut registry = C::register(self, visitor);
        registry.catalogs.insert(TypeId::of::<C>());
        registry
    }
}

/// A producer for a catalog installed on this runtime.
///
/// A job omitted from the catalog cannot be enqueued.
///
/// ```compile_fail,E0277
/// use cadre_data::{PrimaryDb, Tx};
/// use cadre_jobs::{DefaultQueue, Jobs, On, PurgeExpiredFlash, PurgeExpiredIdempotency};
/// type Work = (On<DefaultQueue, (PurgeExpiredFlash,)>,);
/// async fn enqueue(jobs: Jobs<Work>, tx: &mut Tx<'_, PrimaryDb>) {
///     jobs.enqueue_in(tx, PurgeExpiredIdempotency, Default::default()).await.unwrap();
/// }
/// ```
///
/// Catalog producers require a primary transaction.
///
/// ```compile_fail,E0308
/// use cadre_data::{Database, Tx};
/// use cadre_jobs::{DefaultQueue, Jobs, On, PurgeExpiredFlash};
/// struct SecondaryDb;
/// impl Database for SecondaryDb { const NAME: &'static str = "secondary"; }
/// type Work = (On<DefaultQueue, (PurgeExpiredFlash,)>,);
/// async fn enqueue(jobs: Jobs<Work>, tx: &mut Tx<'_, SecondaryDb>) {
///     jobs.enqueue_in(tx, PurgeExpiredFlash, Default::default()).await.unwrap();
/// }
/// ```
pub struct Jobs<C: Catalog> {
    registry: JobRegistry,
    request_id: Option<String>,
    marker: PhantomData<fn() -> C>,
}

impl JobRegistry {
    pub fn jobs_for<C: Catalog>(&self) -> Result<Jobs<C>> {
        if !self.has_catalog::<C>() {
            return Err(Error::msg(format!(
                "work catalog `{}` is not installed",
                type_name::<C>()
            )));
        }
        Ok(Jobs {
            registry: self.clone(),
            request_id: None,
            marker: PhantomData,
        })
    }
}

impl<C: Catalog> Jobs<C> {
    pub fn from_http(cx: &Cx) -> Result<Self> {
        let registry = try_context::<JobRegistry>(cx)
            .ok_or_else(|| Error::msg("JobRegistry is not installed"))?;
        Ok(registry
            .jobs_for::<C>()?
            .with_request_id(try_context::<RequestId>(cx).map(RequestId::as_str)))
    }

    pub(crate) fn with_request_id(mut self, id: Option<&str>) -> Self {
        self.request_id = id.map(str::to_owned);
        self
    }

    pub async fn enqueue_in<J: Job, Position>(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        job: J,
        options: JobEnqueueOptions,
    ) -> Result<JobId>
    where
        C: ContainsJob<J, Position>,
    {
        self.registry
            .enqueue_correlated_in(tx, job, options, self.request_id.as_deref())
            .await
    }
}

impl sealed::Declaration for () {
    fn register(registry: JobRegistryBuilder, _: &mut impl CatalogVisitor) -> JobRegistryBuilder {
        registry
    }
}
