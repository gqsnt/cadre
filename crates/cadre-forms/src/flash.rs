//! Server-side, consume-once PRG Flash & allowlisted old-input repopulation (Module 4.1, K18).
//!
//! Security & ergonomic guarantees:
//! - **Allowlist + defense-in-depth sensitive stripping:** Only types implementing [`Flashable`]
//!   contribute old input, and [`FlashOldInput::insert`] strips sensitive field names (password,
//!   secret, token, csrf, api_key, private_key, cvv, ssn, otp, pin, iban, card_number, etc.)
//!   even if accidentally allowlisted.
//! - **Server-side payload, tiny authenticated cookie nonce with pre-filter metadata:** The flash
//!   cookie (`__Host-cadre_flash` in `Production`/`Test`, `Max-Age = ttl`) holds ONLY an
//!   HMAC-SHA256 authenticated 32-byte random nonce plus expiry and 8-byte hashes of destination
//!   and recipient — never the payload. Unrelated `GET`s, expired cookies, tampered cookies, and
//!   wrong-recipient cookies hit the DB **zero** times, and stale/corrupt cookies auto-clear.
//! - **Fail-open on `GET` store outage:** A transient flash-store error during `GET` consume is
//!   reported to [`FlashErrorObserver`] and degrades to no flash rather than returning `500`.
//! - **Bound to `(recipient, destination, nonce)`:** Authenticated requests bind to their active
//!   session (including a newly committed same-request `login_in_tx` session!); calling
//!   `Flash::put_redirect` while an uncommitted `SessionCookie` is pending fails fast.
//! - **Atomic consume-once on `GET`:** [`FlashStore::consume`] performs an atomic single-row
//!   read-and-delete (`DELETE ... RETURNING` in `cadre-data::ToastyFlashStore`), so two concurrent
//!   or replayed `GET` requests disclose at most once.
//! - **Typed `GET` destinations only:** Redirect helpers take [`RouteUrl<Get>`], making redirects
//!   to `POST` routes or raw unvalidated `Referer` strings impossible at compile time.

use std::{collections::BTreeMap, fmt, future::Future, panic::Location, sync::Arc};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use cadre_core::{Clock, Profile, RequestRecipient, SystemClock, TxTracker};
use cadre_route::{Get, Mountable, RouteUrl};
use garde::Validate;
use hmac::{Hmac, Mac};
use http::Method;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use topcoat::{
    Error, Result,
    context::{ContextMap, Cx, try_context},
    cookie::{Cookie, CookieLayer, Cookies, SameSite, try_cookies},
    router::{
        Body, Layer, Next, Path, RouteFuture, Router, RouterBuilder,
        error::{SeeOther, bad_request},
        request::{Bytes, FromRequest, content_type, method, uri},
    },
};

use crate::{
    problem::FieldError,
    validated::{Validated, ValidationError},
};

type HmacSha256 = Hmac<Sha256>;

const FLASH_COOKIE_BASE: &str = "cadre_flash";
const GUEST_COOKIE_BASE: &str = "cadre_guest";
const DEFAULT_FLASH_TTL_SECS: i64 = 300;
const MIN_GUEST_COOKIE_TTL_SECS: i64 = 24 * 60 * 60;
const DEFAULT_MAX_PAYLOAD_BYTES: usize = 32 * 1024;
const GUEST_TOKEN_VERSION: u8 = 1;
const FLASH_TOKEN_VERSION: u8 = 2;
const NONCE_BYTES: usize = 32;
const HASH_PREFIX_BYTES: usize = 8;
const MAC_BYTES: usize = 32;
// v2 flash token payload: version(1) + nonce(32) + secs(8) + nanos(4) + dest_h8(8) + recip_h8(8) = 61
const FLASH_HEAD_LEN: usize = 1 + NONCE_BYTES + 8 + 4 + HASH_PREFIX_BYTES + HASH_PREFIX_BYTES;

const SENSITIVE_SUBSTRINGS: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "passcode",
    "secret",
    "token",
    "csrf",
    "api_key",
    "apikey",
    "private_key",
    "cvv",
    "cvc",
    "ssn",
    "iban",
    "card_number",
    "credit_card",
    "security_code",
    "routing_number",
];

const SENSITIVE_EXACT_TOKENS: &[&str] = &["pin", "otp", "totp", "mfa", "pan"];

fn is_sensitive_field_name(field: &str) -> bool {
    let lower = field.to_ascii_lowercase();
    if SENSITIVE_SUBSTRINGS.iter().any(|s| lower.contains(s)) {
        return true;
    }
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| SENSITIVE_EXACT_TOKENS.contains(&tok))
}

#[derive(Clone, Copy)]
struct FlashLayerMounted;

/// Server-side observer notified when [`FlashStore::consume`] fails on a `GET` request so
/// page rendering can fail open (no flash) without silently dropping operational errors.
pub trait FlashErrorObserver: Send + Sync + 'static {
    /// Called when consuming a flash entry fails during a `GET` request.
    fn on_consume_error(&self, cx: &Cx, error: &Error);
}

impl<F> FlashErrorObserver for F
where
    F: Fn(&Cx, &Error) + Send + Sync + 'static,
{
    fn on_consume_error(&self, cx: &Cx, error: &Error) {
        (self)(cx, error);
    }
}

/// Startup configuration error reported by [`Flash::verify`] / [`Flash::verify_config`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlashConfigError {
    /// `Profile::Production` requires an explicit persistent 32-byte key via [`Flash::with_key`].
    MissingProductionKey,
    /// `FlashLayer` was never mounted onto the built `Router`.
    FlashLayerNotMounted,
}

