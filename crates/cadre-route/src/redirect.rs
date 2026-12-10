use cadre_core::PublicOrigin;
use http::{HeaderMap, header::REFERER};
use topcoat::router::error::{SeeOther, see_other};
use url::{Position, Url};

use crate::{Get, RouteUrl};

/// A same-application local target for a K14 redirect.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SafeRedirect(String);

impl SafeRedirect {
    /// Validates a local path and optional query without rewriting their bytes.
    #[must_use]
    pub fn parse(candidate: &str, public_origin: Option<&PublicOrigin>) -> Option<Self> {
        if !candidate.starts_with('/') || candidate.starts_with("//") || forbidden_chars(candidate)
        {
            return None;
        }
        let path = candidate
            .split_once('?')
            .map_or(candidate, |(path, _)| path);
        if path == "/_topcoat"
            || path.starts_with("/_topcoat/")
            || path.split('/').any(|segment| matches!(segment, "." | ".."))
            || !valid_path_escapes(path)
        {
            return None;
        }

        let base =
            Url::parse(public_origin.map_or("https://cadre.invalid", PublicOrigin::as_str)).ok()?;
        let resolved = base.join(candidate).ok()?;
        if resolved.origin() != base.origin()
            || candidate != &resolved[Position::BeforePath..Position::AfterQuery]
        {
            return None;
        }
        Some(Self(candidate.to_owned()))
    }

    /// Derives a local target from one same-origin Referer header.
    #[must_use]
    pub fn from_referer(headers: &HeaderMap, public_origin: &PublicOrigin) -> Option<Self> {
        let mut headers = headers.get_all(REFERER).iter();
        let referer = std::str::from_utf8(headers.next()?.as_bytes()).ok()?;
        if headers.next().is_some() || forbidden_chars(referer) {
            return None;
        }

        let (scheme, authority_and_target) = referer.split_once("://")?;
        if !scheme.eq_ignore_ascii_case(public_origin.scheme()) {
            return None;
        }
        let target_start = authority_and_target
            .find(['/', '?', '#'])
            .unwrap_or(authority_and_target.len());
        let (authority, raw_target) = authority_and_target.split_at(target_start);
        if authority.is_empty() || authority.contains('@') {
            return None;
        }

        let url = Url::parse(referer).ok()?;
        let base = Url::parse(public_origin.as_str()).ok()?;
        if url.origin() != base.origin() {
            return None;
        }
        let target = &url[Position::BeforePath..Position::AfterQuery];
        let raw_target = raw_target
            .split_once('#')
            .map_or(raw_target, |(target, _)| target);
        // Reject normalization before trusting the extracted path, including dot segment removal.
        let expected = if raw_target.starts_with('/') {
            target
        } else {
            // HTTP URLs with an omitted path have an implicit root slash.
            target.strip_prefix('/')?
        };
        if raw_target != expected {
            return None;
        }
        Self::parse(target, Some(public_origin))
    }

