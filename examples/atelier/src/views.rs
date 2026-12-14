//! Shared page chrome and composed views used by several pages.

use cadre::prelude::*;
use jiff::Timestamp;
use topcoat::view::{BoxView, ViewExt, view};

use crate::{
    art,
    auth::AtelierAuth,
    booking::Seats,
    button::{ButtonSize, ButtonVariant, button_variants},
    catalog::Listing,
    models::{Role, SessionStatus},
    routes::AppRoutes,
    time::{duration_label, local_clock, local_day},
};

/// Wraps a page body in the document, header navigation, flash message and footer.
pub fn layout<'a>(
    cx: &'a Cx,
    routes: &AppRoutes,
    auth: &Auth<AtelierAuth>,
    title: &str,
    body: BoxView<'a>,
) -> BoxView<'a> {
    let routes = routes.clone();
    let title = format!("{title} · Atelier");
    let auth = *auth;
    view! {
        let identity = auth.try_identity(cx)?;
        let role = identity.as_ref().map(|i| i.user().role);
        let name = identity.as_ref().map(|i| i.user().name.clone());
        let logout = match &identity {
            Some(identity) => Some((identity.csrf_field()?, routes.logout.url_static().form_attrs())),
            None => None,
        };
        let flash = cx.flash();
        let link = "rounded-full px-3 py-1.5 text-sm font-medium hover:bg-foreground/5";
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8">
                <meta name="viewport" content="width=device-width, initial-scale=1">
                <title>(title)</title>
                <link rel="stylesheet" href=(routes.stylesheet.url_static())>
            </head>
            <body class="min-h-screen">
                <a href="#main" class="sr-only focus:not-sr-only focus:absolute focus:left-4 focus:top-4 focus:z-10 focus:rounded-lg focus:bg-card focus:px-4 focus:py-2">"Skip to content"</a>
                <header class="border-b border-border bg-card/80">
                    <div class="mx-auto flex max-w-6xl flex-wrap items-center gap-x-4 gap-y-2 px-4 py-3">
                        <a href=(routes.home.url_static()) class="mr-auto flex items-center gap-2 no-underline">
                            <span aria-hidden="true" class="grid size-9 place-items-center rounded-full bg-primary font-serif text-lg text-primary-foreground">"A"</span>
                            <span class="font-serif text-xl font-semibold">"Atelier"</span>
                            <span class="hidden text-sm text-muted-foreground sm:inline">"neighbourhood workshop studio"</span>
                        </a>
                        <nav aria-label="Main" class="flex flex-wrap items-center gap-1">
                            <a class=(link) href=(routes.workshops.url_static())>"Programme"</a>
                            if role.is_some() {
                                <a class=(link) href=(routes.bookings.url_static())>"My bookings"</a>
                                <a class=(link) href=(routes.mailbox.url_static())>"Mailbox"</a>
                            }
                            if matches!(role, Some(Role::Instructor | Role::Manager)) {
                                <a class=(link) href=(routes.teach.url_static())>"Teaching"</a>
                            }
                            if role == Some(Role::Manager) {
                                <a class=(link) href=(routes.manage.url_static())>"Studio admin"</a>
                            }
                            if let Some((csrf, attrs)) = logout {
                                <form (attrs) class="flex items-center gap-2">
                                    (csrf)
                                    <span class="hidden text-sm text-muted-foreground md:inline">(name.unwrap_or_default())</span>
                                    <button type="submit" class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))>"Sign out"</button>
                                </form>
                            } else {
                                <a class=(link) href=(routes.login.url_static())>"Sign in"</a>
                                <a class=(button_variants(ButtonVariant::Primary, ButtonSize::Sm)) href=(routes.signup.url_static())>"Join free"</a>
                            }
                        </nav>
                    </div>
                </header>
                <main id="main" class="mx-auto max-w-6xl px-4 py-8">
                    if let Some(message) = flash.message() {
                        <p role="status" data-flash="message" class="notice mb-6">(message)</p>
                    }
                    (body)
                </main>
                <footer class="mt-16 border-t border-border">
                    <div class="mx-auto flex max-w-6xl flex-wrap justify-between gap-2 px-4 py-6 text-sm text-muted-foreground">
                        <p>"Atelier · 14 rue des Potiers, 75011 Paris · free small-group classes"</p>
                        <p>"All times are Paris time (Europe/Paris)."</p>
                    </div>
                </footer>
            </body>
        </html>
    }
    .boxed()
}

