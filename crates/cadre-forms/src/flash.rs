//! Server-side, consume-once PRG Flash & allowlisted old-input repopulation (Module 4.1, K18).
//!
//! Security & ergonomic guarantees:
//! - **Allowlist + defense-in-depth sensitive stripping:** Only types implementing [`Flashable`]
//!   contribute old input, and [`FlashOldInput::insert`] strips sensitive field names (password,
//!   secret, token, csrf, api_key, private_key, cvv, ssn) even if accidentally allowlisted.
//! - **Server-side payload, tiny authenticated cookie nonce:** The flash cookie (`__Host-cadre_flash`
//!   in `Production`/`Test`) holds ONLY an HMAC-SHA256 authenticated 32-byte random nonce (~90 bytes),
//!   never the payload.
//! - **Bound to `(recipient, destination, nonce)`:** Authenticated requests bind to their active
//!   session (including a newly committed same-request `login_in_tx` session!); guest requests
//!   receive a signed `__Host-cadre_guest` cookie. Wrong recipient or wrong destination discloses
//!   nothing and does NOT delete the entry.
//! - **Atomic consume-once on `GET`:** [`FlashStore::consume`] performs an atomic single-row
//!   read-and-delete (`DELETE ... RETURNING` in `cadre-data::ToastyFlashStore`), so two concurrent
//!   or replayed `GET` requests disclose at most once.
//! - **Typed `GET` destinations only:** Redirect helpers take [`RouteUrl<Get>`], making redirects
//!   to `POST` routes or raw unvalidated `Referer` strings impossible at compile time.

use std::{collections::BTreeMap, future::Future, panic::Location, sync::Arc};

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
    context::{Cx, try_context},
    cookie::{Cookie, Cookies, SameSite, try_cookies},
    router::{
        Body, Layer, Next, Path, RouteFuture, RouterBuilder,
        content::Form,
        error::SeeOther,
        request::{FromRequest, method, uri},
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
const DEFAULT_MAX_PAYLOAD_BYTES: usize = 32 * 1024;
const TOKEN_VERSION: u8 = 1;
const NONCE_BYTES: usize = 32;
const MAC_BYTES: usize = 32;

const SENSITIVE_SUBSTRINGS: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "secret",
    "token",
    "csrf",
    "api_key",
    "apikey",
    "private_key",
    "cvv",
    "cvc",
    "ssn",
];