impl fmt::Display for FlashConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingProductionKey => f.write_str(
                "Profile::Production requires an explicit persistent 32-byte flash key via `Flash::with_key(...)` (ephemeral random keys break multi-instance deploys and restarts)",
            ),
            Self::FlashLayerNotMounted => f.write_str(
                "cadre_forms::Flash layer is not mounted on this Router (call `.mount(&flash)` BEFORE `.mount(&auth)`)",
            ),
        }
    }
}

impl std::error::Error for FlashConfigError {}

/// Allowlisted old-input map passed into [`Flashable::write_flash_old_input`].
///
/// Automatically drops any sensitive field name as defense-in-depth (K18).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashOldInput {
    fields: BTreeMap<String, String>,
}

impl FlashOldInput {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts an allowlisted old field value, silently dropping sensitive field names
    /// (`password`, `secret`, `token`, `csrf`, `api_key`, `private_key`, `cvv`, `ssn`, `otp`,
    /// `pin`, `iban`, `card_number`, etc.).
    pub fn insert(&mut self, field: impl Into<String>, value: impl Into<String>) {
        let key = field.into();
        if is_sensitive_field_name(&key) {
            return;
        }
        self.fields.insert(key, value.into());
    }

    #[must_use]
    pub fn get(&self, field: &str) -> Option<&str> {
        self.fields.get(field).map(String::as_str)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    #[must_use]
    pub fn into_map(self) -> BTreeMap<String, String> {
        self.fields
    }
}

/// Explicit allowlist trait for form DTOs whose non-sensitive old input may be repopulated
/// across a PRG `303` redirect (K18).
///
/// **Recommended compiler-backed pattern:** Exhaustively destructure `self` inside
/// [`write_flash_old_input`](Self::write_flash_old_input) without `..` (e.g.
/// `let Self { email, name, password: _ } = self;`) so adding a new field to the struct
/// triggers a compile error forcing an explicit flash/skip decision.
pub trait Flashable {
    /// Raw field names allowed to be preserved if `FlashForm<Self>` fails type deserialization
    /// (e.g. typing `"abc"` into an `i64` field). Defaults to empty (deny-by-default).
    /// Sensitive names are still stripped by [`FlashOldInput::insert`].
    const ALLOWED_RAW_FIELDS: &'static [&'static str] = &[];

    /// Writes ONLY non-sensitive allowlisted fields into `out`.
    fn write_flash_old_input(&self, out: &mut FlashOldInput);
}

/// Declares form field names and implements [`Flashable`] from the same list.
/// Each field maps to an associated constant. An optional expression produces
/// an `Option` of the value to store. List excluded fields in a `skip` block.
///
/// ```
/// struct Note { title: String, count: Option<u32>, password: String }
/// cadre_forms::flash_fields!(Note {
///     title => TITLE,
///     count => COUNT = count.map(|n| n.to_string()),
/// } skip { password });
/// ```
#[macro_export]
macro_rules! flash_fields {
    ($form:ident { $($field:ident => $key:ident $(= $value:expr)?),* $(,)? }
        $(skip { $($skip:ident),* $(,)? })?) => {
        impl $form {
            $(pub const $key: &'static str = stringify!($field);)*
        }

        impl $crate::Flashable for $form {
            const ALLOWED_RAW_FIELDS: &'static [&'static str] = &[$(Self::$key),*];

            fn write_flash_old_input(&self, out: &mut $crate::FlashOldInput) {
                let Self { $($field,)* $($($skip: _,)*)? } = self;
                $($crate::flash_fields!(@insert out, Self::$key, $field $(, $value)?);)*
            }
        }
    };
    (@insert $out:ident, $key:expr, $field:ident) => {
        $out.insert($key, $field);
    };
    (@insert $out:ident, $key:expr, $field:ident, $value:expr) => {
        if let Some(value) = $value {
            $out.insert($key, value);
        }
    };
}

/// Server-side flash payload delivered once to the bound destination `GET` page.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<FieldError>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub old: BTreeMap<String, String>,
}

impl FlashPayload {
    /// Creates a flash payload carrying a single status banner message.
    #[must_use]
    pub fn message(msg: impl Into<String>) -> Self {
        Self {
            message: Some(msg.into()),
            errors: Vec::new(),
            old: BTreeMap::new(),
        }
    }

    /// Creates a flash payload carrying validation errors + allowlisted old input.
    #[must_use]
    pub fn validation(errors: Vec<FieldError>, old: FlashOldInput) -> Self {
        Self {
            message: None,
            errors,
            old: old.into_map(),
        }
    }

    /// Attaches a human-readable banner message.
    #[must_use]
    pub fn with_message(mut self, msg: impl Into<String>) -> Self {
        self.message = Some(msg.into());
        self
    }

    /// Appends one field-level error.
    #[must_use]
    pub fn with_field_error(
        mut self,
        field: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        self.errors.push(FieldError::new(field, message));
        self
    }

    /// Attaches allowlisted, sensitive-stripped old input from `form`.
    #[must_use]
    pub fn with_old<T: Flashable>(mut self, form: &T) -> Self {
        let mut buf = FlashOldInput::new();
        form.write_flash_old_input(&mut buf);
        self.old = buf.into_map();
        self
    }
}

enum FlashFormInner<T> {
    Parsed(T),
    DecodeFailed {
        message: String,
        raw_fields: Vec<(String, String)>,
    },
}

