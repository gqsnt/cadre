//! Redacted secret wrapper (`Secret<T>`) and diagnostic redaction helpers (K10).

use std::fmt;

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
    let mut tokens: Vec<String> = Vec::new();
    let mut iter = input.split_whitespace().peekable();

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

        // Key=value or key:value pairs where key looks sensitive.
        if let Some((sep_idx, sep)) = find_kv_separator(raw_tok) {
            let key = raw_tok[..sep_idx]
                .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
                .to_ascii_lowercase();
            if is_sensitive_key(&key) {
                let prefix = &raw_tok[..=sep_idx];
                let _ = sep;
                tokens.push(format!("{prefix}[REDACTED]"));
                continue;
            }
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

fn find_kv_separator(tok: &str) -> Option<(usize, char)> {
    for (idx, ch) in tok.char_indices() {
        if matches!(ch, '=' | ':') && idx > 0 {
            return Some((idx, ch));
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
}
