//! Editorial Desk handlers for writers and editors: story lifecycle, immutable revisions,
//! optimistic conflict guards, revocable previews, collections curation, and local outbox inspection.

use std::collections::HashMap;

use cadre::{FlashPayload, data::ToastyErrorExt, prelude::*};
use jiff::SignedDuration;
use topcoat::{
    router::error::{SeeOther, not_found},
    view::{BoxView, ViewExt, attributes, view},
};

use crate::{
    auth::{
        AccessDesk, AuthorStory, CreateStory, EditorialDesk, GazetteAuth, ManageEditorial,
        ReviewStory, RevokePreview, ViewEditorialAdmin, ViewStoryDesk,
    },
    button::{ButtonSize, ButtonVariant, button, button_variants},
    editorial::{
        COVER_MOTIFS, SUPPORTED_ZONES, attach_topics_to_revision_in_tx, estimate_reading_minutes,
        format_sections_text, format_timestamp_in_zone, generate_secret_token, hash_token,
        is_valid_slug, load_topics_for_revision, normalize_motif, parse_schedule_instant,
        parse_sections_text, publish_revision_in_tx, slugify,
    },
    error::GazetteError,
    handlers::{
        CollectionAddItemForm, CollectionCreateForm, CreatePreviewForm, RequestChangesForm,
        RevisionActionForm, ScheduleStoryForm, StoryCreateForm, StoryEditForm, StoryVersionForm,
        require_viewer,
    },
    jobs::FanoutStoryIssue,
    models::{
        Collection, CollectionItem, Comment, CommentStatus, OutboxMail, PreviewLink, PreviewLinkId,
        ReviewAction, ReviewEvent, RevisionId, RevisionStatus, Story, StoryId, StoryRevision,
        Subscriber, SubscriberStatus, User, UserId,
    },
    routes::AppRoutes,
    views::{PageHead, empty_state, flash_field_errors, page_shell, revision_status_badge},
};

pub fn desk_home(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
) -> BoxView<'_> {
    view! {
        let _proof = auth.authorize_read(cx, AccessDesk, &EditorialDesk)?;
        let viewer = require_viewer(cx, &auth)?;
        let flash = cx.flash();
        let is_editor = viewer.user.role.is_editor();

        let all_stories = Story::all().exec(&mut db).await?;
        let all_revisions = StoryRevision::all().exec(&mut db).await?;
        let all_users = User::all().exec(&mut db).await?;
        let rev_map: HashMap<RevisionId, StoryRevision> =
            all_revisions.into_iter().map(|r| (r.id, r)).collect();
        let user_map: HashMap<UserId, User> =
            all_users.into_iter().map(|u| (u.id, u)).collect();

        let visible_stories: Vec<Story> = {
            let mut list: Vec<Story> = if is_editor {
                all_stories
            } else {
                all_stories
                    .into_iter()
                    .filter(|s| s.author_id == viewer.user.id)
                    .collect()
            };
            list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id)));
            list
        };

        let review_queue: Vec<Story> = if is_editor {
            visible_stories
                .iter()
                .filter(|s| {
                    s.latest_revision_id
                        .and_then(|id| rev_map.get(&id))
                        .is_some_and(|r| {
                            matches!(r.status, RevisionStatus::Submitted | RevisionStatus::Approved)
                        })
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        let scheduled_stories: Vec<Story> = visible_stories
            .iter()
            .filter(|s| s.scheduled_revision_id.is_some() && s.scheduled_for.is_some())
            .cloned()
            .collect();

        let reported_comments: Vec<Comment> = if is_editor {
            Comment::all()
                .exec(&mut db)
                .await?
                .into_iter()
                .filter(|c| c.status == CommentStatus::Visible && c.reported_count > 0)
                .collect()
        } else {
            Vec::new()
        };

        let story_slug_by_id: HashMap<StoryId, String> = visible_stories
            .iter()
            .map(|s| (s.id, s.slug.clone()))
            .collect();

        let new_story_href = routes.desk_story_new.url_static();
        let collections_href = routes.desk_collections.url_static();
        let outbox_href = routes.desk_outbox.url_static();

        let routes_ref = &routes;
        let viewer_ref = &viewer;
        let content = view! {
            <div class="space-y-10">
                <div class="border-b border-border pb-5 flex flex-wrap items-end justify-between gap-4">
                    <div>
                        <p class="font-mono text-xs uppercase tracking-widest text-primary">
                            (if is_editor { "Editor Review Desk" } else { "Writer Workspace" })
                        </p>
                        <h1 class="mt-1 font-serif text-4xl font-bold text-foreground">"Editorial Desk"</h1>
                        <p class="mt-2 text-sm text-muted-foreground">
                            (if is_editor {
                                "Review submitted revisions, schedule pinned editions, moderate reported comments, and curate collections."
                            } else {
                                "Draft immutable revisions, share time-limited preview links, and submit editions for editorial review."
                            })
                        </p>
                    </div>
                    <div class="flex flex-wrap items-center gap-2">
                        <a href=(new_story_href) class=(button_variants(ButtonVariant::Primary, ButtonSize::Md))>
                            "New story draft"
                        </a>
                        if is_editor {
                            <a href=(collections_href) class=(button_variants(ButtonVariant::Outline, ButtonSize::Md))>
                                "Collections"
                            </a>
                            <a href=(outbox_href) class=(button_variants(ButtonVariant::Outline, ButtonSize::Md))>
                                "Mail Outbox"
                            </a>
                        }
                    </div>
                </div>

                if is_editor {
                    <section aria-labelledby="review-queue-heading" class="space-y-4">
                        <div class="flex items-baseline justify-between border-b border-border pb-2">
                            <h2 id="review-queue-heading" class="font-serif text-2xl font-bold text-foreground">
                                "Review Queue"
                            </h2>
                            <span class="font-mono text-xs text-muted-foreground">
                                (review_queue.len()) " awaiting editorial action"
                            </span>
                        </div>
                        if review_queue.is_empty() {
                            <p class="text-sm text-muted-foreground italic">"No submitted or approved revisions waiting in the queue."</p>
                        } else {
                            <div class="divide-y divide-border border border-border bg-card">
                                for story in &review_queue {
                                    let latest = story.latest_revision_id.and_then(|id| rev_map.get(&id));
                                    let author_name = user_map
                                        .get(&story.author_id)
                                        .map_or("Staff", |u| u.name.as_str());
                                    let edit_href = routes_ref.desk_story_edit.url(story.slug.clone())?;
                                    let history_href = routes_ref.desk_story_history.url(story.slug.clone())?;

                                    <div class="p-4 sm:p-5 flex flex-wrap items-center justify-between gap-4">
                                        <div class="space-y-1">
                                            <div class="flex flex-wrap items-center gap-2">
                                                if let Some(rev) = latest {
                                                    (revision_status_badge(cx, rev.status))
                                                    <span class="font-mono text-xs text-muted-foreground">
                                                        "Rev #" (rev.revision_number)
                                                    </span>
                                                }
                                                <span class="font-mono text-xs text-muted-foreground">
                                                    "by " (author_name)
                                                </span>
                                            </div>
                                            <h3 class="font-serif text-lg font-bold text-foreground">
                                                <a href=(edit_href.clone()) class="hover:text-primary">
                                                    (latest.map_or(story.slug.as_str(), |r| r.title.as_str()))
                                                </a>
                                            </h3>
                                        </div>
                                        <div class="flex items-center gap-2">
                                            <a href=(edit_href) class=(button_variants(ButtonVariant::Primary, ButtonSize::Sm))>
                                                "Review"
                                            </a>
                                            <a href=(history_href) class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))>
                                                "History"
                                            </a>
                                        </div>
                                    </div>
                                }
                            </div>
                        }
                    </section>
                }

                if !scheduled_stories.is_empty() {
                    <section aria-labelledby="scheduled-heading" class="space-y-4">
                        <div class="flex items-baseline justify-between border-b border-border pb-2">
                            <h2 id="scheduled-heading" class="font-serif text-2xl font-bold text-foreground">
                                "Pinned Scheduled Editions"
                            </h2>
                            <span class="font-mono text-xs text-muted-foreground">
                                (scheduled_stories.len()) " scheduled"
                            </span>
                        </div>
                        <div class="divide-y divide-border border border-border bg-card">
                            for story in &scheduled_stories {
                                let sched_rev = story.scheduled_revision_id.and_then(|id| rev_map.get(&id));
                                let when_label = story
                                    .scheduled_for
                                    .map(|ts| format_timestamp_in_zone(ts, story.scheduled_zone.as_deref()))
                                    .unwrap_or_default();
                                let edit_href = routes_ref.desk_story_edit.url(story.slug.clone())?;
                                <div class="p-4 sm:p-5 flex flex-wrap items-center justify-between gap-4">
                                    <div>
                                        <p class="font-mono text-xs text-primary font-semibold">
                                            "Scheduled for " (when_label)
                                            if let Some(rev) = sched_rev {
                                                " · Pinned Rev #" (rev.revision_number)
                                            }
                                        </p>
                                        <h3 class="mt-1 font-serif text-lg font-bold text-foreground">
                                            <a href=(edit_href.clone()) class="hover:text-primary">
                                                (sched_rev.map_or(story.slug.as_str(), |r| r.title.as_str()))
                                            </a>
                                        </h3>
                                    </div>
                                    <a href=(edit_href) class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))>
                                        "Manage schedule"
                                    </a>
                                </div>
                            }
                        </div>
                    </section>
                }

                if is_editor && !reported_comments.is_empty() {
                    <section aria-labelledby="moderation-heading" class="space-y-4">
                        <div class="flex items-baseline justify-between border-b border-border pb-2">
                            <h2 id="moderation-heading" class="font-serif text-2xl font-bold text-foreground">
                                "Reported Comments"
                            </h2>
                            <span class="font-mono text-xs text-destructive">
                                (reported_comments.len()) " reported"
                            </span>
                        </div>
                        <div class="divide-y divide-border border border-border bg-card">
                            for comment in &reported_comments {
                                let commenter = user_map
                                    .get(&comment.author_id)
                                    .map_or("Reader", |u| u.name.as_str());
                                let moderate_attrs = routes_ref.comment_moderate.url(comment.id)?.form_attrs();
                                let story_slug = story_slug_by_id
                                    .get(&comment.story_id)
                                    .cloned()
                                    .unwrap_or_default();

                                <div class="p-4 sm:p-5 space-y-3">
                                    <div class="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
                                        <span>
                                            <strong class="text-foreground">(commenter)</strong>
                                            " on " <code class="font-mono">(story_slug.as_str())</code>
                                        </span>
                                        <span class="font-mono text-destructive">
                                            (comment.reported_count) " report(s)"
                                            if let Some(reason) = &comment.last_report_reason {
                                                " — " (reason.as_str())
                                            }
                                        </span>
                                    </div>
                                    <p class="text-sm text-foreground bg-background border border-border/60 p-3 rounded">
                                        (comment.body.as_str())
                                    </p>
                                    <div class="flex flex-wrap items-center gap-3">
                                        <form (moderate_attrs.clone()) class="flex items-center gap-2">
                                            <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                            <input type="hidden" name="decision" value="hide" />
                                            <input
                                                type="text"
                                                name="note"
                                                placeholder="Moderation note"
                                                class="h-8 rounded border border-border bg-background px-2 text-xs"
                                            />
                                            button(
                                                variant: ButtonVariant::Destructive,
                                                size: ButtonSize::Sm,
                                                attrs: attributes! { type="submit" },
                                                "Hide comment"
                                            )
                                        </form>
                                        <form (moderate_attrs)>
                                            <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                            <input type="hidden" name="decision" value="dismiss" />
                                            <input type="hidden" name="note" value="" />
                                            button(
                                                variant: ButtonVariant::Outline,
                                                size: ButtonSize::Sm,
                                                attrs: attributes! { type="submit" },
                                                "Dismiss report"
                                            )
                                        </form>
                                    </div>
                                </div>
                            }
                        </div>
                    </section>
                }

                <section aria-labelledby="all-stories-heading" class="space-y-4">
                    <div class="flex items-baseline justify-between border-b border-border pb-2">
                        <h2 id="all-stories-heading" class="font-serif text-2xl font-bold text-foreground">
                            (if is_editor { "All Stories & Drafts" } else { "Your Stories & Drafts" })
                        </h2>
                        <span class="font-mono text-xs text-muted-foreground">
                            (visible_stories.len()) " total"
                        </span>
                    </div>

                    if visible_stories.is_empty() {
                        (empty_state(
                            cx,
                            "No stories yet",
                            "Start a new draft with structured plain-text sections and pull quotes.",
                            Some(("New story draft", routes_ref.desk_story_new.url_static())),
                        ))
                    } else {
                        <div class="overflow-x-auto border border-border bg-card">
                            <table class="w-full text-left text-sm">
                                <thead class="border-b border-border bg-accent/60 font-mono text-[11px] uppercase tracking-wider text-muted-foreground">
                                    <tr>
                                        <th class="px-4 py-3">"Story"</th>
                                        <th class="px-4 py-3">"Latest Revision"</th>
                                        <th class="px-4 py-3">"Live Edition"</th>
                                        <th class="px-4 py-3">"Updated (UTC)"</th>
                                        <th class="px-4 py-3 text-right">"Actions"</th>
                                    </tr>
                                </thead>
                                <tbody class="divide-y divide-border">
                                    for story in &visible_stories {
                                        let latest = story.latest_revision_id.and_then(|id| rev_map.get(&id));
                                        let live = story.live_revision_id.and_then(|id| rev_map.get(&id));
                                        let author_name = user_map
                                            .get(&story.author_id)
                                            .map_or("Staff", |u| u.name.as_str());
                                        let edit_href = routes_ref.desk_story_edit.url(story.slug.clone())?;
                                        let history_href = routes_ref.desk_story_history.url(story.slug.clone())?;
                                        let public_href = routes_ref.story.url(story.slug.clone())?;
                                        let updated_label = format_timestamp_in_zone(story.updated_at, Some("UTC"));

                                        <tr class="hover:bg-accent/30">
                                            <td class="px-4 py-3">
                                                <div class="font-serif font-bold text-foreground">
                                                    <a href=(edit_href.clone()) class="hover:text-primary">
                                                        (latest.map_or(story.slug.as_str(), |r| r.title.as_str()))
                                                    </a>
                                                </div>
                                                <div class="mt-0.5 font-mono text-xs text-muted-foreground">
                                                    "/" (story.slug.as_str()) " · " (author_name)
                                                    if story.is_featured {
                                                        " · " <span class="text-primary font-semibold">"COVER"</span>
                                                    }
                                                </div>
                                            </td>
                                            <td class="px-4 py-3">
                                                if let Some(rev) = latest {
                                                    <div class="flex items-center gap-2">
                                                        (revision_status_badge(cx, rev.status))
                                                        <span class="font-mono text-xs text-muted-foreground">"#" (rev.revision_number)</span>
                                                    </div>
                                                }
                                            </td>
                                            <td class="px-4 py-3 font-mono text-xs">
                                                if let Some(live_rev) = live {
                                                    if story.withdrawn_at.is_none() {
                                                        <a href=(public_href) class="text-primary hover:underline">
                                                            "Live rev #" (live_rev.revision_number)
                                                        </a>
                                                    } else {
                                                        <span class="text-muted-foreground">"Withdrawn"</span>
                                                    }
                                                } else if story.withdrawn_at.is_some() {
                                                    <span class="text-muted-foreground">"Withdrawn"</span>
                                                } else {
                                                    <span class="text-muted-foreground">"Unpublished"</span>
                                                }
                                            </td>
                                            <td class="px-4 py-3 font-mono text-xs text-muted-foreground whitespace-nowrap">
                                                (updated_label)
                                            </td>
                                            <td class="px-4 py-3 text-right whitespace-nowrap space-x-2">
                                                <a href=(edit_href) class="text-xs font-medium text-primary hover:underline">"Edit"</a>
                                                <a href=(history_href) class="text-xs text-muted-foreground hover:text-foreground underline">"History"</a>
                                            </td>
                                        </tr>
                                    }
                                </tbody>
                            </table>
                        </div>
                    }
                </section>
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, PageHead::new("Editorial Desk"), Some(&viewer), flash.message(), content))
    }
    .boxed()
}

