//! Method-bound, expiring signed URLs (K27).

use std::{
    borrow::Borrow,
    collections::{HashMap, HashSet, hash_map::Entry},
    fmt,
};

use cadre_core::{Clock, Secret};
use hmac::{Hmac, Mac};
use http::Method;
use jiff::{SignedDuration, Timestamp};
use serde::de::DeserializeOwned;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use topcoat::{
    context::Cx,
    router::error::bad_request,
    view::{AttributeValueViewParts, PartsWriter},
};

/// A signed URL configuration, signing, or verification failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignedUrlError {
    InvalidKeyId,
    DuplicateKeyId,
    UnknownKeyId,
    EmptyAudience,
    InvalidTtl,
    UnsupportedMethod,
    InvalidPath,
    InvalidQuery,
    DuplicateQueryName,
    ReservedQueryName,
    MissingSigningFields,
    InvalidExpiry,
    Expired,
    InvalidSignature,
    FieldTooLong,
}

impl fmt::Display for SignedUrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidKeyId => "invalid signed URL key ID",
            Self::DuplicateKeyId => "duplicate signed URL key ID",
            Self::UnknownKeyId => "unknown signed URL key ID",
            Self::EmptyAudience => "signed URL audience must be non-empty",
            Self::InvalidTtl => "signed URL TTL must be positive and within the configured maximum",
            Self::UnsupportedMethod => "signed URLs require GET or HEAD",
            Self::InvalidPath => "invalid or noncanonical signed URL path",
            Self::InvalidQuery => "invalid or noncanonical signed URL query",
            Self::DuplicateQueryName => "duplicate signed URL query parameter name",
            Self::ReservedQueryName => "application query uses a reserved signed URL parameter",
            Self::MissingSigningFields => "signed URL requires kid, exp, and sig",
            Self::InvalidExpiry => "signed URL expiry is invalid or outside the permitted window",
            Self::Expired => "signed URL has expired",
            Self::InvalidSignature => "invalid signed URL signature",
            Self::FieldTooLong => "signed URL field exceeds the v1 length limit",
        })
    }
}

impl std::error::Error for SignedUrlError {}

/// Active signing key and any additional keys accepted during verification.
#[derive(Debug, Clone)]
pub struct SignedUrlKeyRing {
    active_kid: String,
    keys: HashMap<String, Secret<[u8; 32]>>,
}

impl SignedUrlKeyRing {
    /// Creates a key ring whose active key is used for signing.
    pub fn new(
        active_kid: impl Into<String>,
        key: Secret<[u8; 32]>,
    ) -> Result<Self, SignedUrlError> {
        let active_kid = active_kid.into();
        validate_kid(&active_kid)?;
        Ok(Self {
            keys: HashMap::from([(active_kid.clone(), key)]),
            active_kid,
        })
    }

    /// Adds a verification key without changing the active signing key.
    pub fn with_key(
        mut self,
        kid: impl Into<String>,
        key: Secret<[u8; 32]>,
    ) -> Result<Self, SignedUrlError> {
        let kid = kid.into();
        validate_kid(&kid)?;
        match self.keys.entry(kid) {
            Entry::Vacant(slot) => {
                slot.insert(key);
                Ok(self)
            }
            Entry::Occupied(_) => Err(SignedUrlError::DuplicateKeyId),
        }
    }
}

fn validate_kid(kid: &str) -> Result<(), SignedUrlError> {
    if (1..=64).contains(&kid.len())
        && kid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        Ok(())
    } else {
        Err(SignedUrlError::InvalidKeyId)
    }
}

/// Application audience, accepted keys, and maximum link lifetime.
#[derive(Debug, Clone)]
pub struct SignedUrlConfig {
    audience: String,
    key_ring: SignedUrlKeyRing,
    max_ttl: SignedDuration,
}

impl SignedUrlConfig {
    pub fn new(
        audience: impl Into<String>,
        key_ring: SignedUrlKeyRing,
        max_ttl: SignedDuration,
    ) -> Result<Self, SignedUrlError> {
        let audience = audience.into();
        if audience.is_empty() {
            return Err(SignedUrlError::EmptyAudience);
        }
        if max_ttl <= SignedDuration::ZERO {
            return Err(SignedUrlError::InvalidTtl);
        }
        Ok(Self {
            audience,
            key_ring,
            max_ttl,
        })
    }
}

/// An origin-relative signed URL suitable for rendering as an href.
#[derive(Clone, PartialEq, Eq)]
pub struct SignedHref(String);

