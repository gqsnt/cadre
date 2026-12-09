//! Bound, cryptographically authenticated cursor pagination over Toasty's `toasty::stmt::Page<T>`.
//!
//! - [`PerPage<MAX, DEFAULT>`]: bounded page-size scalar that rejects `0` or `> MAX` with `400`.
//! - [`Paged<F>`]: query DTO stripping `cursor` before decoding `F` (safe with `#[serde(deny_unknown_fields)]`)
//!   and implementing `garde::Validate` so `ValidatedQuery<Paged<OrderFilter>>` works out of the box.
//! - [`next_cursor`] / [`open_cursor`]: versioned, bounded, HMAC-SHA256 authenticated wire codec
//!   for `toasty::stmt::Value`, bound to `(tenant, scope, filter, sort, direction, per_page)`.

use std::fmt;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use garde::Validate;
use hmac::{Hmac, Mac};
use jiff::Timestamp;
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{
        self, DeserializeOwned, IntoDeserializer, MapAccess, Visitor, value::Error as DeValueError,
    },
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use toasty_core::stmt::{Value, ValueRecord};
use topcoat::{Error, Result, context::Cx, router::error::bad_request};

use crate::tx::data_frame;

type HmacSha256 = Hmac<Sha256>;

const CURSOR_VERSION: u8 = 1;
const MAC_LEN: usize = 32;
const MAX_CURSOR_BYTES: usize = 2048;
const MAX_VALUE_DEPTH: usize = 4;
const MAX_RECORD_ARITY: usize = 16;

// Wire value type tags (version 1):
const TAG_NULL: u8 = 0;
const TAG_BOOL: u8 = 1;
const TAG_I8: u8 = 2;
const TAG_I16: u8 = 3;
const TAG_I32: u8 = 4;
const TAG_I64: u8 = 5;
const TAG_U8: u8 = 6;
const TAG_U16: u8 = 7;
const TAG_U32: u8 = 8;
const TAG_U64: u8 = 9;
const TAG_STRING: u8 = 10;
const TAG_BYTES: u8 = 11;
const TAG_TIMESTAMP: u8 = 12;
const TAG_RECORD: u8 = 13;
const TAG_UUID: u8 = 14;
const TAG_F32: u8 = 15;
const TAG_F64: u8 = 16;

/// Bounded page-size scalar for query DTOs (`1..=MAX`, defaulting to `DEFAULT`).
///
/// Decoding `0` or any value above `MAX` fails deserialization (yielding `400 Bad Request`
/// in query extractors).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct PerPage<const MAX: u32, const DEFAULT: u32>(u32);

impl<const MAX: u32, const DEFAULT: u32> Default for PerPage<MAX, DEFAULT> {
    fn default() -> Self {
        const {
            assert!(MAX >= 1, "PerPage MAX must be >= 1");
            assert!(
                DEFAULT >= 1 && DEFAULT <= MAX,
                "PerPage DEFAULT must be within 1..=MAX"
            );
        }
        Self(DEFAULT)
    }
}

impl<const MAX: u32, const DEFAULT: u32> PerPage<MAX, DEFAULT> {
    /// Constructs a validated page size, returning `None` if `value == 0 || value > MAX`.
    #[must_use]
    pub const fn new(value: u32) -> Option<Self> {
        const {
            assert!(MAX >= 1, "PerPage MAX must be >= 1");
            assert!(
                DEFAULT >= 1 && DEFAULT <= MAX,
                "PerPage DEFAULT must be within 1..=MAX"
            );
        }
        if value >= 1 && value <= MAX {
            Some(Self(value))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self.0
    }

    #[must_use]
    pub const fn as_usize(self) -> usize {
        self.0 as usize
    }
}

impl<const MAX: u32, const DEFAULT: u32> From<PerPage<MAX, DEFAULT>> for u32 {
    fn from(v: PerPage<MAX, DEFAULT>) -> Self {
        v.0
    }
}

impl<const MAX: u32, const DEFAULT: u32> From<PerPage<MAX, DEFAULT>> for usize {
    fn from(v: PerPage<MAX, DEFAULT>) -> Self {
        v.0 as usize
    }
}

impl<'de, const MAX: u32, const DEFAULT: u32> Deserialize<'de> for PerPage<MAX, DEFAULT> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct PerPageVisitor<const MAX: u32, const DEFAULT: u32>;

