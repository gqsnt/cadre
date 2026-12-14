//! Public reading surfaces, search, RSS 2.0 feed, private revocable previews,
//! and double opt-in newsletter confirmation & unsubscribe flows.

use std::collections::HashMap;

use cadre::{FlashPayload, guest_csrf_token, prelude::*};
use http::{HeaderName, HeaderValue, StatusCode, header};
use topcoat::{
    router::{
        Body,
        error::{SeeOther, not_found},
        response::Response,
    },
    view::{BoxView, ViewExt, attributes, view},
};

use crate::{
    artwork::cover_art,
    auth::GazetteAuth,
    button::{ButtonSize, ButtonVariant, button, button_variants},
    editorial::{
        format_editorial_date, format_iso_utc, format_timestamp_in_zone, generate_secret_token,
        hash_token, load_collections_with_stories, load_published_stories,
        load_published_story_by_slug, load_topics_for_revision,
    },
    error::GazetteError,
    handlers::{
        CommentForm, EmptyConfirmForm, NewsletterSubscribeForm, SearchQuery, canonical_url,
        try_viewer,
    },
    jobs::{EditorialService, SendConfirmationEmail},
    models::{
        Bookmark, Collection, CollectionItem, Comment, CommentStatus, PreviewLink, Story,
        StoryRevision, Subscriber, SubscriberStatus, Topic, UnsubscribeToken, User, UserId,
    },
    routes::AppRoutes,
    rss::render_rss_feed,
    views::{
        PageHead, empty_state, flash_field_errors, newsletter_signup_card, page_shell,
        story_body_sections, story_card,
    },
};

const SEARCH_PER_PAGE: usize = 6;

pub fn home(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth, editorial): (Db, Auth<GazetteAuth>, Service<EditorialService>),
) -> BoxView<'_> {
    view! {
        let viewer = try_viewer(cx, &auth)?;
        let guest_csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();

        let published = load_published_stories(&mut db).await?;
        let collections = load_collections_with_stories(&mut db, &published).await?;

        // Build topic counts strictly from live published revisions.
        let active_topics: Vec<(Topic, usize)> = {
            let mut topic_counts: HashMap<String, (Topic, usize)> = HashMap::new();
            for item in &published {
                for topic in &item.topics {
                    topic_counts
                        .entry(topic.slug.clone())
                        .and_modify(|(_, count)| *count += 1)
                        .or_insert_with(|| (topic.clone(), 1));
                }
            }
            let mut list: Vec<(Topic, usize)> = topic_counts.into_values().collect();
            list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.name.cmp(&b.0.name)));
            list
        };

        let cover_idx = published
            .iter()
            .position(|p| p.story.is_featured)
            .unwrap_or(0);
        let cover_story = published.get(cover_idx).cloned();
        let grid_stories: Vec<_> = published
            .iter()
            .enumerate()
            .filter(|(idx, _)| Some(*idx) != cover_story.as_ref().map(|_| cover_idx))
            .map(|(_, item)| item.clone())
            .collect();

        let home_canonical = canonical_url(cx, &editorial, &routes.home.url_static());
        let head = PageHead::new("The Gazette")
            .with_description("An independent magazine of slow reporting, essays, and public works.")
            .with_canonical(home_canonical);

        let routes_ref = &routes;
        let flash_ref = &flash;
        let content = view! {
            <div class="space-y-12">
                if !active_topics.is_empty() {
                    <nav aria-label="Topics" class="flex flex-wrap items-center gap-2 border-b border-border pb-4">
                        <span class="font-mono text-[11px] uppercase tracking-widest text-muted-foreground mr-2">
                            "Sections:"
                        </span>
                        for (topic, count) in &active_topics {
                            let topic_href = routes_ref.topic.url(topic.slug.clone())?;
                            <a
                                href=(topic_href)
                                class="inline-flex items-center gap-1.5 rounded-full border border-border bg-card px-3 py-1 text-xs font-medium text-foreground hover:border-primary hover:text-primary transition-colors"
                            >
                                <span>(topic.name.as_str())</span>
                                <span class="font-mono text-[11px] text-muted-foreground">(*count)</span>
                            </a>
                        }
                    </nav>
                }

                if let Some(cover) = &cover_story {
                    let cover_href = routes_ref.story.url(cover.story.slug.clone())?;
                    let author_href = routes_ref.author.url(cover.author.slug.clone())?;
                    let date_label = format_editorial_date(cover.published_at);
                    let iso_date = format_iso_utc(cover.published_at);

                    <section aria-labelledby="cover-story-heading" class="grid grid-cols-1 lg:grid-cols-12 gap-8 border-b border-border pb-10">
                        <div class="lg:col-span-7 border border-border overflow-hidden bg-card shadow-sm">
                            <a href=(cover_href.clone()) class="block">
                                (cover_art(cx, &cover.story.cover_motif, &cover.revision.title, false))
                            </a>
                        </div>
                        <div class="lg:col-span-5 flex flex-col justify-center">
                            <div class="flex flex-wrap items-center gap-2">
                                <span class="font-mono text-xs uppercase tracking-widest text-primary font-semibold">
                                    "Cover Story"
                                </span>
                                for topic in &cover.topics {
                                    let topic_href = routes_ref.topic.url(topic.slug.clone())?;
                                    <span class="text-muted-foreground">"·"</span>
                                    <a href=(topic_href) class="font-mono text-xs uppercase tracking-wider text-muted-foreground hover:text-primary">
                                        (topic.name.as_str())
                                    </a>
                                }
                            </div>
                            <h1 id="cover-story-heading" class="mt-3 font-serif text-3xl sm:text-4xl font-bold leading-tight text-foreground">
                                <a href=(cover_href.clone()) class="hover:text-primary transition-colors">
                                    (cover.revision.title.as_str())
                                </a>
                            </h1>
                            <p class="mt-4 font-serif text-lg leading-relaxed text-muted-foreground">
                                (cover.revision.summary.as_str())
                            </p>
                            <div class="mt-6 flex flex-wrap items-center gap-x-3 gap-y-1 text-sm text-muted-foreground">
                                <span>
                                    "By "
                                    <a href=(author_href) class="font-medium text-foreground hover:text-primary underline underline-offset-4">
                                        (cover.author.name.as_str())
                                    </a>
                                </span>
                                <span aria-hidden="true">"·"</span>
                                <time datetime=(iso_date) class="font-mono text-xs">(date_label)</time>
                                <span aria-hidden="true">"·"</span>
                                <span class="font-mono text-xs">(cover.revision.reading_minutes) " min read"</span>
                            </div>
                            <div class="mt-6">
                                <a href=(cover_href) class=(button_variants(ButtonVariant::Primary, ButtonSize::Md))>
                                    "Read cover story"
                                </a>
                            </div>
                        </div>
                    </section>
                } else {
                    (empty_state(
                        cx,
                        "The press is quiet",
                        "No stories have been published yet. Editors can publish the first edition from the Editorial Desk.",
                        None,
                    ))
                }

                if !grid_stories.is_empty() {
                    <section aria-labelledby="latest-heading" class="space-y-6">
                        <div class="flex items-baseline justify-between border-b border-border pb-2">
                            <h2 id="latest-heading" class="font-serif text-2xl font-bold text-foreground">
                                "Latest Dispatches"
                            </h2>
                            <a href=(routes_ref.search.url_static()) class="text-xs font-mono uppercase tracking-wider text-primary hover:underline">
                                "Search archive →"
                            </a>
                        </div>
                        <div class="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-6">
                            for item in &grid_stories {
                                (story_card(cx, routes_ref, item))
                            }
                        </div>
                    </section>
                }

                if !collections.is_empty() {
                    <section aria-labelledby="collections-heading" class="space-y-5">
                        <div class="border-b border-border pb-2">
                            <h2 id="collections-heading" class="font-serif text-2xl font-bold text-foreground">
                                "Curated Collections"
                            </h2>
                        </div>
                        <div class="grid grid-cols-1 md:grid-cols-2 gap-6">
                            for (col, col_stories) in &collections {
                                let col_href = routes_ref.collection.url(col.slug.clone())?;
                                <article class="border border-border bg-card p-6 shadow-xs flex flex-col justify-between">
                                    <div>
                                        <p class="font-mono text-[11px] uppercase tracking-widest text-primary">
                                            "Collection · " (col_stories.len()) " published"
                                        </p>
                                        <h3 class="mt-1 font-serif text-2xl font-bold text-foreground">
                                            <a href=(col_href.clone()) class="hover:text-primary">
                                                (col.title.as_str())
                                            </a>
                                        </h3>
                                        <p class="mt-2 text-sm text-muted-foreground leading-relaxed">
                                            (col.description.as_str())
                                        </p>
                                        if !col_stories.is_empty() {
                                            <ol class="mt-4 space-y-2 border-t border-border/70 pt-3">
                                                for (idx, story) in col_stories.iter().take(3).enumerate() {
                                                    let s_href = routes_ref.story.url(story.story.slug.clone())?;
                                                    <li class="text-sm flex items-baseline gap-2">
                                                        <span class="font-mono text-xs text-muted-foreground">(idx + 1) "."</span>
                                                        <a href=(s_href) class="font-serif text-foreground hover:text-primary">
                                                            (story.revision.title.as_str())
                                                        </a>
                                                    </li>
                                                }
                                            </ol>
                                        }
                                    </div>
                                    <div class="mt-5">
                                        <a href=(col_href) class="text-xs font-mono uppercase tracking-wider text-primary hover:underline">
                                            "Open collection →"
                                        </a>
                                    </div>
                                </article>
                            }
                        </div>
                    </section>
                }

                (newsletter_signup_card(cx, routes_ref, &guest_csrf, flash_ref, NewsletterSubscribeForm::EMAIL))
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, head, viewer.as_ref(), flash.message(), content))
    }
    .boxed()
}

