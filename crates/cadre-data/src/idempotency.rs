//! Transactional replay of successful inbound requests.

use std::{borrow::Borrow, fmt, future::Future};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use toasty::{Embed, Executor, Model};
use toasty_core::driver::{Dialect, SqlPlaceholder};
use topcoat::{
    Error, Result,
    context::Cx,
    router::{
        error::bad_request,
        request::{try_headers, try_method},
        try_route,
    },
};

use crate::{Database, Tx, timestamp_bind_value};

pub(crate) const IDEMPOTENCY_TABLE_NAME: &str = "cadre_idempotency";
const DEFAULT_TTL: SignedDuration = SignedDuration::from_hours(24);

/// Typed identifier for a persisted idempotency receipt.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Embed,
)]
pub struct IdempotencyEntryId(pub u64);

/// Successful response stored atomically with the operation that produced it.
#[derive(Debug, Clone, Model)]
#[table = "cadre_idempotency"]
pub struct IdempotencyEntry {
    #[key]
    #[auto]
    pub id: IdempotencyEntryId,
    #[unique]
    pub scope_key: String,
    pub request_hash: String,
    pub response_json: String,
    #[index]
    pub expires_at: Timestamp,
    pub created_at: Timestamp,
}

/// An opaque client key containing 1 to 255 printable ASCII bytes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    /// Validates a client key without using an HTTP request.
    pub fn new(key: impl Into<String>) -> Result<Self> {
        let key = key.into();
        if key.is_empty()
            || key.len() > 255
            || !key.bytes().all(|byte| (b' '..=b'~').contains(&byte))
        {
            return Err(
                bad_request("Idempotency-Key must contain 1 to 255 printable ASCII bytes").into(),
            );
        }
        Ok(Self(key))
    }

    /// Returns the key as supplied by the client.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Reads the required `Idempotency-Key` request header.
pub fn idempotency_key(cx: &Cx) -> Result<IdempotencyKey> {
    try_idempotency_key(cx)?.ok_or_else(|| bad_request("Missing Idempotency-Key header").into())
}

/// Reads an optional `Idempotency-Key` request header. Invalid or repeated values return 400.
pub fn try_idempotency_key(cx: &Cx) -> Result<Option<IdempotencyKey>> {
    let Some(headers) = try_headers(cx) else {
        return Ok(None);
    };
    let mut values = headers.get_all("idempotency-key").iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(bad_request("Expected a single Idempotency-Key header").into());
    }
    let key = value
        .to_str()
        .map_err(|_| bad_request("Idempotency-Key must contain 1 to 255 printable ASCII bytes"))?;
    IdempotencyKey::new(key).map(Some)
}

/// A live key was previously used with a different request payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdempotencyConflictError;

impl fmt::Display for IdempotencyConflictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Idempotency-Key was already used with a different request payload.")
    }
}

impl std::error::Error for IdempotencyConflictError {}

/// A named idempotency bucket shared by several endpoints.
pub trait IdempotencyScope: Send + Sync + 'static {
    const NAME: &'static str;
}

/// Provides the returned future's `Send` bound for an async transaction callback.
#[doc(hidden)]
pub trait IdempotencyOperation<T, R> {
    fn run(self, tx: T) -> impl Future<Output = Result<R>> + Send;
}

impl<T, R, F, Fut> IdempotencyOperation<T, R> for F
where
    F: FnOnce(T) -> Fut,
    Fut: Future<Output = Result<R>> + Send,
{
    fn run(self, tx: T) -> impl Future<Output = Result<R>> + Send {
        self(tx)
    }
}