        impl<const MAX: u32, const DEFAULT: u32> Visitor<'_> for PerPageVisitor<MAX, DEFAULT> {
            type Value = PerPage<MAX, DEFAULT>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "an integer page size between 1 and {MAX}")
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
                let n = u32::try_from(v)
                    .map_err(|_| E::custom(format!("per_page must be <= {MAX}")))?;
                PerPage::<MAX, DEFAULT>::new(n)
                    .ok_or_else(|| E::custom(format!("per_page must be between 1 and {MAX}")))
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> {
                let n = u32::try_from(v)
                    .map_err(|_| E::custom(format!("per_page must be between 1 and {MAX}")))?;
                PerPage::<MAX, DEFAULT>::new(n)
                    .ok_or_else(|| E::custom(format!("per_page must be between 1 and {MAX}")))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                let n: u32 = v.parse().map_err(|_| {
                    E::custom(format!("per_page must be an integer between 1 and {MAX}"))
                })?;
                PerPage::<MAX, DEFAULT>::new(n)
                    .ok_or_else(|| E::custom(format!("per_page must be between 1 and {MAX}")))
            }
        }

        deserializer.deserialize_any(PerPageVisitor::<MAX, DEFAULT>)
    }
}

impl<const MAX: u32, const DEFAULT: u32> Validate for PerPage<MAX, DEFAULT> {
    type Context = ();

    fn validate_into(
        &self,
        _ctx: &Self::Context,
        parent: &mut dyn FnMut() -> garde::Path,
        report: &mut garde::Report,
    ) {
        if self.0 == 0 || self.0 > MAX {
            report.append(
                parent(),
                garde::Error::new(format!("must be between 1 and {MAX}")),
            );
        }
    }
}

/// Query DTO wrapper separating an opaque `cursor` parameter from the application filter `F`.
///
/// Its hand-written `Deserialize` strips `"cursor"` before forwarding remaining fields to `F`,
/// avoiding `#[serde(flatten)]` URL-encoding traps and keeping `#[serde(deny_unknown_fields)]`
/// working on `F`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paged<F> {
    pub filter: F,
    pub cursor: Option<String>,
}

impl<F: Validate> Validate for Paged<F> {
    type Context = F::Context;

    fn validate_into(
        &self,
        ctx: &Self::Context,
        parent: &mut dyn FnMut() -> garde::Path,
        report: &mut garde::Report,
    ) {
        self.filter.validate_into(ctx, parent, report);
    }
}

impl<F: Serialize> Serialize for Paged<F> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::{Error as SerError, SerializeMap};

        let val = serde_json::to_value(&self.filter)
            .map_err(|e| SerError::custom(format!("failed to serialize Paged filter: {e}")))?;
        let obj = val.as_object().ok_or_else(|| {
            SerError::custom("Paged filter must serialize to a flat key/value struct or map")
        })?;
        let mut map = serializer.serialize_map(None)?;
        for (k, v) in obj {
            if k == "cursor" {
                return Err(SerError::custom(
                    "Paged filter must not contain a reserved `cursor` field",
                ));
            }
            if !v.is_null() {
                map.serialize_entry(k, v)?;
            }
        }
        if let Some(cursor) = &self.cursor {
            map.serialize_entry("cursor", cursor)?;
        }
        map.end()
    }
}

