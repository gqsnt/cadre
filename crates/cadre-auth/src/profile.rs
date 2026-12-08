//! Explicit deployment profile governing cookie prefixes and `Secure` attributes.
//!
//! `Profile` deliberately does **not** implement `Default`, so an application
//! cannot silently boot into relaxed development cookie mode.

/// Deployment profile controlling session cookie naming and transport attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Profile {
    /// Production HTTPS: `__Host-` prefix, `Secure`, `HttpOnly`, `SameSite=Lax`, `Path=/`.
    Production,
    /// Automated tests exercising production `__Host-` + `Secure` cookie attributes.
    Test,
    /// Local plain-HTTP development: disjoint `cadre_dev_` prefix, `Secure=false`,
    /// `HttpOnly`, `SameSite=Lax`, `Path=/`. Inert in `Production` and `Test`.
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

    /// Whether session cookies must carry the `Secure` attribute.
    #[must_use]
    pub const fn secure_cookies(self) -> bool {
        match self {
            Self::Production | Self::Test => true,
            Self::Development => false,
        }
    }
}