impl<D: Database> Tx<'_, D> {
    /// Runs an operation once per key and matched HTTP method and route pattern for 24 hours.
    ///
    /// Pass an async closure, such as `async move |tx| { /* ... */ }`. The callback receives
    /// a savepoint in the current transaction. The caller commits the
    /// outer transaction to persist both the operation and its receipt. Include any relevant
    /// actor, tenant, and path parameters in the input so they participate in payload matching.
    pub async fn idempotent<R>(
        &mut self,
        cx: &Cx,
        key: impl Borrow<IdempotencyKey>,
        input: &(impl Serialize + ?Sized),
        f: impl AsyncFnOnce(&mut Tx<'_, D>) -> Result<R>
        + for<'borrow, 'tx> IdempotencyOperation<&'borrow mut Tx<'tx, D>, R>
        + Send,
    ) -> Result<R>
    where
        R: Serialize + DeserializeOwned + Send,
    {
        self.idempotent_with_ttl(cx, key, DEFAULT_TTL, input, f)
            .await
    }

    /// Like [`Self::idempotent`], with caller-supplied retention.
    pub async fn idempotent_with_ttl<R>(
        &mut self,
        cx: &Cx,
        key: impl Borrow<IdempotencyKey>,
        ttl: SignedDuration,
        input: &(impl Serialize + ?Sized),
        f: impl AsyncFnOnce(&mut Tx<'_, D>) -> Result<R>
        + for<'borrow, 'tx> IdempotencyOperation<&'borrow mut Tx<'tx, D>, R>
        + Send,
    ) -> Result<R>
    where
        R: Serialize + DeserializeOwned + Send,
    {
        let method =
            try_method(cx).ok_or_else(|| Error::msg("idempotent requires an HTTP request"))?;
        let route =
            try_route(cx).ok_or_else(|| Error::msg("idempotent requires a matched route"))?;
        let scope = format!("{}:{method}{}", method.as_str().len(), route.path());
        let scope_key = scoped_key("route", &scope, key.borrow());
        self.run_idempotent(scope_key, ttl, input, f).await
    }

    /// Uses an explicit shared bucket with 24-hour retention. Call as
    /// `tx.idempotent_scoped::<MyScope, _>(key, &input, async move |tx| { /* ... */ })`.
    pub async fn idempotent_scoped<S, R>(
        &mut self,
        key: impl Borrow<IdempotencyKey>,
        input: &(impl Serialize + ?Sized),
        f: impl AsyncFnOnce(&mut Tx<'_, D>) -> Result<R>
        + for<'borrow, 'tx> IdempotencyOperation<&'borrow mut Tx<'tx, D>, R>
        + Send,
    ) -> Result<R>
    where
        S: IdempotencyScope,
        R: Serialize + DeserializeOwned + Send,
    {
        let scope_key = scoped_key("named", S::NAME, key.borrow());
        self.run_idempotent(scope_key, DEFAULT_TTL, input, f).await
    }

    async fn run_idempotent<R>(
        &mut self,
        scope_key: String,
        ttl: SignedDuration,
        input: &(impl Serialize + ?Sized),
        f: impl for<'borrow, 'tx> IdempotencyOperation<&'borrow mut Tx<'tx, D>, R> + Send,
    ) -> Result<R>
    where
        R: Serialize + DeserializeOwned + Send,
    {
        let request_hash = format!("{:x}", Sha256::digest(canonical_json(input)?));
        let mut tx = self.savepoint().await?;
        let result = run_operation(&mut tx, scope_key, request_hash, ttl, f).await;
        match result {
            Ok(response) => {
                tx.commit().await?;
                Ok(response)
            }
            Err(error) => {
                tx.rollback().await?;
                Err(error)
            }
        }
    }
}

fn scoped_key(namespace: &str, scope: &str, key: &IdempotencyKey) -> String {
    format!("{namespace}:{}:{scope}{}", scope.len(), key.as_str())
}

fn canonical_json(input: &(impl Serialize + ?Sized)) -> Result<Vec<u8>> {
    // Recursively sort object members, including when serde_json's preserve_order feature is enabled.
    fn sort(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(object) => {
                object.sort_keys();
                object.values_mut().for_each(sort);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(sort),
            _ => {}
        }
    }
    let mut value = serde_json::to_value(input)?;
    sort(&mut value);
    Ok(serde_json::to_vec(&value)?)
}

async fn run_operation<D, R>(
    tx: &mut Tx<'_, D>,
    scope_key: String,
    request_hash: String,
    ttl: SignedDuration,
    f: impl for<'borrow, 'tx> IdempotencyOperation<&'borrow mut Tx<'tx, D>, R>,
) -> Result<R>
where
    D: Database,
    R: Serialize + DeserializeOwned,
{
    if tx.capability().sql == Some(Dialect::Postgresql) {
        // Serialize receipt lookup and creation even when this key has no row yet.
        let digest = Sha256::digest(scope_key.as_bytes());
        let lock_key = i64::from_be_bytes(digest[..8].try_into().expect("SHA-256 has 32 bytes"));
        toasty::sql::query("SELECT 1 FROM pg_advisory_xact_lock($1)")
            .bind(lock_key)
            .exec(tx)
            .await?;
    }

    let now = tx.now_utc();
    // Deleting first acquires SQLite's write lock before reading the matching receipt.
    IdempotencyEntry::filter_by_scope_key(&scope_key)
        .filter(IdempotencyEntry::fields().expires_at().le(now))
        .delete()
        .exec(tx)
        .await?;

    if let Some(entry) = IdempotencyEntry::filter_by_scope_key(&scope_key)
        .first()
        .exec(tx)
        .await?
    {
        if entry.request_hash != request_hash {
            return Err(IdempotencyConflictError.into());
        }
        return Ok(serde_json::from_str(&entry.response_json)?);
    }

    let expires_at = now.checked_add(ttl)?;
    let response = f.run(&mut *tx).await?;
    IdempotencyEntry::create()
        .scope_key(scope_key)
        .request_hash(request_hash)
        .response_json(serde_json::to_string(&response)?)
        .expires_at(expires_at)
        .created_at(now)
        .exec(tx)
        .await?;
    Ok(response)
}

/// Deletes receipts that expire at or before `now` and returns the number deleted.
pub async fn purge_expired_idempotency(db: &toasty::Db, now: Timestamp) -> Result<u64> {
    purge_expired_idempotency_in(&mut db.clone(), now).await
}

/// Run housekeeping on a scoped handle without extracting the raw pool.
#[doc(hidden)]
pub async fn purge_expired_idempotency_in(db: &mut dyn Executor, now: Timestamp) -> Result<u64> {
    let cap = db.capability();
    let placeholder = match cap.sql_placeholder {
        Some(SqlPlaceholder::NumberedQuestionMark) => "?1",
        Some(SqlPlaceholder::DollarNumber) => "$1",
        Some(SqlPlaceholder::QuestionMark) => "?",
        None => {
            return Err(Error::msg(
                "purge_expired_idempotency requires SQL placeholder support",
            ));
        }
    };
    let sql = format!("DELETE FROM {IDEMPOTENCY_TABLE_NAME} WHERE expires_at <= {placeholder}");
    Ok(toasty::sql::statement(sql)
        .bind(timestamp_bind_value(cap.native_timestamp, now))
        .exec(db)
        .await?)
}
