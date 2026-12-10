use std::{
    fmt,
    net::{Ipv4Addr, Ipv6Addr},
};

use crate::Profile;

/// A canonical HTTP or HTTPS origin for the application's public endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PublicOrigin {
    canonical: String,
    host_end: usize,
    port: Option<u16>,
}

/// An invalid public origin or one incompatible with the deployment profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublicOriginError {
    InvalidScheme,
    InvalidAuthority,
    InvalidHost,
    InvalidPort,
    HttpsRequired,
    LoopbackRequired,
}

impl fmt::Display for PublicOriginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidScheme => "public origin must start with http:// or https://",
            Self::InvalidAuthority => "public origin must contain only a host and optional port",
            Self::InvalidHost => {
                "public origin must have a valid DNS name, IPv4 or bracketed IPv6 host"
            }
            Self::InvalidPort => "public origin port must be a decimal number from 1 to 65535",
            Self::HttpsRequired => "production and test public origins require HTTPS",
            Self::LoopbackRequired => {
                "development public origins using HTTP require a loopback host"
            }
        })
    }
}

impl std::error::Error for PublicOriginError {}

impl PublicOrigin {
    /// Parses an origin of the form `scheme://host[:port]` and removes any default port.
    pub fn parse(input: &str) -> Result<Self, PublicOriginError> {
        use PublicOriginError::{InvalidAuthority, InvalidHost, InvalidPort, InvalidScheme};

        let (scheme, authority) = input.split_once("://").ok_or(InvalidScheme)?;
        let (scheme, default_port) = if scheme.eq_ignore_ascii_case("https") {
            ("https", 443)
        } else if scheme.eq_ignore_ascii_case("http") {
            ("http", 80)
        } else {
            return Err(InvalidScheme);
        };

        if authority.is_empty()
            || authority.contains(['/', '\\', '?', '#', '@'])
            || authority
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(InvalidAuthority);
        }

        let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
            let (literal, suffix) = bracketed.split_once(']').ok_or(InvalidHost)?;
            let address = literal.parse::<Ipv6Addr>().map_err(|_| InvalidHost)?;
            let port = if suffix.is_empty() {
                None
            } else {
                Some(suffix.strip_prefix(':').ok_or(InvalidAuthority)?)
            };
            (format!("[{address}]"), port)
        } else {
            let (host, port) = match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            };
            if !valid_host(host) {
                return Err(InvalidHost);
            }
            (host.to_ascii_lowercase(), port)
        };

        let port = port
            .map(|digits| {
                if !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(InvalidPort);
                }
                digits
                    .parse::<u16>()
                    .ok()
                    .filter(|&value| value != 0)
                    .ok_or(InvalidPort)
            })
            .transpose()?
            .filter(|&value| value != default_port);

        let mut canonical = format!("{scheme}://{host}");
        let host_end = canonical.len();
        if let Some(port) = port {
            use fmt::Write;
            write!(canonical, ":{port}").expect("writing to a String is infallible");
        }
        Ok(Self {
            canonical,
            host_end,
            port,
        })
    }

    /// The canonical origin string, with no trailing slash.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.canonical
    }

    #[must_use]
    pub fn scheme(&self) -> &str {
        if self.is_https() { "https" } else { "http" }
    }

    /// The canonical host, including brackets for IPv6 literals.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.canonical[self.scheme().len() + 3..self.host_end]
    }

    /// The non-default port, if present.
    #[must_use]
    pub fn port(&self) -> Option<u16> {
        self.port
    }

    #[must_use]
    pub fn is_https(&self) -> bool {
        self.canonical.starts_with("https://")
    }

    #[must_use]
    pub fn is_loopback(&self) -> bool {
        matches!(self.host(), "localhost" | "[::1]")
            || self
                .host()
                .parse::<Ipv4Addr>()
                .is_ok_and(|ip| ip.is_loopback())
    }

    /// Enforces HTTPS in production and test and limits development HTTP to loopback.
    pub fn validate_for_profile(&self, profile: Profile) -> Result<(), PublicOriginError> {
        if self.is_https() {
            return Ok(());
        }
        match profile {
            Profile::Development if self.is_loopback() => Ok(()),
            Profile::Development => Err(PublicOriginError::LoopbackRequired),
            Profile::Production | Profile::Test => Err(PublicOriginError::HttpsRequired),
        }
    }
}

impl fmt::Display for PublicOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

