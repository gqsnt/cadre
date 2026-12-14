//! Composable Topcoat SSR layouts, accessible form primitives, original SVG graphics,
//! and custom HTML error renderer for Starter Kit.

use cadre::{Cx, FlashView, Problem, Result, forms::HtmlErrorRenderer};
use topcoat::view::{BoxView, Child, View, ViewExt, attributes, component, view};

use crate::{
    button::{ButtonSize, ButtonVariant, button, button_variants},
    models::{Account, Theme},
    routes::AppRoutes,
};

/// Shared `<head>` and `<html>` wrapper with persisted theme class and stylesheet link.
#[component]
pub async fn document(
    cx: &Cx,
    title: &str,
    theme: Theme,
    routes: AppRoutes,
    child: Child<'_>,
) -> Result<impl View> {
    let stylesheet_url = routes.stylesheet.url_static();
    let html_class = theme.html_class();
    let theme_attr = theme.as_str();
    let full_title = format!("{title} — Starter");

    Ok(view! {
        <!DOCTYPE html>
        <html lang="en" class=(html_class) data-theme=(theme_attr)>
            <head>
                <meta charset="utf-8">
                <meta name="viewport" content="width=device-width, initial-scale=1">
                <title>(full_title)</title>
                <link rel="stylesheet" href=(stylesheet_url)>
            </head>
            <body class="min-h-screen bg-background text-foreground antialiased selection:bg-primary/15 selection:text-foreground">
                <a
                    href="#main-content"
                    class="sr-only focus:not-sr-only focus:fixed focus:top-3 focus:left-3 focus:z-50 focus:rounded-lg focus:bg-primary focus:px-3.5 focus:py-2 focus:text-sm focus:font-medium focus:text-primary-foreground focus:shadow-sm"
                >
                    "Skip to main content"
                </a>
                (child)
            </body>
        </html>
    })
}

/// Original minimal geometric keystone mark for Starter.
#[component]
pub async fn starter_emblem(cx: &Cx) -> Result<impl View> {
    Ok(view! {
        <svg
            class="size-7 shrink-0 text-primary"
            viewBox="0 0 28 28"
            fill="none"
            aria-hidden="true"
        >
            <rect
                x="2"
                y="2"
                width="24"
                height="24"
                rx="6"
                stroke="currentColor"
                stroke-width="1.75"
            ></rect>
            <path
                d="M10 21V13.5C10 11.2909 11.7909 9.5 14 9.5C16.2091 9.5 18 11.2909 18 13.5V21"
                stroke="currentColor"
                stroke-width="1.75"
                stroke-linecap="round"
            ></path>
            <circle cx="14" cy="14" r="1.5" fill="currentColor"></circle>
        </svg>
    })
}

/// Echo the doorway in the Starter mark.
#[component]
pub async fn welcome_art(cx: &Cx) -> Result<impl View> {
    Ok(view! {
        <svg class="welcome-art" viewBox="0 0 400 460" fill="none" aria-hidden="true">
            <rect width="400" height="460" fill="#192d49"></rect>
            <path d="M-32 371L400 175V460H0Z" fill="#233e5d"></path>
            <path d="M34 372V199a166 166 0 0 1 332 0V372M51 372V199a149 149 0 0 1 298 0V372M68 372V199a132 132 0 0 1 264 0V372" stroke="#7993ad"></path>
            <path d="M85 372V199a115 115 0 0 1 230 0V372Z" fill="#a5cddd"></path>
            <path d="M85 238Q189 191 315 216V372H85Z" fill="#f3d9ac"></path>
            <circle cx="224" cy="196" r="44" fill="#fff5ce"></circle>
            <path d="M85 225Q128 192 179 231T315 216V372H85Z" fill="#d38459"></path>
            <path d="M85 252Q176 259 224 234T315 257V372H85Z" fill="#477a82"></path>
            <path d="M85 268Q131 232 208 273T315 272V372H85Z" fill="#295561"></path>
            <path d="M85 309Q150 284 205 303T315 291V372H85Z" fill="#163448"></path>
            <path d="M85 372Q112 345 195 326T208 295Q186 280 218 273Q257 266 243 256Q263 268 228 276Q209 282 230 293Q270 310 224 335Q178 351 174 372Z" fill="#f1ca94"></path>
            <path d="M0 372H400M0 394H400M0 422H400M85 372L0 440M315 372L400 440" stroke="#7993ad"></path>
            <path d="M85 372H174L91 460H0V440Z" fill="#f1ca94"></path>
            <path d="M0 394H154M0 422H129" stroke="#192d49"></path>
        </svg>
    })
}

