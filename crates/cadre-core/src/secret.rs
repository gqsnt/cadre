//! Redacted secret wrapper (`Secret<T>`) and diagnostic redaction helpers (K10).

use std::{cell::Cell, fmt};

use serde::{Deserialize, Deserializer, de::Visitor};

/// Serde newtype name used by Cadre's configuration loader to check secret provenance.
pub const SECRET_SERDE_NEWTYPE: &str = "__cadre_secret_slot";

thread_local! {
    // None outside strict loading, false while awaiting a provenance check.
    static SECRET_SERDE_CHECK: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Scopes Cadre's secret provenance check to a synchronous Serde call.
#[doc(hidden)]
pub fn with_secret_serde_check<R>(checked: bool, f: impl FnOnce() -> R) -> R {
    struct Restore<'a>(&'a Cell<Option<bool>>, Option<bool>);

    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            self.0.set(self.1);
        }
    }

    SECRET_SERDE_CHECK.with(|state| {
        let _restore = Restore(state, state.replace(Some(checked)));
        f()
    })
}

/// Wrapper for secrets, credentials, and signing keys whose `Debug` and `Display`
/// implementations are unconditionally redacted (`[REDACTED]`).
///
/// Deliberately does **not** implement `serde::Serialize` so secrets cannot be
/// accidentally serialized into logs, flash payloads, JSON responses, or job payloads.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret<T>(T);

impl<T> Secret<T> {
    /// Wraps a secret value.
    #[must_use]
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// Explicitly exposes the inner secret at an intentional boundary (e.g., signing,
    /// password verification, or one-time credential delivery).
    #[must_use]
    pub const fn expose(&self) -> &T {
        &self.0
    }

    /// Consumes the wrapper and returns the inner secret value.
    #[must_use]
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for Secret<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Secret<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SecretVisitor<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for SecretVisitor<T> {
            type Value = Secret<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a secret value")
            }

            fn visit_newtype_struct<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                // Serde buffering can replay a value without calling the original deserializer.
                // Require a direct provenance check before accepting a secret in that context.
                match SECRET_SERDE_CHECK.with(Cell::get) {
                    None => T::deserialize(deserializer).map(Secret::new),
                    Some(true) => with_secret_serde_check(false, || {
                        T::deserialize(deserializer).map(Secret::new)
                    }),
                    Some(false) => Err(serde::de::Error::custom(
                        "secret provenance was not checked",
                    )),
                }
            }
        }

        deserializer.deserialize_newtype_struct(
            SECRET_SERDE_NEWTYPE,
            SecretVisitor(std::marker::PhantomData),
        )
    }
}

impl<T> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl<T> fmt::Display for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Redacts likely credentials, bearer/basic tokens, secret key-value pairs, and URL query
/// strings from diagnostic messages before persisting them (e.g., to `cadre_outbox.last_error`),
/// and truncates to `max_bytes` on a UTF-8 char boundary.
#[must_use]
pub fn redact_diagnostic(input: &str, max_bytes: usize) -> String {
    let pairs_redacted = redact_sensitive_pairs(input);
    let mut tokens: Vec<String> = Vec::new();
    let mut iter = pairs_redacted.split_whitespace().peekable();

    while let Some(raw_tok) = iter.next() {
        let lower = raw_tok.to_ascii_lowercase();

        // Authorization scheme followed by a separate credential token (`Bearer xxx`, `Basic xxx`).
        if matches!(
            lower.trim_matches(|c: char| matches!(c, ':' | ',' | '"' | '\'' | '(' | ')')),
            "bearer" | "basic" | "authorization" | "authorization:"
        ) {
            tokens.push(raw_tok.to_owned());
            if let Some(next_tok) = iter.peek() {
                let next_lower = next_tok.to_ascii_lowercase();
                if matches!(
                    next_lower.trim_matches(|c: char| matches!(c, ':' | ',')),
                    "bearer" | "basic"
                ) {
                    tokens.push(iter.next().unwrap().to_owned());
                    if iter.next().is_some() {
                        tokens.push("[REDACTED]".to_owned());
                    }
                } else {
                    let _ = iter.next();
                    tokens.push("[REDACTED]".to_owned());
                }
            }
            continue;
        }

        // URL with query parameters or userinfo (`https://user:pass@host/path?sig=abc`).
        if lower.contains("://") {
            tokens.push(redact_url_token(raw_tok));
            continue;
        }

        // Also catch inline pairs embedded in quoted diagnostic prose.
        if let Some((key, value)) = lower.split_once(['=', ':'])
            && !key.ends_with(['"', '\''])
            && !value.is_empty()
            && value != "[redacted]"
            && is_sensitive_key(key)
        {
            tokens.push(format!("{}[REDACTED]", &raw_tok[..=key.len()]));
            continue;
        }

        // Known high-entropy provider key prefixes (`sk_live_...`, `rk_...`, `ghp_...`, `eyJ...` JWT).
        let stripped = raw_tok.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')'));
        if is_secret_shaped_token(stripped) {
            tokens.push("[REDACTED]".to_owned());
            continue;
        }

        tokens.push(raw_tok.to_owned());
    }

    let joined = tokens.join(" ");
    if joined.len() <= max_bytes {
        joined
    } else {
        let mut end = max_bytes.saturating_sub(3);
        while end > 0 && !joined.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &joined[..end])
    }
}