pub fn story_show(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth, editorial): (Db, Auth<GazetteAuth>, Service<EditorialService>),
) -> BoxView<'_> {
    view! {
        let published = load_published_story_by_slug(&mut db, &slug)
            .await?
            .ok_or_else(not_found)?;
        let viewer = try_viewer(cx, &auth)?;
        let flash = cx.flash();

        let is_saved = match &viewer {
            Some(v) => Bookmark::filter(Bookmark::fields().user_id().eq(v.user.id))
                .filter(Bookmark::fields().story_id().eq(published.story.id))
                .first()
                .exec(&mut db)
                .await?
                .is_some(),
            None => false,
        };

        // Load collections that include this story.
        let all_published = load_published_stories(&mut db).await?;
        let story_collections: Vec<Collection> = {
            let col_items = CollectionItem::filter(CollectionItem::fields().story_id().eq(published.story.id))
                .exec(&mut db)
                .await?;
            let mut cols = Vec::new();
            for ci in col_items {
                if let Some(col) = Collection::filter(Collection::fields().id().eq(ci.collection_id))
                    .first()
                    .exec(&mut db)
                    .await?
                {
                    cols.push(col);
                }
            }
            cols
        };

        // Load related published stories sharing a topic (excluding current story).
        let current_topic_ids: std::collections::HashSet<_> =
            published.topics.iter().map(|t| t.id).collect();
        let related: Vec<_> = all_published
            .iter()
            .filter(|p| {
                p.story.id != published.story.id
                    && p.topics.iter().any(|t| current_topic_ids.contains(&t.id))
            })
            .take(3)
            .cloned()
            .collect();

        // Load comments + comment authors.
        let comments: Vec<Comment> = {
            let mut list = Comment::filter(Comment::fields().story_id().eq(published.story.id))
                .exec(&mut db)
                .await?;
            list.sort_by_key(|c| (c.created_at, c.id));
            list
        };
        let all_users = User::all().exec(&mut db).await?;
        let user_map: HashMap<UserId, User> = all_users.into_iter().map(|u| (u.id, u)).collect();

        let sections = published.sections();
        let story_url = routes.story.url(published.story.slug.clone())?;
        let canonical = canonical_url(cx, &editorial, &story_url);
        let author_href = routes.author.url(published.author.slug.clone())?;
        let date_label = format_editorial_date(published.published_at);
        let iso_date = format_iso_utc(published.published_at);
        let updated_note = published
            .story
            .first_published_at
            .filter(|first| *first != published.published_at)
            .map(|_| format_timestamp_in_zone(published.published_at, Some("UTC")));

        let save_attrs = routes.story_save.url(published.story.slug.clone())?.form_attrs();
        let unsave_attrs = routes.story_unsave.url(published.story.slug.clone())?.form_attrs();
        let comment_form_attrs = routes.comment_create.url(published.story.slug.clone())?.form_attrs();
        let old_comment = flash.old(CommentForm::BODY).unwrap_or_default();

        let head = PageHead::new(published.revision.title.clone())
            .with_description(published.revision.summary.clone())
            .with_canonical(canonical.clone());

        let routes_ref = &routes;
        let viewer_ref = viewer.as_ref();
        let flash_ref = &flash;
        let content = view! {
            <article class="mx-auto max-w-3xl">
                <div class="mb-6 flex flex-wrap items-center justify-between gap-3 text-xs text-muted-foreground">
                    <a href=(routes_ref.home.url_static()) class="font-mono uppercase tracking-wider hover:text-primary">
                        "← Front Page"
                    </a>
                    <span class="font-mono">
                        "Edition rev. #" (published.revision.revision_number)
                    </span>
                </div>

                <header class="border-b border-border pb-6">
                    if !published.topics.is_empty() {
                        <div class="mb-3 flex flex-wrap gap-2">
                            for topic in &published.topics {
                                let topic_href = routes_ref.topic.url(topic.slug.clone())?;
                                <a
                                    href=(topic_href)
                                    class="font-mono text-xs uppercase tracking-widest text-primary hover:underline"
                                >
                                    (topic.name.as_str())
                                </a>
                            }
                        </div>
                    }
                    <h1 class="font-serif text-3xl sm:text-5xl font-bold leading-tight text-foreground">
                        (published.revision.title.as_str())
                    </h1>
                    <p class="mt-4 font-serif text-lg sm:text-xl leading-relaxed text-muted-foreground">
                        (published.revision.summary.as_str())
                    </p>

                    <div class="mt-6 flex flex-wrap items-center justify-between gap-4">
                        <div class="text-sm text-muted-foreground">
                            <span>
                                "By "
                                <a href=(author_href.clone()) class="font-semibold text-foreground hover:text-primary underline underline-offset-4">
                                    (published.author.name.as_str())
                                </a>
                            </span>
                            <div class="mt-1 flex flex-wrap items-center gap-x-2 text-xs font-mono">
                                <time datetime=(iso_date)>(date_label)</time>
                                <span aria-hidden="true">"·"</span>
                                <span>(published.revision.reading_minutes) " min read"</span>
                                if let Some(ref updated) = updated_note {
                                    <span aria-hidden="true">"·"</span>
                                    <span>"Updated " (updated.as_str())</span>
                                }
                            </div>
                        </div>

                        <div class="flex flex-wrap items-center gap-2">
                            if let Some(v) = viewer_ref {
                                if is_saved {
                                    <form (unsave_attrs)>
                                        <input type="hidden" name="_csrf" value=(v.csrf_token.as_str()) />
                                        button(
                                            variant: ButtonVariant::Secondary,
                                            size: ButtonSize::Sm,
                                            attrs: attributes! { type="submit" },
                                            "Saved ✓ (Remove)"
                                        )
                                    </form>
                                } else {
                                    <form (save_attrs)>
                                        <input type="hidden" name="_csrf" value=(v.csrf_token.as_str()) />
                                        button(
                                            variant: ButtonVariant::Outline,
                                            size: ButtonSize::Sm,
                                            attrs: attributes! { type="submit" },
                                            "Save story"
                                        )
                                    </form>
                                }
                                if v.user.role.is_editor() || v.user.id == published.story.author_id {
                                    let edit_href = routes_ref.desk_story_edit.url(published.story.slug.clone())?;
                                    <a href=(edit_href) class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))>
                                        "Open in Desk"
                                    </a>
                                }
                            } else {
                                <a href=(routes_ref.login.url_static()) class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))>
                                    "Sign in to save"
                                </a>
                            }
                        </div>
                    </div>
                </header>

                <figure class="my-8 border border-border overflow-hidden bg-card shadow-xs">
                    (cover_art(cx, &published.story.cover_motif, &published.revision.title, false))
                    <figcaption class="px-4 py-2 text-xs font-mono text-muted-foreground border-t border-border bg-card">
                        "Original Gazette plate · Motif: " (published.story.cover_motif.as_str())
                    </figcaption>
                </figure>

                <div class="mx-auto max-w-[65ch]">
                    (story_body_sections(cx, &sections))

                    <div class="mt-10 pt-6 border-t border-border text-xs text-muted-foreground space-y-2">
                        <p>
                            <span class="font-mono uppercase tracking-wider text-foreground">"Canonical URL: "</span>
                            <a href=(canonical.as_str()) class="font-mono underline underline-offset-2 break-all">
                                (canonical.as_str())
                            </a>
                        </p>
                        if !story_collections.is_empty() {
                            <div class="flex flex-wrap items-center gap-2 pt-1">
                                <span class="font-mono uppercase tracking-wider text-foreground">"Filed in collection:"</span>
                                for col in &story_collections {
                                    let col_href = routes_ref.collection.url(col.slug.clone())?;
                                    <a href=(col_href) class="font-medium text-primary hover:underline">
                                        (col.title.as_str())
                                    </a>
                                }
                            </div>
                        }
                    </div>

                    <aside aria-label="About the author" class="mt-8 border border-border bg-card p-5">
                        <p class="font-mono text-[11px] uppercase tracking-widest text-muted-foreground">"About the author"</p>
                        <h2 class="mt-1 font-serif text-lg font-bold text-foreground">
                            <a href=(author_href) class="hover:text-primary">
                                (published.author.name.as_str())
                            </a>
                        </h2>
                        if !published.author.bio.is_empty() {
                            <p class="mt-1 text-sm text-muted-foreground">(published.author.bio.as_str())</p>
                        }
                    </aside>

                    if !related.is_empty() {
                        <section aria-labelledby="related-heading" class="mt-10 pt-8 border-t border-border">
                            <h2 id="related-heading" class="font-serif text-xl font-bold text-foreground mb-4">
                                "Further Reading"
                            </h2>
                            <ul class="space-y-3">
                                for rel in &related {
                                    let rel_href = routes_ref.story.url(rel.story.slug.clone())?;
                                    <li class="border-b border-border/60 pb-3">
                                        <a href=(rel_href) class="font-serif text-lg font-semibold text-foreground hover:text-primary">
                                            (rel.revision.title.as_str())
                                        </a>
                                        <p class="text-xs text-muted-foreground mt-0.5">
                                            "By " (rel.author.name.as_str()) " · " (format_editorial_date(rel.published_at))
                                        </p>
                                    </li>
                                }
                            </ul>
                        </section>
                    }

                    <section id="comments" aria-labelledby="comments-heading" class="mt-12 pt-8 border-t-2 border-border space-y-6">
                        <div class="flex items-baseline justify-between">
                            <h2 id="comments-heading" class="font-serif text-2xl font-bold text-foreground">
                                "Reader Discussion"
                            </h2>
                            <span class="font-mono text-xs text-muted-foreground">
                                (comments.len()) " note(s)"
                            </span>
                        </div>

                        if let Some(v) = viewer_ref {
                            <form (comment_form_attrs) class="border border-border bg-card p-5 space-y-3">
                                <input type="hidden" name="_csrf" value=(v.csrf_token.as_str()) />
                                <label for="comment-body" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground">
                                    "Add a comment as " (v.user.name.as_str())
                                </label>
                                <textarea
                                    id="comment-body"
                                    name=(CommentForm::BODY)
                                    rows="3"
                                    required=(true)
                                    maxlength="2000"
                                    placeholder="Share a plain-text reflection or correction note…"
                                    class="w-full rounded-md border border-border bg-background p-3 text-sm"
                                >(old_comment)</textarea>
                                (flash_field_errors(cx, flash_ref, CommentForm::BODY))
                                <div class="flex justify-end">
                                    button(
                                        variant: ButtonVariant::Primary,
                                        size: ButtonSize::Sm,
                                        attrs: attributes! { type="submit" },
                                        "Post comment"
                                    )
                                </div>
                            </form>
                        } else {
                            <div class="rounded-md border border-border bg-card/70 p-4 text-sm text-muted-foreground flex flex-wrap items-center justify-between gap-3">
                                <span>"Sign in with a reader account to join the discussion."</span>
                                <a href=(routes_ref.login.url_static()) class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))>
                                    "Sign in"
                                </a>
                            </div>
                        }

                        if comments.is_empty() {
                            <p class="text-sm text-muted-foreground italic">
                                "No reader comments yet."
                            </p>
                        } else {
                            <ol class="space-y-4">
                                for comment in &comments {
                                    let commenter = user_map
                                        .get(&comment.author_id)
                                        .map_or("Reader", |u| u.name.as_str());
                                    let ts_label = format_timestamp_in_zone(comment.created_at, Some("UTC"));
                                    let retract_attrs = routes_ref.comment_retract.url(comment.id)?.form_attrs();
                                    let report_attrs = routes_ref.comment_report.url(comment.id)?.form_attrs();
                                    let moderate_attrs = routes_ref.comment_moderate.url(comment.id)?.form_attrs();

                                    <li class="border border-border bg-card p-4 space-y-2">
                                        <div class="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
                                            <span class="font-semibold text-foreground">(commenter)</span>
                                            <span class="font-mono">(ts_label)</span>
                                        </div>

                                        match comment.status {
                                            CommentStatus::Visible => {
                                                <p class="text-sm leading-relaxed text-foreground whitespace-pre-wrap">(comment.body.as_str())</p>
                                            }
                                            CommentStatus::Retracted => {
                                                <p class="text-sm italic text-muted-foreground">"[Comment retracted by its author.]"</p>
                                            }
                                            CommentStatus::Hidden => {
                                                <p class="text-sm italic text-muted-foreground">
                                                    "[Comment hidden by editorial moderation"
                                                    if let Some(note) = &comment.moderation_note {
                                                        ": " (note.as_str())
                                                    }
                                                    ".]"
                                                </p>
                                            }
                                        }

                                        if comment.status == CommentStatus::Visible {
                                            if let Some(v) = viewer_ref {
                                                <div class="pt-2 border-t border-border/60 flex flex-wrap items-center gap-3 text-xs">
                                                    if v.user.id == comment.author_id {
                                                        <form (retract_attrs)>
                                                            <input type="hidden" name="_csrf" value=(v.csrf_token.as_str()) />
                                                            <button type="submit" class="text-destructive hover:underline cursor-pointer">
                                                                "Retract my comment"
                                                            </button>
                                                        </form>
                                                    } else {
                                                        <form (report_attrs) class="flex items-center gap-2">
                                                            <input type="hidden" name="_csrf" value=(v.csrf_token.as_str()) />
                                                            <input
                                                                type="text"
                                                                name="reason"
                                                                required=(true)
                                                                placeholder="Reason for report"
                                                                class="h-7 rounded border border-border bg-background px-2 text-xs"
                                                            />
                                                            <button type="submit" class="text-muted-foreground hover:text-foreground underline cursor-pointer">
                                                                "Report"
                                                            </button>
                                                        </form>
                                                    }
                                                    if v.user.role.is_editor() {
                                                        <form (moderate_attrs) class="flex items-center gap-2 ml-auto">
                                                            <input type="hidden" name="_csrf" value=(v.csrf_token.as_str()) />
                                                            <input type="hidden" name="decision" value="hide" />
                                                            <input
                                                                type="text"
                                                                name="note"
                                                                placeholder="Moderation note"
                                                                class="h-7 rounded border border-border bg-background px-2 text-xs"
                                                            />
                                                            <button type="submit" class="rounded border border-destructive/40 px-2 py-1 text-destructive hover:bg-destructive/10 cursor-pointer">
                                                                "Moderate (Hide)"
                                                            </button>
                                                        </form>
                                                    }
                                                </div>
                                            }
                                        }
                                    </li>
                                }
                            </ol>
                        }
                    </section>
                </div>
            </article>
        }
        .boxed();

        (page_shell(cx, &routes, head, viewer.as_ref(), flash.message(), content))
    }
    .boxed()
}

