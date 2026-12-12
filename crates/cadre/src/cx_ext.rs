//! Cadre operations on the Topcoat request context.

use std::any::type_name;

use jiff::SignedDuration;
use serde::Serialize;
use toasty::stmt::{Page, Value};
use topcoat::{
    context::try_context,
    router::{request::try_method, try_route},
};

use crate::{
    Auth, Cx, Database, DatabaseHandle, Error, FlashView, Get, Head, IdempotencyKey, Identity,
    IdentityLoader, ManagedAuth, PasswordHasher, PrimaryDb, RequestId, Result, RouteUrl,
    SafeRedirect, SignedHref, auth, data, http,
};

pub(crate) type BackgroundSlot = std::sync::Arc<std::sync::OnceLock<crate::Background>>;

/// Transactional producer with optional request correlation and local admission wakeups.
#[derive(Clone)]
pub struct JobProducer {
    pub(crate) registry: crate::JobRegistry,
    pub(crate) routes: std::sync::Arc<std::collections::HashMap<&'static str, ProducerRoute>>,
    request: Option<RequestId>,
    actor: Option<crate::ActorId>,
}

#[derive(Clone)]
pub(crate) struct ProducerRoute {
    pub producer: cadre_jobs::JobProducer,
    pub wake: Option<std::sync::Arc<tokio::sync::Notify>>,
}

impl JobProducer {
    pub(crate) fn new(registry: crate::JobRegistry) -> Self {
        Self {
            registry,
            routes: Default::default(),
            request: None,
            actor: None,
        }
    }

    #[must_use]
    pub fn delegated(&self, actor: crate::ActorId) -> Self {
        Self {
            actor: Some(actor),
            ..self.clone()
        }
    }

    pub async fn enqueue_in<J: crate::Job>(
        &self,
        tx: &mut crate::Tx<'_>,
        job: J,
    ) -> Result<crate::JobId> {
        self.enqueue_with(tx, job, Default::default()).await
    }

    pub async fn enqueue_with<J: crate::Job>(
        &self,
        tx: &mut crate::Tx<'_>,
        job: J,
        mut options: crate::JobEnqueueOptions,
    ) -> Result<crate::JobId> {
        if let Some(actor) = &self.actor {
            options = options.delegated(actor.clone());
        }
        let route = self.routes.get(J::NAME);
        let id = match route {
            Some(route) => route.producer.enqueue_with(tx, job, options).await?,
            None => self.registry.enqueue_in(tx, job, options).await?,
        };
        // The native producer wakes its arbiter but has no correlation parameter.
        // Persist the request ID before the caller can commit the outbox row.
        if let Some(request) = &self.request {
            crate::exec_sql_with_placeholders(
                tx,
                "UPDATE cadre_outbox SET caused_by_request_id = {1} WHERE id = {2}",
                [request.as_str().to_owned().into(), id.get().into()],
            )
            .await?;
        }
        if let Some(wake) = route.and_then(|r| r.wake.as_ref()) {
            wake.notify_one();
        }
        Ok(id)
    }
}

// Preserve registry inspection and catalog access for existing script callers.
impl std::ops::Deref for JobProducer {
    type Target = crate::JobRegistry;
    fn deref(&self) -> &Self::Target {
        &self.registry
    }
}

/// Low-level lookups that bypass route dependency checks.
/// Prefer [`crate::Conn`], [`crate::Svc`], [`crate::Enqueue`] and [`crate::AuthCx`] in handlers.
pub trait CxUntypedExt {
    fn jobs(&self) -> Result<JobProducer>;

    /// Gets the primary database handle, subject to the request's transaction guard.
    #[track_caller]
    fn db(&self) -> Result<DatabaseHandle<PrimaryDb>>;

    /// Gets a database handle for the given marker, subject to its transaction guard.
    #[track_caller]
    fn db_for<D: Database>(&self) -> Result<DatabaseHandle<D>>;

    /// Gets a typed database handle carrying the request transaction guard.
    #[track_caller]
    fn database<D: Database>(&self) -> Result<DatabaseHandle<D>>;

    /// Borrows a typed service registered with the application.
    fn service<T: Send + Sync + 'static>(&self) -> Result<&T>;

    /// Gets the managed identity, rejecting guests with an unauthorized error.
    fn identity<L: IdentityLoader>(&self) -> Result<Identity<'_, ManagedAuth<L>>>;

    /// Gets the optional managed identity, returning `None` for guests.
    fn try_identity<L: IdentityLoader>(&self) -> Result<Option<Identity<'_, ManagedAuth<L>>>>;
}

/// HTTP request operations and supervised background work.
pub trait CxExt {
    fn background(&self) -> Result<crate::Background>;

    /// Borrows the configured password hasher.
    fn password_hasher(&self) -> Result<&PasswordHasher>;

    /// Views the flash payload delivered with this request.
    fn flash(&self) -> FlashView<'_>;

    /// Borrows the request ID, when present.
    fn request_id(&self) -> Option<&RequestId>;