/// Availability in words, plus the badge style.
#[must_use]
pub fn availability(
    status: SessionStatus,
    starts_at: Timestamp,
    now: Timestamp,
    seats: Seats,
) -> (String, &'static str) {
    if status == SessionStatus::Cancelled {
        return ("Cancelled".into(), "badge badge-cancelled");
    }
    if now >= starts_at {
        return ("Started · bookings closed".into(), "badge badge-full");
    }
    match seats.free() {
        0 if seats.waiting > 0 => (
            format!("Full · {} waiting", seats.waiting),
            "badge badge-full",
        ),
        0 => ("Full · waiting list open".into(), "badge badge-full"),
        free if seats.waiting > 0 => (
            format!("{free} seat(s) going to the waiting list"),
            "badge badge-few",
        ),
        1 => ("Last seat available".into(), "badge badge-few"),
        free => (
            format!("{free} of {} seats available", seats.capacity),
            "badge badge-open",
        ),
    }
}

/// A one-line class entry used in the programme, instructor and home pages.
pub fn listing_row<'a>(
    cx: &'a Cx,
    routes: &AppRoutes,
    listing: &Listing,
    now: Timestamp,
) -> BoxView<'a> {
    let (label, badge) = availability(
        listing.session.status,
        listing.session.starts_at,
        now,
        listing.seats,
    );
    let workshop_url = routes
        .workshop
        .url(listing.workshop.slug.clone())
        .map(|u| u.to_string())
        .unwrap_or_default();
    let instructor_url = routes
        .instructor
        .url(listing.instructor.slug.clone())
        .map(|u| u.to_string())
        .unwrap_or_default();
    let time = format!(
        "{}–{}",
        local_clock(listing.session.starts_at),
        local_clock(listing.session.ends_at)
    );
    let title = listing.workshop.title.clone();
    let meta = format!(
        "{} · {} · {}",
        listing.workshop.discipline.label(),
        listing.workshop.level.label(),
        duration_label(listing.workshop.duration_minutes)
    );
    let instructor = listing.instructor.name.clone();
    let art = art::discipline(listing.workshop.discipline);
    view! {
        <li class="flex gap-4 rounded-2xl border border-border bg-card p-3 shadow-card">
            <div class="hidden size-20 shrink-0 overflow-hidden rounded-xl sm:block">(art)</div>
            <div class="flex min-w-0 flex-1 flex-col gap-1">
                <p class="text-sm font-semibold text-primary"><time>(time)</time></p>
                <a href=(workshop_url) class="font-serif text-lg font-semibold">(title)</a>
                <p class="text-sm text-muted-foreground">(meta) " · with " <a href=(instructor_url) class="underline">(instructor)</a></p>
            </div>
            <div class="self-center"><span class=(badge)>(label)</span></div>
        </li>
    }
    .boxed()
}

/// Groups listings by Paris calendar day and renders them as a readable programme.
pub fn programme<'a>(
    cx: &'a Cx,
    routes: &AppRoutes,
    listings: &[Listing],
    now: Timestamp,
) -> BoxView<'a> {
    let mut days: Vec<(String, Vec<BoxView<'a>>)> = Vec::new();
    for listing in listings {
        let day = local_day(listing.session.starts_at);
        let row = listing_row(cx, routes, listing, now);
        match days.last_mut() {
            Some((d, rows)) if *d == day => rows.push(row),
            _ => days.push((day, vec![row])),
        }
    }
    view! {
        <div class="flex flex-col gap-8">
            for (day, rows) in days {
                <section aria-label=(day.clone())>
                    <h3 class="mb-3 border-b border-border pb-1 text-lg font-semibold">(day)</h3>
                    <ul class="flex flex-col gap-3">
                        for row in rows { (row) }
                    </ul>
                </section>
            }
        </div>
    }
    .boxed()
}