pub fn topic_show(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth, editorial): (Db, Auth<GazetteAuth>, Service<EditorialService>),
) -> BoxView<'_> {
    view! {
        let topic = Topic::filter(Topic::fields().slug().eq(slug.as_str()))
            .first()
            .exec(&mut db)
            .await?
            .ok_or_else(not_found)?;
        let viewer = try_viewer(cx, &auth)?;
        let flash = cx.flash();

        let published = load_published_stories(&mut db).await?;
        let matching: Vec<_> = published
            .into_iter()
            .filter(|p| p.topics.iter().any(|t| t.id == topic.id))
            .collect();

        let canonical = canonical_url(cx, &editorial, &routes.topic.url(topic.slug.clone())?);
        let head = PageHead::new(format!("Topic: {}", topic.name))
            .with_description(topic.description.clone())
            .with_canonical(canonical);

        let routes_ref = &routes;
        let content = view! {
            <div class="space-y-8">
                <div class="border-b border-border pb-5">
                    <a href=(routes_ref.home.url_static()) class="font-mono text-xs uppercase tracking-wider text-muted-foreground hover:text-primary">
                        "← Front Page"
                    </a>
                    <p class="mt-3 font-mono text-xs uppercase tracking-widest text-primary">"Topic"</p>
                    <h1 class="mt-1 font-serif text-4xl font-bold text-foreground">(topic.name.as_str())</h1>
                    <p class="mt-2 max-w-2xl text-sm text-muted-foreground">(topic.description.as_str())</p>
                    <p class="mt-3 font-mono text-xs text-muted-foreground">
                        (matching.len()) " published stor" (if matching.len() == 1 { "y" } else { "ies" })
                    </p>
                </div>

                if matching.is_empty() {
                    (empty_state(
                        cx,
                        "No published stories under this topic yet",
                        "Drafts tagged with this topic appear here only once published.",
                        Some(("Back to Front Page", routes_ref.home.url_static())),
                    ))
                } else {
                    <div class="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-6">
                        for item in &matching {
                            (story_card(cx, routes_ref, item))
                        }
                    </div>
                }
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, head, viewer.as_ref(), flash.message(), content))
    }
    .boxed()
}