pub fn desk_story_new_page(cx: &Cx, routes: AppRoutes, auth: Auth<GazetteAuth>) -> BoxView<'_> {
    view! {
        let _proof = auth.authorize_read(cx, AccessDesk, &EditorialDesk)?;
        let viewer = require_viewer(cx, &auth)?;
        let flash = cx.flash();
        let create_attrs = routes.desk_story_create.url_static().form_attrs();

        let old_title = flash.old(StoryCreateForm::TITLE).unwrap_or_default();
        let old_slug = flash.old(StoryCreateForm::SLUG).unwrap_or_default();
        let old_summary = flash.old(StoryCreateForm::SUMMARY).unwrap_or_default();
        let old_topics = flash.old(StoryCreateForm::TOPICS_CSV).unwrap_or_default();
        let old_motif = flash.old(StoryCreateForm::COVER_MOTIF).unwrap_or("meridian");
        let old_sections = flash.old(StoryCreateForm::SECTIONS_TEXT).unwrap_or(
            "## Opening Section\nWrite your opening paragraph in plain text.\n\n> Include a pull quote on its own line starting with >.\n\n## Second Section\nContinue your reporting here."
        );

        let flash_ref = &flash;
        let routes_ref = &routes;
        let viewer_ref = &viewer;
        let content = view! {
            <div class="mx-auto max-w-3xl space-y-6">
                <div class="flex items-center justify-between">
                    <a href=(routes_ref.desk.url_static()) class="font-mono text-xs uppercase tracking-wider text-muted-foreground hover:text-primary">
                        "← Back to Editorial Desk"
                    </a>
                </div>
                <div class="border border-border bg-card p-6 sm:p-8 shadow-xs">
                    <p class="font-mono text-xs uppercase tracking-widest text-primary">"New Manuscript · Revision #1"</p>
                    <h1 class="mt-1 font-serif text-3xl font-bold text-foreground">"Start a New Story"</h1>
                    <p class="mt-2 text-sm text-muted-foreground">
                        "Use structured plain-text sections (`## Heading` and optional `> Pull quote`). Raw HTML is never interpreted."
                    </p>

                    <form (create_attrs) class="mt-6 space-y-5">
                        <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                        <div>
                            <label for="story-title" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                "Headline"
                            </label>
                            <input
                                id="story-title"
                                name=(StoryCreateForm::TITLE)
                                value=(old_title)
                                required=(true)
                                maxlength="180"
                                class="w-full h-10 rounded-md border border-border bg-background px-3 font-serif text-lg"
                            />
                            (flash_field_errors(cx, flash_ref, StoryCreateForm::TITLE))
                        </div>

                        <div class="grid grid-cols-1 sm:grid-cols-2 gap-4">
                            <div>
                                <label for="story-slug" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                    "Permanent Slug (optional; auto-generated if blank)"
                                </label>
                                <input
                                    id="story-slug"
                                    name=(StoryCreateForm::SLUG)
                                    value=(old_slug)
                                    maxlength="80"
                                    placeholder="e.g. harbor-watch"
                                    class="w-full h-9 rounded-md border border-border bg-background px-3 font-mono text-sm"
                                />
                                (flash_field_errors(cx, flash_ref, StoryCreateForm::SLUG))
                            </div>
                            <div>
                                <label for="story-motif" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                    "Original Cover Plate Motif"
                                </label>
                                <select
                                    id="story-motif"
                                    name=(StoryCreateForm::COVER_MOTIF)
                                    class="w-full h-9 rounded-md border border-border bg-background px-3 text-sm"
                                >
                                    for (key, label) in COVER_MOTIFS {
                                        <option value=(*key) selected=(*key == old_motif)>(*label)</option>
                                    }
                                </select>
                            </div>
                        </div>

                        <div>
                            <label for="story-summary" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                "Deck / Summary"
                            </label>
                            <textarea
                                id="story-summary"
                                name=(StoryCreateForm::SUMMARY)
                                rows="2"
                                required=(true)
                                maxlength="500"
                                class="w-full rounded-md border border-border bg-background p-3 text-sm"
                            >(old_summary)</textarea>
                            (flash_field_errors(cx, flash_ref, StoryCreateForm::SUMMARY))
                        </div>

                        <div>
                            <label for="story-topics" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                "Topics (comma-separated, bound to this revision)"
                            </label>
                            <input
                                id="story-topics"
                                name=(StoryCreateForm::TOPICS_CSV)
                                value=(old_topics)
                                placeholder="cities, craft, climate"
                                class="w-full h-9 rounded-md border border-border bg-background px-3 text-sm"
                            />
                        </div>

                        <div>
                            <label for="story-sections" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                "Structured Plain-Text Sections"
                            </label>
                            <textarea
                                id="story-sections"
                                name=(StoryCreateForm::SECTIONS_TEXT)
                                rows="14"
                                required=(true)
                                class="w-full rounded-md border border-border bg-background p-3 font-mono text-sm leading-relaxed"
                            >(old_sections)</textarea>
                            (flash_field_errors(cx, flash_ref, StoryCreateForm::SECTIONS_TEXT))
                        </div>

                        <div class="flex items-center justify-end gap-3 pt-2">
                            <a href=(routes_ref.desk.url_static()) class=(button_variants(ButtonVariant::Outline, ButtonSize::Md))>
                                "Cancel"
                            </a>
                            button(
                                variant: ButtonVariant::Primary,
                                size: ButtonSize::Md,
                                attrs: attributes! { type="submit" },
                                "Create draft (Rev #1)"
                            )
                        </div>
                    </form>
                </div>
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, PageHead::new("New Story"), Some(&viewer), flash.message(), content))
    }
    .boxed()
}