/// Decoded but not-yet-validated HTML form extractor for handlers that want PRG flash
/// repopulation on invalid submissions (including type-decode failures like `"abc"` in a
/// numeric field, preserving fields listed in `T::ALLOWED_RAW_FIELDS`).
///
/// Raw fields are private — the only way to read the form is [`validate`](Self::validate) or
/// [`validate_with`](Self::validate_with), which yields either an unforgeable [`Validated<T>`]
/// proof or an [`InvalidForm`] ready to pass straight into [`Flash::redirect_invalid`].
pub struct FlashForm<T>(FlashFormInner<T>);

impl<T> FlashForm<T>
where
    T: Validate + Flashable,
{
    /// Runs `garde::Validate` with default context: returns `Ok(Validated<T>)` on success, or
    /// `Err(InvalidForm)` containing all collected field errors plus allowlisted old input.
    pub fn validate(self) -> std::result::Result<Validated<T>, InvalidForm>
    where
        T::Context: Default,
    {
        self.validate_with(&T::Context::default())
    }

    /// Runs `garde::Validate` with explicit `garde` context `ctx`.
    pub fn validate_with(self, ctx: &T::Context) -> std::result::Result<Validated<T>, InvalidForm> {
        match self.0 {
            FlashFormInner::Parsed(value) => {
                let mut old = FlashOldInput::new();
                value.write_flash_old_input(&mut old);
                match Validated::check_with(value, ctx) {
                    Ok(valid) => Ok(valid),
                    Err(err) => {
                        let errors = err
                            .downcast_ref::<ValidationError>()
                            .map(|v| v.errors().to_vec())
                            .unwrap_or_default();
                        Err(InvalidForm { errors, old })
                    }
                }
            }
            FlashFormInner::DecodeFailed {
                message,
                raw_fields,
            } => {
                let mut old = FlashOldInput::new();
                for (k, v) in raw_fields {
                    if T::ALLOWED_RAW_FIELDS.contains(&k.as_str()) {
                        old.insert(k, v);
                    }
                }
                let field = extract_serde_field_name(&message)
                    .unwrap_or("_form")
                    .to_owned();
                Err(InvalidForm {
                    errors: vec![FieldError::new(field, message)],
                    old,
                })
            }
        }
    }
}

fn extract_serde_field_name(msg: &str) -> Option<&str> {
    if let Some(rest) = msg.strip_prefix("missing field `")
        && let Some((name, _)) = rest.split_once('`')
        && !name.is_empty()
    {
        return Some(name);
    }
    if let Some(rest) = msg.strip_prefix("unknown field `")
        && let Some((name, _)) = rest.split_once('`')
        && !name.is_empty()
    {
        return Some(name);
    }
    None
}

fn is_urlencoded_content_type(ct: Option<&str>) -> bool {
    ct.is_some_and(|raw| {
        raw.split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("application/x-www-form-urlencoded")
    })
}

impl<T> FromRequest for FlashForm<T>
where
    T: DeserializeOwned + Validate + Flashable + Send + 'static,
{
    async fn from_request(cx: &Cx, body: Body) -> Result<Self> {
        if !is_urlencoded_content_type(content_type(cx)) {
            return Err(
                bad_request("expected content-type application/x-www-form-urlencoded").into(),
            );
        }
        // Honors Topcoat's BodyLimit (413 Content Too Large if exceeded).
        let bytes = Bytes::from_request(cx, body).await?;
        match serde_urlencoded::from_bytes::<T>(&bytes) {
            Ok(raw) => Ok(Self(FlashFormInner::Parsed(raw))),
            Err(err) => {
                let raw_fields = form_urlencoded::parse(&bytes)
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                Ok(Self(FlashFormInner::DecodeFailed {
                    message: err.to_string(),
                    raw_fields,
                }))
            }
        }
    }
}

/// Collected validation failure + allowlisted old input produced by [`FlashForm::validate`].
#[derive(Debug, Clone)]
pub struct InvalidForm {
    errors: Vec<FieldError>,
    old: FlashOldInput,
}

impl InvalidForm {
    /// All collected field errors.
    #[must_use]
    pub fn errors(&self) -> &[FieldError] {
        &self.errors
    }

    /// Allowlisted, sensitive-stripped old input.
    #[must_use]
    pub fn old(&self) -> &FlashOldInput {
        &self.old
    }

    /// Converts into a [`FlashPayload`] ready for [`Flash::put_redirect`].
    #[must_use]
    pub fn into_payload(self) -> FlashPayload {
        FlashPayload::validation(self.errors, self.old)
    }
}

/// Persisted server-side flash row handed to [`FlashStore::put`].
#[derive(Debug, Clone)]
pub struct NewFlashEntry {
    pub nonce_hash: String,
    pub recipient_hash: String,
    pub destination: String,
    pub payload_json: String,
    pub expires_at: Timestamp,
    pub created_at: Timestamp,
}

/// Server-side storage adapter for consume-once PRG flash entries (ORM-free trait).
///
/// Implementations MUST perform an **atomic read-and-delete** in [`consume`](Self::consume)
/// matching `(nonce_hash, recipient_hash, destination, expires_at > now)` so:
/// 1. Two concurrent `GET` requests disclose at most once.
/// 2. A mismatched `recipient_hash` or `destination` returns `Ok(None)` **without** deleting the entry.
pub trait FlashStore: Send + Sync + 'static {
    /// Persists a new server-side flash entry before the flash nonce cookie is staged.
    fn put(&self, entry: NewFlashEntry) -> impl Future<Output = Result<()>> + Send;

    /// Atomically reads and deletes the matching unexpired flash entry, returning `payload_json`.
    fn consume(
        &self,
        nonce_hash: &str,
        recipient_hash: &str,
        destination: &str,
        now: Timestamp,
    ) -> impl Future<Output = Result<Option<String>>> + Send;
}