pub fn author_show(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth, editorial): (Db, Auth<GazetteAuth>, Service<EditorialService>),
) -> BoxView<'_> {
    view! {
        let author = User::filter(User::fields().slug().eq(slug.as_str()))
            .first()
            .exec(&mut db)
            .await?
            .ok_or_else(not_found)?;
        let viewer = try_viewer(cx, &auth)?;
        let flash = cx.flash();

        // Strictly count and list live published stories only.
        let published = load_published_stories(&mut db).await?;
        let authored: Vec<_> = published
            .into_iter()
            .filter(|p| p.author.id == author.id)
            .collect();

        let canonical = canonical_url(cx, &editorial, &routes.author.url(author.slug.clone())?);
        let head = PageHead::new(author.name.clone())
            .with_description(format!("Published stories by {} in The Gazette.", author.name))
            .with_canonical(canonical);

        let routes_ref = &routes;
        let content = view! {
            <div class="space-y-8">
                <div class="border-b border-border pb-6">
                    <a href=(routes_ref.home.url_static()) class="font-mono text-xs uppercase tracking-wider text-muted-foreground hover:text-primary">
                        "← Front Page"
                    </a>
                    <p class="mt-3 font-mono text-xs uppercase tracking-widest text-primary">(author.role.label())</p>
                    <h1 class="mt-1 font-serif text-4xl font-bold text-foreground">(author.name.as_str())</h1>
                    if !author.bio.is_empty() {
                        <p class="mt-3 max-w-2xl font-serif text-base text-muted-foreground leading-relaxed">
                            (author.bio.as_str())
                        </p>
                    }
                    <p class="mt-4 font-mono text-xs text-muted-foreground" data-author-published-count=(authored.len().to_string())>
                        (authored.len()) " published " (if authored.len() == 1 { "story" } else { "stories" })
                    </p>
                </div>

                if authored.is_empty() {
                    (empty_state(
                        cx,
                        "No published stories yet",
                        "Unpublished drafts and scheduled editions do not appear on public author profiles.",
                        Some(("Return to Front Page", routes_ref.home.url_static())),
                    ))
                } else {
                    <div class="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-6">
                        for item in &authored {
                            (story_card(cx, routes_ref, item))
                        }
                    </div>
                }
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, head, viewer.as_ref(), flash.message(), content))
    }
    .boxed()
}