impl fmt::Display for SignedHref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for SignedHref {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SignedHref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Signing appends sig last and rejects collisions with that query name.
        let (prefix, _) = self
            .0
            .rsplit_once("&sig=")
            .expect("signed href has a signature");
        f.debug_tuple("SignedHref")
            .field(&format!("{prefix}&sig=[REDACTED]"))
            .finish()
    }
}

impl AttributeValueViewParts for SignedHref {
    fn attribute_present(&self) -> bool {
        true
    }

    fn into_view_parts(self, cx: &Cx, parts: &mut PartsWriter<'_>) {
        self.0.into_view_parts(cx, parts);
    }
}

impl AttributeValueViewParts for &SignedHref {
    fn attribute_present(&self) -> bool {
        true
    }

    fn into_view_parts(self, cx: &Cx, parts: &mut PartsWriter<'_>) {
        self.0.as_str().into_view_parts(cx, parts);
    }
}

/// Decoded application query pairs from a verified request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSignedQuery(Vec<(String, String)>);

impl VerifiedSignedQuery {
    #[must_use]
    pub fn pairs(&self) -> &[(String, String)] {
        &self.0
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .binary_search_by(|(key, _)| key.as_str().cmp(name))
            .ok()
            .map(|index| self.0[index].1.as_str())
    }

    /// Decodes the application query into a DTO after removing signing fields.
    pub fn deserialize<T: DeserializeOwned>(&self) -> topcoat::Result<T> {
        let query = encode_query(&self.0);
        serde_urlencoded::from_str(&query)
            .map_err(|_| bad_request("invalid signed URL application query").into())
    }
}

pub(crate) fn supports_method(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD)
}

fn split_target(raw: &str) -> Result<(&str, &str), SignedUrlError> {
    let (path, query) = raw.split_once('?').unwrap_or((raw, ""));
    if !path.starts_with('/') || path.contains("//") {
        return Err(SignedUrlError::InvalidPath);
    }
    for segment in path.split('/') {
        if matches!(segment, "." | "..") {
            return Err(SignedUrlError::InvalidPath);
        }
        validate_path_segment(segment)?;
    }
    Ok((path, query))
}

fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

fn validate_path_segment(segment: &str) -> Result<(), SignedUrlError> {
    let mut raw = segment.as_bytes().iter().copied();
    let mut decoded = Vec::with_capacity(segment.len());
    while let Some(byte) = raw.next() {
        if byte == b'%' {
            let digit = |b| match b {
                b'0'..=b'9' => Ok(b - b'0'),
                b'A'..=b'F' => Ok(b - b'A' + 10),
                _ => Err(SignedUrlError::InvalidPath),
            };
            let hi = digit(raw.next().ok_or(SignedUrlError::InvalidPath)?)?;
            let lo = digit(raw.next().ok_or(SignedUrlError::InvalidPath)?)?;
            let decoded_byte = hi << 4 | lo;
            if is_unreserved(decoded_byte) {
                return Err(SignedUrlError::InvalidPath);
            }
            decoded.push(decoded_byte);
        } else if is_unreserved(byte) || b"!$&'()*+,;=:@".contains(&byte) {
            decoded.push(byte);
        } else {
            return Err(SignedUrlError::InvalidPath);
        }
    }
    let decoded = std::str::from_utf8(&decoded).map_err(|_| SignedUrlError::InvalidPath)?;
    if decoded
        .chars()
        .any(|c| c == '\\' || c.is_control() || (c != ' ' && c.is_whitespace()))
    {
        return Err(SignedUrlError::InvalidPath);
    }
    Ok(())
}