trait DynFlashStore: Send + Sync + 'static {
    fn put_dyn<'a>(
        &'a self,
        entry: NewFlashEntry,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

    fn consume_dyn<'a>(
        &'a self,
        nonce_hash: &'a str,
        recipient_hash: &'a str,
        destination: &'a str,
        now: Timestamp,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Option<String>>> + Send + 'a>>;
}

impl<S: FlashStore> DynFlashStore for S {
    fn put_dyn<'a>(
        &'a self,
        entry: NewFlashEntry,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(self.put(entry))
    }

    fn consume_dyn<'a>(
        &'a self,
        nonce_hash: &'a str,
        recipient_hash: &'a str,
        destination: &'a str,
        now: Timestamp,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Option<String>>> + Send + 'a>> {
        Box::pin(self.consume(nonce_hash, recipient_hash, destination, now))
    }
}

#[derive(Clone)]
struct FlashConfig {
    store: Arc<dyn DynFlashStore>,
    clock: Arc<dyn Clock>,
    profile: Profile,
    flash_cookie_name: String,
    guest_cookie_name: String,
    key: [u8; 32],
    explicit_key: bool,
    ttl: SignedDuration,
    max_payload_bytes: usize,
    mount_cookie_layer: bool,
    observer: Option<Arc<dyn FlashErrorObserver>>,
}

impl FlashConfig {
    fn build_cookie(
        &self,
        name: String,
        value: String,
        max_age: SignedDuration,
    ) -> Cookie<'static> {
        Cookie::build((name, value))
            .path("/")
            .http_only(true)
            .secure(self.profile.secure_cookies())
            .same_site(SameSite::Lax)
            .max_age(topcoat::cookie::time::Duration::seconds(
                max_age.as_secs().max(1),
            ))
            .build()
    }

    fn build_expired_cookie(&self, name: String) -> Cookie<'static> {
        Cookie::build((name, String::new()))
            .path("/")
            .http_only(true)
            .secure(self.profile.secure_cookies())
            .same_site(SameSite::Lax)
            .max_age(topcoat::cookie::time::Duration::ZERO)
            .build()
    }

    fn record_consume_error(&self, cx: &Cx, err: &Error) {
        match &self.observer {
            Some(obs) => obs.on_consume_error(cx, err),
            None => eprintln!("cadre-forms flash consume_error (failing open): {err}"),
        }
    }
}

/// Request-scoped flash context installed by [`FlashLayer`].
#[derive(Clone)]
struct FlashFrame {
    config: Arc<FlashConfig>,
    consumed: Option<FlashPayload>,
}

/// Server-side consume-once PRG Flash handle mounted onto a Topcoat [`RouterBuilder`].
///
/// When mounting manually alongside `Auth`, mount `.mount(&flash)` **BEFORE** `.mount(&auth)` so
/// Topcoat's `Some("/")` LIFO ordering runs `CookieLayer` → `AuthLayer` → `FlashLayer` → Handler.
/// For standalone apps without `Auth`, call [`Flash::with_cookie_layer`] so `Flash` installs
/// `CookieLayer` itself.
#[derive(Clone)]
pub struct Flash {
    config: Arc<FlashConfig>,
}

impl fmt::Debug for Flash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Flash")
            .field("profile", &self.config.profile)
            .field("flash_cookie_name", &self.config.flash_cookie_name)
            .field("explicit_key", &self.config.explicit_key)
            .field("key", &"[REDACTED]")
            .field("ttl", &self.config.ttl)
            .field("max_payload_bytes", &self.config.max_payload_bytes)
            .finish()
    }
}

