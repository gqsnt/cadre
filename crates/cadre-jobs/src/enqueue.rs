use crate::{ActorId, JobEnqueueOptions, JobId, JobProducer, JobRegistry};
use cadre_core::env::{Cons, JobKey, Nil};
use cadre_data::{PrimaryDb, Tx};
use cadre_route::FromCx;
use futures_util::future::BoxFuture;
use std::{collections::HashMap, marker::PhantomData, sync::Arc};
use tokio::sync::Notify;
use topcoat::{
    Error, Result,
    context::{Cx, try_context},
};

/// Transactional producer with optional request correlation and local admission wakeups.
#[derive(Clone)]
pub struct RequestJobProducer {
    registry: JobRegistry,
    routes: Arc<HashMap<&'static str, ProducerRoute>>,
    request: Option<String>,
    actor: Option<ActorId>,
}

#[derive(Clone)]
struct ProducerRoute {
    producer: JobProducer,
    wake: Option<Arc<Notify>>,
}

impl RequestJobProducer {
    /// Low-level integration hook for constructing the application producer.
    #[doc(hidden)]
    pub fn new(registry: JobRegistry) -> Self {
        Self {
            registry,
            routes: Default::default(),
            request: None,
            actor: None,
        }
    }

    /// Low-level integration hook for binding an admission lane and its optional wakeup.
    #[doc(hidden)]
    pub fn bind_route(
        &mut self,
        name: &'static str,
        producer: JobProducer,
        wake: Option<Arc<Notify>>,
    ) {
        Arc::make_mut(&mut self.routes).insert(name, ProducerRoute { producer, wake });
    }

    /// Low-level integration hook for attaching request correlation to the producer.
    #[doc(hidden)]
    pub fn from_request(cx: &Cx) -> Result<Self> {
        let mut producer = try_context::<Self>(cx)
            .cloned()
            .ok_or_else(|| Error::msg("job producer missing from request context"))?;
        producer.request = cadre_http::request_id(cx).map(|id| id.as_str().to_owned());
        Ok(producer)
    }

    #[must_use]
    pub fn delegated(&self, actor: ActorId) -> Self {
        Self {
            actor: Some(actor),
            ..self.clone()
        }
    }

    pub async fn enqueue_in<J: crate::Job>(&self, tx: &mut Tx<'_>, job: J) -> Result<JobId> {
        self.enqueue_with(tx, job, Default::default()).await
    }

    pub async fn enqueue_with<J: crate::Job>(
        &self,
        tx: &mut Tx<'_>,
        job: J,
        mut options: JobEnqueueOptions,
    ) -> Result<JobId> {
        if let Some(actor) = &self.actor {
            options = options.delegated(actor.clone());
        }
        let request = self.request.as_deref();
        let Some(route) = self.routes.get(J::NAME) else {
            return self
                .registry
                .enqueue_correlated_in(tx, job, options, request)
                .await;
        };
        let id = route
            .producer
            .enqueue_correlated_in(tx, job, options, request)
            .await?;
        if let Some(wake) = &route.wake {
            wake.notify_one();
        }
        Ok(id)
    }
}

// Preserve registry inspection and catalog access for existing script callers.
impl std::ops::Deref for RequestJobProducer {
    type Target = JobRegistry;
    fn deref(&self) -> &Self::Target {
        &self.registry
    }
}

/// Transactional producer for one job, supplied to handlers, jobs and routines.
pub struct Job<J>(RequestJobProducer, PhantomData<fn() -> J>);

impl<J: crate::Job> FromCx for Job<J> {
    type Needs = Cons<JobKey<J>, Nil>;

    fn from_cx(cx: &Cx) -> Result<Self> {
        Ok(Self(RequestJobProducer::from_request(cx)?, PhantomData))
    }
}

impl<J: crate::Job> Job<J> {
    pub(crate) fn for_worker(registry: &JobRegistry, request: Option<&str>) -> Self {
        let mut producer = RequestJobProducer::new(registry.clone());
        producer.request = request.map(str::to_owned);
        Self(producer, PhantomData)
    }

    /// Bind an actor for this enqueue without changing the original handle.
    #[must_use]
    pub fn delegated(&self, actor: ActorId) -> DelegatedJob<J> {
        DelegatedJob(self.0.delegated(actor), PhantomData)
    }

    // A named future keeps the method bound off the opaque future type.
    // Otherwise rustc repeats a missing PlainJob error at the call and await.
    /// Write the payload to the outbox in the caller’s primary transaction.
    ///
    /// ```compile_fail,E0308
    /// use cadre_data::ReadTx;
    /// use cadre_jobs::{Enqueue, PurgeExpiredFlash};
    /// async fn read_only(tx: &mut ReadTx<'_>, jobs: Enqueue<PurgeExpiredFlash>) {
    ///     let _ = jobs.enqueue(tx, PurgeExpiredFlash).await;
    /// }
    /// ```
    pub fn enqueue<'a>(&'a self, tx: &'a mut Tx<'_>, job: J) -> BoxFuture<'a, Result<JobId>>
    where
        J: crate::PlainJob,
    {
        Box::pin(self.0.enqueue_in(tx, job))
    }

    /// Enqueue with explicit options in the same primary transaction.
    pub fn enqueue_with<'a>(
        &'a self,
        tx: &'a mut Tx<'_>,
        job: J,
        opts: JobEnqueueOptions,
    ) -> BoxFuture<'a, Result<JobId>>
    where
        J: crate::PlainJob,
    {
        Box::pin(self.0.enqueue_with(tx, job, opts))
    }
}

/// A typed producer returned by [`Job::delegated`]. The bound actor takes
/// precedence over enqueue options. Workers still recheck authority at delivery.
pub struct DelegatedJob<J>(RequestJobProducer, PhantomData<fn() -> J>);

impl<J: crate::Job> DelegatedJob<J> {
    /// Write the payload to the outbox in the caller’s primary transaction.
    pub async fn enqueue(&self, tx: &mut Tx<'_, PrimaryDb>, job: J) -> Result<JobId> {
        self.0.enqueue_in(tx, job).await
    }

    /// Enqueue with explicit options in the same primary transaction.
    pub async fn enqueue_with(
        &self,
        tx: &mut Tx<'_, PrimaryDb>,
        job: J,
        opts: JobEnqueueOptions,
    ) -> Result<JobId> {
        self.0.enqueue_with(tx, job, opts).await
    }
}