fn is_sensitive_field_name(field: &str) -> bool {
    let lower = field.to_ascii_lowercase();
    SENSITIVE_SUBSTRINGS.iter().any(|s| lower.contains(s))
}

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
    /// (`password`, `secret`, `token`, `csrf`, `api_key`, `private_key`, `cvv`, `ssn`, etc.).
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
pub trait Flashable {
    /// Writes ONLY non-sensitive allowlisted fields into `out`.
    fn write_flash_old_input(&self, out: &mut FlashOldInput);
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

/// Decoded but not-yet-validated HTML form extractor for handlers that want PRG flash
/// repopulation on invalid submissions (instead of an inline `422` from `ValidatedForm<T>`).
///
/// Raw fields are private — the only way to read the form is [`validate`](Self::validate),
/// which yields either an unforgeable [`Validated<T>`] proof or an [`InvalidForm`] ready to
/// pass straight into [`Flash::redirect_invalid`].
pub struct FlashForm<T>(T);

impl<T> FlashForm<T>
where
    T: Validate + Flashable,
    T::Context: Default,
{
    /// Runs `garde::Validate`: returns `Ok(Validated<T>)` on success, or `Err(InvalidForm)`
    /// containing all collected field errors plus allowlisted, sensitive-stripped old input.
    pub fn validate(self) -> std::result::Result<Validated<T>, InvalidForm> {
        let mut old = FlashOldInput::new();
        self.0.write_flash_old_input(&mut old);
        match Validated::check(self.0) {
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
}

impl<T> FromRequest for FlashForm<T>
where
    T: DeserializeOwned + Validate + Flashable + Send + 'static,
    T::Context: Default,
{
    async fn from_request(cx: &Cx, body: Body) -> Result<Self> {
        let Form(raw): Form<T> = Form::from_request(cx, body).await?;
        Ok(Self(raw))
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
    ttl: SignedDuration,
    max_payload_bytes: usize,
}

impl FlashConfig {
    fn build_cookie(&self, name: String, value: String) -> Cookie<'static> {
        Cookie::build((name, value))
            .path("/")
            .http_only(true)
            .secure(self.profile.secure_cookies())
            .same_site(SameSite::Lax)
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
}

/// Request-scoped flash context installed by [`FlashLayer`].
#[derive(Clone)]
struct FlashFrame {
    config: Arc<FlashConfig>,
    consumed: Option<FlashPayload>,
}

/// Server-side consume-once PRG Flash handle mounted onto a Topcoat [`RouterBuilder`].
///
/// Mount `.mount(&flash)` **BEFORE** `.mount(&auth)` so Topcoat's `Some("/")` LIFO ordering runs
/// `CookieLayer` → `AuthLayer` → `FlashLayer` → Handler. If accidentally mounted in the wrong
/// order, `FlashLayer` detects the missing `CookieLayer` immediately and fails closed (`500`)
/// naming the exact fix!
#[derive(Clone)]
pub struct Flash {
    config: Arc<FlashConfig>,
}

impl std::fmt::Debug for Flash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Flash")
            .field("profile", &self.config.profile)
            .field("flash_cookie_name", &self.config.flash_cookie_name)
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
    /// Configure a persistent 32-byte key via [`with_key`](Self::with_key) in multi-instance
    /// deployments or tests.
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
                ttl: SignedDuration::from_secs(DEFAULT_FLASH_TTL_SECS),
                max_payload_bytes: DEFAULT_MAX_PAYLOAD_BYTES,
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

    /// Installs an explicit 32-byte HMAC secret key for authenticating flash and guest cookies.
    #[must_use]
    pub fn with_key(mut self, key: [u8; 32]) -> Self {
        let cfg = Arc::make_mut(&mut self.config);
        cfg.key = key;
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
    /// the authenticated flash nonce cookie (and signed guest cookie if unauthenticated), and
    /// returns `303 See Other` to the typed `GET` destination `target`.
    ///
    /// Fails fast with `500` if a `cadre-data` transaction is still open on `cx` (call
    /// `tx.commit().await?` first so rolled-back mutations never flash).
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
            let frame = try_context::<FlashFrame>(cx).ok_or_else(|| {
                Error::msg(
                    "cadre_forms::Flash layer is not mounted on this Router (call `.mount(&flash)`)",
                )
            })?;
            let jar = try_cookies(cx).ok_or_else(|| {
                Error::msg(
                    "cadre_forms::Flash ran outside CookieLayer — mount `.mount(&flash)` BEFORE `.mount(&auth)` (or inside `CookieLayer`)",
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
            let sealed_nonce = seal_bytes(&cfg.key, b"cadre-flash-nonce-v1:", &nonce);

            let now = cfg.clock.now_utc();
            let expires_at = now
                .checked_add(cfg.ttl)
                .map_err(|e| Error::msg(format!("flash expires_at overflow: {e}")))?;
            let destination = normalize_destination(target.as_str());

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
                jar.add(cfg.build_cookie(cfg.guest_cookie_name.clone(), guest_cookie_val));
            }
            jar.add(cfg.build_cookie(cfg.flash_cookie_name.clone(), sealed_nonce));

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

    fn handle<'cx>(&'cx self, cx: &'cx Cx, body: Body, next: Next<'cx>) -> RouteFuture<'cx> {
        let cfg = Arc::clone(&self.config);
        Box::pin(async move {
            let jar = try_cookies(cx).ok_or_else(|| {
                Error::msg(
                    "cadre_forms::Flash ran outside CookieLayer — mount `.mount(&flash)` BEFORE `.mount(&auth)` (or inside `CookieLayer`)",
                )
            })?;

            let mut consumed: Option<FlashPayload> = None;

            // Only consume flash on GET requests carrying a valid sealed flash nonce cookie.
            if method(cx) == Method::GET
                && let Some(cookie) = jar.get(&cfg.flash_cookie_name)
                && let Some(nonce) =
                    unseal_bytes(&cfg.key, b"cadre-flash-nonce-v1:", cookie.value())
                && let Some(recipient_hash) = read_existing_recipient(cx, jar, &cfg)
            {
                let nonce_hash = sha256_hex(&nonce);
                let destination = normalize_destination(uri(cx).path());
                let now = cfg.clock.now_utc();
                if let Some(payload_json) = cfg
                    .store
                    .consume_dyn(&nonce_hash, &recipient_hash, &destination, now)
                    .await?
                {
                    if let Ok(parsed) = serde_json::from_str::<FlashPayload>(&payload_json) {
                        consumed = Some(parsed);
                    }
                    // Clear the consumed flash nonce cookie so subsequent GETs skip DB lookup.
                    jar.add(cfg.build_expired_cookie(cfg.flash_cookie_name.clone()));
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
        builder.layer(FlashLayer {
            config: self.config,
        })
    }
}

impl Mountable for &Flash {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder.layer(FlashLayer {
            config: Arc::clone(&self.config),
        })
    }
}

/// Reads the consumed [`FlashPayload`] for the current `GET` request, if any.
#[must_use]
pub fn flash_payload(cx: &Cx) -> Option<&FlashPayload> {
    try_context::<FlashFrame>(cx).and_then(|f| f.consumed.as_ref())
}

/// Reads the consumed flash banner message for the current `GET` request, if any.
#[must_use]
pub fn flash_message(cx: &Cx) -> Option<&str> {
    flash_payload(cx).and_then(|p| p.message.as_deref())
}

/// Reads the allowlisted flashed old value for `field`, returning `""` when absent
/// (convenient directly inside `<input value=(flash_old(cx, "reason"))>`).
#[must_use]
pub fn flash_old<'cx>(cx: &'cx Cx, field: &str) -> &'cx str {
    flash_payload(cx)
        .and_then(|p| p.old.get(field))
        .map_or("", String::as_str)
}

/// Reads all flashed validation/domain error messages for `field` on the current `GET` request.
#[must_use]
pub fn flash_field_errors<'cx>(cx: &'cx Cx, field: &str) -> Vec<&'cx str> {
    flash_payload(cx)
        .map(|p| {
            p.errors
                .iter()
                .filter(|e| e.field == field)
                .map(|e| e.message.as_str())
                .collect()
        })
        .unwrap_or_default()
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
    let guest_id = unseal_bytes(&cfg.key, b"cadre-flash-guest-v1:", cookie.value())?;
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
    let sealed_guest = seal_bytes(&cfg.key, b"cadre-flash-guest-v1:", &guest_id);
    Ok((recipient_hash, Some(sealed_guest)))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn seal_bytes(key: &[u8; 32], domain: &[u8], raw: &[u8; NONCE_BYTES]) -> String {
    let mut payload = [0u8; 1 + NONCE_BYTES + MAC_BYTES];
    payload[0] = TOKEN_VERSION;
    payload[1..1 + NONCE_BYTES].copy_from_slice(raw);
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key");
    mac.update(domain);
    mac.update(&payload[..1 + NONCE_BYTES]);
    let tag = mac.finalize().into_bytes();
    payload[1 + NONCE_BYTES..].copy_from_slice(&tag);
    URL_SAFE_NO_PAD.encode(payload)
}

fn unseal_bytes(key: &[u8; 32], domain: &[u8], token: &str) -> Option<[u8; NONCE_BYTES]> {
    let decoded = URL_SAFE_NO_PAD.decode(token).ok()?;
    if decoded.len() != 1 + NONCE_BYTES + MAC_BYTES || decoded[0] != TOKEN_VERSION {
        return None;
    }
    let (head, tag) = decoded.split_at(1 + NONCE_BYTES);
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key");
    mac.update(domain);
    mac.update(head);
    let expected = mac.finalize().into_bytes();
    if expected.as_slice().ct_eq(tag).unwrap_u8() != 1 {
        return None;
    }
    let mut out = [0u8; NONCE_BYTES];
    out.copy_from_slice(&head[1..]);
    Some(out)
}