impl Flash {
    /// Creates a new [`Flash`] service backed by `store` and `profile` (no `Default`), using
    /// [`SystemClock`], a 5-minute TTL, a 32 KiB payload limit, and an ephemeral per-process HMAC key.
    ///
    /// In `Profile::Production`, you MUST call [`with_key`](Self::with_key) with a persistent
    /// 32-byte secret key — [`verify`](Self::verify) / [`verify_config`](Self::verify_config)
    /// fail loudly if an ephemeral key is left configured in Production.
    ///
    /// # Panics
    ///
    /// Panics if the OS CSPRNG fails.
    #[must_use]
    pub fn new<S: FlashStore>(store: S, profile: Profile) -> Self {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).expect("OS CSPRNG failed for flash key");
        Self {
            config: Arc::new(FlashConfig {
                store: Arc::new(store),
                clock: Arc::new(SystemClock),
                profile,
                flash_cookie_name: profile.cookie_name(FLASH_COOKIE_BASE),
                guest_cookie_name: profile.cookie_name(GUEST_COOKIE_BASE),
                key,
                explicit_key: false,
                ttl: SignedDuration::from_secs(DEFAULT_FLASH_TTL_SECS),
                max_payload_bytes: DEFAULT_MAX_PAYLOAD_BYTES,
                mount_cookie_layer: false,
                observer: None,
            }),
        }
    }

    /// Injects a custom [`Clock`] (e.g. [`cadre_core::TestClock`]) for flash expiration.
    #[must_use]
    pub fn with_clock<C: Clock>(mut self, clock: C) -> Self {
        let cfg = Arc::make_mut(&mut self.config);
        cfg.clock = Arc::new(clock);
        self
    }

    /// Installs an explicit 32-byte HMAC secret key for authenticating flash and guest cookies
    /// (required in `Profile::Production`).
    #[must_use]
    pub fn with_key(mut self, key: [u8; 32]) -> Self {
        let cfg = Arc::make_mut(&mut self.config);
        cfg.key = key;
        cfg.explicit_key = true;
        self
    }

    /// Configures the flash entry lifetime (default 5 minutes).
    ///
    /// # Panics
    ///
    /// Panics if `ttl <= 0`.
    #[must_use]
    #[track_caller]
    pub fn with_ttl(mut self, ttl: SignedDuration) -> Self {
        assert!(ttl > SignedDuration::ZERO, "flash TTL must be positive");
        let cfg = Arc::make_mut(&mut self.config);
        cfg.ttl = ttl;
        self
    }

    /// Configures the maximum serialized server-side payload size in bytes (default 32 KiB).
    ///
    /// # Panics
    ///
    /// Panics if `max_bytes == 0`.
    #[must_use]
    #[track_caller]
    pub fn with_max_payload_bytes(mut self, max_bytes: usize) -> Self {
        assert!(max_bytes > 0, "flash max_payload_bytes must be > 0");
        let cfg = Arc::make_mut(&mut self.config);
        cfg.max_payload_bytes = max_bytes;
        self
    }

    /// Also mounts Topcoat's `CookieLayer` outside `FlashLayer` for apps that use `Flash`
    /// without mounting `cadre-auth`.
    #[must_use]
    pub fn with_cookie_layer(mut self) -> Self {
        let cfg = Arc::make_mut(&mut self.config);
        cfg.mount_cookie_layer = true;
        self
    }

    /// Installs a custom [`FlashErrorObserver`] called if `FlashStore::consume` fails during a
    /// `GET` request (which always fails open so a flash-store hiccup never breaks page loads).
    #[must_use]
    pub fn with_error_observer<O: FlashErrorObserver>(mut self, observer: O) -> Self {
        let cfg = Arc::make_mut(&mut self.config);
        cfg.observer = Some(Arc::new(observer));
        self
    }

    /// Checks Flash configuration invariants (rejecting ephemeral random keys in `Profile::Production`).
    pub fn verify_config(&self) -> std::result::Result<(), FlashConfigError> {
        if self.config.profile == Profile::Production && !self.config.explicit_key {
            return Err(FlashConfigError::MissingProductionKey);
        }
        Ok(())
    }

    /// Verifies both Flash configuration (explicit key in Production) and that `FlashLayer` was
    /// mounted onto `router`.
    pub fn verify(&self, router: &Router) -> std::result::Result<(), FlashConfigError> {
        self.verify_config()?;
        let has_routes = router.routes().next().is_some();
        let mounted = router.context().get::<FlashLayerMounted>().is_some()
            || router
                .routes()
                .any(|r| r.context().get::<FlashLayerMounted>().is_some());
        if has_routes && !mounted {
            return Err(FlashConfigError::FlashLayerNotMounted);
        }
        Ok(())
    }

    /// Panics at startup if [`verify`](Self::verify) detects any configuration or mounting error.
    #[track_caller]
    pub fn assert_valid(&self, router: &Router) {
        if let Err(err) = self.verify(router) {
            panic!("{err}");
        }
    }

    /// Resolved flash cookie name for the configured [`Profile`].
    #[must_use]
    pub fn flash_cookie_name(&self) -> &str {
        &self.config.flash_cookie_name
    }

    /// Resolved guest recipient cookie name for the configured [`Profile`].
    #[must_use]
    pub fn guest_cookie_name(&self) -> &str {
        &self.config.guest_cookie_name
    }

    /// Stores `payload` server-side bound to `(current_recipient, target.as_str(), nonce)`, stages
    /// the authenticated flash nonce cookie (`Max-Age = ttl`) and signed guest cookie if guest,
    /// and returns `303 See Other` to the typed `GET` destination `target`.
    ///
    /// Fails fast with `500` if:
    /// - a `cadre-data` transaction is still open on `cx`, OR
    /// - an uncommitted `SessionCookie` transition is pending on `cx` (call
    ///   `tx.commit_and(session_cookie).await?` first so the flash binds to the new session!).
    #[track_caller]
    pub fn put_redirect<'a>(
        cx: &'a Cx,
        target: RouteUrl<Get>,
        payload: FlashPayload,
    ) -> impl Future<Output = Result<SeeOther>> + Send + 'a {
        let caller = Location::caller();
        async move {
            if let Some(started_at) =
                try_context::<TxTracker>(cx).and_then(TxTracker::active_location)
            {
                return Err(Error::msg(format!(
                    "cannot call `Flash::put_redirect` at {caller} while database transaction started at {started_at} is active; commit or drop `tx` first"
                )));
            }
            if try_context::<RequestRecipient>(cx)
                .is_some_and(RequestRecipient::has_pending_transition)
            {
                return Err(Error::msg(format!(
                    "cannot call `Flash::put_redirect` at {caller} while an uncommitted SessionCookie is pending; commit with `tx.commit_and(session_cookie).await?` first so the flash binds to the new session"
                )));
            }
            let frame = try_context::<FlashFrame>(cx).ok_or_else(|| {
                Error::msg(
                    "cadre_forms::Flash layer is not mounted on this Router (call `.mount(&flash)`)",
                )
            })?;
            let jar = try_cookies(cx).ok_or_else(|| {
                Error::msg(
                    "cadre_forms::Flash ran outside CookieLayer — mount `.mount(&flash)` BEFORE `.mount(&auth)` (or call `Flash::with_cookie_layer()` when not using Auth)",
                )
            })?;

            let cfg = &frame.config;
            let payload_json = serde_json::to_string(&payload)
                .map_err(|e| Error::msg(format!("failed to serialize flash payload: {e}")))?;
            if payload_json.len() > cfg.max_payload_bytes {
                return Err(Error::msg(format!(
                    "flash payload ({} bytes) exceeds configured limit ({} bytes)",
                    payload_json.len(),
                    cfg.max_payload_bytes,
                )));
            }

            let (recipient_hash, maybe_new_guest_cookie) = resolve_or_mint_recipient(cx, jar, cfg)?;

            let mut nonce = [0u8; NONCE_BYTES];
            getrandom::fill(&mut nonce)
                .map_err(|e| Error::msg(format!("OS CSPRNG failed for flash nonce: {e}")))?;
            let nonce_hash = sha256_hex(&nonce);

            let now = cfg.clock.now_utc();
            let expires_at = now
                .checked_add(cfg.ttl)
                .map_err(|e| Error::msg(format!("flash expires_at overflow: {e}")))?;
            let destination = normalize_destination(target.as_str());

            let dest_prefix = sha256_prefix8(destination.as_bytes());
            let recip_prefix = sha256_prefix8(recipient_hash.as_bytes());
            let sealed_flash =
                seal_flash_token(&cfg.key, &nonce, expires_at, &dest_prefix, &recip_prefix);

            // Persist server-side FIRST before staging any cookies!
            cfg.store
                .put_dyn(NewFlashEntry {
                    nonce_hash,
                    recipient_hash,
                    destination,
                    payload_json,
                    expires_at,
                    created_at: now,
                })
                .await?;

            if let Some(guest_cookie_val) = maybe_new_guest_cookie {
                let guest_ttl =
                    SignedDuration::from_secs(cfg.ttl.as_secs().max(MIN_GUEST_COOKIE_TTL_SECS));
                jar.add(cfg.build_cookie(
                    cfg.guest_cookie_name.clone(),
                    guest_cookie_val,
                    guest_ttl,
                ));
            }
            jar.add(cfg.build_cookie(cfg.flash_cookie_name.clone(), sealed_flash, cfg.ttl));

            Ok(target.see_other())
        }
    }

    /// Convenience helper storing collected validation errors + allowlisted old input from
    /// [`InvalidForm`] and returning `303 See Other` to `target`.
    pub async fn redirect_invalid(
        cx: &Cx,
        target: RouteUrl<Get>,
        invalid: InvalidForm,
    ) -> Result<SeeOther> {
        Self::put_redirect(cx, target, invalid.into_payload()).await
    }

    /// Convenience helper flashing a single field-level domain error (e.g. `email` already taken
    /// or `amount_cents` exceeds balance) plus allowlisted old input and redirecting to `target`.
    pub async fn redirect_field_error<T: Flashable>(
        cx: &Cx,
        target: RouteUrl<Get>,
        form: &T,
        field: impl Into<String>,
        message: impl Into<String>,
    ) -> Result<SeeOther> {
        let payload = FlashPayload::default()
            .with_field_error(field, message)
            .with_old(form);
        Self::put_redirect(cx, target, payload).await
    }
}