    /// Uses an already validated target or a trusted typed GET route.
    #[must_use]
    pub fn or_fallback(candidate: Option<Self>, fallback: RouteUrl<Get>) -> Self {
        candidate.unwrap_or_else(|| Self(fallback.as_str().to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Builds a `303 See Other` response to this target.
    #[must_use]
    pub fn into_see_other(self) -> SeeOther {
        see_other(self.0)
    }
}

fn forbidden_chars(input: &str) -> bool {
    input.contains('\\')
        || input
            .chars()
            .any(|c| c.is_ascii_control() || c.is_whitespace())
}

fn valid_path_escapes(path: &str) -> bool {
    for (index, _) in path.match_indices('%') {
        let [b'%', hi, lo, rest @ ..] = &path.as_bytes()[index..] else {
            return false;
        };
        let (Some(hi), Some(lo)) = (char::from(*hi).to_digit(16), char::from(*lo).to_digit(16))
        else {
            return false;
        };
        let byte = ((hi << 4) | lo) as u8;
        if byte.is_ascii_control() || matches!(byte, b'/' | b'\\') {
            return false;
        }
        if byte == b'%'
            && rest.get(..2).is_some_and(|pair| {
                pair.eq_ignore_ascii_case(b"2f") || pair.eq_ignore_ascii_case(b"5c")
            })
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use cadre_core::PublicOrigin;
    use http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{LOCATION, REFERER},
    };
    use topcoat::{context::Cx, router::response::IntoResponse};

    use crate::{SafeRedirect, Scope};

    #[test]
    fn rejects_unsafe_local_redirects() {
        let origin = PublicOrigin::parse("https://example.com:8443").unwrap();
        for target in [
            "",
            "account",
            "?tab=1",
            "#fragment",
            "//evil",
            "///evil",
            "/\\evil",
            "/a\\evil",
            "https://evil.com",
            "https://example.com:8443/a",
            "javascript:alert(1)",
            "//user@example.com",
            "/%2f/evil",
            "/%2F/evil",
            "/%5cevil",
            "/%5Cevil",
            "/%00",
            "/%252f",
            "/%252F",
            "/%255c",
            "/%255C",
            "/a/%",
            "/a/%1",
            "/a/%1z",
            "/%GG",
            "/a/../b",
            "/./a",
            "/a/..",
            "/a/.",
            "/%2e/a",
            "/a/.%2E/b",
            "/a/%2e%2E",
            "/_topcoat/x",
            "/_topcoat/",
            "/_topcoat",
            "/a\r\nLocation:/evil",
            "/a\t",
            "/a b",
            " /a",
            "/a\u{a0}",
            "/a\0",
            "/a\x7f",
            "/a?b=\\evil",
            "/café",
            "/a?b=café",
            "/a#fragment",
        ] {
            assert!(
                SafeRedirect::parse(target, None).is_none(),
                "accepted {target:?}"
            );
            assert!(
                SafeRedirect::parse(target, Some(&origin)).is_none(),
                "accepted {target:?}"
            );
        }
        for control in (0..=0x1f).chain([0x7f]) {
            assert!(SafeRedirect::parse(&format!("/a{}b", char::from(control)), None).is_none());
            let encoded = format!("/a%{control:02x}b");
            assert!(SafeRedirect::parse(&encoded, None).is_none(), "{encoded}");
        }
    }

    #[test]
    fn preserves_local_paths_and_queries_byte_for_byte() {
        let origin = PublicOrigin::parse("http://[::1]:8080").unwrap();
        for target in [
            "/",
            "/account",
            "/a//b",
            "/a/.well-known",
            "/_topcoat-info",
            "/a/%20/%c3%A9/%25",
            "/a/%3F%23",
            "/orders?",
            "/orders?tag=x+y&tag=%2b&empty=",
            "/a?next=https://elsewhere.test/a/../b&data=%2F%5c%00%252F",
            "/a?raw=@&q=%23",
        ] {
            for base in [None, Some(&origin)] {
                assert_eq!(SafeRedirect::parse(target, base).unwrap().as_str(), target);
            }
        }
    }

    fn referer(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(REFERER, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn accepts_same_origin_referers_and_preserves_local_target() {
        for (origin, header, target) in [
            (
                "https://example.com",
                "HTTPS://EXAMPLE.COM:443/orders?q=x+y&next=%2f",
                "/orders?q=x+y&next=%2f",
            ),
            (
                "https://example.com:8443",
                "https://EXAMPLE.COM:8443/orders?",
                "/orders?",
            ),
            ("http://127.0.0.1", "http://127.0.0.1:80", "/"),
            (
                "https://example.com",
                "https://example.com?tab=1",
                "/?tab=1",
            ),
            (
                "https://example.com",
                "https://example.com/orders#summary",
                "/orders",
            ),
            ("http://[::1]:8080", "http://[0:0:0:0:0:0:0:1]:8080/a", "/a"),
        ] {
            let origin = PublicOrigin::parse(origin).unwrap();
            let redirect = SafeRedirect::from_referer(&referer(header), &origin).unwrap();
            assert_eq!(redirect.as_str(), target, "{header}");
        }
    }

    #[test]
    fn rejects_missing_duplicate_invalid_and_unsafe_referers() {
        let origin = PublicOrigin::parse("https://example.com").unwrap();
        let mut headers = HeaderMap::new();
        assert!(SafeRedirect::from_referer(&headers, &origin).is_none());
        headers.insert(
            REFERER,
            HeaderValue::from_bytes(b"https://example.com/\xff").unwrap(),
        );
        assert!(SafeRedirect::from_referer(&headers, &origin).is_none());
        headers.insert(REFERER, HeaderValue::from_static("https://example.com/a"));
        headers.append(REFERER, HeaderValue::from_static("https://example.com/a"));
        assert!(SafeRedirect::from_referer(&headers, &origin).is_none());

        for header in [
            "",
            "/a",
            "//example.com/a",
            "https:example.com/a",
            "https:///example.com/a",
            "http://example.com/a",
            "https://example.com:444/a",
            "https://example.com:0/a",
            "https://example.com.evil/a",
            "https://evil.test/a",
            "https://example.com./a",
            "https://user@example.com/a",
            "https://user:pass@example.com/a",
            "https://@example.com/a",
            "https://example.com@evil.test/a",
            "https://example.com\\a",
            "https://example.com/a\\b",
            " https://example.com/a",
            "https://example.com/a ",
            "https://example.com/a\tb",
            "https://example.com//evil",
            "https://example.com/%2f",
            "https://example.com/%5C",
            "https://example.com/%00",
            "https://example.com/%252F",
            "https://example.com/%GG",
            "https://example.com/a/../b",
            "https://example.com/%2e/b",
            "https://example.com/_topcoat/x",
        ] {
            assert!(
                SafeRedirect::from_referer(&referer(header), &origin).is_none(),
                "accepted {header:?}"
            );
        }

        let non_default = PublicOrigin::parse("https://example.com:8443").unwrap();
        assert!(
            SafeRedirect::from_referer(&referer("https://example.com/a"), &non_default).is_none()
        );
    }

    #[test]
    fn uses_typed_fallback_and_emits_see_other() {
        let fallback = Scope::root()
            .lit("login")
            .get()
            .url_static()
            .with_query(&[("next", "/orders")])
            .unwrap();
        let rejected = SafeRedirect::parse("//evil", None);
        let redirect = SafeRedirect::or_fallback(rejected, fallback.clone());
        assert_eq!(redirect.as_str(), "/login?next=%2Forders");

        let valid = SafeRedirect::parse("/orders?item=%2f", None);
        let redirect = SafeRedirect::or_fallback(valid, fallback);
        let response = redirect.into_see_other().into_response(&Cx::new()).unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers()[LOCATION], "/orders?item=%2f");
    }
}