    /// Reads the required idempotency key.
    fn idempotency_key(&self) -> Result<IdempotencyKey>;

    /// Reads the optional idempotency key, rejecting an invalid header.
    fn try_idempotency_key(&self) -> Result<Option<IdempotencyKey>>;

    /// Validates a local redirect target and falls back to the given GET route.
    fn safe_redirect(&self, candidate: Option<&str>, fallback: &RouteUrl<Get>) -> SafeRedirect;

    /// Signs a GET URL using the target endpoint's signed URL policy.
    fn sign_url(&self, url: &RouteUrl<Get>, ttl: SignedDuration) -> Result<SignedHref>;

    /// Signs a HEAD URL using the target endpoint's signed URL policy.
    fn sign_head_url(&self, url: &RouteUrl<Head>, ttl: SignedDuration) -> Result<SignedHref>;

    /// Opens a cursor bound to the current method, route pattern, and application scope.
    fn open_cursor<B: Serialize>(&self, extra_scope: &B, token: &str) -> Result<Value>;

    /// Seals a page's next cursor for the current method, route pattern, and application scope.
    ///
    /// Include values that distinguish queries on the same route, such as tenant IDs,
    /// authorization scope, and filters.
    fn next_cursor<B: Serialize, T>(
        &self,
        page: &Page<T>,
        extra_scope: &B,
    ) -> Result<Option<String>>;
}

impl CxUntypedExt for Cx {
    fn jobs(&self) -> Result<JobProducer> {
        let mut producer = self.service::<JobProducer>()?.clone();
        producer.request = self.request_id().cloned();
        Ok(producer)
    }

    #[track_caller]
    fn db(&self) -> Result<DatabaseHandle<PrimaryDb>> {
        data::db(self)
    }

    #[track_caller]
    fn db_for<D: Database>(&self) -> Result<DatabaseHandle<D>> {
        data::db_for::<D>(self)
    }

    fn database<D: Database>(&self) -> Result<DatabaseHandle<D>> {
        data::database(self)
    }

    fn service<T: Send + Sync + 'static>(&self) -> Result<&T> {
        try_context(self).ok_or_else(|| {
            Error::msg(format!(
                "application service `{}` is missing from request context (register with App::service)",
                type_name::<T>()
            ))
        })
    }

    fn identity<L: IdentityLoader>(&self) -> Result<Identity<'_, ManagedAuth<L>>> {
        Auth::<ManagedAuth<L>>::identity(self)
    }

    fn try_identity<L: IdentityLoader>(&self) -> Result<Option<Identity<'_, ManagedAuth<L>>>> {
        Auth::<ManagedAuth<L>>::try_identity(self)
    }
}

impl CxExt for Cx {
    fn background(&self) -> Result<crate::Background> {
        self.service::<BackgroundSlot>()?
            .get()
            .cloned()
            .ok_or_else(|| Error::msg("background supervisor unavailable"))
    }

    fn password_hasher(&self) -> Result<&PasswordHasher> {
        data::password_hasher(self)
            .ok_or_else(|| Error::msg("password hasher is missing from request context"))
    }

    fn flash(&self) -> FlashView<'_> {
        FlashView::from_cx(self)
    }

    fn request_id(&self) -> Option<&RequestId> {
        http::request_id(self)
    }

    fn idempotency_key(&self) -> Result<IdempotencyKey> {
        data::idempotency_key(self)
    }

    fn try_idempotency_key(&self) -> Result<Option<IdempotencyKey>> {
        data::try_idempotency_key(self)
    }

    fn safe_redirect(&self, candidate: Option<&str>, fallback: &RouteUrl<Get>) -> SafeRedirect {
        let target = candidate
            .and_then(|candidate| SafeRedirect::parse(candidate, data::public_origin(self)));
        SafeRedirect::or_fallback(target, fallback.clone())
    }

    fn sign_url(&self, url: &RouteUrl<Get>, ttl: SignedDuration) -> Result<SignedHref> {
        auth::sign_route_url_from_cx(self, url, ttl)
    }

    fn sign_head_url(&self, url: &RouteUrl<Head>, ttl: SignedDuration) -> Result<SignedHref> {
        auth::sign_head_route_url_from_cx(self, url, ttl)
    }

    fn open_cursor<B: Serialize>(&self, extra_scope: &B, token: &str) -> Result<Value> {
        data::open_cursor(self, &(cursor_route(self)?, extra_scope), token)
    }

    fn next_cursor<B: Serialize, T>(
        &self,
        page: &Page<T>,
        extra_scope: &B,
    ) -> Result<Option<String>> {
        if !page.has_next() {
            return Ok(None);
        }
        data::next_cursor(self, &(cursor_route(self)?, extra_scope), page)
    }
}

fn cursor_route(cx: &Cx) -> Result<(&str, &str)> {
    let method = try_method(cx).ok_or_else(|| Error::msg("cursor requires an HTTP request"))?;
    let route = try_route(cx).ok_or_else(|| Error::msg("cursor requires a matched route"))?;
    Ok((method.as_str(), route.path().as_str()))
}
