//! Explicit route wire format attachment (`.format(Format::Json)` / `.format(Format::Html)`)
//! and deterministic format resolution (`Format` -> `DefaultFormat` -> `Accept` negotiation).

use cadre_core::{DefaultFormat, Format};
use cadre_route::{MethodMarker, PageBinding, Params, RouteBinding};
use http::header;
use topcoat::{
    context::{Cx, try_context},
    router::{Path, request::headers},
};

/// Extension trait attaching an explicit [`Format`] to a `cadre-route` [`RouteBinding`]
/// or [`PageBinding`].
///
/// Explicit `.format(...)` always takes precedence over any guard-derived default (regardless
/// of whether `.format(...)` is called before or after `.protected(...)`), while calling
/// `.format(...)` twice on the same binding panics loudly at startup.
pub trait BindingFormatExt: Sized {
    /// Declares the authoritative error/response wire format for this route or page.
    ///
    /// # Panics
    ///
    /// Panics at the caller's line if an explicit [`Format`] is already attached.
    #[must_use]
    #[track_caller]
    fn format(self, format: Format) -> Self;
}

impl<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static> BindingFormatExt
    for RouteBinding<M, P, S>
{
    #[track_caller]
    fn format(self, format: Format) -> Self {
        assert!(
            !self.contains_context::<Format>(),
            "Format already attached to route `{}` (cannot silently overwrite an explicit format)",
            display_path(self.endpoint().path()),
        );
        self.with(format)
    }
}

impl<P: Params, S: Clone + Send + Sync + 'static> BindingFormatExt for PageBinding<P, S> {
    #[track_caller]
    fn format(self, format: Format) -> Self {
        assert!(
            !self.contains_context::<Format>(),
            "Format already attached to page `{}` (cannot silently overwrite an explicit format)",
            display_path(self.endpoint().path()),
        );
        self.with(format)
    }
}

fn display_path(path: &Path) -> &str {
    let s = path.as_str();
    if s.is_empty() { "/" } else { s }
}

/// Resolves the authoritative [`Format`] for the current request:
///
/// 1. Explicit `.format(...)` on the matched route (never overridden by `Accept`).
/// 2. Guard-derived [`DefaultFormat`] (e.g. `Guard::Bearer` -> `Json`, `Guard::Session`/`None` -> `Html`).
/// 3. `Accept` header negotiation (only when no route format is present — e.g. unmatched `404`/`405`
///    or routes without `cadre-auth`), falling back to [`Format::Html`] for absent or wildcard headers.
#[must_use]
pub fn resolve_format(cx: &Cx) -> Format {
    if let Some(&explicit) = try_context::<Format>(cx) {
        return explicit;
    }
    if let Some(&DefaultFormat(default)) = try_context::<DefaultFormat>(cx) {
        return default;
    }
    negotiate_accept(cx)
}

fn negotiate_accept(cx: &Cx) -> Format {
    let mut best_html: f32 = -1.0;
    let mut best_json: f32 = -1.0;

    for raw in headers(cx).get_all(header::ACCEPT) {
        let Ok(s) = raw.to_str() else {
            continue;
        };
        for item in s.split(',') {
            let mut parts = item.split(';');
            let media = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
            if media.is_empty() {
                continue;
            }
            let mut q: f32 = 1.0;
            for param in parts {
                let param = param.trim();
                if let Some((k, v)) = param.split_once('=')
                    && k.trim().eq_ignore_ascii_case("q")
                {
                    if let Ok(parsed) = v.trim().parse::<f32>()
                        && (0.0..=1.0).contains(&parsed)
                    {
                        q = parsed;
                    } else {
                        q = 0.0;
                    }
                }
            }
            if q <= 0.0 {
                continue;
            }
            match media.as_str() {
                "application/json" | "application/problem+json" if q > best_json => {
                    best_json = q;
                }
                "text/html" | "application/xhtml+xml" if q > best_html => {
                    best_html = q;
                }
                _ => {}
            }
        }
    }

    if best_json > best_html {
        Format::Json
    } else {
        Format::Html
    }
}