fn redact_sensitive_pairs(mut rest: &str) -> String {
    let mut out = String::with_capacity(rest.len());
    while let Some(first) = rest.chars().next() {
        let quoted_key = matches!(first, '"' | '\'');
        let key_end = if quoted_key {
            quoted_end(rest, first).unwrap_or(first.len_utf8())
        } else {
            rest.find(|c: char| c.is_whitespace() || "\":=,{}[]".contains(c))
                .unwrap_or(rest.len())
        };
        if key_end == 0 {
            out.push(first);
            rest = &rest[first.len_utf8()..];
            continue;
        }

        let key = rest[..key_end]
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
            .to_ascii_lowercase();
        let separator = rest[key_end..].trim_start();
        if separator.starts_with("://") {
            // Preserve URL tokens for query and userinfo redaction.
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            out.push_str(&rest[..end]);
            rest = &rest[end..];
        } else if is_sensitive_key(&key)
            && let Some(value) = separator.strip_prefix([':', '='])
        {
            let value = value.trim_start();
            out.push_str(&rest[..rest.len() - value.len()]);
            let value = if key.contains("auth") {
                let scheme = value.split_whitespace().next().unwrap_or("");
                let name = scheme.trim_matches([':', ',']);
                if name.eq_ignore_ascii_case("bearer") || name.eq_ignore_ascii_case("basic") {
                    value[scheme.len()..].trim_start()
                } else {
                    value
                }
            } else {
                value
            };
            if let Some(quote @ ('"' | '\'')) = value.chars().next() {
                out.push(quote);
                out.push_str("[REDACTED]");
                rest = if let Some(end) = quoted_end(value, quote) {
                    out.push(quote);
                    &value[end..]
                } else {
                    ""
                };
            } else {
                out.push_str("[REDACTED]");
                let unredacted_suffix = value.strip_prefix("[REDACTED]").unwrap_or(value);
                let end = unredacted_suffix
                    .find(|c: char| c.is_whitespace() || (quoted_key && ",}]".contains(c)))
                    .unwrap_or(unredacted_suffix.len());
                rest = &unredacted_suffix[end..];
            }
        } else {
            out.push_str(&rest[..key_end]);
            rest = &rest[key_end..];
        }
    }
    out
}

fn quoted_end(text: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    for (index, ch) in text.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == quote {
            return Some(index + ch.len_utf8());
        }
    }
    None
}

fn is_sensitive_key(key: &str) -> bool {
    const NEEDLES: &[&str] = &[
        "password",
        "passwd",
        "passcode",
        "secret",
        "token",
        "api_key",
        "apikey",
        "auth",
        "bearer",
        "cookie",
        "session",
        "csrf",
        "sig",
        "signature",
        "private_key",
        "access_key",
        "refresh",
        "credential",
        "otp",
        "pin",
    ];
    NEEDLES.iter().any(|n| key.contains(n))
}