/// A friendly empty state with a way forward.
pub fn empty_state<'a>(
    cx: &'a Cx,
    title: &str,
    hint: &str,
    link: Option<(String, &str)>,
) -> BoxView<'a> {
    let title = title.to_owned();
    let hint = hint.to_owned();
    let link = link.map(|(href, label)| (href, label.to_owned()));
    view! {
        <div class="panel flex flex-col items-center gap-3 py-10 text-center">
            (art::empty())
            <p class="font-serif text-xl">(title)</p>
            <p class="max-w-md text-muted-foreground">(hint)</p>
            if let Some((href, label)) = link {
                <a href=(href) class=(button_variants(ButtonVariant::Outline, ButtonSize::Md))>(label)</a>
            }
        </div>
    }
    .boxed()
}

/// Field-level error messages for one form field.
pub fn field_errors<'a>(cx: &'a Cx, errors: Vec<String>, id: &str) -> BoxView<'a> {
    let id = format!("{id}-error");
    view! {
        if !errors.is_empty() {
            <p id=(id) class="field-error" role="alert">
                for e in errors { (e) " " }
            </p>
        }
    }
    .boxed()
}

/// Two-letter monogram used instead of portraits.
#[must_use]
pub fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase()
}

/// One labelled input with its hint and flash errors.
pub struct Field<'f> {
    pub label: &'f str,
    pub name: &'f str,
    pub kind: &'f str,
    pub value: String,
    pub errors: Vec<String>,
    pub hint: Option<&'f str>,
    pub required: bool,
    pub autocomplete: &'f str,
    pub min: Option<&'f str>,
    pub max: Option<&'f str>,
}

impl<'f> Field<'f> {
    #[must_use]
    pub fn new(label: &'f str, name: &'f str) -> Self {
        Self {
            label,
            name,
            kind: "text",
            value: String::new(),
            errors: Vec::new(),
            hint: None,
            required: true,
            autocomplete: "off",
            min: None,
            max: None,
        }
    }

    /// Fills the value and errors from the flash (old input wins over `fallback`).
    #[must_use]
    pub fn from_flash(mut self, flash: &cadre::FlashView<'_>, fallback: impl Into<String>) -> Self {
        self.value = flash
            .old(self.name)
            .map_or_else(|| fallback.into(), str::to_owned);
        self.errors = flash
            .errors(self.name)
            .into_iter()
            .map(str::to_owned)
            .collect();
        self
    }

    #[must_use]
    pub fn kind(mut self, kind: &'f str) -> Self {
        self.kind = kind;
        self
    }

    #[must_use]
    pub fn hint(mut self, hint: &'f str) -> Self {
        self.hint = Some(hint);
        self
    }

    #[must_use]
    pub fn optional(mut self) -> Self {
        self.required = false;
        self
    }

    #[must_use]
    pub fn autocomplete(mut self, value: &'f str) -> Self {
        self.autocomplete = value;
        self
    }

    #[must_use]
    pub fn range(mut self, min: &'f str, max: &'f str) -> Self {
        self.min = Some(min);
        self.max = Some(max);
        self
    }
}

