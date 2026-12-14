//! Reusable Topcoat SSR layout, masthead, editorial cards, article typography, and form helpers.

use cadre::prelude::*;
use topcoat::view::{BoxView, ViewExt, attributes, view};

use crate::{
    artwork::cover_art,
    button::{ButtonSize, ButtonVariant, button, button_variants},
    editorial::{PublishedStory, format_editorial_date, format_iso_utc},
    models::{RevisionStatus, StorySection, User},
    routes::AppRoutes,
};

/// Metadata for the HTML document head.
#[derive(Debug, Clone, Default)]
pub struct PageHead {
    pub title: String,
    pub description: Option<String>,
    pub canonical_url: Option<String>,
    pub noindex: bool,
}

impl PageHead {
    #[must_use]
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            description: None,
            canonical_url: None,
            noindex: false,
        }
    }

    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    #[must_use]
    pub fn with_canonical(mut self, canonical: impl Into<String>) -> Self {
        self.canonical_url = Some(canonical.into());
        self
    }

    #[must_use]
    pub fn noindex(mut self) -> Self {
        self.noindex = true;
        self
    }
}

/// Optional authenticated viewer for header navigation and logout form.
#[derive(Clone)]
pub struct Viewer {
    pub user: User,
    pub csrf_token: String,
}

/// Full Gazette editorial page shell with serif masthead, semantic landmarks,
/// flash notices, and accessible navigation.
pub fn page_shell<'a>(
    cx: &'a Cx,
    routes: &'a AppRoutes,
    head: PageHead,
    viewer: Option<&'a Viewer>,
    flash_message: Option<&'a str>,
    body: BoxView<'a>,
) -> BoxView<'a> {
    let stylesheet_href = routes.stylesheet.url_static();
    let feed_href = routes.feed_xml.url_static();
    let home_href = routes.home.url_static();
    let search_href = routes.search.url_static();
    let newsletter_href = routes.newsletter.url_static();
    let saved_href = routes.saved.url_static();
    let desk_href = routes.desk.url_static();
    let login_href = routes.login.url_static();
    let signup_href = routes.signup.url_static();
    let logout_form = routes.logout.url_static().form_attrs();

    let page_title = if head.title == "The Gazette" {
        "The Gazette — Independent Magazine".to_owned()
    } else {
        format!("{} · The Gazette", head.title)
    };

    view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8" />
                <meta name="viewport" content="width=device-width, initial-scale=1" />
                <title>(page_title)</title>
                if let Some(desc) = head.description {
                    <meta name="description" content=(desc) />
                }
                if let Some(canonical) = head.canonical_url {
                    <link rel="canonical" href=(canonical) />
                }
                if head.noindex {
                    <meta name="robots" content="noindex, nofollow, noarchive" />
                }
                <link rel="stylesheet" href=(stylesheet_href) />
                <link
                    rel="alternate"
                    type="application/rss+xml"
                    title="The Gazette RSS"
                    href=(feed_href.clone())
                />
            </head>
            <body class="min-h-screen flex flex-col bg-background text-foreground">
                <a
                    href="#main-content"
                    class="sr-only focus:not-sr-only focus:fixed focus:top-3 focus:left-3 focus:z-50 focus:rounded-md focus:bg-primary focus:px-4 focus:py-2 focus:text-sm focus:font-medium focus:text-primary-foreground"
                >
                    "Skip to main content"
                </a>

                <header class="border-b border-border bg-card/80">
                    <div class="mx-auto max-w-6xl px-4 sm:px-6">
                        <div class="flex flex-wrap items-center justify-between gap-2 border-b border-border/70 py-2 text-xs text-muted-foreground">
                            <span class="font-mono uppercase tracking-widest">
                                "Independent Print & Digital Edition"
                            </span>
                            <div class="flex flex-wrap items-center gap-3">
                                if let Some(v) = viewer {
                                    <span class="text-foreground font-medium">
                                        (v.user.name.as_str())
                                        " "
                                        <span class="ml-1 rounded border border-border bg-accent px-1.5 py-0.5 font-mono text-[11px] uppercase tracking-wider text-accent-foreground">
                                            (v.user.role.label())
                                        </span>
                                    </span>
                                    <form (logout_form) class="inline">
                                        <input type="hidden" name="_csrf" value=(v.csrf_token.as_str()) />
                                        <button
                                            type="submit"
                                            class="text-xs font-medium text-muted-foreground underline underline-offset-4 hover:text-foreground cursor-pointer"
                                        >
                                            "Sign out"
                                        </button>
                                    </form>
                                } else {
                                    <a href=(login_href) class="hover:text-foreground underline-offset-4 hover:underline">
                                        "Sign in"
                                    </a>
                                    <a href=(signup_href) class="font-medium text-primary hover:underline underline-offset-4">
                                        "Create account"
                                    </a>
                                }
                            </div>
                        </div>

                        <div class="py-6 text-center border-b-2 border-foreground/90">
                            <a href=(home_href.clone()) class="inline-block group">
                                <span class="masthead-title block text-4xl sm:text-5xl font-bold uppercase text-foreground tracking-[0.12em]">
                                    "The Gazette"
                                </span>
                            </a>
                            <p class="mt-1.5 font-serif italic text-sm text-muted-foreground">
                                "Slow reporting on cities, craft, climate, and public works"
                            </p>
                        </div>

                        <nav aria-label="Primary" class="flex flex-wrap items-center justify-between gap-4 py-3 text-sm">
                            <div class="flex flex-wrap items-center gap-x-5 gap-y-2">
                                <a href=(home_href) class="font-medium text-foreground hover:text-primary">
                                    "Front Page"
                                </a>
                                <a href=(search_href) class="text-muted-foreground hover:text-foreground">
                                    "Search"
                                </a>
                                <a href=(newsletter_href) class="text-muted-foreground hover:text-foreground">
                                    "Newsletter"
                                </a>
                                <a href=(feed_href) class="text-muted-foreground hover:text-foreground font-mono text-xs uppercase tracking-wider">
                                    "RSS"
                                </a>
                            </div>
                            <div class="flex flex-wrap items-center gap-x-5 gap-y-2">
                                if let Some(v) = viewer {
                                    <a href=(saved_href) class="text-muted-foreground hover:text-foreground">
                                        "Saved"
                                    </a>
                                    if v.user.role.can_access_desk() {
                                        <a
                                            href=(desk_href)
                                            class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))
                                        >
                                            "Editorial Desk"
                                        </a>
                                    }
                                }
                            </div>
                        </nav>
                    </div>
                </header>

                <main id="main-content" class="flex-1 mx-auto w-full max-w-6xl px-4 sm:px-6 py-8">
                    if let Some(msg) = flash_message {
                        <div
                            role="status"
                            data-flash="message"
                            class="mb-6 rounded-md border border-primary/30 bg-accent px-4 py-3 text-sm font-medium text-foreground"
                        >
                            (msg)
                        </div>
                    }
                    (body)
                </main>

                <footer class="mt-12 border-t border-border bg-card/60">
                    <div class="mx-auto max-w-6xl px-4 sm:px-6 py-8 flex flex-col sm:flex-row items-start sm:items-center justify-between gap-4 text-xs text-muted-foreground">
                        <div>
                            <p class="font-serif text-sm font-semibold text-foreground">"The Gazette"</p>
                            <p class="mt-1">
                                "Independent magazine published from immutable editorial revisions. All dates shown with explicit time zones."
                            </p>
                        </div>
                        <div class="flex flex-wrap gap-4">
                            <a href=(routes.home.url_static()) class="hover:text-foreground">"Front Page"</a>
                            <a href=(routes.search.url_static()) class="hover:text-foreground">"Archive Search"</a>
                            <a href=(routes.newsletter.url_static()) class="hover:text-foreground">"Newsletter"</a>
                            <a href=(routes.feed_xml.url_static()) class="hover:text-foreground">"RSS Feed"</a>
                        </div>
                    </div>
                </footer>
            </body>
        </html>
    }
    .boxed()
}

