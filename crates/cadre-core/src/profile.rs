//! Explicit deployment profile governing cookie prefixes, `Secure` attributes,
//! and production `500` error redaction.
//!
//! `Profile` deliberately does **not** implement `Default`, so an application
//! cannot silently boot into relaxed development cookie or detailed-error mode.

/// Deployment profile controlling cookie naming/transport attributes and `500` error detail exposure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Profile {
    /// Production HTTPS: `__Host-` prefix, `Secure`, `HttpOnly`, `SameSite=Lax`, `Path=/`,
    /// and redacted `500` responses with correlation IDs only.
    Production,
    /// Automated tests exercising production `__Host-` + `Secure` cookies and redacted `500` responses.
    Test,
    /// Local plain-HTTP development: disjoint `cadre_dev_` prefix, `Secure=false`,
    /// `HttpOnly`, `SameSite=Lax`, `Path=/`, and detailed `500` error chains.
    /// Inert in `Production` and `Test`.
    Development,
}

impl Profile {
    /// Builds the profile-scoped cookie name from a plain base name (e.g. `"backroom_session"`).
    ///
    /// - `Production` / `Test` -> `"__Host-{base}"`
    /// - `Development` -> `"cadre_dev_{base}"`
    ///
    /// # Panics
    ///
    /// Panics if `base` is empty, already starts with `__Host-` or `cadre_dev_`,
    /// or contains characters outside ASCII `[A-Za-z0-9_-]` (which would be
    /// invalid RFC 6265 cookie names or percent-encoded by `CookieLayer`).
    #[must_use]
    #[track_caller]
    pub fn cookie_name(self, base: &str) -> String {
        assert!(
            !base.is_empty(),
            "Profile::cookie_name requires a non-empty base cookie name"
        );
        assert!(
            !base.starts_with("__Host-") && !base.starts_with("cadre_dev_"),
            "pass the bare base name to Profile::cookie_name (got \"{base}\"); Profile adds the prefix"
        );
        assert!(
            base.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
            "Profile::cookie_name base must contain only ASCII letters, digits, `_`, or `-` (got \"{base}\")"
        );
        match self {
            Self::Production | Self::Test => format!("__Host-{base}"),
            Self::Development => format!("cadre_dev_{base}"),
        }
    }

    /// Whether session/flash cookies must carry the `Secure` attribute.
    #[must_use]
    pub const fn secure_cookies(self) -> bool {
        match self {
            Self::Production | Self::Test => true,
            Self::Development => false,
        }
    }

    /// Whether unhandled `500 Internal Server Error` responses may include the internal error chain.
    ///
    /// Returns `false` in both `Production` and `Test` so automated tests assert the real
    /// redacted production body.
    #[must_use]
    pub const fn show_error_details(self) -> bool {
        matches!(self, Self::Development)
    }
}
