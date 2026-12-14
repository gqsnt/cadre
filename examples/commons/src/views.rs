//! Shared Topcoat views: document shell, navigation, group emblems, flash banners,
//! form fragments and the HTML error page.

use cadre::{Cx, CxExt, Problem, Result, forms::HtmlErrorRenderer};
use jiff::{Timestamp, tz::TimeZone};
use topcoat::view::{Child, StaticClass, View, attributes, class, component, view};

use crate::{
    button::{ButtonSize, ButtonVariant, button, button_variants},
    models::{Emblem, Group, Visibility},
    routes::AppRoutes,
};

/// The zone used to display instants. Times are stored in UTC.
pub const DISPLAY_ZONE: &str = "UTC";

pub const INPUT: StaticClass = class!(
    "block w-full rounded-lg border border-border bg-card px-3 py-2 text-base text-foreground",
    "placeholder:text-muted-foreground/80 focus-visible:outline-none focus-visible:ring-2",
    "focus-visible:ring-ring sm:text-sm",
);
pub const LABEL: StaticClass = class!("block text-sm font-medium text-foreground");
pub const HINT: StaticClass = class!("mt-1 text-xs text-muted-foreground");
pub const FIELD_ERROR: StaticClass = class!("mt-1 text-sm font-medium text-destructive");
pub const PANEL: StaticClass = class!("rounded-2xl border border-border bg-card p-5 sm:p-6");
pub const EYEBROW: StaticClass =
    class!("text-xs font-semibold uppercase tracking-[0.14em] text-muted-foreground");
pub const LINK: StaticClass = class!(
    "font-medium text-primary underline decoration-primary/30 underline-offset-4",
    "hover:decoration-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring rounded-sm",
);
pub const HEADING: StaticClass =
    class!("font-display text-3xl tracking-tight text-foreground sm:text-4xl");
pub const SUBHEADING: StaticClass = class!("font-display text-xl tracking-tight text-foreground");

/// Formats an instant for display with its zone label.
#[must_use]
pub fn when(ts: Timestamp) -> String {
    let zoned = ts.to_zoned(TimeZone::UTC);
    format!("{} {DISPLAY_ZONE}", zoned.strftime("%b %-d, %H:%M"))
}

/// Shortens text to `max` characters on a char boundary.
#[must_use]
pub fn excerpt(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max).collect();
        format!("{}…", cut.trim_end())
    }
}

/// Who is looking at the page, for the navigation bar.
#[derive(Clone, Debug, Default)]
pub struct Nav {
    pub handle: Option<String>,
    pub csrf: Option<String>,
    pub unread: usize,
}

#[component]
pub async fn document(
    cx: &Cx,
    title: &str,
    routes: AppRoutes,
    child: Child<'_>,
) -> Result<impl View> {
    let css = routes.stylesheet.url_static();
    let full_title = format!("{title} · Commons");
    Ok(view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8">
                <meta name="viewport" content="width=device-width, initial-scale=1">
                <title>(full_title)</title>
                <link rel="stylesheet" href=(css)>
            </head>
            <body class="min-h-screen bg-background text-foreground antialiased">
                <a href="#main" class="sr-only focus:not-sr-only focus:fixed focus:top-3 focus:left-3 focus:z-50 focus:rounded-lg focus:bg-primary focus:px-3 focus:py-2 focus:text-sm focus:text-primary-foreground">
                    "Skip to content"
                </a>
                (child)
            </body>
        </html>
    })
}

