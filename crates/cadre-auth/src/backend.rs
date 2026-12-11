//! Zero-ORM [`AuthBackend`] and [`AuthRecheck`] traits plus [`Resource`].
//!
//! `cadre-auth` has **zero** dependency on `toasty` or any SQL driver:
//! applications implement `AuthRecheck<toasty::Transaction<'_>> for MyBackend`,
//! making out-of-transaction `proof.recheck(&mut db)` a compile-time error while
//! letting every backend method be a plain, zero-lifetime `async fn`.

use std::{fmt, future::Future, hash::Hash};

use jiff::Timestamp;
use topcoat::{Result, session::TokenHash};

use crate::token::BearerHash;

/// A persisted session row loaded by [`AuthBackend::load_session`] or
/// [`AuthRecheck::recheck_session_in_tx`].
#[derive(Clone)]
pub struct SessionRecord<U> {
    pub user: U,
    pub csrf_token: String,
    pub expires_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
}

impl<U: fmt::Debug> fmt::Debug for SessionRecord<U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionRecord")
            .field("user", &self.user)
            .field("csrf_token", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .field("revoked_at", &self.revoked_at)
            .finish()
    }
}

/// A printable ASCII label for managing bearer tokens.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct BearerLabel(String);

impl BearerLabel {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if !(1..=128).contains(&value.len())
            || value.trim() != value
            || !value.bytes().all(|b| (b' '..=b'~').contains(&b))
        {
            return Err(topcoat::Error::msg("invalid bearer label"));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for BearerLabel {
    type Err = topcoat::Error;
    fn from_str(value: &str) -> Result<Self> {
        Self::new(value)
    }
}

/// Optional tenant restriction and management label of a bearer token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BearerBinding<T = ()> {
    pub tenant: Option<T>,
    pub label: Option<BearerLabel>,
}

impl<T> Default for BearerBinding<T> {
    fn default() -> Self {
        Self {
            tenant: None,
            label: None,
        }
    }
}

/// A persisted Bearer token row loaded by [`AuthBackend::load_bearer`] or
/// [`AuthRecheck::recheck_bearer_in_tx`].
#[derive(Debug, Clone)]
pub struct BearerRecord<U, G, T = ()> {
    pub binding: BearerBinding<T>,
    pub user: U,
    pub grant: G,
    pub expires_at: Option<Timestamp>,
    pub revoked_at: Option<Timestamp>,
}

/// Parameters passed to [`AuthBackend::create_session`], [`AuthBackend::rotate_session`],
/// and [`AuthSessionTx`].
///
/// Only the SHA-256 [`TokenHash`] is passed — never the raw session cookie secret.
pub struct NewSession<'a, U, M = ()> {
    pub user: &'a U,
    pub token_hash: &'a TokenHash,
    pub csrf_token: &'a str,
    pub expires_at: Timestamp,
    pub created_at: Timestamp,
    pub meta: &'a M,
}

impl<U: fmt::Debug, M: fmt::Debug> fmt::Debug for NewSession<'_, U, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewSession")
            .field("user", &self.user)
            .field("token_hash", &"[REDACTED]")
            .field("csrf_token", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .field("created_at", &self.created_at)
            .field("meta", &self.meta)
            .finish()
    }
}

/// Result of an atomic [`AuthBackend::rotate_session`] attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotateOutcome {
    /// Old session was live and atomically revoked & replaced; caller may now stage the new cookie.
    Rotated,
    /// Old session was already revoked, expired, or lost a concurrent rotation race;
    /// caller MUST fail closed with `401` and stage NO cookie.
    StaleOrRevoked,
}

/// Domain entity that can be authorized via [`Auth::authorize_in_tx`](crate::Auth::authorize_in_tx),
/// [`Auth::authorize_read`](crate::Auth::authorize_read), and [`Auth::can`](crate::Auth::can).
///
/// Returning `Some(&tenant_id)` enforces the One-Target Rule: on any tenant-bound
/// route, authorizing a record belonging to a different tenant fails closed with `404`.
pub trait Resource: Send + Sync + 'static {
    type TenantId: Eq + Send + Sync + 'static;

    /// The tenant owning this record, or `None` for global resources.
    fn tenant_id(&self) -> Option<&Self::TenantId>;
}

type BackendBearer<B> = BearerRecord<
    <B as AuthBackend>::User,
    <B as AuthBackend>::BearerGrant,
    <B as AuthBackend>::TenantId,
>;