pub async fn desk_story_create(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<StoryCreateForm>,
) -> Result<SeeOther> {
    let form = input.into_inner();
    let sections = parse_sections_text(&form.sections_text)?;
    let reading_minutes = estimate_reading_minutes(&sections);
    let sections_json = serde_json::to_string(&sections)?;
    let motif = normalize_motif(&form.cover_motif);

    let slug = if form.slug.trim().is_empty() {
        slugify(&form.title)
    } else {
        form.slug.trim().to_ascii_lowercase()
    };
    if !is_valid_slug(&slug) {
        return Err(GazetteError::InvalidSlug.into());
    }

    let mut tx = db.begin().await?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, CreateStory, &EditorialDesk)
        .await?;
    let author_id = proof.user().id;
    let now = tx.now_utc();

    let story = match Story::create()
        .slug(slug.clone())
        .author_id(author_id)
        .live_revision_id(None)
        .latest_revision_id(None)
        .scheduled_revision_id(None)
        .scheduled_for(None)
        .scheduled_zone(None)
        .first_published_at(None)
        .live_published_at(None)
        .withdrawn_at(None)
        .is_featured(false)
        .cover_motif(motif)
        .version(1)
        .created_at(now)
        .updated_at(now)
        .exec(&mut tx)
        .await
    {
        Ok(s) => s,
        Err(err) if err.is_unique_violation() => return Err(GazetteError::SlugTaken.into()),
        Err(err) => return Err(err.into()),
    };

    let revision = StoryRevision::create()
        .story_id(story.id)
        .revision_number(1)
        .author_id(author_id)
        .title(form.title.trim().to_owned())
        .summary(form.summary.trim().to_owned())
        .sections_json(sections_json)
        .reading_minutes(reading_minutes)
        .status(RevisionStatus::Draft)
        .parent_revision_id(None)
        .created_at(now)
        .submitted_at(None)
        .approved_at(None)
        .published_at(None)
        .exec(&mut tx)
        .await?;

    Story::filter(Story::fields().id().eq(story.id))
        .update()
        .latest_revision_id(Some(revision.id))
        .exec(&mut tx)
        .await?;

    attach_topics_to_revision_in_tx(&mut tx, revision.id, &form.topics_csv).await?;

    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(revision.id)
        .actor_id(author_id)
        .action(ReviewAction::Created)
        .note("Initial draft created".to_owned())
        .created_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.desk_story_edit.url(slug)?,
        FlashPayload::message("Draft revision #1 created."),
    )
    .await
}