/// Editorial grid card for a published story.
pub fn story_card<'a>(cx: &'a Cx, routes: &'a AppRoutes, item: &'a PublishedStory) -> BoxView<'a> {
    let story_href = routes
        .story
        .url(item.story.slug.clone())
        .unwrap_or_else(|_| routes.home.url_static());
    let author_href = routes
        .author
        .url(item.author.slug.clone())
        .unwrap_or_else(|_| routes.home.url_static());
    let date_label = format_editorial_date(item.published_at);
    let iso_date = format_iso_utc(item.published_at);
    let motif = item.story.cover_motif.as_str();
    let title = item.revision.title.as_str();

    view! {
        <article class="flex flex-col border border-border bg-card shadow-xs overflow-hidden">
            <a href=(story_href.clone()) class="block border-b border-border overflow-hidden">
                (cover_art(cx, motif, title, true))
            </a>
            <div class="p-5 flex-1 flex flex-col">
                if !item.topics.is_empty() {
                    <div class="mb-2 flex flex-wrap gap-2">
                        for topic in &item.topics {
                            let topic_href = routes
                                .topic
                                .url(topic.slug.clone())
                                .unwrap_or_else(|_| routes.home.url_static());
                            <a
                                href=(topic_href)
                                class="font-mono text-[11px] uppercase tracking-wider text-primary hover:underline"
                            >
                                (topic.name.as_str())
                            </a>
                        }
                    </div>
                }
                <h3 class="font-serif text-xl font-bold leading-snug text-foreground">
                    <a href=(story_href) class="hover:text-primary transition-colors">
                        (title)
                    </a>
                </h3>
                <p class="mt-2 text-sm leading-relaxed text-muted-foreground flex-1">
                    (item.revision.summary.as_str())
                </p>
                <div class="mt-4 pt-3 border-t border-border/70 flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
                    <span>
                        "By "
                        <a href=(author_href) class="font-medium text-foreground hover:text-primary underline-offset-2 hover:underline">
                            (item.author.name.as_str())
                        </a>
                    </span>
                    <div class="flex items-center gap-2 font-mono">
                        <time datetime=(iso_date)>(date_label)</time>
                        <span aria-hidden="true">"·"</span>
                        <span>(item.revision.reading_minutes) " min read"</span>
                    </div>
                </div>
            </div>
        </article>
    }
    .boxed()
}