/// The page frame: masthead with navigation, main landmark, footer.
#[component]
pub async fn shell(
    cx: &Cx,
    title: &str,
    routes: AppRoutes,
    nav: Nav,
    child: Child<'_>,
) -> Result<impl View> {
    let home = routes.home.url_static();
    let search = routes.search.url_static();
    let inbox = routes.inbox.url_static();
    let login = routes.login_page.url_static();
    let signup = routes.signup_page.url_static();
    let logout = routes.logout.url_static().form_attrs();
    let profile = nav
        .handle
        .as_ref()
        .map(|h| routes.person.url(h.clone()))
        .transpose()?;
    let unread = nav.unread;
    let inbox_label = if unread == 0 {
        "Inbox".to_owned()
    } else {
        format!("Inbox, {unread} unread")
    };
    Ok(view! {
        document(title: title, routes: routes.clone(),
            <div class="flex min-h-screen flex-col">
                <header class="border-b border-border bg-card/70">
                    <div class="mx-auto flex w-full max-w-5xl flex-wrap items-center justify-between gap-x-4 gap-y-2 px-4 py-3 sm:px-6">
                        <a href=(home) class="inline-flex items-center gap-2 rounded-md font-display text-xl text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">
                            commons_mark()
                            <span>"Commons"</span>
                        </a>
                        <nav aria-label="Main" class="flex flex-wrap items-center gap-1">
                            <a href=(search) class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))>"Search"</a>
                            if let Some(profile) = profile {
                                <a href=(inbox) class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm)) aria-label=(inbox_label)>
                                    "Inbox"
                                    if unread > 0 {
                                        <span class="ml-1 rounded-full bg-accent px-1.5 text-xs font-semibold text-accent-foreground" data-unread=(unread)>(unread)</span>
                                    }
                                </a>
                                <a href=(profile) class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))>"Profile"</a>
                                if let Some(csrf) = nav.csrf {
                                    <form (logout) class="inline">
                                        <input type="hidden" name="_csrf" value=(csrf)>
                                        button(variant: ButtonVariant::Outline, size: ButtonSize::Sm, attrs: attributes! { type="submit" }, "Sign out")
                                    </form>
                                }
                            } else {
                                <a href=(login) class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))>"Sign in"</a>
                                <a href=(signup) class=(button_variants(ButtonVariant::Primary, ButtonSize::Sm))>"Join Commons"</a>
                            }
                        </nav>
                    </div>
                </header>
                <main id="main" class="mx-auto w-full max-w-5xl flex-1 px-4 py-8 sm:px-6 sm:py-10">
                    (child)
                </main>
                <footer class="border-t border-border">
                    <p class="mx-auto max-w-5xl px-4 py-5 text-xs text-muted-foreground sm:px-6">
                        "Commons · neighbourhood discussion groups · times shown in " (DISPLAY_ZONE)
                    </p>
                </footer>
            </div>
        )
    })
}

/// The Commons mark: three overlapping speech arcs around a shared green.
#[component]
pub async fn commons_mark(cx: &Cx) -> Result<impl View> {
    Ok(view! {
        <svg class="size-7 text-primary" viewBox="0 0 32 32" fill="none" aria-hidden="true">
            <circle cx="16" cy="16" r="13" stroke="currentColor" stroke-width="2"></circle>
            <path d="M9 19c2.5 3 11.5 3 14 0" stroke="currentColor" stroke-width="2" stroke-linecap="round"></path>
            <circle cx="11" cy="13" r="2" fill="currentColor"></circle>
            <circle cx="21" cy="13" r="2" fill="currentColor"></circle>
            <circle cx="16" cy="10" r="2" class="fill-accent"></circle>
        </svg>
    })
}

fn emblem_tone(emblem: Emblem) -> StaticClass {
    match emblem {
        Emblem::Sprout => class!("bg-sprout/15 text-sprout ring-sprout/30"),
        Emblem::Keystone => class!("bg-keystone/15 text-keystone ring-keystone/30"),
        Emblem::Lantern => class!("bg-lantern/20 text-lantern-ink ring-lantern/40"),
        Emblem::Kettle => class!("bg-kettle/15 text-kettle ring-kettle/30"),
    }
}