pub fn desk_story_edit_page(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
) -> BoxView<'_> {
    view! {
        let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
            .first()
            .exec(&mut db)
            .await?
            .ok_or_else(not_found)?;
        let _proof = auth.authorize_read(cx, ViewStoryDesk, &story)?;
        let viewer = require_viewer(cx, &auth)?;
        let flash = cx.flash();
        let now = now_utc(cx)?;
        let is_editor = viewer.user.role.is_editor();

        let revisions: Vec<StoryRevision> = {
            let mut list = StoryRevision::filter(StoryRevision::fields().story_id().eq(story.id))
                .exec(&mut db)
                .await?;
            list.sort_by_key(|a| std::cmp::Reverse(a.revision_number));
            list
        };
        let latest = revisions
            .first()
            .cloned()
            .ok_or_else(not_found)?;
        let live_rev = story
            .live_revision_id
            .and_then(|id| revisions.iter().find(|r| r.id == id).cloned());
        let scheduled_rev = story
            .scheduled_revision_id
            .and_then(|id| revisions.iter().find(|r| r.id == id).cloned());

        let latest_topics = load_topics_for_revision(&mut db, latest.id).await?;
        let topics_csv_default = latest_topics
            .iter()
            .map(|t| t.slug.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let sections_default = format_sections_text(&latest.sections());

        let events: Vec<ReviewEvent> = {
            let mut list = ReviewEvent::filter(ReviewEvent::fields().story_id().eq(story.id))
                .exec(&mut db)
                .await?;
            list.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
            list
        };
        let latest_feedback = events
            .iter()
            .find(|e| e.action == ReviewAction::ChangesRequested)
            .cloned();

        let previews: Vec<PreviewLink> = PreviewLink::filter(PreviewLink::fields().story_id().eq(story.id))
            .exec(&mut db)
            .await?
            .into_iter()
            .filter(|p| p.revoked_at.is_none() && p.expires_at > now)
            .collect();

        let edit_attrs = routes.desk_story_edit_submit.url(story.slug.clone())?.form_attrs();
        let submit_attrs = routes.desk_story_submit.url(story.slug.clone())?.form_attrs();
        let preview_attrs = routes.desk_preview_create.url(story.slug.clone())?.form_attrs();
        let req_changes_attrs = routes.desk_story_request_changes.url(story.slug.clone())?.form_attrs();
        let approve_attrs = routes.desk_story_approve.url(story.slug.clone())?.form_attrs();
        let schedule_attrs = routes.desk_story_schedule.url(story.slug.clone())?.form_attrs();
        let unschedule_attrs = routes.desk_story_unschedule.url(story.slug.clone())?.form_attrs();
        let publish_attrs = routes.desk_story_publish.url(story.slug.clone())?.form_attrs();
        let withdraw_attrs = routes.desk_story_withdraw.url(story.slug.clone())?.form_attrs();
        let feature_attrs = routes.desk_story_feature.url(story.slug.clone())?.form_attrs();
        let history_href = routes.desk_story_history.url(story.slug.clone())?;
        let public_href = routes.story.url(story.slug.clone())?;

        let version_str = story.version.to_string();
        let latest_rev_id_str = latest.id.to_string();

        let old_title = flash.old(StoryEditForm::TITLE).unwrap_or(latest.title.as_str()).to_owned();
        let old_summary = flash.old(StoryEditForm::SUMMARY).unwrap_or(latest.summary.as_str()).to_owned();
        let old_topics = flash.old(StoryEditForm::TOPICS_CSV).unwrap_or(topics_csv_default.as_str()).to_owned();
        let old_motif = flash.old(StoryEditForm::COVER_MOTIF).unwrap_or(story.cover_motif.as_str()).to_owned();
        let old_sections = flash.old(StoryEditForm::SECTIONS_TEXT).unwrap_or(sections_default.as_str()).to_owned();
        let edit_page_title = format!("Desk: {}", latest.title);

        let flash_ref = &flash;
        let routes_ref = &routes;
        let viewer_ref = &viewer;
        let content = view! {
            <div class="space-y-8">
                <div class="flex flex-wrap items-center justify-between gap-3 border-b border-border pb-4">
                    <div>
                        <a href=(routes_ref.desk.url_static()) class="font-mono text-xs uppercase tracking-wider text-muted-foreground hover:text-primary">
                            "← Editorial Desk"
                        </a>
                        <h1 class="mt-2 font-serif text-3xl font-bold text-foreground">
                            (latest.title.as_str())
                        </h1>
                        <div class="mt-2 flex flex-wrap items-center gap-2 text-xs font-mono text-muted-foreground">
                            <span>"Slug: /stories/" (story.slug.as_str())</span>
                            <span>"·"</span>
                            <span>"Version #" (story.version)</span>
                            <span>"·"</span>
                            (revision_status_badge(cx, latest.status))
                            <span>"Latest Rev #" (latest.revision_number)</span>
                        </div>
                    </div>
                    <div class="flex flex-wrap items-center gap-2">
                        <a href=(history_href) class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))>
                            "Revision History (" (revisions.len()) ")"
                        </a>
                        if live_rev.is_some() && story.withdrawn_at.is_none() {
                            <a href=(public_href) class=(button_variants(ButtonVariant::Secondary, ButtonSize::Sm))>
                                "View Live Edition"
                            </a>
                        }
                    </div>
                </div>

                <div class="grid grid-cols-1 lg:grid-cols-12 gap-8">
                    <div class="lg:col-span-8 space-y-6">
                        if let Some(ref fb) = latest_feedback {
                            if latest.status == RevisionStatus::ChangesRequested {
                                <div role="alert" class="rounded-md border border-rose-300 bg-rose-50 px-5 py-4 text-sm text-rose-950">
                                    <p class="font-mono text-xs uppercase tracking-wider font-bold">"Editor requested changes"</p>
                                    <p class="mt-1">(fb.note.as_str())</p>
                                </div>
                            }
                        }

                        <div class="border border-border bg-card p-6 shadow-xs">
                            <div class="flex items-baseline justify-between mb-4">
                                <h2 class="font-serif text-xl font-bold text-foreground">
                                    "Save New Immutable Revision (Rev #" (latest.revision_number + 1) ")"
                                </h2>
                                <span class="font-mono text-xs text-muted-foreground">
                                    "Editing never mutates published or scheduled revisions"
                                </span>
                            </div>

                            <form (edit_attrs) class="space-y-4">
                                <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                <input type="hidden" name="expected_version" value=(version_str.as_str()) />
                                <div>
                                    <label for="edit-title" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                        "Headline"
                                    </label>
                                    <input
                                        id="edit-title"
                                        name=(StoryEditForm::TITLE)
                                        value=(old_title.as_str())
                                        required=(true)
                                        maxlength="180"
                                        class="w-full h-10 rounded-md border border-border bg-background px-3 font-serif text-lg"
                                    />
                                    (flash_field_errors(cx, flash_ref, StoryEditForm::TITLE))
                                </div>

                                <div class="grid grid-cols-1 sm:grid-cols-2 gap-4">
                                    <div>
                                        <label for="edit-topics" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                            "Topics (comma-separated)"
                                        </label>
                                        <input
                                            id="edit-topics"
                                            name=(StoryEditForm::TOPICS_CSV)
                                            value=(old_topics.as_str())
                                            class="w-full h-9 rounded-md border border-border bg-background px-3 text-sm"
                                        />
                                    </div>
                                    <div>
                                        <label for="edit-motif" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                            "Cover Plate Motif"
                                        </label>
                                        <select
                                            id="edit-motif"
                                            name=(StoryEditForm::COVER_MOTIF)
                                            class="w-full h-9 rounded-md border border-border bg-background px-3 text-sm"
                                        >
                                            for (key, label) in COVER_MOTIFS {
                                                <option value=(*key) selected=(*key == old_motif.as_str())>(*label)</option>
                                            }
                                        </select>
                                    </div>
                                </div>

                                <div>
                                    <label for="edit-summary" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                        "Deck / Summary"
                                    </label>
                                    <textarea
                                        id="edit-summary"
                                        name=(StoryEditForm::SUMMARY)
                                        rows="2"
                                        required=(true)
                                        maxlength="500"
                                        class="w-full rounded-md border border-border bg-background p-3 text-sm"
                                    >(old_summary.as_str())</textarea>
                                    (flash_field_errors(cx, flash_ref, StoryEditForm::SUMMARY))
                                </div>

                                <div>
                                    <label for="edit-sections" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                        "Structured Plain-Text Sections (`## Heading`, `> Pull quote`)"
                                    </label>
                                    <textarea
                                        id="edit-sections"
                                        name=(StoryEditForm::SECTIONS_TEXT)
                                        rows="14"
                                        required=(true)
                                        class="w-full rounded-md border border-border bg-background p-3 font-mono text-sm leading-relaxed"
                                    >(old_sections.as_str())</textarea>
                                    (flash_field_errors(cx, flash_ref, StoryEditForm::SECTIONS_TEXT))
                                </div>

                                <div>
                                    <label for="edit-note" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                        "Revision Note (optional)"
                                    </label>
                                    <input
                                        id="edit-note"
                                        name=(StoryEditForm::EDIT_NOTE)
                                        placeholder="e.g. Corrected ferry timetable and expanded second section"
                                        class="w-full h-9 rounded-md border border-border bg-background px-3 text-sm"
                                    />
                                </div>

                                <div class="flex items-center justify-end pt-2">
                                    button(
                                        variant: ButtonVariant::Primary,
                                        size: ButtonSize::Md,
                                        attrs: attributes! { type="submit" },
                                        "Save as new draft revision"
                                    )
                                </div>
                            </form>
                        </div>
                    </div>

                    <aside class="lg:col-span-4 space-y-6">
                        <div class="border border-border bg-card p-5 space-y-3 text-sm">
                            <h2 class="font-mono text-xs uppercase tracking-widest text-primary font-semibold">
                                "Publication Pointers"
                            </h2>
                            <dl class="space-y-2 text-xs">
                                <div class="flex justify-between gap-2">
                                    <dt class="text-muted-foreground">"Live revision"</dt>
                                    <dd class="font-mono font-semibold text-foreground">
                                        if let Some(ref lr) = live_rev {
                                            if story.withdrawn_at.is_none() {
                                                "Rev #" (lr.revision_number)
                                            } else {
                                                "Withdrawn"
                                            }
                                        } else {
                                            "None (Unpublished)"
                                        }
                                    </dd>
                                </div>
                                <div class="flex justify-between gap-2">
                                    <dt class="text-muted-foreground">"Pinned schedule"</dt>
                                    <dd class="font-mono font-semibold text-foreground text-right">
                                        if let (Some(sr), Some(ts)) = (&scheduled_rev, story.scheduled_for) {
                                            "Rev #" (sr.revision_number) " · " (format_timestamp_in_zone(ts, story.scheduled_zone.as_deref()))
                                        } else {
                                            "Not scheduled"
                                        }
                                    </dd>
                                </div>
                                <div class="flex justify-between gap-2">
                                    <dt class="text-muted-foreground">"Latest draft"</dt>
                                    <dd class="font-mono text-foreground">"Rev #" (latest.revision_number) " (" (latest.status.label()) ")"</dd>
                                </div>
                            </dl>
                        </div>

                        if matches!(latest.status, RevisionStatus::Draft | RevisionStatus::ChangesRequested) {
                            <div class="border border-border bg-card p-5 space-y-3">
                                <h2 class="font-mono text-xs uppercase tracking-widest text-primary font-semibold">
                                    "Submit for Review"
                                </h2>
                                <p class="text-xs text-muted-foreground">
                                    "Submit Rev #" (latest.revision_number) " to the editor review queue. Editing after submission creates a new draft that requires fresh review."
                                </p>
                                <form (submit_attrs) class="space-y-3">
                                    <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                    <input type="hidden" name="expected_version" value=(version_str.as_str()) />
                                    <input type="hidden" name="revision_id" value=(latest_rev_id_str.as_str()) />
                                    <input
                                        type="text"
                                        name="note"
                                        placeholder="Note for the editor (optional)"
                                        class="w-full h-8 rounded border border-border bg-background px-2 text-xs"
                                    />
                                    button(
                                        variant: ButtonVariant::Primary,
                                        size: ButtonSize::Sm,
                                        attrs: attributes! { type="submit" class="w-full" },
                                        "Submit Rev #" (latest.revision_number) " for review"
                                    )
                                </form>
                            </div>
                        }

                        <div class="border border-border bg-card p-5 space-y-3">
                            <h2 class="font-mono text-xs uppercase tracking-widest text-primary font-semibold">
                                "Private Preview Links (24h)"
                            </h2>
                            <p class="text-xs text-muted-foreground">
                                "Share one immutable revision with outside reviewers. Previews are revocable, expire after 24 hours, and emit `noindex` headers."
                            </p>
                            <form (preview_attrs) class="flex items-center gap-2">
                                <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                <select name="revision_id" class="flex-1 h-8 rounded border border-border bg-background px-2 text-xs font-mono">
                                    for rev in &revisions {
                                        <option value=(rev.id.to_string())>
                                            "Rev #" (rev.revision_number) " (" (rev.status.label()) ")"
                                        </option>
                                    }
                                </select>
                                button(
                                    variant: ButtonVariant::Outline,
                                    size: ButtonSize::Sm,
                                    attrs: attributes! { type="submit" },
                                    "Create link"
                                )
                            </form>

                            if !previews.is_empty() {
                                <ul class="space-y-2 pt-2 border-t border-border/70">
                                    for p in &previews {
                                        let revoke_attrs = routes_ref.desk_preview_revoke.url(p.id)?.form_attrs();
                                        let rev_num = revisions
                                            .iter()
                                            .find(|r| r.id == p.revision_id)
                                            .map_or(0, |r| r.revision_number);
                                        <li class="flex items-center justify-between gap-2 text-xs">
                                            <div>
                                                <span class="font-mono font-semibold">"Rev #" (rev_num)</span>
                                                <span class="text-muted-foreground">
                                                    " · " (p.token_prefix.as_str()) "… · exp "
                                                    (format_timestamp_in_zone(p.expires_at, Some("UTC")))
                                                </span>
                                            </div>
                                            <form (revoke_attrs)>
                                                <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                                <button type="submit" class="text-destructive hover:underline cursor-pointer">
                                                    "Revoke"
                                                </button>
                                            </form>
                                        </li>
                                    }
                                </ul>
                            }
                        </div>

                        if is_editor {
                            <div class="border-2 border-primary/40 bg-card p-5 space-y-5">
                                <h2 class="font-mono text-xs uppercase tracking-widest text-primary font-bold">
                                    "Editorial Decisions (Editor Only)"
                                </h2>

                                if latest.status == RevisionStatus::Submitted {
                                    <form (approve_attrs) class="space-y-2 border-b border-border pb-4">
                                        <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                        <input type="hidden" name="expected_version" value=(version_str.as_str()) />
                                        <input type="hidden" name="revision_id" value=(latest_rev_id_str.as_str()) />
                                        <input type="hidden" name="note" value="Approved for publication" />
                                        button(
                                            variant: ButtonVariant::Primary,
                                            size: ButtonSize::Sm,
                                            attrs: attributes! { type="submit" class="w-full" },
                                            "Approve Rev #" (latest.revision_number)
                                        )
                                    </form>

                                    <form (req_changes_attrs) class="space-y-2 border-b border-border pb-4">
                                        <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                        <input type="hidden" name="expected_version" value=(version_str.as_str()) />
                                        <input type="hidden" name="revision_id" value=(latest_rev_id_str.as_str()) />
                                        <label for="feedback-input" class="block text-xs font-medium text-muted-foreground">
                                            "Request changes on Rev #" (latest.revision_number)
                                        </label>
                                        <textarea
                                            id="feedback-input"
                                            name="feedback"
                                            rows="2"
                                            required=(true)
                                            placeholder="Specify required edits or fact checks…"
                                            class="w-full rounded border border-border bg-background p-2 text-xs"
                                        ></textarea>
                                        button(
                                            variant: ButtonVariant::Outline,
                                            size: ButtonSize::Sm,
                                            attrs: attributes! { type="submit" class="w-full" },
                                            "Request changes"
                                        )
                                    </form>
                                }

                                if matches!(latest.status, RevisionStatus::Approved | RevisionStatus::Submitted) {
                                    <form (schedule_attrs) class="space-y-2 border-b border-border pb-4">
                                        <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                        <input type="hidden" name="expected_version" value=(version_str.as_str()) />
                                        <input type="hidden" name="revision_id" value=(latest_rev_id_str.as_str()) />
                                        <p class="text-xs font-semibold text-foreground">
                                            "Schedule Rev #" (latest.revision_number)
                                        </p>
                                        <div>
                                            <label for="schedule-dt" class="block text-[11px] text-muted-foreground mb-0.5">
                                                "Local date & time (YYYY-MM-DDTHH:MM)"
                                            </label>
                                            <input
                                                id="schedule-dt"
                                                type="datetime-local"
                                                name="scheduled_local"
                                                required=(true)
                                                class="w-full h-8 rounded border border-border bg-background px-2 font-mono text-xs"
                                            />
                                        </div>
                                        <div>
                                            <label for="schedule-tz" class="block text-[11px] text-muted-foreground mb-0.5">
                                                "Time zone (ambiguous DST times rejected)"
                                            </label>
                                            <select id="schedule-tz" name="timezone" class="w-full h-8 rounded border border-border bg-background px-2 text-xs">
                                                for (tz_key, tz_label) in SUPPORTED_ZONES {
                                                    <option value=(*tz_key)>(*tz_label)</option>
                                                }
                                            </select>
                                        </div>
                                        <input
                                            type="text"
                                            name="note"
                                            placeholder="Schedule note (optional)"
                                            class="w-full h-8 rounded border border-border bg-background px-2 text-xs"
                                        />
                                        button(
                                            variant: ButtonVariant::Secondary,
                                            size: ButtonSize::Sm,
                                            attrs: attributes! { type="submit" class="w-full" },
                                            "Pin & Schedule Rev #" (latest.revision_number)
                                        )
                                    </form>

                                    <form (publish_attrs) class="space-y-2 border-b border-border pb-4">
                                        <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                        <input type="hidden" name="expected_version" value=(version_str.as_str()) />
                                        <input type="hidden" name="revision_id" value=(latest_rev_id_str.as_str()) />
                                        <input type="hidden" name="note" value="Published immediately from Editorial Desk" />
                                        button(
                                            variant: ButtonVariant::Primary,
                                            size: ButtonSize::Sm,
                                            attrs: attributes! { type="submit" class="w-full" },
                                            "Publish Rev #" (latest.revision_number) " immediately"
                                        )
                                    </form>
                                }

                                if story.scheduled_revision_id.is_some() {
                                    <form (unschedule_attrs) class="border-b border-border pb-4">
                                        <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                        <input type="hidden" name="expected_version" value=(version_str.as_str()) />
                                        <input type="hidden" name="note" value="Schedule cleared by editor" />
                                        button(
                                            variant: ButtonVariant::Outline,
                                            size: ButtonSize::Sm,
                                            attrs: attributes! { type="submit" class="w-full" },
                                            "Clear pinned schedule"
                                        )
                                    </form>
                                }

                                <div class="flex flex-col gap-2">
                                    if story.live_revision_id.is_some() && story.withdrawn_at.is_none() {
                                        <form (feature_attrs)>
                                            <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                            <input type="hidden" name="expected_version" value=(version_str.as_str()) />
                                            <input type="hidden" name="note" value="" />
                                            button(
                                                variant: ButtonVariant::Outline,
                                                size: ButtonSize::Sm,
                                                attrs: attributes! { type="submit" class="w-full" },
                                                (if story.is_featured { "Remove from Cover Story" } else { "Set as Cover Story" })
                                            )
                                        </form>

                                        <form (withdraw_attrs)>
                                            <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                            <input type="hidden" name="expected_version" value=(version_str.as_str()) />
                                            <input type="hidden" name="note" value="Withdrawn from publication" />
                                            button(
                                                variant: ButtonVariant::Destructive,
                                                size: ButtonSize::Sm,
                                                attrs: attributes! { type="submit" class="w-full" },
                                                "Withdraw live story"
                                            )
                                        </form>
                                    }
                                </div>
                            </div>
                        }
                    </aside>
                </div>
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, PageHead::new(edit_page_title), Some(&viewer), flash.message(), content))
    }
    .boxed()
}