fn valid_host(host: &str) -> bool {
    if host.parse::<Ipv4Addr>().is_ok() {
        return true;
    }

    // Numeric final labels are interpreted as IPv4 by browser URL parsers.
    let last = host.rsplit('.').next().unwrap_or_default();
    let numeric = last.bytes().all(|b| b.is_ascii_digit())
        || last
            .strip_prefix("0x")
            .or_else(|| last.strip_prefix("0X"))
            .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));

    !numeric
        && host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use crate::{Profile, PublicOrigin, PublicOriginError};

    #[test]
    fn canonicalizes_and_exposes_origin_components() {
        for (input, scheme, host, port, canonical) in [
            (
                "hTTp://EXAMPLE.COM:080",
                "http",
                "example.com",
                None,
                "http://example.com",
            ),
            (
                "HTTPS://A-B.Example:443",
                "https",
                "a-b.example",
                None,
                "https://a-b.example",
            ),
            (
                "https://127.0.0.42:00444",
                "https",
                "127.0.0.42",
                Some(444),
                "https://127.0.0.42:444",
            ),
            (
                "http://[2001:0DB8:0:0::2]:65535",
                "http",
                "[2001:db8::2]",
                Some(65535),
                "http://[2001:db8::2]:65535",
            ),
            ("https://[::1]:443", "https", "[::1]", None, "https://[::1]"),
            (
                "https://example.com:80",
                "https",
                "example.com",
                Some(80),
                "https://example.com:80",
            ),
            (
                "http://localhost:443",
                "http",
                "localhost",
                Some(443),
                "http://localhost:443",
            ),
            (
                "https://XN--BCHER-KVA.example",
                "https",
                "xn--bcher-kva.example",
                None,
                "https://xn--bcher-kva.example",
            ),
        ] {
            let origin = PublicOrigin::parse(input).unwrap();
            assert_eq!(origin.scheme(), scheme);
            assert_eq!(origin.host(), host);
            assert_eq!(origin.port(), port);
            assert_eq!(origin.is_https(), scheme == "https");
            assert_eq!(origin.as_str(), canonical);
            assert_eq!(origin.to_string(), canonical);
            assert_eq!(PublicOrigin::parse(canonical), Ok(origin));
        }
    }

    #[test]
    fn canonical_origins_compare_and_hash_equally() {
        let origin = PublicOrigin::parse("HTTPS://EXAMPLE.COM:443").unwrap();
        let same = PublicOrigin::parse("https://example.com").unwrap();
        let different = PublicOrigin::parse("https://example.com:8443").unwrap();
        assert_eq!(origin, same);
        assert_ne!(origin, different);
        let origins = HashSet::from([origin.clone(), different]);
        assert!(origins.contains(&same));
        assert!(origins.contains(&origin));
    }

    #[test]
    fn rejects_non_origin_and_ambiguous_authorities() {
        for input in [
            "",
            "example.com",
            "ftp://example.com",
            "https:/example.com",
            "https://",
            " https://example.com",
            "https://example.com ",
            "https://exam ple.com",
            "https://example.com\t",
            "https://example.com\n",
            "https://example.com\r",
            "https://example.com\0",
            "https://example.com\x7f",
            "https://example.com\u{a0}",
            "https://example.com/",
            "https://example.com/path",
            "https://example.com?",
            "https://example.com?x=1",
            "https://example.com#",
            "https://example.com#fragment",
            "https://example.com\\evil",
            "https://user:pass@example.com",
            "https://@example.com",
            "https://:443",
            "https://example.com:",
            "https://example.com:0",
            "https://example.com:000",
            "https://example.com:65536",
            "https://example.com:-1",
            "https://example.com:+1",
            "https://example.com:abc",
            "https://example.com:80:90",
            "https://example..com",
            "https://.example.com",
            "https://example.com.",
            "https://-example.com",
            "https://example-.com",
            "https://ex_ample.com",
            "https://ex%61mple.com",
            "https://bücher.example",
            "https://127.1",
            "https://0177.0.0.1",
            "https://2130706433",
            "https://0x7f000001",
            "https://256.0.0.1",
            "https://example.123",
            "https://::1",
            "https://[::1",
            "https://[]",
            "https://[127.0.0.1]",
            "https://[fe80::1%25eth0]",
            "https://[2001::x]",
            "https://[::1]extra",
            "https://[::1]:",
        ] {
            assert!(PublicOrigin::parse(input).is_err(), "accepted {input:?}");
        }
    }

    #[test]
    fn enforces_dns_label_and_host_length_limits() {
        let label = "a".repeat(63);
        assert!(PublicOrigin::parse(&format!("https://{label}.example")).is_ok());
        assert!(PublicOrigin::parse(&format!("https://{label}b.example")).is_err());
        let max = format!("{label}.{label}.{label}.{}", "b".repeat(61));
        assert_eq!(max.len(), 253);
        assert!(PublicOrigin::parse(&format!("https://{max}")).is_ok());
        assert!(PublicOrigin::parse(&format!("https://{max}b")).is_err());
    }

    #[test]
    fn applies_profile_rules_to_loopback_and_remote_hosts() {
        for (host, is_loopback) in [
            ("LOCALHOST", true),
            ("127.0.0.0", true),
            ("127.0.0.1", true),
            ("127.255.255.255", true),
            ("[0:0:0:0:0:0:0:1]", true),
            ("localhost.example", false),
            ("sub.localhost", false),
            ("126.255.255.255", false),
            ("128.0.0.0", false),
            ("0.0.0.0", false),
            ("[::]", false),
            ("[::ffff:127.0.0.1]", false),
            ("example.com", false),
        ] {
            let http = PublicOrigin::parse(&format!("http://{host}:8080")).unwrap();
            assert_eq!(http.is_loopback(), is_loopback, "{host}");
            assert_eq!(
                http.validate_for_profile(Profile::Development),
                if is_loopback {
                    Ok(())
                } else {
                    Err(PublicOriginError::LoopbackRequired)
                },
                "{host}"
            );
            let https = PublicOrigin::parse(&format!("https://{host}:8443")).unwrap();
            assert_eq!(https.validate_for_profile(Profile::Development), Ok(()));
            for profile in [Profile::Production, Profile::Test] {
                assert_eq!(
                    http.validate_for_profile(profile),
                    Err(PublicOriginError::HttpsRequired)
                );
                assert_eq!(https.validate_for_profile(profile), Ok(()));
            }
        }
    }
}