impl<'de, F: DeserializeOwned> Deserialize<'de> for Paged<F> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct PagedVisitor<F>(std::marker::PhantomData<F>);

        impl<'de, F: DeserializeOwned> Visitor<'de> for PagedVisitor<F> {
            type Value = Paged<F>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map of query parameters")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut cursor: Option<String> = None;
                let mut rest: Vec<(String, QueryScalar)> = Vec::new();

                while let Some((k, v)) = map.next_entry::<String, QueryScalar>()? {
                    if k == "cursor" {
                        if cursor.is_some() {
                            return Err(de::Error::duplicate_field("cursor"));
                        }
                        match v {
                            QueryScalar::String(s) => {
                                if !s.is_empty() {
                                    cursor = Some(s);
                                }
                            }
                            QueryScalar::Null => {}
                            _ => return Err(de::Error::custom("cursor must be a string")),
                        }
                    } else {
                        rest.push((k, v));
                    }
                }

                let filter = F::deserialize(QueryMapDeserializer(rest.into_iter()))
                    .map_err(de::Error::custom)?;
                Ok(Paged { filter, cursor })
            }
        }

        deserializer.deserialize_map(PagedVisitor(std::marker::PhantomData))
    }
}

#[derive(Debug, Clone)]
enum QueryScalar {
    Null,
    Bool(bool),
    I64(i64),
    U64(u64),
    F64(f64),
    String(String),
}

impl<'de> Deserialize<'de> for QueryScalar {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ScalarVisitor;
        impl Visitor<'_> for ScalarVisitor {
            type Value = QueryScalar;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a scalar query parameter value")
            }

            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(QueryScalar::Null)
            }

            fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(QueryScalar::Null)
            }

            fn visit_bool<E: de::Error>(self, v: bool) -> std::result::Result<Self::Value, E> {
                Ok(QueryScalar::Bool(v))
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> {
                Ok(QueryScalar::I64(v))
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
                Ok(QueryScalar::U64(v))
            }

            fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<Self::Value, E> {
                Ok(QueryScalar::F64(v))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                Ok(QueryScalar::String(v.to_owned()))
            }

            fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Self::Value, E> {
                Ok(QueryScalar::String(v))
            }
        }
        deserializer.deserialize_any(ScalarVisitor)
    }
}

struct QueryMapDeserializer(std::vec::IntoIter<(String, QueryScalar)>);

impl<'de> Deserializer<'de> for QueryMapDeserializer {
    type Error = DeValueError;

    fn deserialize_any<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        visitor.visit_map(QueryMapAccess {
            iter: self.0,
            current_value: None,
        })
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

struct QueryMapAccess {
    iter: std::vec::IntoIter<(String, QueryScalar)>,
    current_value: Option<QueryScalar>,
}

impl<'de> MapAccess<'de> for QueryMapAccess {
    type Error = DeValueError;

    fn next_key_seed<K: de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> std::result::Result<Option<K::Value>, Self::Error> {
        match self.iter.next() {
            Some((k, v)) => {
                self.current_value = Some(v);
                seed.deserialize(k.into_deserializer()).map(Some)
            }
            None => Ok(None),
        }
    }

    fn next_value_seed<V: de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        let v = self
            .current_value
            .take()
            .expect("next_value_seed called without key");
        seed.deserialize(v)
    }
}

macro_rules! parse_scalar_int {
    ($method:ident, $visit:ident, $ty:ty) => {
        fn $method<V: Visitor<'de>>(
            self,
            visitor: V,
        ) -> std::result::Result<V::Value, Self::Error> {
            match self {
                QueryScalar::String(s) => {
                    let parsed: $ty = s.parse().map_err(de::Error::custom)?;
                    visitor.$visit(parsed)
                }
                QueryScalar::I64(n) => {
                    let parsed: $ty = n.try_into().map_err(de::Error::custom)?;
                    visitor.$visit(parsed)
                }
                QueryScalar::U64(n) => {
                    let parsed: $ty = n.try_into().map_err(de::Error::custom)?;
                    visitor.$visit(parsed)
                }
                other => other.deserialize_any(visitor),
            }
        }
    };
}

impl<'de> Deserializer<'de> for QueryScalar {
    type Error = DeValueError;

    fn deserialize_any<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        match self {
            QueryScalar::Null => visitor.visit_unit(),
            QueryScalar::Bool(b) => visitor.visit_bool(b),
            QueryScalar::I64(n) => visitor.visit_i64(n),
            QueryScalar::U64(n) => visitor.visit_u64(n),
            QueryScalar::F64(n) => visitor.visit_f64(n),
            QueryScalar::String(s) => visitor.visit_string(s),
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        match self {
            QueryScalar::Bool(b) => visitor.visit_bool(b),
            QueryScalar::String(s) => {
                let b: bool = s.parse().map_err(de::Error::custom)?;
                visitor.visit_bool(b)
            }
            other => other.deserialize_any(visitor),
        }
    }