pub async fn desk_story_edit_submit(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<StoryEditForm>,
) -> Result<SeeOther> {
    let form = input.into_inner();
    let sections = parse_sections_text(&form.sections_text)?;
    let reading_minutes = estimate_reading_minutes(&sections);
    let sections_json = serde_json::to_string(&sections)?;
    let motif = normalize_motif(&form.cover_motif);

    let mut tx = db.begin().await?;
    let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, AuthorStory, &story)
        .await?;
    let actor_id = proof.user().id;
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }

    let existing_revs = StoryRevision::filter(StoryRevision::fields().story_id().eq(story.id))
        .exec(&mut tx)
        .await?;
    let max_num = existing_revs
        .iter()
        .map(|r| r.revision_number)
        .max()
        .unwrap_or(0);
    let next_num = max_num
        .checked_add(1)
        .ok_or_else(|| cadre::Error::msg("revision number overflow"))?;
    let next_version = story
        .version
        .checked_add(1)
        .ok_or_else(|| cadre::Error::msg("story version overflow"))?;

    // Create a brand new immutable Draft revision.
    let new_rev = StoryRevision::create()
        .story_id(story.id)
        .revision_number(next_num)
        .author_id(actor_id)
        .title(form.title.trim().to_owned())
        .summary(form.summary.trim().to_owned())
        .sections_json(sections_json)
        .reading_minutes(reading_minutes)
        .status(RevisionStatus::Draft)
        .parent_revision_id(story.latest_revision_id)
        .created_at(now)
        .submitted_at(None)
        .approved_at(None)
        .published_at(None)
        .exec(&mut tx)
        .await?;

    // Optimistic version-guarded update of story pointer.
    // Note: live_revision_id and scheduled_revision_id are NEVER modified here!
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .latest_revision_id(Some(new_rev.id))
        .cover_motif(motif)
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(&mut tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    // Edits after submission supersede an unscheduled Submitted revision so new review is required.
    if let Some(prev_id) = story.latest_revision_id
        && Some(prev_id) != story.scheduled_revision_id
        && Some(prev_id) != story.live_revision_id
        && let Some(prev_rev) = existing_revs.iter().find(|r| r.id == prev_id)
        && prev_rev.status == RevisionStatus::Submitted
    {
        StoryRevision::filter(StoryRevision::fields().id().eq(prev_id))
            .update()
            .status(RevisionStatus::Superseded)
            .exec(&mut tx)
            .await?;
    }

    attach_topics_to_revision_in_tx(&mut tx, new_rev.id, &form.topics_csv).await?;

    let note = if form.edit_note.trim().is_empty() {
        format!("Saved draft revision #{next_num}")
    } else {
        form.edit_note.trim().to_owned()
    };
    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(new_rev.id)
        .actor_id(actor_id)
        .action(ReviewAction::Edited)
        .note(note)
        .created_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.desk_story_edit.url(slug)?,
        FlashPayload::message(format!(
            "Saved immutable draft revision #{next_num}. Submit it when ready for review."
        )),
    )
    .await
}

pub fn desk_story_history(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
) -> BoxView<'_> {
    view! {
        let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
            .first()
            .exec(&mut db)
            .await?
            .ok_or_else(not_found)?;
        let _proof = auth.authorize_read(cx, ViewStoryDesk, &story)?;
        let viewer = require_viewer(cx, &auth)?;
        let flash = cx.flash();

        let revisions: Vec<StoryRevision> = {
            let mut list = StoryRevision::filter(StoryRevision::fields().story_id().eq(story.id))
                .exec(&mut db)
                .await?;
            list.sort_by_key(|a| std::cmp::Reverse(a.revision_number));
            list
        };

        let events: Vec<ReviewEvent> = {
            let mut list = ReviewEvent::filter(ReviewEvent::fields().story_id().eq(story.id))
                .exec(&mut db)
                .await?;
            list.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
            list
        };

        let users = User::all().exec(&mut db).await?;
        let user_map: HashMap<UserId, User> = users.into_iter().map(|u| (u.id, u)).collect();
        let rev_num_map: HashMap<RevisionId, i64> =
            revisions.iter().map(|r| (r.id, r.revision_number)).collect();

        let edit_href = routes.desk_story_edit.url(story.slug.clone())?;
        let history_page_title = format!("History: {}", story.slug);

        let content = view! {
            <div class="space-y-10">
                <div class="border-b border-border pb-4 flex flex-wrap items-end justify-between gap-4">
                    <div>
                        <a href=(edit_href.clone()) class="font-mono text-xs uppercase tracking-wider text-muted-foreground hover:text-primary">
                            "← Back to Story Editor"
                        </a>
                        <h1 class="mt-2 font-serif text-3xl font-bold text-foreground">
                            "Revision History · /" (story.slug.as_str())
                        </h1>
                    </div>
                    <a href=(edit_href) class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))>
                        "Edit story"
                    </a>
                </div>

                <section aria-labelledby="revisions-list-heading" class="space-y-4">
                    <h2 id="revisions-list-heading" class="font-serif text-2xl font-bold text-foreground">
                        "Immutable Revisions (" (revisions.len()) ")"
                    </h2>
                    <div class="divide-y divide-border border border-border bg-card">
                        for rev in &revisions {
                            let author = user_map
                                .get(&rev.author_id)
                                .map_or("Staff", |u| u.name.as_str());
                            let is_live = story.live_revision_id == Some(rev.id) && story.withdrawn_at.is_none();
                            let is_scheduled = story.scheduled_revision_id == Some(rev.id);
                            let created_label = format_timestamp_in_zone(rev.created_at, Some("UTC"));
                            let section_count = rev.sections().len();

                            <div class="p-5 space-y-2">
                                <div class="flex flex-wrap items-center justify-between gap-2">
                                    <div class="flex flex-wrap items-center gap-2">
                                        <span class="font-mono text-sm font-bold text-foreground">
                                            "Rev #" (rev.revision_number)
                                        </span>
                                        (revision_status_badge(cx, rev.status))
                                        if is_live {
                                            <span class="rounded bg-primary px-2 py-0.5 font-mono text-[11px] uppercase text-primary-foreground">
                                                "LIVE"
                                            </span>
                                        }
                                        if is_scheduled {
                                            <span class="rounded border border-primary/50 bg-accent px-2 py-0.5 font-mono text-[11px] uppercase text-foreground">
                                                "PINNED SCHEDULE"
                                            </span>
                                        }
                                    </div>
                                    <span class="font-mono text-xs text-muted-foreground">
                                        (created_label)
                                    </span>
                                </div>
                                <h3 class="font-serif text-lg font-bold text-foreground">(rev.title.as_str())</h3>
                                <p class="text-sm text-muted-foreground">(rev.summary.as_str())</p>
                                <p class="font-mono text-xs text-muted-foreground">
                                    "Saved by " (author) " · " (section_count) " section(s) · " (rev.reading_minutes) " min read"
                                </p>
                            </div>
                        }
                    </div>
                </section>

                <section aria-labelledby="events-list-heading" class="space-y-4">
                    <h2 id="events-list-heading" class="font-serif text-2xl font-bold text-foreground">
                        "Review & Publication Audit Log"
                    </h2>
                    <ol class="divide-y divide-border border border-border bg-card">
                        for ev in &events {
                            let actor = user_map
                                .get(&ev.actor_id)
                                .map_or("System", |u| u.name.as_str());
                            let rev_num = rev_num_map.get(&ev.revision_id).copied().unwrap_or(0);
                            let ts_label = format_timestamp_in_zone(ev.created_at, Some("UTC"));

                            <li class="p-4 flex flex-wrap items-baseline justify-between gap-3 text-sm">
                                <div>
                                    <span class="font-semibold text-foreground">(ev.action.label())</span>
                                    <span class="ml-2 font-mono text-xs text-muted-foreground">"Rev #" (rev_num)</span>
                                    <span class="ml-2 text-xs text-muted-foreground">"by " (actor)</span>
                                    if !ev.note.is_empty() {
                                        <p class="mt-1 text-xs text-muted-foreground">(ev.note.as_str())</p>
                                    }
                                </div>
                                <span class="font-mono text-xs text-muted-foreground whitespace-nowrap">
                                    (ts_label)
                                </span>
                            </li>
                        }
                    </ol>
                </section>
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, PageHead::new(history_page_title), Some(&viewer), flash.message(), content))
    }
    .boxed()
}

