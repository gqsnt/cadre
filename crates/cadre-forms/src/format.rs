//! Explicit route wire format attachment (`.format(Format::Json)` / `.format(Format::Html)`)
//! and deterministic format resolution (explicit `Format` -> `Accept` negotiation).

use cadre_core::Format;
use cadre_route::{MethodMarker, PageBinding, Params, RouteBinding};
use http::header;
use std::fmt;
use topcoat::{
    context::{Cx, try_context},
    router::{Path, Router, request::headers},
};

/// Extension trait attaching an explicit [`Format`] to a `cadre-route` [`RouteBinding`]
/// or [`PageBinding`].
///
/// Explicit `.format(...)` is authoritative for the route (never overridden by `Accept`),
/// and calling `.format(...)` twice on the same binding panics loudly at startup.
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

impl<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static, N: cadre_core::List>
    BindingFormatExt for RouteBinding<M, P, S, N>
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

impl<P: Params, S: Clone + Send + Sync + 'static, N: cadre_core::List> BindingFormatExt
    for PageBinding<P, S, N>
{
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

/// Error for a route missing an explicit [`Format`] declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingFormatError {
    pub path: String,
}

impl fmt::Display for MissingFormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "route `{}` has no explicit Format (attach `.format(Format::Html)` or `.format(Format::Json)`)",
            self.path
        )
    }
}

/// Collection of startup format errors returned by [`ErrorLayer::verify_formats`](crate::ErrorLayer::verify_formats).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatErrors {
    errors: Vec<MissingFormatError>,
}

impl FormatErrors {
    /// All routes missing an explicit [`Format`].
    #[must_use]
    pub fn errors(&self) -> &[MissingFormatError] {
        &self.errors
    }
}

impl fmt::Display for FormatErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{} route format error(s):", self.errors.len())?;
        for err in &self.errors {
            writeln!(f, "  - {err}")?;
        }
        Ok(())
    }
}

impl std::error::Error for FormatErrors {}

pub(crate) fn verify_router_formats(router: &Router) -> std::result::Result<(), FormatErrors> {
    let mut errors = Vec::new();
    for registered in router.routes() {
        if registered.context().get::<Format>().is_none() {
            errors.push(MissingFormatError {
                path: display_path(registered.path()).to_owned(),
            });
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(FormatErrors { errors })
    }
}

/// Resolves the authoritative [`Format`] for the current request:
///
/// 1. Explicit `.format(Format::Html | Format::Json)` on the matched route (never overridden by `Accept`).
/// 2. `Accept` header negotiation (for unmatched `404`/`405` or routes mounted without explicit format),
///    falling back to [`Format::Html`] for absent or wildcard headers.
#[must_use]
pub fn resolve_format(cx: &Cx) -> Format {
    if let Some(&explicit) = try_context::<Format>(cx) {
        return explicit;
    }
    negotiate_accept(cx)
}

fn negotiate_accept(cx: &Cx) -> Format {
    let mut exact_json: Option<f32> = None;
    let mut exact_html: Option<f32> = None;
    let mut type_json: Option<f32> = None;
    let mut type_html: Option<f32> = None;
    let mut wildcard: Option<f32> = None;

    let update_max = |slot: &mut Option<f32>, q: f32| {
        *slot = Some(match *slot {
            Some(prev) => prev.max(q),
            None => q,
        });
    };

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
                        && parsed.is_finite()
                        && (0.0..=1.0).contains(&parsed)
                    {
                        q = parsed;
                    } else {
                        q = 0.0;
                    }
                    break;
                }
            }
            match media.as_str() {
                "application/json" | "application/problem+json" => update_max(&mut exact_json, q),
                "text/html" | "application/xhtml+xml" => update_max(&mut exact_html, q),
                "application/*" => update_max(&mut type_json, q),
                "text/*" => update_max(&mut type_html, q),
                "*/*" => update_max(&mut wildcard, q),
                _ => {}
            }
        }
    }

    let eff_json = exact_json.or(type_json).or(wildcard).unwrap_or(0.0);
    let eff_html = exact_html.or(type_html).or(wildcard).unwrap_or(0.0);

    if eff_json > eff_html {
        Format::Json
    } else {
        Format::Html
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ValidatedForm, ValidatedJson, ValidatedQuery};
    use cadre_auth::{Access, BindingPolicyExt, Guard};
    use cadre_core::{Cons, Nil, SvcKey};
    use cadre_route::{FromCx, Scope, TypedMountable};
    use topcoat::Result;

    #[derive(serde::Deserialize, garde::Validate)]
    struct Input {
        #[garde(length(min = 1))]
        value: String,
    }

    struct Client;
    impl FromCx for Client {
        type Needs = Cons<SvcKey<Client>, Nil>;
        fn from_cx(_: &Cx) -> Result<Self> {
            Ok(Self)
        }
    }

    #[test]
    fn validated_handlers_keep_requirements_through_format_and_policy() {
        async fn form(_: &Cx, _: Client, _: ValidatedForm<Input>) -> Result<&'static str> {
            Ok("form")
        }
        async fn json(
            _: &Cx,
            _: u32,
            _: (Client, ()),
            _: ValidatedJson<Input>,
        ) -> Result<&'static str> {
            Ok("json")
        }
        async fn query(_: &Cx, _: Client, _: ValidatedQuery<Input>) -> Result<&'static str> {
            Ok("query")
        }
        fn requires_client(_: impl TypedMountable<Needs = Cons<SvcKey<Client>, Nil>>) {}

        let root = Scope::root();
        requires_client(root.post().route_deps(form).format(Format::Html));
        requires_client(
            root.lit("api")
                .post()
                .route_with_deps(1, json)
                .format(Format::Json),
        );
        requires_client(
            root.get()
                .route_deps(query)
                .protected(Guard::None, Access::Public)
                .format(Format::Html),
        );
    }
}