/// Application-supplied persistence adapter for request-admission lookups and
/// commit-first session lifecycle operations.
///
/// Pair with [`AuthRecheck`] to support authoritative in-transaction `proof.recheck(&mut tx)`.
pub trait AuthBackend: Send + Sync + 'static {
    type User: Clone + Send + Sync + 'static;
    type TenantId: Clone + Eq + Hash + Send + Sync + 'static;
    type Membership: Send + Sync + 'static;
    type BearerGrant: Send + Sync + 'static;
    /// Optional app-specific metadata persisted alongside each session row (e.g. `user_agent`,
    /// `ip_hash`, `device_name`). Set to `()` if you need no extra session columns; omit `Default`
    /// on a custom struct if you want the compiler to require every login/signup/rotate call site
    /// to supply it explicitly.
    type SessionMeta: Send + Sync + 'static;

    /// Returns a stable user identifier for request rate limiting, if available.
    fn rate_limit_user_key(&self, _user: &Self::User) -> Option<String> {
        None
    }

    /// Loads a session record by its SHA-256 [`TokenHash`] during request admission.
    fn load_session(
        &self,
        token_hash: &TokenHash,
    ) -> impl Future<Output = Result<Option<SessionRecord<Self::User>>>> + Send;

    /// Loads a bearer token record by its SHA-256 [`BearerHash`] during request admission.
    fn load_bearer(
        &self,
        token_hash: &BearerHash,
    ) -> impl Future<Output = Result<Option<BackendBearer<Self>>>> + Send;

    /// Loads a user's membership in `tenant_id` during request admission.
    fn load_membership(
        &self,
        tenant_id: &Self::TenantId,
        user: &Self::User,
    ) -> impl Future<Output = Result<Option<Self::Membership>>> + Send;

    /// Persists a newly created session **before** `Auth::login` stages its cookie.
    fn create_session(
        &self,
        new_session: NewSession<'_, Self::User, Self::SessionMeta>,
    ) -> impl Future<Output = Result<()>> + Send;

    /// Atomically revokes `old_hash` (if still live and unrevoked at `now`) and persists
    /// `replacement` in one transaction **before** `Auth::rotate` stages the new cookie.
    fn rotate_session(
        &self,
        old_hash: &TokenHash,
        replacement: NewSession<'_, Self::User, Self::SessionMeta>,
        now: Timestamp,
    ) -> impl Future<Output = Result<RotateOutcome>> + Send;

    /// Atomically revokes `token_hash` (if still unrevoked) **before** `Auth::logout`
    /// stages the expired cookie. Returns `true` iff a live row was revoked.
    fn revoke_session(
        &self,
        token_hash: &TokenHash,
        now: Timestamp,
    ) -> impl Future<Output = Result<bool>> + Send;
}

/// Transaction-scoped session persistence capability for [`AuthBackend`], enabling atomic
/// [`Auth::login_in_tx`](crate::Auth::login_in_tx), [`Auth::rotate_in_tx`](crate::Auth::rotate_in_tx),
/// and [`Auth::logout_in_tx`](crate::Auth::logout_in_tx) inside the caller's open transaction.
///
/// Implement this **only** for your database transaction type (e.g.
/// `impl AuthSessionTx<cadre_data::Tx<'_>> for BackroomAuth`), so passing a raw connection pool
/// into `login_in_tx` / `rotate_in_tx` / `logout_in_tx` fails at compile time.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not support transactional session lifecycle writes on `{Tx}`",
    label = "pass `&mut tx` (an open database transaction implementing `AuthSessionTx<Tx>` for `{Self}`), not a raw pool or non-transaction handle"
)]
pub trait AuthSessionTx<Tx: ?Sized>: AuthBackend {
    /// Persists a new session row inside the caller's open write transaction `tx`.
    fn create_session_in_tx(
        &self,
        tx: &mut Tx,
        new_session: NewSession<'_, Self::User, Self::SessionMeta>,
    ) -> impl Future<Output = Result<()>> + Send;

    /// Atomically revokes `old_hash` (if live at `now`) and persists `replacement` inside `tx`.
    fn rotate_session_in_tx(
        &self,
        tx: &mut Tx,
        old_hash: &TokenHash,
        replacement: NewSession<'_, Self::User, Self::SessionMeta>,
        now: Timestamp,
    ) -> impl Future<Output = Result<RotateOutcome>> + Send;

    /// Revokes `token_hash` (if unrevoked) inside `tx`. Returns `true` iff a live row was revoked.
    fn revoke_session_in_tx(
        &self,
        tx: &mut Tx,
        token_hash: &TokenHash,
        now: Timestamp,
    ) -> impl Future<Output = Result<bool>> + Send;
}

/// Transaction-scoped authoritative recheck capability for [`AuthBackend`].
///
/// Implement this **only** for your database transaction type (e.g.
/// `impl AuthRecheck<toasty::Transaction<'_>> for BackroomAuth`), so passing a
/// raw connection pool or non-transaction handle into `proof.recheck(&mut ...)`
/// fails at compile time.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not support transactional auth rechecks on `{Tx}`",
    label = "pass `&mut tx` (an open database transaction implementing `AuthRecheck<Tx>` for `{Self}`), not a raw pool or non-transaction handle"
)]
pub trait AuthRecheck<Tx: ?Sized>: AuthBackend {
    /// Authoritatively reloads a session inside the caller's open write transaction `tx`.
    fn recheck_session_in_tx(
        &self,
        tx: &mut Tx,
        token_hash: &TokenHash,
    ) -> impl Future<Output = Result<Option<SessionRecord<Self::User>>>> + Send;

    /// Authoritatively reloads a bearer token inside the caller's open write transaction `tx`.
    fn recheck_bearer_in_tx(
        &self,
        tx: &mut Tx,
        token_hash: &BearerHash,
    ) -> impl Future<Output = Result<Option<BackendBearer<Self>>>> + Send;

    /// Authoritatively reloads a user's tenant membership inside the caller's open write transaction `tx`.
    fn load_membership_in_tx(
        &self,
        tx: &mut Tx,
        tenant_id: &Self::TenantId,
        user: &Self::User,
    ) -> impl Future<Output = Result<Option<Self::Membership>>> + Send;
}

#[cfg(test)]
mod tests {
    use super::BearerLabel;

    #[test]
    fn label_requires_trimmed_printable_ascii() {
        for invalid in ["", " ", " padded", "padded ", "a\tb", "café", "a\x7f"] {
            assert!(BearerLabel::new(invalid).is_err());
        }
        assert!(BearerLabel::new("x".repeat(129)).is_err());
        assert_eq!(
            BearerLabel::new("x".repeat(128)).unwrap().as_str().len(),
            128
        );
        assert!(BearerLabel::new("deploy key").is_ok());
    }
}