/// Original geometric empty-canvas blueprint motif for the verified empty dashboard.
#[component]
pub async fn empty_canvas_graphic(cx: &Cx) -> Result<impl View> {
    Ok(view! {
        <svg
            class="mx-auto h-28 w-44 text-muted-foreground"
            viewBox="0 0 180 112"
            fill="none"
            aria-hidden="true"
        >
            <rect
                x="12"
                y="12"
                width="156"
                height="88"
                rx="12"
                stroke="var(--border)"
                stroke-width="1.5"
                stroke-dasharray="5 5"
            ></rect>
            <rect
                x="30"
                y="28"
                width="120"
                height="16"
                rx="4"
                fill="var(--surface-muted)"
            ></rect>
            <rect
                x="30"
                y="54"
                width="76"
                height="10"
                rx="3"
                fill="var(--surface-muted)"
            ></rect>
            <rect
                x="30"
                y="72"
                width="52"
                height="10"
                rx="3"
                fill="var(--surface-muted)"
            ></rect>
            <circle cx="136" cy="68" r="14" stroke="var(--primary)" stroke-width="1.5"></circle>
            <path
                d="M136 62V74M130 68H142"
                stroke="var(--primary)"
                stroke-width="1.5"
                stroke-linecap="round"
            ></path>
        </svg>
    })
}

/// Accessible status banner for consume-once flash messages or inline notices.
pub fn status_banner<'a>(cx: &'a Cx, message: &'a str, is_error: bool) -> BoxView<'a> {
    let role = if is_error { "alert" } else { "status" };
    let tone = if is_error {
        "border-destructive/35 bg-destructive/8 text-foreground"
    } else {
        "border-border bg-surface-muted text-foreground"
    };
    let dot_tone = if is_error {
        "bg-destructive"
    } else {
        "bg-success"
    };
    let data_kind = if is_error { "error" } else { "message" };

    view! {
        <div
            role=(role)
            data-flash=(data_kind)
            class=(format!("flex items-start gap-3 rounded-xl border px-4 py-3 text-sm {tone}"))
        >
            <span class=(format!("mt-1.5 size-2 shrink-0 rounded-full {dot_tone}")) aria-hidden="true"></span>
            <p class="leading-relaxed">(message)</p>
        </div>
    }
    .boxed()
}

/// Renders flash message and top-level form errors if present.
pub fn flash_region<'a>(cx: &'a Cx, flash: &'a FlashView<'a>) -> BoxView<'a> {
    let message = flash.message();
    let form_errors = flash.errors("_form");

    view! {
        if let Some(msg) = message {
            (status_banner(cx, msg, false))
        }
        for err in form_errors {
            (status_banner(cx, err, true))
        }
    }
    .boxed()
}

/// Small semantic status pill.
pub fn badge<'a>(cx: &'a Cx, text: &'a str, tone: BadgeTone) -> BoxView<'a> {
    let classes = match tone {
        BadgeTone::Neutral => "border-border bg-surface-muted text-muted-foreground",
        BadgeTone::Primary => "border-primary/25 bg-primary/10 text-foreground",
        BadgeTone::Success => "border-success/30 bg-success/10 text-success",
        BadgeTone::Warning => "border-warning/35 bg-warning/10 text-warning",
    };
    view! {
        <span class=(format!("inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-medium {classes}"))>
            (text)
        </span>
    }
    .boxed()
}

#[derive(Clone, Copy)]
pub enum BadgeTone {
    Neutral,
    Primary,
    Success,
    Warning,
}