    parse_scalar_int!(deserialize_i8, visit_i8, i8);
    parse_scalar_int!(deserialize_i16, visit_i16, i16);
    parse_scalar_int!(deserialize_i32, visit_i32, i32);
    parse_scalar_int!(deserialize_i64, visit_i64, i64);
    parse_scalar_int!(deserialize_u8, visit_u8, u8);
    parse_scalar_int!(deserialize_u16, visit_u16, u16);
    parse_scalar_int!(deserialize_u32, visit_u32, u32);
    parse_scalar_int!(deserialize_u64, visit_u64, u64);

    fn deserialize_f32<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        match self {
            QueryScalar::F64(n) => visitor.visit_f32(n as f32),
            QueryScalar::String(s) => {
                let n: f32 = s.parse().map_err(de::Error::custom)?;
                visitor.visit_f32(n)
            }
            other => other.deserialize_any(visitor),
        }
    }

    fn deserialize_f64<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        match self {
            QueryScalar::F64(n) => visitor.visit_f64(n),
            QueryScalar::String(s) => {
                let n: f64 = s.parse().map_err(de::Error::custom)?;
                visitor.visit_f64(n)
            }
            other => other.deserialize_any(visitor),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        match self {
            QueryScalar::Null => visitor.visit_none(),
            other => visitor.visit_some(other),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        match self {
            QueryScalar::String(s) => visitor.visit_enum(s.into_deserializer()),
            other => other.deserialize_any(visitor),
        }
    }

    serde::forward_to_deserialize_any! {
        i128 u128 char str string bytes byte_buf unit unit_struct
        seq tuple tuple_struct map struct identifier ignored_any
    }
}

/// Seals Toasty's `page.next_cursor` into a URL-safe, HMAC-SHA256 authenticated opaque cursor
/// bound to `binding` (e.g. `(org_id, "orders-v1", &filter, "id", "desc", per_page)`).
pub fn next_cursor<B: Serialize, T>(
    cx: &Cx,
    binding: &B,
    page: &toasty::stmt::Page<T>,
) -> Result<Option<String>> {
    let Some(cursor_val) = page.next_cursor.as_ref() else {
        return Ok(None);
    };
    let key = data_frame(cx)?.cursor_key();
    seal_cursor(key, binding, cursor_val).map(Some)
}

/// Verifies and decodes an opaque cursor produced by [`next_cursor`], checking the version byte,
/// HMAC-SHA256 tag, `binding` match, and strict wire value bounds.
///
/// Any malformed, tampered, or mismatched-binding cursor fails with `400 Bad Request`.
pub fn open_cursor<B: Serialize>(cx: &Cx, binding: &B, token: &str) -> Result<Value> {
    let key = data_frame(cx)?.cursor_key();
    unseal_cursor(key, binding, token)
}

fn binding_digest<B: Serialize>(binding: &B) -> Result<[u8; 32]> {
    let json = serde_json::to_vec(binding)
        .map_err(|e| Error::msg(format!("failed to serialize cursor binding: {e}")))?;
    let hash = Sha256::digest(&json);
    let mut out = [0u8; 32];
    out.copy_from_slice(&hash);
    Ok(out)
}

fn compute_mac(key: &[u8; 32], binding_hash: &[u8; 32], payload: &[u8]) -> [u8; MAC_LEN] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key size");
    mac.update(b"cadre-cursor-v1:");
    mac.update(binding_hash);
    mac.update(payload);
    let result = mac.finalize().into_bytes();
    let mut out = [0u8; MAC_LEN];
    out.copy_from_slice(&result);
    out
}