pub async fn desk_story_submit(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<RevisionActionForm>,
) -> Result<SeeOther> {
    let form = input.into_inner();
    let rev_id = RevisionId::try_from(form.revision_id)?;

    let mut tx = db.begin().await?;
    let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, AuthorStory, &story)
        .await?;
    let actor_id = proof.user().id;
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }
    let rev = StoryRevision::filter(StoryRevision::fields().id().eq(rev_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    if rev.story_id != story.id {
        return Err(not_found().into());
    }
    if !matches!(
        rev.status,
        RevisionStatus::Draft | RevisionStatus::ChangesRequested
    ) {
        return Err(GazetteError::InvalidTransition(format!(
            "Revision #{} cannot be submitted from state {}.",
            rev.revision_number,
            rev.status.label()
        ))
        .into());
    }

    let next_version = story.version + 1;
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(&mut tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    StoryRevision::filter(StoryRevision::fields().id().eq(rev.id))
        .update()
        .status(RevisionStatus::Submitted)
        .submitted_at(Some(now))
        .exec(&mut tx)
        .await?;

    let note = if form.note.trim().is_empty() {
        format!(
            "Submitted revision #{} for editorial review",
            rev.revision_number
        )
    } else {
        form.note.trim().to_owned()
    };
    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(rev.id)
        .actor_id(actor_id)
        .action(ReviewAction::Submitted)
        .note(note)
        .created_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.desk_story_edit.url(slug)?,
        FlashPayload::message(format!(
            "Revision #{} submitted for review.",
            rev.revision_number
        )),
    )
    .await
}

pub async fn desk_story_request_changes(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<RequestChangesForm>,
) -> Result<SeeOther> {
    let form = input.into_inner();
    let rev_id = RevisionId::try_from(form.revision_id)?;

    let mut tx = db.begin().await?;
    let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, ReviewStory, &story)
        .await?;
    let editor_id = proof.user().id;
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }
    let rev = StoryRevision::filter(StoryRevision::fields().id().eq(rev_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    if rev.story_id != story.id {
        return Err(not_found().into());
    }
    if rev.status != RevisionStatus::Submitted {
        return Err(GazetteError::InvalidTransition(format!(
            "Revision #{} is {}, not awaiting review.",
            rev.revision_number,
            rev.status.label()
        ))
        .into());
    }

    let next_version = story.version + 1;
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(&mut tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    StoryRevision::filter(StoryRevision::fields().id().eq(rev.id))
        .update()
        .status(RevisionStatus::ChangesRequested)
        .exec(&mut tx)
        .await?;

    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(rev.id)
        .actor_id(editor_id)
        .action(ReviewAction::ChangesRequested)
        .note(form.feedback.trim().to_owned())
        .created_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.desk_story_edit.url(slug)?,
        FlashPayload::message(format!(
            "Changes requested on revision #{}. Feedback recorded.",
            rev.revision_number
        )),
    )
    .await
}

pub async fn desk_story_approve(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<RevisionActionForm>,
) -> Result<SeeOther> {
    let form = input.into_inner();
    let rev_id = RevisionId::try_from(form.revision_id)?;

    let mut tx = db.begin().await?;
    let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, ReviewStory, &story)
        .await?;
    let editor_id = proof.user().id;
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }
    let rev = StoryRevision::filter(StoryRevision::fields().id().eq(rev_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    if rev.story_id != story.id {
        return Err(not_found().into());
    }
    if rev.status != RevisionStatus::Submitted {
        return Err(GazetteError::InvalidTransition(format!(
            "Only a Submitted revision can be approved (Rev #{} is {}).",
            rev.revision_number,
            rev.status.label()
        ))
        .into());
    }

    let next_version = story.version + 1;
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(&mut tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    StoryRevision::filter(StoryRevision::fields().id().eq(rev.id))
        .update()
        .status(RevisionStatus::Approved)
        .approved_at(Some(now))
        .exec(&mut tx)
        .await?;

    let note = if form.note.trim().is_empty() {
        format!("Approved revision #{}", rev.revision_number)
    } else {
        form.note.trim().to_owned()
    };
    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(rev.id)
        .actor_id(editor_id)
        .action(ReviewAction::Approved)
        .note(note)
        .created_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.desk_story_edit.url(slug)?,
        FlashPayload::message(format!(
            "Revision #{} approved. You may now schedule or publish it.",
            rev.revision_number
        )),
    )
    .await
}

pub async fn desk_story_schedule(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<ScheduleStoryForm>,
) -> Result<SeeOther> {
    let form = input.into_inner();
    let rev_id = RevisionId::try_from(form.revision_id)?;

    let mut tx = db.begin().await?;
    let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, ReviewStory, &story)
        .await?;
    let editor_id = proof.user().id;
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }

    let (scheduled_utc, zone) = parse_schedule_instant(&form.scheduled_local, &form.timezone, now)?;

    let rev = StoryRevision::filter(StoryRevision::fields().id().eq(rev_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    if rev.story_id != story.id {
        return Err(not_found().into());
    }
    if rev.status != RevisionStatus::Approved {
        return Err(GazetteError::InvalidTransition(format!(
            "Approve revision #{} before scheduling it (current state: {}).",
            rev.revision_number,
            rev.status.label()
        ))
        .into());
    }

    let previous_sched = story.scheduled_revision_id;
    let next_version = story.version + 1;
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .scheduled_revision_id(Some(rev.id))
        .scheduled_for(Some(scheduled_utc))
        .scheduled_zone(Some(zone.clone()))
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(&mut tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    if let Some(prev_rev_id) = previous_sched
        && prev_rev_id != rev.id
    {
        ReviewEvent::create()
            .story_id(story.id)
            .revision_id(prev_rev_id)
            .actor_id(editor_id)
            .action(ReviewAction::ScheduleSuperseded)
            .note(format!(
                "Superseded by scheduled revision #{}",
                rev.revision_number
            ))
            .created_at(now)
            .exec(&mut tx)
            .await?;
    }

    let when_label = format_timestamp_in_zone(scheduled_utc, Some(&zone));
    let note = if form.note.trim().is_empty() {
        format!("Pinned revision #{} for {when_label}", rev.revision_number)
    } else {
        format!("{} ({when_label})", form.note.trim())
    };
    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(rev.id)
        .actor_id(editor_id)
        .action(ReviewAction::Scheduled)
        .note(note)
        .created_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.desk_story_edit.url(slug)?,
        FlashPayload::message(format!(
            "Revision #{} pinned and scheduled for {when_label}.",
            rev.revision_number
        )),
    )
    .await
}

pub async fn desk_story_unschedule(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<StoryVersionForm>,
) -> Result<SeeOther> {
    let form = input.into_inner();

    let mut tx = db.begin().await?;
    let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, ReviewStory, &story)
        .await?;
    let editor_id = proof.user().id;
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }
    let Some(sched_rev_id) = story.scheduled_revision_id else {
        return Err(
            GazetteError::InvalidTransition("Story has no scheduled revision.".into()).into(),
        );
    };

    let next_version = story.version + 1;
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .scheduled_revision_id(None)
        .scheduled_for(None)
        .scheduled_zone(None)
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(&mut tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(sched_rev_id)
        .actor_id(editor_id)
        .action(ReviewAction::ScheduleSuperseded)
        .note(if form.note.trim().is_empty() {
            "Cleared scheduled publication".to_owned()
        } else {
            form.note.trim().to_owned()
        })
        .created_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.desk_story_edit.url(slug)?,
        FlashPayload::message("Pinned schedule cleared."),
    )
    .await
}