/// A group's drawn emblem in a tinted roundel.
#[component]
pub async fn emblem(cx: &Cx, kind: Emblem, #[default] large: bool) -> Result<impl View> {
    let size = if large {
        class!("size-16 rounded-2xl")
    } else {
        class!("size-10 rounded-xl")
    };
    let classes = class!(
        "inline-grid shrink-0 place-items-center ring-1 ring-inset",
        size,
        emblem_tone(kind)
    );
    Ok(view! {
        <span class=(classes) aria-hidden="true">
            <svg class="size-3/5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
                match kind {
                    Emblem::Sprout => {
                        <path d="M12 21v-9"></path>
                        <path d="M12 12c0-4 3-7 8-7 0 5-3 7-8 7z"></path>
                        <path d="M12 14c0-3-2.5-5.5-7-5.5 0 4 2.5 5.5 7 5.5z"></path>
                        <path d="M7 21h10"></path>
                    }
                    Emblem::Keystone => {
                        <path d="M4 20V11a8 8 0 0 1 16 0v9"></path>
                        <path d="M10 4.3 10.8 9h2.4l.8-4.7"></path>
                        <path d="M2.5 20h19"></path>
                        <path d="M9 20v-5h6v5"></path>
                    }
                    Emblem::Lantern => {
                        <path d="M9 3h6"></path>
                        <path d="M12 3v2"></path>
                        <path d="M8 7h8l1 10H7z"></path>
                        <path d="M12 10c-1 1.4-1 2.6 0 4 1-1.4 1-2.6 0-4z"></path>
                        <path d="M9 21h6"></path>
                    }
                    Emblem::Kettle => {
                        <path d="M6 19h12l-1-8H7z"></path>
                        <path d="M9 11V9a3 3 0 0 1 6 0v2"></path>
                        <path d="M17 13l3-2"></path>
                        <path d="M5 19h14"></path>
                    }
                }
            </svg>
        </span>
    })
}

/// "Public" / "Private" pill.
#[component]
pub async fn visibility_badge(cx: &Cx, visibility: Visibility) -> Result<impl View> {
    let (label, tone) = match visibility {
        Visibility::Public => ("Public", class!("border-sprout/30 text-sprout")),
        Visibility::Private => ("Private", class!("border-kettle/40 text-kettle")),
    };
    Ok(view! {
        <span class=(class!("inline-flex items-center rounded-full border px-2 py-0.5 text-xs font-medium", tone))>(label)</span>
    })
}

/// Group heading used on group, manage and invitation pages.
#[component]
pub async fn group_banner(cx: &Cx, group: Group, routes: AppRoutes) -> Result<impl View> {
    let href = routes.group.url(group.slug.clone())?;
    Ok(view! {
        <div class="flex items-start gap-4">
            emblem(kind: group.emblem, large: true)
            <div class="min-w-0">
                <div class="flex flex-wrap items-center gap-2">
                    <h1 class=(HEADING)><a href=(href) class="focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring rounded-sm">(group.name.clone())</a></h1>
                    visibility_badge(visibility: group.visibility)
                </div>
                <p class="mt-1 max-w-prose text-muted-foreground">(group.about.clone())</p>
            </div>
        </div>
    })
}

/// The flash status message and any non-field errors.
#[component]
pub async fn flash_banner(cx: &Cx) -> Result<impl View> {
    let flash = cx.flash();
    let message = flash.message().map(ToOwned::to_owned);
    Ok(view! {
        if let Some(message) = message {
            <p role="status" data-flash="message" class="mb-6 rounded-xl border border-primary/25 bg-primary/8 px-4 py-3 text-sm text-foreground">(message)</p>
        }
    })
}

/// Field errors from the flash for `field`.
#[component]
pub async fn field_errors(cx: &Cx, field: &'static str) -> Result<impl View> {
    let flash = cx.flash();
    let errors: Vec<String> = flash
        .errors(field)
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();
    Ok(view! {
        for error in errors {
            <p class=(FIELD_ERROR) data-flash-error=(field)>(error)</p>
        }
    })
}

/// Hidden session CSRF input.
#[component]
pub async fn csrf(cx: &Cx, token: String) -> Result<impl View> {
    Ok(view! { <input type="hidden" name="_csrf" value=(token)> })
}

/// A single-button POST form carrying the session CSRF token and optional hidden inputs.
#[component]
pub async fn post_button(
    cx: &Cx,
    action: cadre::route::FormAttrs,
    token: String,
    label: String,
    #[default] variant: ButtonVariant,
    #[default] pressed: Option<bool>,
    #[default] child: Child<'_>,
) -> Result<impl View> {
    let pressed = pressed.map(|p| if p { "true" } else { "false" });
    Ok(view! {
        <form (action) class="inline">
            <input type="hidden" name="_csrf" value=(token)>
            (child)
            if let Some(pressed) = pressed {
                button(variant: variant, size: ButtonSize::Sm, attrs: attributes! { type="submit" aria-pressed=(pressed) }, (label))
            } else {
                button(variant: variant, size: ButtonSize::Sm, attrs: attributes! { type="submit" }, (label))
            }
        </form>
    })
}