fn is_secret_shaped_token(tok: &str) -> bool {
    if tok.len() >= 16
        && (tok.starts_with("sk_")
            || tok.starts_with("rk_")
            || tok.starts_with("pk_")
            || tok.starts_with("re_")
            || tok.starts_with("ghp_")
            || tok.starts_with("gho_")
            || tok.starts_with("xoxb-")
            || tok.starts_with("xoxp-")
            || tok.starts_with("AKIA"))
    {
        return true;
    }
    // JWT shape: `eyJ... . eyJ... . ...`
    if tok.starts_with("eyJ") && tok.matches('.').count() == 2 && tok.len() >= 24 {
        return true;
    }
    false
}

fn redact_url_token(tok: &str) -> String {
    let mut out = tok.to_owned();
    // Strip userinfo (`scheme://user:pass@host` -> `scheme://[REDACTED]@host`).
    if let Some(scheme_end) = out.find("://") {
        let rest_start = scheme_end + 3;
        let authority_end = out[rest_start..]
            .find(['/', '?', '#'])
            .map_or(out.len(), |i| rest_start + i);
        if let Some(at_rel) = out[rest_start..authority_end].rfind('@') {
            let at_idx = rest_start + at_rel;
            out.replace_range(rest_start..at_idx, "[REDACTED]");
        }
    }
    // Strip query string (`?a=b` -> `?[REDACTED]`).
    if let Some(q_idx) = out.find('?') {
        let end = out[q_idx..].find('#').map_or(out.len(), |i| q_idx + i);
        out.replace_range(q_idx..end, "?[REDACTED]");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_redacts_debug_and_display() {
        let s = Secret::new("top-secret-value");
        assert_eq!(format!("{s:?}"), "[REDACTED]");
        assert_eq!(format!("{s}"), "[REDACTED]");
        assert_eq!(*s.expose(), "top-secret-value");
    }

    #[test]
    fn diagnostic_redacts_bearer_secrets_urls_and_truncates() {
        let raw = "provider rejected Authorization: Bearer super_secret_tok_123 \
                   at https://user:urlsecret99@api.example.com/send?sig=deadbeef&token=xyz \
                   api_key=abc123 password=hunter2 sk_live_1234567890abcdef";
        let clean = redact_diagnostic(raw, 512);
        assert!(!clean.contains("super_secret_tok_123"), "{clean}");
        assert!(!clean.contains("urlsecret99"), "{clean}");
        assert!(!clean.contains("deadbeef"), "{clean}");
        assert!(!clean.contains("abc123"), "{clean}");
        assert!(!clean.contains("hunter2"), "{clean}");
        assert!(!clean.contains("sk_live_1234567890abcdef"), "{clean}");
        assert!(clean.contains("[REDACTED]"), "{clean}");

        let short = redact_diagnostic("abcdefghijklmnopqrstuvwxyz", 10);
        assert_eq!(short, "abcdefg...");
    }

    #[test]
    fn diagnostic_redacts_spaced_and_json_pairs_and_compact_authorization() {
        for (raw, expected) in [
            ("password: hunter2", "password: [REDACTED]"),
            ("token = abc", "token = [REDACTED]"),
            (
                r#"{"user":"bob","password":"secret123"}"#,
                r#"{"user":"bob","password":"[REDACTED]"}"#,
            ),
            (r#""token": "abc""#, r#""token": "[REDACTED]""#),
            (
                r#"{"token":"abc \" def","user":"bob"}"#,
                r#"{"token":"[REDACTED]","user":"bob"}"#,
            ),
            ("Authorization:Bearer tok123", "Authorization:[REDACTED]"),
            (
                r#""request failed password=hunter2""#,
                r#""request failed password=[REDACTED]"#,
            ),
            (
                "Authorization: Basic, base64value status=403",
                "Authorization: [REDACTED] status=403",
            ),
        ] {
            assert_eq!(redact_diagnostic(raw, 512), expected);
            assert_eq!(redact_diagnostic(expected, 512), expected);
        }
    }
}