pub(crate) fn seal_cursor<B: Serialize>(
    key: &[u8; 32],
    binding: &B,
    value: &Value,
) -> Result<String> {
    let binding_hash = binding_digest(binding)?;
    let mut payload = Vec::with_capacity(64);
    payload.push(CURSOR_VERSION);
    encode_value(value, 0, &mut payload)?;
    if payload.len() + MAC_LEN > MAX_CURSOR_BYTES {
        return Err(Error::msg("encoded cursor exceeds maximum byte length"));
    }
    let mac = compute_mac(key, &binding_hash, &payload);
    payload.extend_from_slice(&mac);
    Ok(URL_SAFE_NO_PAD.encode(&payload))
}

pub(crate) fn unseal_cursor<B: Serialize>(
    key: &[u8; 32],
    binding: &B,
    token: &str,
) -> Result<Value> {
    if token.is_empty() || token.len() > MAX_CURSOR_BYTES * 2 {
        return Err(bad_request("invalid cursor").into());
    }
    let raw = URL_SAFE_NO_PAD
        .decode(token)
        .map_err(|_| bad_request("invalid cursor"))?;
    if raw.len() > MAX_CURSOR_BYTES || raw.len() < 1 + MAC_LEN {
        return Err(bad_request("invalid cursor").into());
    }
    let (payload, tag) = raw.split_at(raw.len() - MAC_LEN);
    if payload[0] != CURSOR_VERSION {
        return Err(bad_request("invalid cursor").into());
    }
    let binding_hash = binding_digest(binding)?;
    let expected = compute_mac(key, &binding_hash, payload);
    if expected.ct_eq(tag).unwrap_u8() != 1 {
        return Err(bad_request("invalid cursor").into());
    }

    let mut pos = 1;
    let val = decode_value(payload, &mut pos, 0).map_err(|()| bad_request("invalid cursor"))?;
    if pos != payload.len() {
        return Err(bad_request("invalid cursor").into());
    }
    Ok(val)
}

fn encode_value(value: &Value, depth: usize, out: &mut Vec<u8>) -> Result<()> {
    if depth > MAX_VALUE_DEPTH {
        return Err(Error::msg("cursor value nesting exceeds maximum depth"));
    }
    if out.len() > MAX_CURSOR_BYTES {
        return Err(Error::msg("encoded cursor exceeds maximum byte length"));
    }
    match value {
        Value::Null => out.push(TAG_NULL),
        Value::Bool(b) => {
            out.push(TAG_BOOL);
            out.push(u8::from(*b));
        }
        Value::I8(n) => {
            out.push(TAG_I8);
            out.extend_from_slice(&n.to_be_bytes());
        }
        Value::I16(n) => {
            out.push(TAG_I16);
            out.extend_from_slice(&n.to_be_bytes());
        }
        Value::I32(n) => {
            out.push(TAG_I32);
            out.extend_from_slice(&n.to_be_bytes());
        }
        Value::I64(n) => {
            out.push(TAG_I64);
            out.extend_from_slice(&n.to_be_bytes());
        }
        Value::U8(n) => {
            out.push(TAG_U8);
            out.push(*n);
        }
        Value::U16(n) => {
            out.push(TAG_U16);
            out.extend_from_slice(&n.to_be_bytes());
        }
        Value::U32(n) => {
            out.push(TAG_U32);
            out.extend_from_slice(&n.to_be_bytes());
        }
        Value::U64(n) => {
            out.push(TAG_U64);
            out.extend_from_slice(&n.to_be_bytes());
        }
        Value::String(s) => {
            let len = u32::try_from(s.len())
                .map_err(|_| Error::msg("cursor string exceeds length limit"))?;
            out.push(TAG_STRING);
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        Value::Bytes(b) => {
            let len = u32::try_from(b.len())
                .map_err(|_| Error::msg("cursor bytes exceed length limit"))?;
            out.push(TAG_BYTES);
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(b);
        }
        Value::Timestamp(ts) => {
            out.push(TAG_TIMESTAMP);
            out.extend_from_slice(&ts.as_second().to_be_bytes());
            out.extend_from_slice(&ts.subsec_nanosecond().to_be_bytes());
        }
        Value::Record(rec) => {
            if rec.fields.len() > MAX_RECORD_ARITY {
                return Err(Error::msg("cursor record exceeds maximum arity"));
            }
            out.push(TAG_RECORD);
            out.push(rec.fields.len() as u8);
            for field in &rec.fields {
                encode_value(field, depth + 1, out)?;
            }
        }
        Value::Uuid(id) => {
            out.push(TAG_UUID);
            out.extend_from_slice(id.as_bytes());
        }
        Value::F32(n) => {
            if n.is_nan() {
                return Err(Error::msg("cursor cannot encode NaN float"));
            }
            let normalized = if *n == 0.0 { 0.0_f32 } else { *n };
            out.push(TAG_F32);
            out.extend_from_slice(&normalized.to_be_bytes());
        }
        Value::F64(n) => {
            if n.is_nan() {
                return Err(Error::msg("cursor cannot encode NaN float"));
            }
            let normalized = if *n == 0.0 { 0.0_f64 } else { *n };
            out.push(TAG_F64);
            out.extend_from_slice(&normalized.to_be_bytes());
        }
        other => {
            return Err(Error::msg(format!(
                "unsupported Toasty cursor Value variant: {other:?}"
            )));
        }
    }
    Ok(())
}

fn read_bytes<'a>(buf: &'a [u8], pos: &mut usize, n: usize) -> std::result::Result<&'a [u8], ()> {
    let end = pos.checked_add(n).ok_or(())?;
    if end > buf.len() {
        return Err(());
    }
    let slice = &buf[*pos..end];
    *pos = end;
    Ok(slice)
}