struct FlashLayer {
    config: Arc<FlashConfig>,
}

impl Layer for FlashLayer {
    fn path(&self) -> Option<&Path> {
        Some(Path::new("/"))
    }

    fn context(&self) -> ContextMap {
        let mut map = ContextMap::new();
        map.insert(FlashLayerMounted);
        map
    }

    fn handle<'cx>(&'cx self, cx: &'cx Cx, body: Body, next: Next<'cx>) -> RouteFuture<'cx> {
        let cfg = Arc::clone(&self.config);
        Box::pin(async move {
            let jar = try_cookies(cx).ok_or_else(|| {
                Error::msg(
                    "cadre_forms::Flash ran outside CookieLayer — mount `.mount(&flash)` BEFORE `.mount(&auth)` (or call `Flash::with_cookie_layer()` when not using Auth)",
                )
            })?;

            let mut consumed: Option<FlashPayload> = None;

            // Only inspect/consume flash on GET requests carrying a flash cookie.
            if method(cx) == Method::GET
                && let Some(cookie) = jar.get(&cfg.flash_cookie_name)
            {
                match unseal_flash_token(&cfg.key, cookie.value()) {
                    None => {
                        // Corrupt, tampered, or rotated-key cookie: clear immediately so subsequent
                        // GETs never carry garbage and hit zero DB queries.
                        jar.add(cfg.build_expired_cookie(cfg.flash_cookie_name.clone()));
                    }
                    Some(token) => {
                        let now = cfg.clock.now_utc();
                        if now >= token.expires_at {
                            // Expired flash cookie: clear immediately with zero DB queries.
                            jar.add(cfg.build_expired_cookie(cfg.flash_cookie_name.clone()));
                        } else {
                            let destination = normalize_destination(uri(cx).path());
                            let dest_prefix = sha256_prefix8(destination.as_bytes());
                            if dest_prefix == token.dest_prefix
                                && let Some(recipient_hash) = read_existing_recipient(cx, jar, &cfg)
                                && sha256_prefix8(recipient_hash.as_bytes())
                                    == token.recipient_prefix
                            {
                                let nonce_hash = sha256_hex(&token.nonce);
                                match cfg
                                    .store
                                    .consume_dyn(&nonce_hash, &recipient_hash, &destination, now)
                                    .await
                                {
                                    Ok(Some(payload_json)) => {
                                        if let Ok(parsed) =
                                            serde_json::from_str::<FlashPayload>(&payload_json)
                                        {
                                            consumed = Some(parsed);
                                        }
                                        jar.add(
                                            cfg.build_expired_cookie(cfg.flash_cookie_name.clone()),
                                        );
                                    }
                                    Ok(None) => {
                                        // Destination, recipient, and expiry all matched the
                                        // authenticated cookie, so the row is already consumed or
                                        // gone: clear the stale cookie to avoid repeat DB writes.
                                        jar.add(
                                            cfg.build_expired_cookie(cfg.flash_cookie_name.clone()),
                                        );
                                    }
                                    Err(err) => {
                                        // Fail open: a flash store outage must never turn GET page
                                        // loads into 500s. Report to observer and continue.
                                        cfg.record_consume_error(cx, &err);
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let frame = FlashFrame {
                config: cfg,
                consumed,
            };
            let child = cx.with(frame);
            next.run(&child, body).await
        })
    }
}

impl Mountable for Flash {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        let mount_cookie = self.config.mount_cookie_layer;
        let b = builder.layer(FlashLayer {
            config: self.config,
        });
        if mount_cookie {
            b.layer(CookieLayer::new())
        } else {
            b
        }
    }
}

impl Mountable for &Flash {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        let mount_cookie = self.config.mount_cookie_layer;
        let b = builder.layer(FlashLayer {
            config: Arc::clone(&self.config),
        });
        if mount_cookie {
            b.layer(CookieLayer::new())
        } else {
            b
        }
    }
}

/// Reads the consumed [`FlashPayload`] for the current `GET` request, if any.
#[must_use]
pub fn flash_payload(cx: &Cx) -> Option<&FlashPayload> {
    try_context::<FlashFrame>(cx).and_then(|f| f.consumed.as_ref())
}

/// Borrows the consumed flash payload for display in the current request.
#[derive(Debug, Clone, Copy)]
pub struct FlashView<'a> {
    payload: Option<&'a FlashPayload>,
}

impl<'a> FlashView<'a> {
    /// Reads the flash payload already delivered to this request.
    #[must_use]
    pub fn from_cx(cx: &'a Cx) -> Self {
        Self {
            payload: flash_payload(cx),
        }
    }

    /// Returns the flashed banner message, if present.
    #[must_use]
    pub fn message(&self) -> Option<&'a str> {
        self.payload.and_then(|payload| payload.message.as_deref())
    }

    /// Returns the allowlisted old value for a field, if present.
    #[must_use]
    pub fn old(&self, field: &str) -> Option<&'a str> {
        self.payload?.old.get(field).map(String::as_str)
    }

    /// Returns all flashed messages for a field in payload order.
    #[must_use]
    pub fn errors(&self, field: &str) -> Vec<&'a str> {
        self.payload
            .into_iter()
            .flat_map(|payload| &payload.errors)
            .filter(|error| error.field == field)
            .map(|error| error.message.as_str())
            .collect()
    }

    /// Returns whether any errors were flashed.
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.payload
            .is_some_and(|payload| !payload.errors.is_empty())
    }
}