pub async fn desk_story_publish_now(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth, fanout): (Db, Auth<GazetteAuth>, Job<FanoutStoryIssue>),
    ValidatedForm(input): ValidatedForm<RevisionActionForm>,
) -> Result<SeeOther> {
    let form = input.into_inner();
    let rev_id = RevisionId::try_from(form.revision_id)?;

    let mut tx = db.begin().await?;
    let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, ReviewStory, &story)
        .await?;
    let editor_id = proof.user().id;

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }

    let rev = StoryRevision::filter(StoryRevision::fields().id().eq(rev_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    if rev.story_id != story.id {
        return Err(not_found().into());
    }
    if !matches!(
        rev.status,
        RevisionStatus::Approved | RevisionStatus::Submitted
    ) {
        return Err(GazetteError::InvalidTransition(format!(
            "Revision #{} must be Submitted or Approved before publishing (current state: {}).",
            rev.revision_number,
            rev.status.label()
        ))
        .into());
    }

    let note = if form.note.trim().is_empty() {
        format!("Published revision #{} immediately", rev.revision_number)
    } else {
        form.note.trim().to_owned()
    };
    let is_first =
        publish_revision_in_tx(&mut tx, &story, &rev, editor_id, false, note, &fanout).await?;

    tx.commit().await?;

    let msg = if is_first {
        format!(
            "Revision #{} published. Newsletter issue dispatch queued for confirmed subscribers.",
            rev.revision_number
        )
    } else {
        format!(
            "Corrected edition (revision #{}) published. Newsletter delivery skipped for correction.",
            rev.revision_number
        )
    };
    Flash::put_redirect(
        cx,
        routes.desk_story_edit.url(slug)?,
        FlashPayload::message(msg),
    )
    .await
}

pub async fn desk_story_withdraw(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<StoryVersionForm>,
) -> Result<SeeOther> {
    let form = input.into_inner();

    let mut tx = db.begin().await?;
    let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, ReviewStory, &story)
        .await?;
    let editor_id = proof.user().id;
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }
    let Some(live_rev_id) = story.live_revision_id else {
        return Err(GazetteError::InvalidTransition("Story is not currently live.".into()).into());
    };

    let next_version = story.version + 1;
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .live_revision_id(None)
        .withdrawn_at(Some(now))
        .is_featured(false)
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(&mut tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(live_rev_id)
        .actor_id(editor_id)
        .action(ReviewAction::Withdrawn)
        .note(if form.note.trim().is_empty() {
            "Withdrawn from public circulation".to_owned()
        } else {
            form.note.trim().to_owned()
        })
        .created_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.desk_story_edit.url(slug)?,
        FlashPayload::message("Story withdrawn from public reading, search, and RSS."),
    )
    .await
}

pub async fn desk_story_toggle_feature(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<StoryVersionForm>,
) -> Result<SeeOther> {
    let form = input.into_inner();
    let mut tx = db.begin().await?;
    let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, ReviewStory, &story)
        .await?;
    let editor_id = proof.user().id;
    let now = tx.now_utc();

    if story.version != form.expected_version {
        return Err(GazetteError::VersionConflict.into());
    }
    let Some(live_rev_id) = story.live_revision_id else {
        return Err(
            GazetteError::InvalidTransition("Only a live story can be featured.".into()).into(),
        );
    };

    let next_featured = !story.is_featured;
    if next_featured {
        // Clear previous featured story so one clear cover story leads the front page.
        Story::filter(Story::fields().is_featured().eq(true))
            .update()
            .is_featured(false)
            .exec(&mut tx)
            .await?;
    }

    let next_version = story.version + 1;
    let fields = Story::fields();
    let update = Story::filter(fields.id().eq(story.id))
        .filter(fields.version().eq(form.expected_version))
        .update()
        .is_featured(next_featured)
        .version(next_version)
        .updated_at(now);
    if !cadre::update_one(&mut tx, update).await? {
        return Err(GazetteError::VersionConflict.into());
    }

    ReviewEvent::create()
        .story_id(story.id)
        .revision_id(live_rev_id)
        .actor_id(editor_id)
        .action(if next_featured {
            ReviewAction::Featured
        } else {
            ReviewAction::Unfeatured
        })
        .note(if next_featured {
            "Promoted to front-page cover story".to_owned()
        } else {
            "Removed from cover story slot".to_owned()
        })
        .created_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.desk_story_edit.url(slug)?,
        FlashPayload::message(if next_featured {
            "Story set as the Front Page cover story."
        } else {
            "Story removed from cover slot."
        }),
    )
    .await
}

