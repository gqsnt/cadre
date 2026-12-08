//! Strict RFC 3986 single-segment percent-encoding and wire decoding.
//!
//! Topcoat's `raw_path_params` decodes invalid UTF-8 lossily (`from_utf8_lossy`).
//! On ingress, `cadre-route` inspects the raw matched URI path so malformed
//! `%XX` escapes and invalid UTF-8 fail closed with `400 Bad Request` instead
//! of silently becoming U+FFFD.

use std::fmt;

use topcoat::{Result, router::error::bad_request};

/// Errors produced when binding typed parameters into a concrete URL path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlError {
    /// A capture formatted to an empty string, `.`, or `..`.
    ForbiddenSegment { name: &'static str, value: String },
    /// The formatted capture failed round-trip validation through its own `FromStr`.
    InvalidValue { name: &'static str, value: String },
}

impl fmt::Display for UrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ForbiddenSegment { name, value } => {
                write!(
                    f,
                    "path parameter `{name}` formatted to forbidden segment `{value}`"
                )
            }
            Self::InvalidValue { name, value } => {
                write!(
                    f,
                    "path parameter `{name}` formatted to `{value}`, which does not parse back"
                )
            }
        }
    }
}

impl std::error::Error for UrlError {}

/// Validates a static literal segment added via `Scope::lit`.
///
/// Restricts literals to non-empty RFC 3986 ASCII unreserved characters
/// (`A-Z`, `a-z`, `0-9`, `-`, `.`, `_`, `~`, excluding `.` and `..`), so:
/// - Topcoat `(group)` segments, `{param}` braces, `/`, `?`, `#`, `%`, and whitespace are rejected immediately at `.lit(...)`.
/// - Browsers transmit the literal verbatim without percent-encoding drift against `matchit`.
#[track_caller]
pub(crate) fn validate_literal_segment(seg: &str) {
    assert!(
        !seg.is_empty(),
        "Scope::lit requires a non-empty single path segment (got \"\")"
    );
    assert!(
        seg != "." && seg != "..",
        "Scope::lit forbids dot segments (got \"{seg}\")"
    );
    assert!(
        seg.bytes().all(is_unreserved),
        "Scope::lit requires ASCII RFC 3986 unreserved bytes (`A-Za-z0-9-._~`) so browsers and Topcoat matchit agree verbatim (got \"{seg}\")"
    );
}

/// Validates a capture name passed to `Scope::param`.
#[track_caller]
pub(crate) fn validate_param_name(name: &str) {
    assert!(
        !name.is_empty(),
        "Scope::param requires a non-empty parameter name"
    );
    let mut chars = name.chars();
    let first = chars.next().expect("non-empty checked above");
    assert!(
        first.is_ascii_alphabetic() || first == '_',
        "Scope::param name must start with an ASCII letter or `_` (got \"{name}\")"
    );
    assert!(
        chars.all(|c| c.is_ascii_alphanumeric() || c == '_'),
        "Scope::param name must contain only ASCII alphanumerics or `_` (got \"{name}\")"
    );
}

/// Encodes one capture value as a single RFC 3986 path segment.
///
/// Rejects empty, `.`, and `..` segments and encodes every byte outside the
/// unreserved set (`A-Z`, `a-z`, `0-9`, `-`, `.`, `_`, `~`), so `/`, `?`, `#`,
/// `%`, spaces, and UTF-8 bytes stay safely inside one segment.
pub(crate) fn encode_segment(
    name: &'static str,
    raw: &str,
) -> std::result::Result<String, UrlError> {
    if raw.is_empty() || raw == "." || raw == ".." {
        return Err(UrlError::ForbiddenSegment {
            name,
            value: raw.to_owned(),
        });
    }
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        if is_unreserved(b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    Ok(out)
}

/// Strictly percent-decodes one raw wire segment into valid UTF-8.
///
/// Rejects truncated/non-hex `%` sequences, invalid UTF-8 byte sequences, and
/// empty / `.` / `..` segments with `400 Bad Request`.
pub(crate) fn decode_segment(name: &'static str, raw: &str) -> Result<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(bad_request(format!(
                    "malformed percent-encoding in path parameter `{name}`"
                ))
                .into());
            }
            let hi = hex_nibble(bytes[i + 1]).ok_or_else(|| {
                bad_request(format!(
                    "malformed percent-encoding in path parameter `{name}`"
                ))
            })?;
            let lo = hex_nibble(bytes[i + 2]).ok_or_else(|| {
                bad_request(format!(
                    "malformed percent-encoding in path parameter `{name}`"
                ))
            })?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out)
        .map_err(|_| bad_request(format!("invalid UTF-8 in path parameter `{name}`")))?;
    if decoded.is_empty() || decoded == "." || decoded == ".." {
        return Err(bad_request(format!(
            "forbidden segment value in path parameter `{name}`"
        ))
        .into());
    }
    Ok(decoded)
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