pub fn collection_show(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth, editorial): (Db, Auth<GazetteAuth>, Service<EditorialService>),
) -> BoxView<'_> {
    view! {
        let collection = Collection::filter(Collection::fields().slug().eq(slug.as_str()))
            .first()
            .exec(&mut db)
            .await?
            .ok_or_else(not_found)?;
        let viewer = try_viewer(cx, &auth)?;
        let flash = cx.flash();

        let published = load_published_stories(&mut db).await?;
        let by_id: HashMap<_, _> = published.into_iter().map(|p| (p.story.id, p)).collect();
        let items: Vec<CollectionItem> = {
            let mut list = CollectionItem::filter(CollectionItem::fields().collection_id().eq(collection.id))
                .exec(&mut db)
                .await?;
            list.sort_by_key(|i| (i.position, i.id));
            list
        };
        let col_stories: Vec<_> = items
            .into_iter()
            .filter_map(|item| by_id.get(&item.story_id).cloned())
            .collect();

        let canonical = canonical_url(cx, &editorial, &routes.collection.url(collection.slug.clone())?);
        let head = PageHead::new(collection.title.clone())
            .with_description(collection.description.clone())
            .with_canonical(canonical);

        let routes_ref = &routes;
        let content = view! {
            <div class="space-y-8">
                <div class="border-b border-border pb-6">
                    <a href=(routes_ref.home.url_static()) class="font-mono text-xs uppercase tracking-wider text-muted-foreground hover:text-primary">
                        "← Front Page"
                    </a>
                    <p class="mt-3 font-mono text-xs uppercase tracking-widest text-primary">"Editorial Collection"</p>
                    <h1 class="mt-1 font-serif text-4xl font-bold text-foreground">(collection.title.as_str())</h1>
                    <p class="mt-3 max-w-2xl font-serif text-lg text-muted-foreground leading-relaxed">
                        (collection.description.as_str())
                    </p>
                    <p class="mt-3 font-mono text-xs text-muted-foreground">
                        (col_stories.len()) " published " (if col_stories.len() == 1 { "piece" } else { "pieces" })
                    </p>
                </div>

                if col_stories.is_empty() {
                    (empty_state(
                        cx,
                        "This collection has no published pieces yet",
                        "Editors can add published stories to this collection from the Editorial Desk.",
                        Some(("Return to Front Page", routes_ref.home.url_static())),
                    ))
                } else {
                    <div class="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-6">
                        for item in &col_stories {
                            (story_card(cx, routes_ref, item))
                        }
                    </div>
                }
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, head, viewer.as_ref(), flash.message(), content))
    }
    .boxed()
}