/// Reads the consumed flash banner message for the current `GET` request, if any.
#[must_use]
pub fn flash_message(cx: &Cx) -> Option<&str> {
    FlashView::from_cx(cx).message()
}

/// Reads the allowlisted flashed old value for `field`, returning `""` when absent
/// (convenient directly inside `<input value=(flash_old(cx, "reason"))>`).
#[must_use]
pub fn flash_old<'cx>(cx: &'cx Cx, field: &str) -> &'cx str {
    FlashView::from_cx(cx).old(field).unwrap_or_default()
}

/// Reads all flashed validation/domain error messages for `field` on the current `GET` request.
#[must_use]
pub fn flash_field_errors<'cx>(cx: &'cx Cx, field: &str) -> Vec<&'cx str> {
    FlashView::from_cx(cx).errors(field)
}

fn normalize_destination(path: &str) -> String {
    let base = path.split('?').next().unwrap_or(path);
    if base.is_empty() {
        "/".to_owned()
    } else {
        base.to_owned()
    }
}

fn read_existing_recipient(
    cx: &Cx,
    jar: &topcoat::cookie::CookieJar,
    cfg: &FlashConfig,
) -> Option<String> {
    if let Some(auth_id) = try_context::<RequestRecipient>(cx).and_then(RequestRecipient::get) {
        return Some(sha256_hex(auth_id.as_bytes()));
    }
    let cookie = jar.get(&cfg.guest_cookie_name)?;
    let guest_id = unseal_guest_bytes(&cfg.key, cookie.value())?;
    Some(sha256_hex(&guest_id))
}