/// A quiet empty state with a small drawing.
#[component]
pub async fn empty_state(cx: &Cx, title: &str, child: Child<'_>) -> Result<impl View> {
    Ok(view! {
        <div class="rounded-2xl border border-dashed border-border px-6 py-10 text-center">
            <svg class="mx-auto h-14 w-24 text-muted-foreground" viewBox="0 0 96 56" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true">
                <path d="M8 46h80" stroke-dasharray="3 4"></path>
                <rect x="18" y="14" width="34" height="22" rx="6"></rect>
                <path d="M26 36l-4 8 10-8"></path>
                <rect x="46" y="22" width="32" height="18" rx="6" class="stroke-accent"></rect>
                <path d="M70 40l4 6-10-6" class="stroke-accent"></path>
            </svg>
            <p class="mt-3 font-display text-lg text-foreground">(title)</p>
            <div class="mt-1 text-sm text-muted-foreground">(child)</div>
        </div>
    })
}

/// Renders problems as a full Commons page with a way back.
pub struct CommonsErrorPage;

impl HtmlErrorRenderer for CommonsErrorPage {
    fn render(&self, cx: &Cx, problem: &Problem) -> String {
        let code = problem.status().as_u16();
        let title = escape_html(problem.title());
        let detail = problem
            .detail()
            .map(escape_html)
            .unwrap_or_else(|| "The request could not be completed.".to_owned());
        let mut fields = String::new();
        for err in problem.errors() {
            fields.push_str(&format!(
                "<li data-field=\"{}\"><strong>{}</strong>: {}</li>",
                escape_html(&err.field),
                escape_html(&err.field),
                escape_html(&err.message)
            ));
        }
        if !fields.is_empty() {
            fields = format!("<ul class=\"mt-4 space-y-1 text-sm text-destructive\">{fields}</ul>");
        }
        let back = topcoat::router::request::headers(cx)
            .get(http::header::REFERER)
            .and_then(|v| v.to_str().ok())
            .and_then(|r| r.parse::<http::Uri>().ok())
            .and_then(|uri| uri.path_and_query().map(|p| p.as_str().to_owned()))
            .filter(|p| p.starts_with('/') && !p.starts_with("//"))
            .map(|p| {
                format!(
                    "<a href=\"{}\" class=\"inline-flex h-9 items-center rounded-lg border border-border px-4 text-sm font-medium\">Go back</a>",
                    escape_html(&p)
                )
            })
            .unwrap_or_default();
        let routes = AppRoutes::new();
        let css = escape_html(routes.stylesheet.url_static().as_str());
        let home = escape_html(routes.home.url_static().as_str());
        format!(
            "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
             <title>{title} · Commons</title><link rel=\"stylesheet\" href=\"{css}\"></head>\
             <body class=\"min-h-screen bg-background text-foreground antialiased\">\
             <main id=\"main\" class=\"mx-auto flex min-h-screen max-w-lg flex-col justify-center px-4 py-12\">\
             <section class=\"rounded-2xl border border-border bg-card p-6 sm:p-8\" data-problem-status=\"{code}\">\
             <p class=\"text-xs font-semibold uppercase tracking-[0.14em] text-muted-foreground\">Error {code}</p>\
             <h1 class=\"mt-2 font-display text-2xl text-foreground\">{title}</h1>\
             <p class=\"mt-2 text-muted-foreground\" data-problem-detail>{detail}</p>{fields}\
             <div class=\"mt-6 flex flex-wrap gap-3\">{back}\
             <a href=\"{home}\" class=\"inline-flex h-9 items-center rounded-lg bg-primary px-4 text-sm font-medium text-primary-foreground\">Commons home</a>\
             </div></section></main></body></html>"
        )
    }
}

fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}