fn encode_query(pairs: &[(String, String)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

fn parse_query(raw: &str) -> Result<Vec<(String, String)>, SignedUrlError> {
    // Match RouteUrl::with_query's form encoding. Re-encoding in input order
    // detects malformed escapes, lossy UTF-8 and alternate spellings.
    let pairs: Vec<_> = form_urlencoded::parse(raw.as_bytes())
        .into_owned()
        .collect();
    if encode_query(&pairs) != raw {
        return Err(SignedUrlError::InvalidQuery);
    }
    let mut seen = HashSet::with_capacity(pairs.len());
    if !pairs.iter().all(|(name, _)| seen.insert(name)) {
        return Err(SignedUrlError::DuplicateQueryName);
    }
    Ok(pairs)
}

fn tag(config: &SignedUrlConfig, fields: [&str; 6]) -> Result<[u8; 32], SignedUrlError> {
    let [_, _, _, _, kid, _] = fields;
    let key = config
        .key_ring
        .keys
        .get(kid)
        .ok_or(SignedUrlError::UnknownKeyId)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key.expose()).expect("HMAC accepts a 32-byte key");
    for field in ["cadre-signed-url-v1", &config.audience]
        .into_iter()
        .chain(fields)
    {
        let len = u32::try_from(field.len()).map_err(|_| SignedUrlError::FieldTooLong)?;
        mac.update(&len.to_be_bytes());
        mac.update(field.as_bytes());
    }
    Ok(mac.finalize().into_bytes().into())
}

/// Signs a canonical origin-relative path and its application query for GET or HEAD.
pub fn sign_url(
    config: &SignedUrlConfig,
    clock: &dyn Clock,
    method: impl Borrow<Method>,
    leaf_name: &str,
    raw_path_and_query: &str,
    ttl: SignedDuration,
) -> Result<SignedHref, SignedUrlError> {
    let method = method.borrow();
    if !supports_method(method) {
        return Err(SignedUrlError::UnsupportedMethod);
    }
    if ttl <= SignedDuration::ZERO || ttl > config.max_ttl {
        return Err(SignedUrlError::InvalidTtl);
    }

    let (path, raw_query) = split_target(raw_path_and_query)?;
    let mut pairs = parse_query(raw_query)?;
    if pairs
        .iter()
        .any(|(name, _)| matches!(name.as_str(), "kid" | "exp" | "sig"))
    {
        return Err(SignedUrlError::ReservedQueryName);
    }
    pairs.sort_unstable();
    let query = encode_query(&pairs);

    let now = clock.now_utc();
    let expiry = now
        .checked_add(ttl)
        .map_err(|_| SignedUrlError::InvalidExpiry)?
        .as_second();
    if expiry <= 0 || expiry <= now.as_second() {
        return Err(SignedUrlError::InvalidExpiry);
    }
    let exp = expiry.to_string();
    let kid = &config.key_ring.active_kid;
    let sig = hex::encode(tag(
        config,
        [leaf_name, method.as_str(), path, &query, kid, &exp],
    )?);
    let separator = if query.is_empty() { "" } else { "&" };
    Ok(SignedHref(format!(
        "{path}?{query}{separator}kid={kid}&exp={exp}&sig={sig}"
    )))
}

/// Verifies a signed request and returns its decoded application query.
pub fn verify_signed_request(
    config: &SignedUrlConfig,
    clock: &dyn Clock,
    method: impl Borrow<Method>,
    leaf_name: &str,
    raw_path_and_query: &str,
) -> Result<VerifiedSignedQuery, SignedUrlError> {
    let method = method.borrow();
    if !supports_method(method) {
        return Err(SignedUrlError::UnsupportedMethod);
    }
    let (path, raw_query) = split_target(raw_path_and_query)?;
    let mut pairs = parse_query(raw_query)?;
    let Some((app, [(kid_name, kid), (exp_name, exp), (sig_name, sig)])) =
        pairs.split_last_chunk::<3>()
    else {
        return Err(SignedUrlError::MissingSigningFields);
    };
    if (kid_name.as_str(), exp_name.as_str(), sig_name.as_str()) != ("kid", "exp", "sig") {
        return Err(SignedUrlError::MissingSigningFields);
    }
    if !app.is_sorted() {
        return Err(SignedUrlError::InvalidQuery);
    }
    validate_kid(kid)?;
    let seconds = exp
        .parse::<i64>()
        .map_err(|_| SignedUrlError::InvalidExpiry)?;
    if seconds <= 0 || seconds.to_string() != *exp {
        return Err(SignedUrlError::InvalidExpiry);
    }
    let expiry = Timestamp::from_second(seconds).map_err(|_| SignedUrlError::InvalidExpiry)?;
    let now = clock.now_utc();
    if now >= expiry {
        return Err(SignedUrlError::Expired);
    }
    // The difference between representable timestamps fits in SignedDuration.
    // This enforces the upper bound even when now + max_ttl exceeds Timestamp::MAX.
    if expiry.duration_since(now) > config.max_ttl {
        return Err(SignedUrlError::InvalidExpiry);
    }

    let mut received = [0; 32];
    if sig.bytes().any(|b| b.is_ascii_uppercase())
        || hex::decode_to_slice(sig, &mut received).is_err()
    {
        return Err(SignedUrlError::InvalidSignature);
    }
    let expected = tag(
        config,
        [
            leaf_name,
            method.as_str(),
            path,
            &encode_query(app),
            kid,
            exp,
        ],
    )?;
    if !bool::from(expected.ct_eq(&received)) {
        return Err(SignedUrlError::InvalidSignature);
    }
    pairs.truncate(pairs.len() - 3);
    Ok(VerifiedSignedQuery(pairs))
}