/// Accessible form input field with label, hint, preserved value, and inline errors.
#[allow(clippy::too_many_arguments)]
pub fn form_field<'a>(
    cx: &'a Cx,
    id: &'a str,
    name: &'a str,
    label: &'a str,
    input_type: &'a str,
    value: &'a str,
    autocomplete: &'a str,
    required: bool,
    hint: Option<&'a str>,
    flash: &'a FlashView<'a>,
) -> BoxView<'a> {
    let errors = flash.errors(name);
    let has_error = !errors.is_empty();
    let error_id = format!("{id}-error");
    let hint_id = format!("{id}-hint");
    let described_by = match (has_error, hint.is_some()) {
        (true, true) => Some(format!("{hint_id} {error_id}")),
        (true, false) => Some(error_id.clone()),
        (false, true) => Some(hint_id.clone()),
        (false, false) => None,
    };
    let border_class = if has_error {
        "border-destructive focus-visible:ring-destructive"
    } else {
        "border-border focus-visible:ring-ring"
    };

    view! {
        <div class="space-y-1.5">
            <label for=(id) class="block text-sm font-medium text-foreground">
                (label)
            </label>
            <input
                id=(id)
                name=(name)
                type=(input_type)
                value=(value)
                autocomplete=(autocomplete)
                required=(required)
                aria-invalid=(has_error.then_some("true"))
                aria-describedby=(described_by)
                class=(format!(
                    "block h-10 w-full rounded-lg border bg-background px-3 text-sm text-foreground \
                     placeholder:text-muted-foreground transition-colors outline-none \
                     focus-visible:ring-2 focus-visible:ring-offset-2 focus-visible:ring-offset-background {border_class}"
                ))
            >
            if let Some(hint_text) = hint {
                <p id=(hint_id) class="text-xs leading-relaxed text-muted-foreground">
                    (hint_text)
                </p>
            }
            if has_error {
                <div id=(error_id) class="space-y-1">
                    for err in errors {
                        <p data-flash-error=(name) role="alert" class="text-xs font-medium text-destructive">
                            (err)
                        </p>
                    }
                </div>
            }
        </div>
    }
    .boxed()
}

/// Public layout for welcome and non-panel public pages.
#[component]
pub async fn public_shell(
    cx: &Cx,
    title: &str,
    theme: Theme,
    routes: AppRoutes,
    signed_in: Option<Account>,
    csrf_field: Option<BoxView<'_>>,
    child: Child<'_>,
) -> Result<impl View> {
    let home_url = routes.home.url_static();
    let dashboard_url = routes.dashboard.url_static();
    let verify_url = routes.verify_email.url_static();
    let account_url = routes.account.url_static();
    let logout_form = routes.logout.url_static().form_attrs();

    Ok(view! {
        document(
            title: title,
            theme: theme,
            routes: routes.clone(),
            <div class="flex min-h-screen flex-col">
                <header class="border-b border-border/80 bg-background/95">
                    <div class="mx-auto flex w-full max-w-4xl flex-wrap items-center justify-between gap-4 px-4 py-4 sm:px-6">
                        <a
                            href=(home_url)
                            class="inline-flex items-center gap-2.5 rounded-lg text-sm font-semibold tracking-tight text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:ring-offset-background"
                        >
                            starter_emblem()
                            <span>"Starter"</span>
                        </a>
                        <nav aria-label="Primary" class="flex items-center gap-2">
                            if let Some(account) = signed_in {
                                if account.is_verified() {
                                    <a
                                        href=(dashboard_url)
                                        class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))
                                    >
                                        "Dashboard"
                                    </a>
                                } else {
                                    <a
                                        href=(verify_url)
                                        class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))
                                    >
                                        "Verify email"
                                    </a>
                                }
                                <a
                                    href=(account_url)
                                    class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))
                                >
                                    "Account"
                                </a>
                                if let Some(csrf) = csrf_field {
                                    <form (logout_form)>
                                        (csrf)
                                        button(
                                            variant: ButtonVariant::Ghost,
                                            size: ButtonSize::Sm,
                                            attrs: attributes! { type="submit" },
                                            "Sign out"
                                        )
                                    </form>
                                }
                            }
                        </nav>
                    </div>
                </header>

                <main id="main-content" class="mx-auto w-full max-w-4xl flex-1 px-4 py-10 sm:px-6 sm:py-16">
                    (child)
                </main>


            </div>
        )
    })
}