pub fn search(cx: &Cx, routes: AppRoutes, (mut db, auth): (Db, Auth<GazetteAuth>)) -> BoxView<'_> {
    view! {
        let query = Validated::<SearchQuery>::from_query(cx)?.into_inner();
        let viewer = try_viewer(cx, &auth)?;
        let flash = cx.flash();

        let published = load_published_stories(&mut db).await?;
        let all_topics: Vec<Topic> = {
            let mut list = Topic::all().exec(&mut db).await?;
            list.sort_by(|a, b| a.name.cmp(&b.name));
            list
        };

        let filtered: Vec<_> = published
            .into_iter()
            .filter(|p| {
                let topic_ok = query.topic.trim().is_empty()
                    || p.topics.iter().any(|t| t.slug == query.topic.trim());
                topic_ok && p.matches_query(&query.q)
            })
            .collect();

        let total = filtered.len();
        let total_pages = total.div_ceil(SEARCH_PER_PAGE).max(1);
        let page = query.page.clamp(1, total_pages);
        let start = (page - 1) * SEARCH_PER_PAGE;
        let page_items: Vec<_> = filtered
            .into_iter()
            .skip(start)
            .take(SEARCH_PER_PAGE)
            .collect();

        let search_form_attrs = routes.search.url_static().form_attrs();
        let prev_href = if page > 1 {
            Some(routes.search.url_static().with_query(&SearchQuery {
                q: query.q.clone(),
                topic: query.topic.clone(),
                page: page - 1,
            })?)
        } else {
            None
        };
        let next_href = if page < total_pages {
            Some(routes.search.url_static().with_query(&SearchQuery {
                q: query.q.clone(),
                topic: query.topic.clone(),
                page: page + 1,
            })?)
        } else {
            None
        };

        let routes_ref = &routes;
        let content = view! {
            <div class="space-y-8">
                <div class="border-b border-border pb-6">
                    <p class="font-mono text-xs uppercase tracking-widest text-primary">"Published Archive"</p>
                    <h1 class="mt-1 font-serif text-4xl font-bold text-foreground">"Search The Gazette"</h1>
                    <p class="mt-2 text-sm text-muted-foreground">
                        "Searches titles, summaries, pull quotes, sections, authors, and topics across live published editions only."
                    </p>

                    <form (search_form_attrs) class="mt-5 grid grid-cols-1 sm:grid-cols-12 gap-3 items-end">
                        <div class="sm:col-span-6">
                            <label for="search-q" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                "Keywords"
                            </label>
                            <input
                                id="search-q"
                                type="search"
                                name="q"
                                value=(query.q.as_str())
                                placeholder="ferries, iron, libraries…"
                                class="w-full h-9 rounded-md border border-border bg-card px-3 text-sm"
                            />
                        </div>
                        <div class="sm:col-span-4">
                            <label for="search-topic" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                "Topic"
                            </label>
                            <select
                                id="search-topic"
                                name="topic"
                                class="w-full h-9 rounded-md border border-border bg-card px-3 text-sm"
                            >
                                <option value="">"All topics"</option>
                                for topic in &all_topics {
                                    <option
                                        value=(topic.slug.as_str())
                                        selected=(topic.slug == query.topic)
                                    >
                                        (topic.name.as_str())
                                    </option>
                                }
                            </select>
                        </div>
                        <div class="sm:col-span-2">
                            button(
                                variant: ButtonVariant::Primary,
                                size: ButtonSize::Md,
                                attrs: attributes! { type="submit" class="w-full" },
                                "Search"
                            )
                        </div>
                    </form>
                </div>

                <div class="flex items-center justify-between text-xs font-mono text-muted-foreground">
                    <span>(total) " matching published " (if total == 1 { "story" } else { "stories" })</span>
                    <span>"Page " (page) " of " (total_pages)</span>
                </div>

                if page_items.is_empty() {
                    (empty_state(
                        cx,
                        "No published editions matched your query",
                        "Try broader keywords or clear the topic filter. Draft and scheduled pieces are excluded until published.",
                        Some(("Reset search", routes_ref.search.url_static())),
                    ))
                } else {
                    <ol class="divide-y divide-border border-t border-b border-border bg-card">
                        for item in &page_items {
                            let story_href = routes_ref.story.url(item.story.slug.clone())?;
                            let author_href = routes_ref.author.url(item.author.slug.clone())?;
                            let snippet = item.search_snippet(&query.q);
                            <li class="p-5 sm:p-6 space-y-2">
                                <div class="flex flex-wrap items-center gap-2 text-xs font-mono text-muted-foreground">
                                    for topic in &item.topics {
                                        let topic_href = routes_ref.topic.url(topic.slug.clone())?;
                                        <a href=(topic_href) class="uppercase tracking-wider text-primary hover:underline">
                                            (topic.name.as_str())
                                        </a>
                                    }
                                    <span>(format_editorial_date(item.published_at))</span>
                                </div>
                                <h2 class="font-serif text-2xl font-bold text-foreground">
                                    <a href=(story_href) class="hover:text-primary">
                                        (item.revision.title.as_str())
                                    </a>
                                </h2>
                                <p class="text-sm text-muted-foreground leading-relaxed">(snippet)</p>
                                <p class="text-xs text-muted-foreground">
                                    "By "
                                    <a href=(author_href) class="font-medium text-foreground hover:text-primary">
                                        (item.author.name.as_str())
                                    </a>
                                    " · " (item.revision.reading_minutes) " min read"
                                </p>
                            </li>
                        }
                    </ol>

                    if prev_href.is_some() || next_href.is_some() {
                        <nav aria-label="Search pagination" class="flex items-center justify-between pt-2">
                            if let Some(prev) = prev_href {
                                <a rel="prev" href=(prev) class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))>
                                    "← Previous"
                                </a>
                            } else {
                                <span></span>
                            }
                            if let Some(next) = next_href {
                                <a rel="next" href=(next) class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))>
                                    "Next →"
                                </a>
                            }
                        </nav>
                    }
                }
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, PageHead::new("Search"), viewer.as_ref(), flash.message(), content))
    }
    .boxed()
}