pub fn input_field<'a>(cx: &'a Cx, f: Field<'_>) -> BoxView<'a> {
    let id = format!("f-{}", f.name);
    let described = format!("{id}-error {id}-hint");
    let label = f.label.to_owned();
    let name = f.name.to_owned();
    let kind = f.kind.to_owned();
    let hint = f.hint.map(str::to_owned);
    let hint_id = format!("{id}-hint");
    let invalid = if f.errors.is_empty() { "false" } else { "true" };
    let errors = field_errors(cx, f.errors, &id);
    let required = f.required;
    let autocomplete = f.autocomplete.to_owned();
    let min = f.min.map(str::to_owned);
    let max = f.max.map(str::to_owned);
    let value = f.value;
    view! {
        <div class="field">
            <label for=(id.clone())>(label)</label>
            if kind == "textarea" {
                <textarea id=(id.clone()) name=(name) class="textarea" required=(required) aria-invalid=(invalid) aria-describedby=(described)>(value)</textarea>
            } else {
                <input id=(id.clone()) name=(name) type=(kind) class="input" value=(value) required=(required) autocomplete=(autocomplete) aria-invalid=(invalid) aria-describedby=(described) min=(min) max=(max)>
            }
            if let Some(hint) = hint {
                <p id=(hint_id) class="text-xs font-normal text-muted-foreground">(hint)</p>
            }
            (errors)
        </div>
    }
    .boxed()
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Branded error pages that explain the refusal and offer a way on.
pub struct AtelierErrorPage;

impl cadre::forms::HtmlErrorRenderer for AtelierErrorPage {
    fn render(&self, _cx: &Cx, problem: &cadre::forms::Problem) -> String {
        let routes = AppRoutes::new();
        let status = problem.status().as_u16();
        let (heading, explanation) = match status {
            401 => (
                "Please sign in",
                "This page belongs to an Atelier account. Sign in or join for free.",
            ),
            403 => (
                "This page is not for your account",
                "Class rosters open only for the class's own instructor and studio managers, and studio admin is for managers. If you think you should have access, ask the studio manager.",
            ),
            404 => (
                "We could not find that",
                "The class, workshop or booking does not exist, or it is not yours.",
            ),
            409 => ("That change did not go through", "Nothing was changed."),
            400 | 422 => (
                "Please check the request",
                "Some of the information sent could not be used.",
            ),
            _ => (
                "Something went wrong on our side",
                "Nothing was changed. Please try again in a moment.",
            ),
        };
        let detail = problem
            .detail()
            .filter(|d| status < 500 && !d.is_empty())
            .map(|d| format!("<p class=\"mt-2\">{}</p>", escape_html(d)))
            .unwrap_or_default();
        let fields: String = problem
            .errors()
            .iter()
            .map(|e| {
                format!(
                    "<li data-field=\"{}\">{}: {}</li>",
                    escape_html(&e.field),
                    escape_html(&e.field),
                    escape_html(&e.message)
                )
            })
            .collect();
        let fields = if fields.is_empty() {
            String::new()
        } else {
            format!("<ul class=\"mt-3 list-disc pl-6 text-sm text-destructive\">{fields}</ul>")
        };
        let reference = problem
            .correlation_id()
            .map(|id| {
                format!(
                    "<p class=\"mt-3 text-xs text-muted-foreground\">Reference: {}</p>",
                    escape_html(id)
                )
            })
            .unwrap_or_default();
        format!(
            "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{status} · {heading} · Atelier</title><link rel=\"stylesheet\" href=\"{css}\"></head>\
<body class=\"min-h-screen\"><main id=\"main\" data-problem-code=\"{code}\" class=\"mx-auto flex max-w-xl flex-col gap-4 px-4 py-16\">\
<a href=\"{home}\" class=\"font-serif text-xl font-semibold no-underline\">Atelier</a>\
<div class=\"panel\"><p class=\"text-sm font-semibold text-primary\">Error {status}</p><h1 class=\"text-3xl font-semibold\">{heading}</h1><p class=\"mt-2\">{explanation}</p>{detail}{fields}{reference}</div>\
<nav aria-label=\"Ways on\" class=\"flex flex-wrap gap-3 text-sm font-medium\"><a class=\"underline\" href=\"{programme}\">Programme</a><a class=\"underline\" href=\"{bookings}\">My bookings</a><a class=\"underline\" href=\"{login}\">Sign in</a></nav>\
</main></body></html>",
            css = routes.stylesheet.url_static(),
            code = escape_html(problem.code()),
            home = routes.home.url_static(),
            programme = routes.workshops.url_static(),
            bookings = routes.bookings.url_static(),
            login = routes.login.url_static(),
        )
    }
}