/// Compact centered authentication panel for login, registration, recovery, and verification.
#[component]
pub async fn auth_panel(
    cx: &Cx,
    title: &str,
    heading: &str,
    subtitle: &str,
    theme: Theme,
    routes: AppRoutes,
    child: Child<'_>,
) -> Result<impl View> {
    let home_url = routes.home.url_static();

    Ok(view! {
        document(
            title: title,
            theme: theme,
            routes: routes.clone(),
            <div class="flex min-h-screen flex-col">
                <header class="mx-auto flex w-full max-w-md items-center justify-between px-4 pt-6 sm:px-0">
                    <a
                        href=(home_url.clone())
                        class="inline-flex items-center gap-2.5 rounded-lg text-sm font-semibold tracking-tight text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:ring-offset-background"
                    >
                        starter_emblem()
                        <span>"Starter"</span>
                    </a>
                    <a
                        href=(home_url)
                        class="text-xs font-medium text-muted-foreground underline-offset-4 hover:text-foreground hover:underline"
                    >
                        "Back to home"
                    </a>
                </header>

                <main id="main-content" class="mx-auto flex w-full max-w-md flex-1 flex-col justify-center px-4 py-8 sm:px-0">
                    <section class="rounded-2xl border border-border bg-card p-6 shadow-sm sm:p-8">
                        <div class="mb-6 space-y-1.5">
                            <h1 class="text-xl font-semibold tracking-tight text-card-foreground">
                                (heading)
                            </h1>
                            <p class="text-sm leading-relaxed text-muted-foreground">
                                (subtitle)
                            </p>
                        </div>
                        <div class="space-y-5">
                            (child)
                        </div>
                    </section>
                </main>
            </div>
        )
    })
}