fn decode_value(buf: &[u8], pos: &mut usize, depth: usize) -> std::result::Result<Value, ()> {
    if depth > MAX_VALUE_DEPTH {
        return Err(());
    }
    let tag = read_bytes(buf, pos, 1)?[0];
    match tag {
        TAG_NULL => Ok(Value::Null),
        TAG_BOOL => match read_bytes(buf, pos, 1)?[0] {
            0 => Ok(Value::Bool(false)),
            1 => Ok(Value::Bool(true)),
            _ => Err(()),
        },
        TAG_I8 => Ok(Value::I8(i8::from_be_bytes([read_bytes(buf, pos, 1)?[0]]))),
        TAG_I16 => Ok(Value::I16(i16::from_be_bytes(
            read_bytes(buf, pos, 2)?.try_into().map_err(|_| ())?,
        ))),
        TAG_I32 => Ok(Value::I32(i32::from_be_bytes(
            read_bytes(buf, pos, 4)?.try_into().map_err(|_| ())?,
        ))),
        TAG_I64 => Ok(Value::I64(i64::from_be_bytes(
            read_bytes(buf, pos, 8)?.try_into().map_err(|_| ())?,
        ))),
        TAG_U8 => Ok(Value::U8(read_bytes(buf, pos, 1)?[0])),
        TAG_U16 => Ok(Value::U16(u16::from_be_bytes(
            read_bytes(buf, pos, 2)?.try_into().map_err(|_| ())?,
        ))),
        TAG_U32 => Ok(Value::U32(u32::from_be_bytes(
            read_bytes(buf, pos, 4)?.try_into().map_err(|_| ())?,
        ))),
        TAG_U64 => Ok(Value::U64(u64::from_be_bytes(
            read_bytes(buf, pos, 8)?.try_into().map_err(|_| ())?,
        ))),
        TAG_STRING => {
            let len =
                u32::from_be_bytes(read_bytes(buf, pos, 4)?.try_into().map_err(|_| ())?) as usize;
            let bytes = read_bytes(buf, pos, len)?;
            let s = std::str::from_utf8(bytes).map_err(|_| ())?.to_owned();
            Ok(Value::String(s))
        }
        TAG_BYTES => {
            let len =
                u32::from_be_bytes(read_bytes(buf, pos, 4)?.try_into().map_err(|_| ())?) as usize;
            let bytes = read_bytes(buf, pos, len)?;
            Ok(Value::Bytes(bytes.to_vec()))
        }
        TAG_TIMESTAMP => {
            let secs = i64::from_be_bytes(read_bytes(buf, pos, 8)?.try_into().map_err(|_| ())?);
            let nanos = i32::from_be_bytes(read_bytes(buf, pos, 4)?.try_into().map_err(|_| ())?);
            let ts = Timestamp::new(secs, nanos).map_err(|_| ())?;
            Ok(Value::Timestamp(ts))
        }
        TAG_RECORD => {
            let arity = read_bytes(buf, pos, 1)?[0] as usize;
            if arity > MAX_RECORD_ARITY {
                return Err(());
            }
            let mut fields = Vec::with_capacity(arity);
            for _ in 0..arity {
                fields.push(decode_value(buf, pos, depth + 1)?);
            }
            Ok(Value::Record(ValueRecord::from_vec(fields)))
        }
        TAG_UUID => {
            let bytes: [u8; 16] = read_bytes(buf, pos, 16)?.try_into().map_err(|_| ())?;
            Ok(Value::Uuid(uuid::Uuid::from_bytes(bytes)))
        }
        TAG_F32 => {
            let n = f32::from_be_bytes(read_bytes(buf, pos, 4)?.try_into().map_err(|_| ())?);
            if n.is_nan() {
                return Err(());
            }
            Ok(Value::F32(n))
        }
        TAG_F64 => {
            let n = f64::from_be_bytes(read_bytes(buf, pos, 8)?.try_into().map_err(|_| ())?);
            if n.is_nan() {
                return Err(());
            }
            Ok(Value::F64(n))
        }
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_codec_round_trips_composite_record_and_rejects_tampering_or_wrong_binding() {
        let key = [42u8; 32];
        let ts = Timestamp::new(1_750_000_000, 123_456_789).unwrap();
        let val = Value::Record(ValueRecord::from_vec(vec![
            Value::I64(42),
            Value::String("ORD-042".into()),
            Value::Timestamp(ts),
            Value::Uuid(uuid::Uuid::from_u128(
                0x0192_8374_6556_4738_92a1_b2c3_d4e5_f607,
            )),
            Value::F64(12.5),
            Value::Null,
            Value::Bool(true),
        ]));
        let binding_a = (1_u64, "orders-v1", "desc", 25_u32);
        let binding_b = (2_u64, "orders-v1", "desc", 25_u32);

        let token = seal_cursor(&key, &binding_a, &val).unwrap();
        let decoded = unseal_cursor(&key, &binding_a, &token).unwrap();
        assert_eq!(decoded, val);

        // Wrong tenant / binding must be rejected with 400!
        assert!(unseal_cursor(&key, &binding_b, &token).is_err());

        // Single flipped character must be rejected with 400!
        let mut tampered = token.into_bytes();
        tampered[4] = if tampered[4] == b'A' { b'B' } else { b'A' };
        let tampered = String::from_utf8(tampered).unwrap();
        assert!(unseal_cursor(&key, &binding_a, &tampered).is_err());
    }

    #[test]
    fn paged_strips_cursor_even_with_deny_unknown_fields() {
        #[derive(Debug, Deserialize, PartialEq)]
        #[serde(deny_unknown_fields)]
        struct Filter {
            #[serde(default)]
            per_page: PerPage<50, 25>,
            #[serde(default)]
            q: Option<String>,
        }

        let parsed: Paged<Filter> =
            serde_urlencoded::from_str("cursor=abc123&per_page=10&q=hello").unwrap();
        assert_eq!(parsed.cursor.as_deref(), Some("abc123"));
        assert_eq!(parsed.filter.per_page.as_u32(), 10);
        assert_eq!(parsed.filter.q.as_deref(), Some("hello"));

        let default_parsed: Paged<Filter> = serde_urlencoded::from_str("").unwrap();
        assert_eq!(default_parsed.cursor, None);
        assert_eq!(default_parsed.filter.per_page.as_u32(), 25);

        // Out-of-bounds per_page and duplicate cursor query parameters fail cleanly!
        assert!(serde_urlencoded::from_str::<Paged<Filter>>("per_page=0").is_err());
        assert!(serde_urlencoded::from_str::<Paged<Filter>>("per_page=51").is_err());
        assert!(serde_urlencoded::from_str::<Paged<Filter>>("cursor=a&cursor=b").is_err());
    }
}