pub async fn desk_preview_create(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<CreatePreviewForm>,
) -> Result<SeeOther> {
    let rev_id = RevisionId::try_from(input.into_inner().revision_id)?;
    let raw_token = generate_secret_token()?;
    let token_hash = hash_token(&raw_token);
    let token_prefix: String = raw_token.chars().take(10).collect();

    let mut tx = db.begin().await?;
    let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, AuthorStory, &story)
        .await?;
    let actor_id = proof.user().id;
    let now = tx.now_utc();

    let rev = StoryRevision::filter(StoryRevision::fields().id().eq(rev_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    if rev.story_id != story.id {
        return Err(not_found().into());
    }

    let expires_at = now.checked_add(SignedDuration::from_hours(24))?;
    PreviewLink::create()
        .story_id(story.id)
        .revision_id(rev.id)
        .token_hash(token_hash)
        .token_prefix(token_prefix)
        .created_by(actor_id)
        .expires_at(expires_at)
        .revoked_at(None)
        .created_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit().await?;

    let preview_url = routes.preview.url(raw_token)?;
    Flash::put_redirect(
        cx,
        routes.desk_story_edit.url(slug)?,
        FlashPayload::message(format!(
            "Private 24h preview created for Rev #{}: {}",
            rev.revision_number,
            preview_url.as_str()
        )),
    )
    .await
}

pub async fn desk_preview_revoke(
    cx: &Cx,
    preview_id: PreviewLinkId,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let preview = PreviewLink::filter(PreviewLink::fields().id().eq(preview_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let _proof = auth
        .authorize_in_tx(cx, &mut tx, RevokePreview, &preview)
        .await?;
    let now = tx.now_utc();
    let story = Story::filter(Story::fields().id().eq(preview.story_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;

    PreviewLink::filter(PreviewLink::fields().id().eq(preview.id))
        .update()
        .revoked_at(Some(now))
        .exec(&mut tx)
        .await?;

    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.desk_story_edit.url(story.slug)?,
        FlashPayload::message("Preview link revoked."),
    )
    .await
}

pub fn desk_collections_page(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
) -> BoxView<'_> {
    view! {
        let _proof = auth.authorize_read(cx, ViewEditorialAdmin, &EditorialDesk)?;
        let viewer = require_viewer(cx, &auth)?;
        let flash = cx.flash();

        let collections: Vec<Collection> = {
            let mut list = Collection::all().exec(&mut db).await?;
            list.sort_by(|a, b| a.title.cmp(&b.title));
            list
        };
        let items = CollectionItem::all().exec(&mut db).await?;
        let stories = Story::all().exec(&mut db).await?;
        let revisions = StoryRevision::all().exec(&mut db).await?;
        let rev_map: HashMap<RevisionId, StoryRevision> =
            revisions.into_iter().map(|r| (r.id, r)).collect();
        let story_map: HashMap<StoryId, Story> = stories.iter().cloned().map(|s| (s.id, s)).collect();

        let published_stories: Vec<&Story> = stories
            .iter()
            .filter(|s| s.live_revision_id.is_some() && s.withdrawn_at.is_none())
            .collect();

        let create_attrs = routes.desk_collection_create.url_static().form_attrs();

        let routes_ref = &routes;
        let viewer_ref = &viewer;
        let content = view! {
            <div class="space-y-10">
                <div class="border-b border-border pb-4 flex items-end justify-between">
                    <div>
                        <a href=(routes_ref.desk.url_static()) class="font-mono text-xs uppercase tracking-wider text-muted-foreground hover:text-primary">
                            "← Editorial Desk"
                        </a>
                        <h1 class="mt-2 font-serif text-3xl font-bold text-foreground">"Collections Management"</h1>
                    </div>
                </div>

                <div class="border border-border bg-card p-6 space-y-4">
                    <h2 class="font-serif text-xl font-bold text-foreground">"Create Collection"</h2>
                    <form (create_attrs) class="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                        <div>
                            <label for="col-title" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">"Title"</label>
                            <input id="col-title" name=(CollectionCreateForm::TITLE) required=(true) class="w-full h-9 rounded border border-border bg-background px-3 text-sm" />
                        </div>
                        <div>
                            <label for="col-slug" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">"Slug (optional)"</label>
                            <input id="col-slug" name=(CollectionCreateForm::SLUG) class="w-full h-9 rounded border border-border bg-background px-3 font-mono text-sm" />
                        </div>
                        <div class="sm:col-span-2">
                            <label for="col-desc" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">"Description"</label>
                            <textarea id="col-desc" name=(CollectionCreateForm::DESCRIPTION) rows="2" required=(true) class="w-full rounded border border-border bg-background p-2 text-sm"></textarea>
                        </div>
                        <div class="sm:col-span-2 flex items-center justify-between">
                            <label class="flex items-center gap-2 text-sm text-muted-foreground">
                                <input type="checkbox" name="is_featured" value="true" />
                                "Feature on Front Page"
                            </label>
                            button(
                                variant: ButtonVariant::Primary,
                                size: ButtonSize::Sm,
                                attrs: attributes! { type="submit" },
                                "Create collection"
                            )
                        </div>
                    </form>
                </div>

                <div class="space-y-6">
                    for col in &collections {
                        let col_href = routes_ref.collection.url(col.slug.clone())?;
                        let add_attrs = routes_ref.desk_collection_add_item.url(col.slug.clone())?.form_attrs();
                        let col_items: Vec<&CollectionItem> = {
                            let mut list: Vec<&CollectionItem> = items
                                .iter()
                                .filter(|i| i.collection_id == col.id)
                                .collect();
                            list.sort_by_key(|i| (i.position, i.id));
                            list
                        };

                        <section class="border border-border bg-card p-6 space-y-4">
                            <div class="flex flex-wrap items-baseline justify-between gap-2">
                                <div>
                                    <h3 class="font-serif text-2xl font-bold text-foreground">
                                        <a href=(col_href) class="hover:text-primary">(col.title.as_str())</a>
                                    </h3>
                                    <p class="text-sm text-muted-foreground">(col.description.as_str())</p>
                                </div>
                                <span class="font-mono text-xs text-muted-foreground">"/collections/" (col.slug.as_str())</span>
                            </div>

                            if !col_items.is_empty() {
                                <ol class="divide-y divide-border border-t border-b border-border">
                                    for ci in &col_items {
                                        let story = story_map.get(&ci.story_id);
                                        let title = story
                                            .and_then(|s| s.live_revision_id.or(s.latest_revision_id))
                                            .and_then(|rid| rev_map.get(&rid))
                                            .map_or("Story", |r| r.title.as_str());
                                        let remove_attrs = routes_ref
                                            .desk_collection_remove_item
                                            .url((col.slug.clone(), ci.story_id))?
                                            .form_attrs();
                                        <li class="py-2.5 flex items-center justify-between gap-3 text-sm">
                                            <span>
                                                <span class="font-mono text-xs text-muted-foreground mr-2">"#" (ci.position)</span>
                                                <span class="font-serif font-medium">(title)</span>
                                            </span>
                                            <form (remove_attrs)>
                                                <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                                <button type="submit" class="text-xs text-destructive hover:underline cursor-pointer">
                                                    "Remove"
                                                </button>
                                            </form>
                                        </li>
                                    }
                                </ol>
                            }

                            if !published_stories.is_empty() {
                                <form (add_attrs) class="flex flex-wrap items-end gap-3 pt-2">
                                    <input type="hidden" name="_csrf" value=(viewer_ref.csrf_token.as_str()) />
                                    <div class="flex-1 min-w-[200px]">
                                        <label class="block text-xs text-muted-foreground mb-1">"Add published story"</label>
                                        <select name="story_id" class="w-full h-8 rounded border border-border bg-background px-2 text-xs">
                                            for st in &published_stories {
                                                let t = st
                                                    .live_revision_id
                                                    .and_then(|rid| rev_map.get(&rid))
                                                    .map_or(st.slug.as_str(), |r| r.title.as_str());
                                                <option value=(st.id.to_string())>(t)</option>
                                            }
                                        </select>
                                    </div>
                                    <div class="w-24">
                                        <label class="block text-xs text-muted-foreground mb-1">"Position"</label>
                                        <input type="number" name="position" min="1" value=((col_items.len() + 1).to_string()) class="w-full h-8 rounded border border-border bg-background px-2 text-xs font-mono" />
                                    </div>
                                    button(
                                        variant: ButtonVariant::Outline,
                                        size: ButtonSize::Sm,
                                        attrs: attributes! { type="submit" },
                                        "Add story"
                                    )
                                </form>
                            }
                        </section>
                    }
                </div>
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, PageHead::new("Collections · Desk"), Some(&viewer), flash.message(), content))
    }
    .boxed()
}

pub async fn desk_collection_create(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<CollectionCreateForm>,
) -> Result<SeeOther> {
    let form = input.into_inner();
    let slug = if form.slug.trim().is_empty() {
        slugify(&form.title)
    } else {
        form.slug.trim().to_ascii_lowercase()
    };
    if !is_valid_slug(&slug) {
        return Err(GazetteError::InvalidSlug.into());
    }

    let mut tx = db.begin().await?;
    let _proof = auth
        .authorize_in_tx(cx, &mut tx, ManageEditorial, &EditorialDesk)
        .await?;
    let now = tx.now_utc();

    match Collection::create()
        .slug(slug)
        .title(form.title.trim().to_owned())
        .description(form.description.trim().to_owned())
        .is_featured(form.is_featured)
        .created_at(now)
        .updated_at(now)
        .exec(&mut tx)
        .await
    {
        Ok(_) => {}
        Err(err) if err.is_unique_violation() => {
            return Err(GazetteError::CollectionSlugTaken.into());
        }
        Err(err) => return Err(err.into()),
    }
    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.desk_collections.url_static(),
        FlashPayload::message("Collection created."),
    )
    .await
}

pub async fn desk_collection_add_item(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<CollectionAddItemForm>,
) -> Result<SeeOther> {
    let form = input.into_inner();
    let story_id = StoryId::try_from(form.story_id)?;

    let mut tx = db.begin().await?;
    let _proof = auth
        .authorize_in_tx(cx, &mut tx, ManageEditorial, &EditorialDesk)
        .await?;
    let col = Collection::filter(Collection::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let _story = Story::filter(Story::fields().id().eq(story_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;

    let existing = CollectionItem::filter(CollectionItem::fields().collection_id().eq(col.id))
        .filter(CollectionItem::fields().story_id().eq(story_id))
        .first()
        .exec(&mut tx)
        .await?;
    if let Some(item) = existing {
        CollectionItem::filter(CollectionItem::fields().id().eq(item.id))
            .update()
            .position(form.position)
            .exec(&mut tx)
            .await?;
    } else {
        CollectionItem::create()
            .collection_id(col.id)
            .story_id(story_id)
            .position(form.position)
            .exec(&mut tx)
            .await?;
    }

    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.desk_collections.url_static(),
        FlashPayload::message("Collection updated."),
    )
    .await
}

pub async fn desk_collection_remove_item(
    cx: &Cx,
    (slug, story_id): (String, StoryId),
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let _proof = auth
        .authorize_in_tx(cx, &mut tx, ManageEditorial, &EditorialDesk)
        .await?;
    let col = Collection::filter(Collection::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;

    CollectionItem::filter(CollectionItem::fields().collection_id().eq(col.id))
        .filter(CollectionItem::fields().story_id().eq(story_id))
        .delete()
        .exec(&mut tx)
        .await?;
    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.desk_collections.url_static(),
        FlashPayload::message("Story removed from collection."),
    )
    .await
}

pub fn desk_outbox_page(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
) -> BoxView<'_> {
    view! {
        let _proof = auth.authorize_read(cx, ViewEditorialAdmin, &EditorialDesk)?;
        let viewer = require_viewer(cx, &auth)?;
        let flash = cx.flash();

        let mails: Vec<OutboxMail> = {
            let mut list = OutboxMail::all().exec(&mut db).await?;
            list.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
            list
        };

        let subscribers: Vec<Subscriber> = {
            let mut list = Subscriber::all().exec(&mut db).await?;
            list.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
            list
        };
        let confirmed_count = subscribers.iter().filter(|s| s.status == SubscriberStatus::Confirmed).count();
        let pending_count = subscribers.iter().filter(|s| s.status == SubscriberStatus::Pending).count();
        let unsub_count = subscribers.iter().filter(|s| s.status == SubscriberStatus::Unsubscribed).count();

        let routes_ref = &routes;
        let content = view! {
            <div class="space-y-10">
                <div class="border-b border-border pb-4 flex flex-wrap items-end justify-between gap-4">
                    <div>
                        <a href=(routes_ref.desk.url_static()) class="font-mono text-xs uppercase tracking-wider text-muted-foreground hover:text-primary">
                            "← Editorial Desk"
                        </a>
                        <h1 class="mt-2 font-serif text-3xl font-bold text-foreground">"Local Newsletter Outbox"</h1>
                        <p class="mt-1 text-sm text-muted-foreground">
                            "Inspectable local delivery log with stable operation ID deduplication. No external mail providers are called."
                        </p>
                    </div>
                    <div class="flex gap-4 font-mono text-xs text-muted-foreground">
                        <span>(confirmed_count) " confirmed"</span>
                        <span>(pending_count) " pending"</span>
                        <span>(unsub_count) " unsubscribed"</span>
                    </div>
                </div>

                <section aria-labelledby="outbox-messages-heading" class="space-y-4">
                    <h2 id="outbox-messages-heading" class="font-serif text-2xl font-bold text-foreground">
                        "Delivered Messages (" (mails.len()) ")"
                    </h2>
                    if mails.is_empty() {
                        (empty_state(
                            cx,
                            "No local messages delivered yet",
                            "Confirmation notes and first-publish story dispatches will appear here once processed by the worker.",
                            None,
                        ))
                    } else {
                        <div class="space-y-4">
                            for mail in &mails {
                                let ts_label = format_timestamp_in_zone(mail.created_at, Some("UTC"));
                                <article class="border border-border bg-card p-5 space-y-2">
                                    <div class="flex flex-wrap items-center justify-between gap-2 text-xs font-mono text-muted-foreground">
                                        <span>
                                            <strong class="text-primary uppercase">(mail.kind.label())</strong>
                                            " · To: " <span class="text-foreground">(mail.recipient_email.as_str())</span>
                                        </span>
                                        <span>"op=" (mail.operation_id.as_str()) " · " (ts_label)</span>
                                    </div>
                                    <h3 class="font-serif text-lg font-bold text-foreground">(mail.subject.as_str())</h3>
                                    <pre class="whitespace-pre-wrap rounded border border-border/70 bg-background p-3 font-mono text-xs text-foreground/90">
                                        (mail.body_text.as_str())
                                    </pre>
                                </article>
                            }
                        </div>
                    }
                </section>

                <section aria-labelledby="subscribers-heading" class="space-y-4">
                    <h2 id="subscribers-heading" class="font-serif text-2xl font-bold text-foreground">
                        "Subscribers (" (subscribers.len()) ")"
                    </h2>
                    <div class="overflow-x-auto border border-border bg-card">
                        <table class="w-full text-left text-sm">
                            <thead class="border-b border-border bg-accent/60 font-mono text-[11px] uppercase tracking-wider text-muted-foreground">
                                <tr>
                                    <th class="px-4 py-2.5">"Email"</th>
                                    <th class="px-4 py-2.5">"Status"</th>
                                    <th class="px-4 py-2.5">"Updated (UTC)"</th>
                                </tr>
                            </thead>
                            <tbody class="divide-y divide-border">
                                for sub in &subscribers {
                                    <tr>
                                        <td class="px-4 py-2.5 font-mono text-xs">(sub.email.as_str())</td>
                                        <td class="px-4 py-2.5 font-mono text-xs">(sub.status.label())</td>
                                        <td class="px-4 py-2.5 font-mono text-xs text-muted-foreground">
                                            (format_timestamp_in_zone(sub.updated_at, Some("UTC")))
                                        </td>
                                    </tr>
                                }
                            </tbody>
                        </table>
                    </div>
                </section>
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, PageHead::new("Mail Outbox · Desk"), Some(&viewer), flash.message(), content))
    }
    .boxed()
}
