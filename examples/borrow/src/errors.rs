//! Branded HTML error pages and the guest-to-login redirect.

use cadre::{Cx, HttpExtension, HttpPolicies, forms::HtmlErrorRenderer, forms::Problem};

use crate::routes::AppRoutes;

pub struct BorrowHttp;

impl HttpExtension for BorrowHttp {
    type Inputs = ();

    fn install((): (), policies: &mut HttpPolicies) -> cadre::Result<()> {
        policies
            .html_unauthorized_redirect(AppRoutes::new().login.url_static())
            .html_error_renderer(BorrowErrorPage);
        Ok(())
    }
}

/// Refusals in plain language with a way back. Only fixed text is rendered, so no
/// request data reaches the page unescaped.
pub struct BorrowErrorPage;

impl HtmlErrorRenderer for BorrowErrorPage {
    fn render(&self, _cx: &Cx, problem: &Problem) -> String {
        let routes = AppRoutes::new();
        let status = problem.status().as_u16();
        let (heading, explanation) = match status {
            401 => ("Please log in", "This page belongs to a Borrow account."),
            403 => (
                "Not available to your account",
                "Desk and inventory pages are for staff at their assigned desk. Members manage reservations from My loans. Forms also need a fresh page: reload and try again.",
            ),
            404 => (
                "We could not find that",
                "The item, reservation or loan does not exist, or it belongs to another desk or member.",
            ),
            409 => (
                "That change did not go through",
                "Someone changed this meanwhile. Nothing was changed; reload and try again.",
            ),
            400 | 422 => (
                "Please check the form",
                "Some of the information sent could not be used. Nothing was changed.",
            ),
            429 => ("Too many attempts", "Wait a minute before trying again."),
            _ => (
                "Something went wrong on our side",
                "Nothing was changed. Please try again in a moment.",
            ),
        };
        format!(
            "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{status} {heading} · Borrow</title><link rel=\"stylesheet\" href=\"{css}\"></head>\
<body class=\"min-h-screen\"><main id=\"main\" class=\"mx-auto max-w-xl px-4 py-16\" data-problem-status=\"{status}\">\
<p class=\"text-xs font-semibold uppercase tracking-widest text-accent-ink\">Error {status}</p>\
<h1 class=\"mt-1 font-serif text-3xl font-bold\">{heading}</h1><p class=\"mt-3 text-muted-foreground\">{explanation}</p>\
<nav aria-label=\"Ways back\" class=\"mt-6 flex flex-wrap gap-4 text-sm\"><a class=\"font-medium text-link underline underline-offset-4\" href=\"{catalog}\">Catalog</a><a class=\"font-medium text-link underline underline-offset-4\" href=\"{loans}\">My loans</a><a class=\"font-medium text-link underline underline-offset-4\" href=\"{login}\">Log in</a></nav></main></body></html>",
            css = routes.stylesheet.url_static(),
            catalog = routes.catalog.url_static(),
            loans = routes.loans.url_static(),
            login = routes.login.url_static(),
        )
    }
}