pub async fn feed_xml(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, editorial): (Db, Service<EditorialService>),
) -> Result<Response> {
    let published = load_published_stories(&mut db).await?;
    let now = now_utc(cx)?;
    let origin = cadre::data::public_origin(cx)
        .map(|o| o.as_str().to_owned())
        .unwrap_or_else(|| editorial.public_origin().to_owned());
    let xml = render_rss_feed(
        &origin,
        routes.feed_xml.url_static().as_str(),
        &published,
        now,
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/rss+xml; charset=utf-8")
        .body(Body::from(xml))
        .map_err(Into::into)
}

pub async fn preview_show(
    cx: &Cx,
    token: String,
    routes: AppRoutes,
    mut db: Db,
) -> Result<Response> {
    let token_hash = hash_token(&token);
    let now = now_utc(cx)?;

    let preview = PreviewLink::filter(PreviewLink::fields().token_hash().eq(token_hash.as_str()))
        .first()
        .exec(&mut db)
        .await?
        .ok_or(GazetteError::PreviewUnavailable)?;

    // Enforce expiry and revocation on every read even if no cleanup worker ran.
    if preview.revoked_at.is_some() || preview.expires_at <= now {
        return Err(GazetteError::PreviewUnavailable.into());
    }

    let story = Story::filter(Story::fields().id().eq(preview.story_id))
        .first()
        .exec(&mut db)
        .await?
        .ok_or_else(not_found)?;
    let revision = StoryRevision::filter(StoryRevision::fields().id().eq(preview.revision_id))
        .first()
        .exec(&mut db)
        .await?
        .ok_or_else(not_found)?;
    let author = User::filter(User::fields().id().eq(story.author_id))
        .first()
        .exec(&mut db)
        .await?
        .ok_or_else(not_found)?;
    let topics = load_topics_for_revision(&mut db, revision.id).await?;
    let sections = revision.sections();
    let expires_label = format_timestamp_in_zone(preview.expires_at, Some("UTC"));

    let head = PageHead::new(format!(
        "Preview (Rev #{}) · {}",
        revision.revision_number, revision.title
    ))
    .noindex();

    let view = view! {
        let content = view! {
            <article class="mx-auto max-w-3xl">
                <div
                    role="note"
                    class="mb-6 rounded-md border border-amber-400 bg-amber-50 px-5 py-4 text-sm text-amber-950"
                >
                    <p class="font-mono text-xs uppercase tracking-widest font-bold">
                        "Private Editorial Preview · Do Not Index"
                    </p>
                    <p class="mt-1">
                        "You are viewing immutable Revision #" (revision.revision_number)
                        " (" (revision.status.label()) ") of story "
                        <code class="font-mono">(story.slug.as_str())</code>
                        ". This link expires " (expires_label) "."
                    </p>
                </div>

                <header class="border-b border-border pb-6">
                    if !topics.is_empty() {
                        <div class="mb-2 flex flex-wrap gap-2">
                            for topic in &topics {
                                <span class="font-mono text-xs uppercase tracking-widest text-primary">
                                    (topic.name.as_str())
                                </span>
                            }
                        </div>
                    }
                    <h1 class="font-serif text-3xl sm:text-5xl font-bold leading-tight text-foreground">
                        (revision.title.as_str())
                    </h1>
                    <p class="mt-4 font-serif text-lg text-muted-foreground">
                        (revision.summary.as_str())
                    </p>
                    <p class="mt-4 text-sm text-muted-foreground">
                        "By " <strong class="text-foreground">(author.name.as_str())</strong>
                        " · " (revision.reading_minutes) " min read"
                    </p>
                </header>

                <figure class="my-8 border border-border overflow-hidden bg-card">
                    (cover_art(cx, &story.cover_motif, &revision.title, false))
                </figure>

                <div class="mx-auto max-w-[65ch]">
                    (story_body_sections(cx, &sections))
                </div>
            </article>
        }
        .boxed();

        (page_shell(cx, &routes, head, None, None, content))
    };

    let html = view.first().await?.render(cx);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(
            HeaderName::from_static("x-robots-tag"),
            HeaderValue::from_static("noindex, nofollow, noarchive"),
        )
        .body(Body::from(html))
        .map_err(Into::into)
}

pub fn newsletter_page(cx: &Cx, routes: AppRoutes, auth: Auth<GazetteAuth>) -> BoxView<'_> {
    view! {
        let viewer = try_viewer(cx, &auth)?;
        let guest_csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();

        let routes_ref = &routes;
        let flash_ref = &flash;
        let content = view! {
            <div class="mx-auto max-w-2xl space-y-6">
                <a href=(routes_ref.home.url_static()) class="font-mono text-xs uppercase tracking-wider text-muted-foreground hover:text-primary">
                    "← Front Page"
                </a>
                <h1 class="font-serif text-3xl font-bold">"Newsletter"</h1>
                (newsletter_signup_card(cx, routes_ref, &guest_csrf, flash_ref, NewsletterSubscribeForm::EMAIL))
                <div class="border border-border bg-card/60 p-5 text-xs text-muted-foreground space-y-2">
                    <p class="font-mono uppercase tracking-wider text-foreground">"How local delivery works"</p>
                    <p>
                        "After subscribing, a double opt-in confirmation message is queued into The Gazette's local outbox. Confirming via its link activates delivery for future newly published stories. Corrections to already-published pieces never resend mail."
                    </p>
                </div>
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, PageHead::new("Newsletter"), viewer.as_ref(), flash.message(), content))
    }
    .boxed()
}

pub async fn newsletter_subscribe(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, send_confirm): (Db, Job<SendConfirmationEmail>),
    form: cadre::forms::FlashForm<NewsletterSubscribeForm>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(input) => input,
        Err(invalid) => {
            return Flash::redirect_invalid(cx, routes.newsletter.url_static(), invalid).await;
        }
    };
    let email = input.into_inner().email.trim().to_ascii_lowercase();
    let raw_token = generate_secret_token()?;
    let token_hash = hash_token(&raw_token);
    let token_prefix: String = raw_token.chars().take(12).collect();
    let confirm_path = routes
        .newsletter_confirm_page
        .url(raw_token)?
        .as_str()
        .to_owned();

    let mut tx = db.begin().await?;
    let now = tx.now_utc();

    let existing = Subscriber::filter(Subscriber::fields().email().eq(email.as_str()))
        .first()
        .exec(&mut tx)
        .await?;

    let (subscriber_id, should_send) = match existing {
        Some(sub) if sub.status == SubscriberStatus::Confirmed => (sub.id, false),
        Some(sub) => {
            Subscriber::filter(Subscriber::fields().id().eq(sub.id))
                .update()
                .status(SubscriberStatus::Pending)
                .confirm_token_hash(token_hash)
                .unsubscribed_at(None)
                .updated_at(now)
                .exec(&mut tx)
                .await?;
            (sub.id, true)
        }
        None => {
            let sub = Subscriber::create()
                .email(email)
                .status(SubscriberStatus::Pending)
                .confirm_token_hash(token_hash)
                .confirmed_at(None)
                .unsubscribed_at(None)
                .created_at(now)
                .updated_at(now)
                .exec(&mut tx)
                .await?;
            (sub.id, true)
        }
    };

    if should_send {
        send_confirm
            .enqueue(
                &mut tx,
                SendConfirmationEmail {
                    subscriber_id,
                    confirm_path,
                    token_prefix,
                },
            )
            .await?;
    }

    tx.commit().await?;

    let message = if should_send {
        "Check your local outbox for a confirmation link to activate your newsletter subscription."
    } else {
        "This email address is already confirmed for The Gazette newsletter."
    };
    Flash::put_redirect(
        cx,
        routes.newsletter.url_static(),
        FlashPayload::message(message),
    )
    .await
}