/// Minimal signed-in shell without decorative navigation.
#[component]
pub async fn app_shell(
    cx: &Cx,
    title: &str,
    active: ActiveNav,
    account: Account,
    routes: AppRoutes,
    csrf_field: BoxView<'_>,
    child: Child<'_>,
) -> Result<impl View> {
    let home_dest = if account.is_verified() {
        routes.dashboard.url_static()
    } else {
        routes.verify_email.url_static()
    };
    let dashboard_url = routes.dashboard.url_static();
    let verify_url = routes.verify_email.url_static();
    let account_url = routes.account.url_static();
    let logout_form = routes.logout.url_static().form_attrs();

    let dash_variant = if active == ActiveNav::Dashboard {
        ButtonVariant::Secondary
    } else {
        ButtonVariant::Ghost
    };
    let verify_variant = if active == ActiveNav::VerifyEmail {
        ButtonVariant::Secondary
    } else {
        ButtonVariant::Ghost
    };
    let account_variant = if active == ActiveNav::Account {
        ButtonVariant::Secondary
    } else {
        ButtonVariant::Ghost
    };

    Ok(view! {
        document(
            title: title,
            theme: account.theme,
            routes: routes.clone(),
            <div class="flex min-h-screen flex-col">
                <header class="border-b border-border bg-card/90">
                    <div class="mx-auto flex w-full max-w-4xl flex-wrap items-center justify-between gap-3 px-4 py-3.5 sm:px-6">
                        <div class="flex items-center gap-3">
                            <a
                                href=(home_dest)
                                class="inline-flex items-center gap-2.5 rounded-lg text-sm font-semibold tracking-tight text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:ring-offset-background"
                            >
                                starter_emblem()
                                <span>"Starter"</span>
                            </a>
                            <span class="hidden text-border sm:inline" aria-hidden="true">"/"</span>
                            <span class="hidden truncate text-xs text-muted-foreground sm:inline max-w-48">
                                (account.display_name.as_str())
                            </span>
                        </div>

                        <nav aria-label="Account navigation" class="flex flex-wrap items-center gap-1.5">
                            if account.is_verified() {
                                <a
                                    href=(dashboard_url)
                                    aria-current=((active == ActiveNav::Dashboard).then_some("page"))
                                    class=(button_variants(dash_variant, ButtonSize::Sm))
                                >
                                    "Dashboard"
                                </a>
                            } else {
                                <a
                                    href=(verify_url)
                                    aria-current=((active == ActiveNav::VerifyEmail).then_some("page"))
                                    class=(button_variants(verify_variant, ButtonSize::Sm))
                                >
                                    "Verify email"
                                </a>
                            }
                            <a
                                href=(account_url)
                                aria-current=((active == ActiveNav::Account).then_some("page"))
                                class=(button_variants(account_variant, ButtonSize::Sm))
                            >
                                "Account"
                            </a>
                            <form (logout_form)>
                                (csrf_field)
                                button(
                                    variant: ButtonVariant::Outline,
                                    size: ButtonSize::Sm,
                                    attrs: attributes! { type="submit" },
                                    "Sign out"
                                )
                            </form>
                        </nav>
                    </div>
                </header>

                <main id="main-content" class="mx-auto w-full max-w-4xl flex-1 px-4 py-8 sm:px-6 sm:py-10">
                    (child)
                </main>
            </div>
        )
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ActiveNav {
    Dashboard,
    VerifyEmail,
    Account,
}

/// Styled section panel used on `/account` and `/verify-email`.
#[component]
pub async fn section_card(
    cx: &Cx,
    id: &str,
    heading: &str,
    description: &str,
    #[default] danger: bool,
    child: Child<'_>,
) -> Result<impl View> {
    let frame_class = if danger {
        "rounded-2xl border border-destructive/40 bg-card p-6 shadow-xs"
    } else {
        "rounded-2xl border border-border bg-card p-6 shadow-xs"
    };
    let heading_class = if danger {
        "text-base font-semibold tracking-tight text-destructive"
    } else {
        "text-base font-semibold tracking-tight text-card-foreground"
    };

    Ok(view! {
        <section id=(id) aria-labelledby=(format!("{id}-heading")) class=(frame_class)>
            <div class="mb-5 space-y-1">
                <h2 id=(format!("{id}-heading")) class=(heading_class)>
                    (heading)
                </h2>
                <p class="text-sm leading-relaxed text-muted-foreground">
                    (description)
                </p>
            </div>
            (child)
        </section>
    })
}

/// Custom styled HTML error renderer for `403`, `404`, `409`, `422`, `429`, and `5xx` responses.
#[derive(Clone, Copy, Default)]
pub struct StarterHtmlErrorRenderer;

impl HtmlErrorRenderer for StarterHtmlErrorRenderer {
    fn render(&self, _cx: &Cx, problem: &Problem) -> String {
        let status = problem.status();
        let code = status.as_u16();
        let title = escape_html(problem.title());
        let detail = problem
            .detail()
            .map(escape_html)
            .unwrap_or_else(|| "The request could not be completed.".to_owned());

        let mut field_items = String::new();
        if !problem.errors().is_empty() {
            field_items.push_str("<ul class=\"mt-4 space-y-1.5 text-sm text-destructive\">");
            for err in problem.errors() {
                field_items.push_str("<li data-field=\"");
                field_items.push_str(&escape_html(&err.field));
                field_items.push_str("\"><strong>");
                field_items.push_str(&escape_html(&err.field));
                field_items.push_str("</strong>: ");
                field_items.push_str(&escape_html(&err.message));
                field_items.push_str("</li>");
            }
            field_items.push_str("</ul>");
        }

        let routes = AppRoutes::new();
        let home = escape_html(routes.home.url_static().as_str());
        let login = escape_html(routes.login.url_static().as_str());
        let css = escape_html(routes.stylesheet.url_static().as_str());

        format!(
            "<!DOCTYPE html>\
            <html lang=\"en\" data-theme=\"system\">\
            <head>\
                <meta charset=\"utf-8\">\
                <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
                <title>{code} {title} — Starter</title>\
                <link rel=\"stylesheet\" href=\"{css}\">\
            </head>\
            <body class=\"min-h-screen bg-background text-foreground antialiased\">\
                <main id=\"main-content\" class=\"mx-auto flex min-h-screen max-w-md flex-col justify-center px-4 py-12\">\
                    <section class=\"rounded-2xl border border-border bg-card p-6 shadow-sm sm:p-8\">\
                        <p class=\"text-xs font-semibold uppercase tracking-wider text-muted-foreground\">HTTP {code}</p>\
                        <h1 class=\"mt-2 text-xl font-semibold tracking-tight text-card-foreground\">{title}</h1>\
                        <p class=\"mt-2 text-sm leading-relaxed text-muted-foreground\">{detail}</p>\
                        {field_items}\
                        <div class=\"mt-6 flex flex-wrap gap-3\">\
                            <a href=\"{home}\" class=\"inline-flex h-9 items-center justify-center rounded-lg border border-transparent bg-primary px-4 text-sm font-medium text-primary-foreground\">Back to home</a>\
                            <a href=\"{login}\" class=\"inline-flex h-9 items-center justify-center rounded-lg border border-border px-4 text-sm font-medium text-foreground\">Sign in</a>\
                        </div>\
                    </section>\
                </main>\
            </body>\
            </html>"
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