fn resolve_or_mint_recipient(
    cx: &Cx,
    jar: &topcoat::cookie::CookieJar,
    cfg: &FlashConfig,
) -> Result<(String, Option<String>)> {
    if let Some(existing) = read_existing_recipient(cx, jar, cfg) {
        return Ok((existing, None));
    }
    let mut guest_id = [0u8; NONCE_BYTES];
    getrandom::fill(&mut guest_id)
        .map_err(|e| Error::msg(format!("OS CSPRNG failed for guest flash id: {e}")))?;
    let recipient_hash = sha256_hex(&guest_id);
    let sealed_guest = seal_guest_bytes(&cfg.key, &guest_id);
    Ok((recipient_hash, Some(sealed_guest)))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn sha256_prefix8(bytes: &[u8]) -> [u8; HASH_PREFIX_BYTES] {
    let digest = Sha256::digest(bytes);
    let mut out = [0u8; HASH_PREFIX_BYTES];
    out.copy_from_slice(&digest[..HASH_PREFIX_BYTES]);
    out
}

struct UnsealedFlashToken {
    nonce: [u8; NONCE_BYTES],
    expires_at: Timestamp,
    dest_prefix: [u8; HASH_PREFIX_BYTES],
    recipient_prefix: [u8; HASH_PREFIX_BYTES],
}

fn seal_flash_token(
    key: &[u8; 32],
    nonce: &[u8; NONCE_BYTES],
    expires_at: Timestamp,
    dest_prefix: &[u8; HASH_PREFIX_BYTES],
    recipient_prefix: &[u8; HASH_PREFIX_BYTES],
) -> String {
    let mut buf = [0u8; FLASH_HEAD_LEN + MAC_BYTES];
    buf[0] = FLASH_TOKEN_VERSION;
    buf[1..33].copy_from_slice(nonce);
    buf[33..41].copy_from_slice(&expires_at.as_second().to_be_bytes());
    buf[41..45].copy_from_slice(&expires_at.subsec_nanosecond().to_be_bytes());
    buf[45..53].copy_from_slice(dest_prefix);
    buf[53..61].copy_from_slice(recipient_prefix);
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key");
    mac.update(b"cadre-flash-token-v2:");
    mac.update(&buf[..FLASH_HEAD_LEN]);
    let tag = mac.finalize().into_bytes();
    buf[FLASH_HEAD_LEN..].copy_from_slice(&tag);
    URL_SAFE_NO_PAD.encode(buf)
}

fn unseal_flash_token(key: &[u8; 32], token: &str) -> Option<UnsealedFlashToken> {
    let decoded = URL_SAFE_NO_PAD.decode(token).ok()?;
    if decoded.len() != FLASH_HEAD_LEN + MAC_BYTES || decoded[0] != FLASH_TOKEN_VERSION {
        return None;
    }
    let (head, tag) = decoded.split_at(FLASH_HEAD_LEN);
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key");
    mac.update(b"cadre-flash-token-v2:");
    mac.update(head);
    let expected = mac.finalize().into_bytes();
    if expected.as_slice().ct_eq(tag).unwrap_u8() != 1 {
        return None;
    }
    let mut nonce = [0u8; NONCE_BYTES];
    nonce.copy_from_slice(&head[1..33]);
    let secs = i64::from_be_bytes(head[33..41].try_into().ok()?);
    let nanos = i32::from_be_bytes(head[41..45].try_into().ok()?);
    let expires_at = Timestamp::new(secs, nanos).ok()?;
    let mut dest_prefix = [0u8; HASH_PREFIX_BYTES];
    dest_prefix.copy_from_slice(&head[45..53]);
    let mut recipient_prefix = [0u8; HASH_PREFIX_BYTES];
    recipient_prefix.copy_from_slice(&head[53..61]);
    Some(UnsealedFlashToken {
        nonce,
        expires_at,
        dest_prefix,
        recipient_prefix,
    })
}

fn seal_guest_bytes(key: &[u8; 32], raw: &[u8; NONCE_BYTES]) -> String {
    let mut payload = [0u8; 1 + NONCE_BYTES + MAC_BYTES];
    payload[0] = GUEST_TOKEN_VERSION;
    payload[1..1 + NONCE_BYTES].copy_from_slice(raw);
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key");
    mac.update(b"cadre-flash-guest-v1:");
    mac.update(&payload[..1 + NONCE_BYTES]);
    let tag = mac.finalize().into_bytes();
    payload[1 + NONCE_BYTES..].copy_from_slice(&tag);
    URL_SAFE_NO_PAD.encode(payload)
}

fn unseal_guest_bytes(key: &[u8; 32], token: &str) -> Option<[u8; NONCE_BYTES]> {
    let decoded = URL_SAFE_NO_PAD.decode(token).ok()?;
    if decoded.len() != 1 + NONCE_BYTES + MAC_BYTES || decoded[0] != GUEST_TOKEN_VERSION {
        return None;
    }
    let (head, tag) = decoded.split_at(1 + NONCE_BYTES);
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key");
    mac.update(b"cadre-flash-guest-v1:");
    mac.update(head);
    let expected = mac.finalize().into_bytes();
    if expected.as_slice().ct_eq(tag).unwrap_u8() != 1 {
        return None;
    }
    let mut out = [0u8; NONCE_BYTES];
    out.copy_from_slice(&head[1..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flash_fields_matches_raw_allowlist() {
        struct Form {
            label: String,
            quantity: Option<u32>,
        }
        flash_fields!(Form {
            label => LABEL,
            quantity => QUANTITY = quantity.map(|n| n.to_string()),
        });
        let mut form = Form {
            label: "boxes".into(),
            quantity: Some(3),
        };
        let mut old = FlashOldInput::new();
        form.write_flash_old_input(&mut old);
        assert_eq!(old.get(Form::QUANTITY), Some("3"));
        assert_eq!(
            old.into_map().keys().collect::<Vec<_>>(),
            Form::ALLOWED_RAW_FIELDS
        );
        form.quantity = None;
        let mut old = FlashOldInput::new();
        form.write_flash_old_input(&mut old);
        assert_eq!(old.get(Form::QUANTITY), None);
    }
}