pub fn newsletter_confirm_page(
    cx: &Cx,
    token: String,
    routes: AppRoutes,
    mut db: Db,
) -> BoxView<'_> {
    view! {
        let token_hash = hash_token(&token);
        let sub = Subscriber::filter(Subscriber::fields().confirm_token_hash().eq(token_hash.as_str()))
            .first()
            .exec(&mut db)
            .await?
            .ok_or_else(not_found)?;
        let guest_csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();
        let confirm_attrs = routes.newsletter_confirm_submit.url(token)?.form_attrs();

        let routes_ref = &routes;
        let content = view! {
            <div class="mx-auto max-w-lg border border-border bg-card p-6 sm:p-8 space-y-5">
                <p class="font-mono text-xs uppercase tracking-widest text-primary">"Newsletter Confirmation"</p>
                <h1 class="font-serif text-3xl font-bold text-foreground">"Confirm your subscription"</h1>
                if sub.status == SubscriberStatus::Confirmed {
                    <p class="text-sm text-muted-foreground">
                        "Your address " <strong class="text-foreground">(sub.email.as_str())</strong> " is already confirmed."
                    </p>
                    <a href=(routes_ref.home.url_static()) class=(button_variants(ButtonVariant::Outline, ButtonSize::Md))>
                        "Return to Front Page"
                    </a>
                } else {
                    <p class="text-sm text-muted-foreground">
                        "Confirm that " <strong class="text-foreground">(sub.email.as_str())</strong>
                        " should receive one plain-text dispatch per newly published story."
                    </p>
                    <form (confirm_attrs)>
                        <input type="hidden" name="_csrf" value=(&guest_csrf) />
                        button(
                            variant: ButtonVariant::Primary,
                            size: ButtonSize::Md,
                            attrs: attributes! { type="submit" },
                            "Confirm subscription"
                        )
                    </form>
                }
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, PageHead::new("Confirm Newsletter").noindex(), None, flash.message(), content))
    }
    .boxed()
}

pub async fn newsletter_confirm_submit(
    cx: &Cx,
    token: String,
    routes: AppRoutes,
    mut db: Db,
    ValidatedForm(_): ValidatedForm<EmptyConfirmForm>,
) -> Result<SeeOther> {
    let token_hash = hash_token(&token);
    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let sub = Subscriber::filter(
        Subscriber::fields()
            .confirm_token_hash()
            .eq(token_hash.as_str()),
    )
    .first()
    .exec(&mut tx)
    .await?
    .ok_or_else(not_found)?;

    Subscriber::filter(Subscriber::fields().id().eq(sub.id))
        .update()
        .status(SubscriberStatus::Confirmed)
        .confirmed_at(Some(now))
        .unsubscribed_at(None)
        .updated_at(now)
        .exec(&mut tx)
        .await?;
    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.newsletter.url_static(),
        FlashPayload::message(
            "Subscription confirmed. You will receive future new story editions.",
        ),
    )
    .await
}

pub fn newsletter_unsubscribe_page(
    cx: &Cx,
    token: String,
    routes: AppRoutes,
    mut db: Db,
) -> BoxView<'_> {
    view! {
        let token_hash = hash_token(&token);
        let tok = UnsubscribeToken::filter(UnsubscribeToken::fields().token_hash().eq(token_hash.as_str()))
            .first()
            .exec(&mut db)
            .await?
            .filter(|t| t.revoked_at.is_none())
            .ok_or(GazetteError::PreviewUnavailable)?;
        let sub = Subscriber::filter(Subscriber::fields().id().eq(tok.subscriber_id))
            .first()
            .exec(&mut db)
            .await?
            .ok_or_else(not_found)?;

        let guest_csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();
        let unsub_attrs = routes.newsletter_unsubscribe_submit.url(token)?.form_attrs();

        let routes_ref = &routes;
        let content = view! {
            <div class="mx-auto max-w-lg border border-border bg-card p-6 sm:p-8 space-y-5">
                <p class="font-mono text-xs uppercase tracking-widest text-primary">"Newsletter Preferences"</p>
                <h1 class="font-serif text-3xl font-bold text-foreground">"Unsubscribe from The Gazette"</h1>
                if sub.status == SubscriberStatus::Unsubscribed {
                    <p class="text-sm text-muted-foreground">
                        <strong class="text-foreground">(sub.email.as_str())</strong> " is already unsubscribed."
                    </p>
                } else {
                    <p class="text-sm text-muted-foreground">
                        "Confirm below to stop future issue emails to "
                        <strong class="text-foreground">(sub.email.as_str())</strong>
                        " and revoke this unsubscribe link."
                    </p>
                    <form (unsub_attrs) class="flex flex-wrap gap-3">
                        <input type="hidden" name="_csrf" value=(&guest_csrf) />
                        button(
                            variant: ButtonVariant::Destructive,
                            size: ButtonSize::Md,
                            attrs: attributes! { type="submit" },
                            "Confirm unsubscribe"
                        )
                        <a href=(routes_ref.home.url_static()) class=(button_variants(ButtonVariant::Outline, ButtonSize::Md))>
                            "Keep subscription"
                        </a>
                    </form>
                }
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, PageHead::new("Unsubscribe").noindex(), None, flash.message(), content))
    }
    .boxed()
}

pub async fn newsletter_unsubscribe_submit(
    cx: &Cx,
    token: String,
    routes: AppRoutes,
    mut db: Db,
    ValidatedForm(_): ValidatedForm<EmptyConfirmForm>,
) -> Result<SeeOther> {
    let token_hash = hash_token(&token);
    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let tok = UnsubscribeToken::filter(
        UnsubscribeToken::fields()
            .token_hash()
            .eq(token_hash.as_str()),
    )
    .first()
    .exec(&mut tx)
    .await?
    .ok_or_else(not_found)?;
    if tok.revoked_at.is_some() {
        return Err(GazetteError::PreviewUnavailable.into());
    }

    Subscriber::filter(Subscriber::fields().id().eq(tok.subscriber_id))
        .update()
        .status(SubscriberStatus::Unsubscribed)
        .unsubscribed_at(Some(now))
        .updated_at(now)
        .exec(&mut tx)
        .await?;

    // Revoke all active unsubscribe tokens for this subscriber once used.
    UnsubscribeToken::filter(
        UnsubscribeToken::fields()
            .subscriber_id()
            .eq(tok.subscriber_id),
    )
    .update()
    .revoked_at(Some(now))
    .exec(&mut tx)
    .await?;

    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.newsletter.url_static(),
        FlashPayload::message("You have been unsubscribed from The Gazette newsletter."),
    )
    .await
}