/// Renders structured plain-text story sections in a narrow, quiet editorial column.
pub fn story_body_sections<'a>(cx: &'a Cx, sections: &'a [StorySection]) -> BoxView<'a> {
    view! {
        <div class="article-prose space-y-6">
            for section in sections {
                <section>
                    if !section.heading.trim().is_empty() {
                        <h2>(section.heading.as_str())</h2>
                    }
                    for paragraph in section.body.split("\n\n").filter(|p| !p.trim().is_empty()) {
                        <p class="mt-4 text-foreground/95">(paragraph.trim())</p>
                    }
                    if let Some(quote) = section.pull_quote.as_deref().filter(|q| !q.trim().is_empty()) {
                        <blockquote class="editorial-pullquote">
                            <p>"“" (quote) "”"</p>
                        </blockquote>
                    }
                </section>
            }
        </div>
    }
    .boxed()
}

/// Renders a revision lifecycle badge.
pub fn revision_status_badge<'a>(cx: &'a Cx, status: RevisionStatus) -> BoxView<'a> {
    let classes = format!(
        "inline-flex items-center rounded border px-2 py-0.5 font-mono text-[11px] uppercase tracking-wider {}",
        status.badge_class()
    );
    view! {
        <span class=(classes)>(status.label())</span>
    }
    .boxed()
}

/// Renders inline field validation errors from flash.
pub fn flash_field_errors<'a>(
    cx: &'a Cx,
    flash: &'a FlashView<'a>,
    field: &'static str,
) -> BoxView<'a> {
    view! {
        for err in flash.errors(field) {
            <p data-flash-error=(field) class="mt-1 text-xs font-medium text-destructive">
                (err)
            </p>
        }
    }
    .boxed()
}

/// Renders a quiet magazine-styled empty state panel.
pub fn empty_state<'a>(
    cx: &'a Cx,
    heading: &'a str,
    detail: &'a str,
    cta: Option<(&'a str, RouteUrl<Get>)>,
) -> BoxView<'a> {
    view! {
        <div class="rounded-md border border-dashed border-border bg-card/60 px-6 py-10 text-center">
            <h2 class="font-serif text-xl font-semibold text-foreground">(heading)</h2>
            <p class="mt-2 mx-auto max-w-md text-sm text-muted-foreground">(detail)</p>
            if let Some((label, href)) = cta {
                <div class="mt-5">
                    <a href=(href) class=(button_variants(ButtonVariant::Outline, ButtonSize::Md))>
                        (label)
                    </a>
                </div>
            }
        </div>
    }
    .boxed()
}

/// Newsletter opt-in subscription panel (uses guest CSRF token so both guests and signed-in readers can subscribe).
pub fn newsletter_signup_card<'a>(
    cx: &'a Cx,
    routes: &'a AppRoutes,
    guest_csrf: &'a str,
    flash: &'a FlashView<'a>,
    email_field: &'static str,
) -> BoxView<'a> {
    let form_attrs = routes.newsletter_subscribe.url_static().form_attrs();
    let old_email = flash.old(email_field).unwrap_or_default();
    view! {
        <section aria-labelledby="newsletter-heading" class="border border-border bg-card p-6 sm:p-8 shadow-xs">
            <div class="max-w-2xl">
                <p class="font-mono text-xs uppercase tracking-widest text-primary">
                    "The Gazette Dispatch"
                </p>
                <h2 id="newsletter-heading" class="mt-1 font-serif text-2xl font-bold text-foreground">
                    "New editions delivered once, never noise."
                </h2>
                <p class="mt-2 text-sm text-muted-foreground">
                    "Receive a single plain-text note whenever a new story publishes for the first time. Corrections never trigger duplicate emails, and every issue includes a revocable unsubscribe link."
                </p>
                <form (form_attrs) class="mt-5 flex flex-col sm:flex-row gap-3 items-start sm:items-end">
                    <input type="hidden" name="_csrf" value=(guest_csrf) />
                    <div class="w-full sm:flex-1">
                        <label for="newsletter-email" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                            "Email address"
                        </label>
                        <input
                            id="newsletter-email"
                            type="email"
                            name=(email_field)
                            value=(old_email)
                            required=(true)
                            placeholder="reader@example.com"
                            class="w-full h-9 rounded-md border border-border bg-background px-3 text-sm text-foreground"
                        />
                        (flash_field_errors(cx, flash, email_field))
                    </div>
                    button(
                        variant: ButtonVariant::Primary,
                        size: ButtonSize::Md,
                        attrs: attributes! { type="submit" },
                        "Subscribe"
                    )
                </form>
            </div>
        </section>
    }
    .boxed()
}
