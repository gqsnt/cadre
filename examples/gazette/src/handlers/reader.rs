//! Authenticated reader handlers: /saved bookmarks, comments, retract, report, and editor moderation.

use std::collections::HashSet;

use cadre::{FlashPayload, data::ToastyErrorExt, prelude::*};
use topcoat::{
    router::error::{SeeOther, not_found},
    view::{BoxView, ViewExt, view},
};

use crate::{
    auth::{GazetteAuth, ModerateComment, PostComment, ReportComment, RetractComment, SaveStory},
    editorial::load_published_stories,
    handlers::{CommentForm, ModerateCommentForm, ReportCommentForm, require_viewer},
    models::{Bookmark, Comment, CommentId, CommentStatus, Story},
    routes::AppRoutes,
    views::{PageHead, empty_state, page_shell, story_card},
};

pub fn saved_stories(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
) -> BoxView<'_> {
    view! {
        let viewer = require_viewer(cx, &auth)?;
        let flash = cx.flash();
        let bookmarks = Bookmark::filter(Bookmark::fields().user_id().eq(viewer.user.id))
            .exec(&mut db)
            .await?;
        let saved_ids: HashSet<_> = bookmarks.into_iter().map(|b| b.story_id).collect();
        let published = load_published_stories(&mut db).await?;
        let saved: Vec<_> = published
            .into_iter()
            .filter(|p| saved_ids.contains(&p.story.id))
            .collect();

        let routes_ref = &routes;
        let content = view! {
            <div class="space-y-8">
                <div class="border-b border-border pb-4 flex flex-wrap items-end justify-between gap-4">
                    <div>
                        <p class="font-mono text-xs uppercase tracking-widest text-primary">"Reading List"</p>
                        <h1 class="mt-1 font-serif text-3xl font-bold text-foreground">"Saved Stories"</h1>
                    </div>
                    <p class="font-mono text-xs text-muted-foreground">
                        (saved.len()) " saved"
                    </p>
                </div>

                if saved.is_empty() {
                    (empty_state(
                        cx,
                        "No saved stories yet",
                        "Bookmark any published story while reading to keep it in your personal archive.",
                        Some(("Browse the Front Page", routes_ref.home.url_static())),
                    ))
                } else {
                    <div class="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-6">
                        for item in &saved {
                            (story_card(cx, routes_ref, item))
                        }
                    </div>
                }
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, PageHead::new("Saved Stories"), Some(&viewer), flash.message(), content))
    }
    .boxed()
}

pub async fn story_save(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
) -> Result<SeeOther> {
    cx.execute(save, auth, &mut db, slug.clone(), ()).await?;

    Flash::put_redirect(
        cx,
        routes.story.url(slug)?,
        FlashPayload::message("Saved to your reading list."),
    )
    .await
}

async fn save(proof: Proof<'_, '_, SaveStory>, (): ()) -> Result<()> {
    let (tx, story, actor) = proof.into_parts();
    let user_id = actor.id;
    let now = tx.now_utc();

    let exists = Bookmark::filter(Bookmark::fields().user_id().eq(user_id))
        .filter(Bookmark::fields().story_id().eq(story.id))
        .first()
        .exec(tx)
        .await?
        .is_some();
    if !exists {
        match Bookmark::create()
            .user_id(user_id)
            .story_id(story.id)
            .created_at(now)
            .exec(tx)
            .await
        {
            Ok(_) => {}
            Err(err) if err.is_unique_violation() => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

pub async fn story_unsave(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
) -> Result<SeeOther> {
    cx.execute(unsave, auth, &mut db, slug.clone(), ()).await?;

    Flash::put_redirect(
        cx,
        routes.story.url(slug)?,
        FlashPayload::message("Removed from your reading list."),
    )
    .await
}

async fn unsave(proof: Proof<'_, '_, SaveStory>, (): ()) -> Result<()> {
    let (tx, story, actor) = proof.into_parts();
    let user_id = actor.id;

    Bookmark::filter(Bookmark::fields().user_id().eq(user_id))
        .filter(Bookmark::fields().story_id().eq(story.id))
        .delete()
        .exec(tx)
        .await?;
    Ok(())
}

pub async fn comment_create(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    form: cadre::forms::FlashForm<CommentForm>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(input) => input,
        Err(invalid) => return Flash::redirect_invalid(cx, routes.story.url(slug)?, invalid).await,
    };
    let body = input.into_inner().body.trim().to_owned();
    cx.execute(post, auth, &mut db, slug.clone(), body).await?;

    Flash::put_redirect(
        cx,
        routes.story.url(slug)?,
        FlashPayload::message("Comment posted."),
    )
    .await
}

async fn post(proof: Proof<'_, '_, PostComment>, body: String) -> Result<()> {
    let (tx, story, actor) = proof.into_parts();
    let now = tx.now_utc();

    Comment::create()
        .story_id(story.id)
        .author_id(actor.id)
        .body(body)
        .status(CommentStatus::Visible)
        .reported_count(0)
        .last_report_reason(None)
        .moderated_by(None)
        .moderation_note(None)
        .created_at(now)
        .updated_at(now)
        .exec(tx)
        .await?;
    Ok(())
}

pub async fn comment_retract(
    cx: &Cx,
    comment_id: CommentId,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
) -> Result<SeeOther> {
    let slug = cx.execute(retract, auth, &mut db, comment_id, ()).await?;

    Flash::put_redirect(
        cx,
        routes.story.url(slug)?,
        FlashPayload::message("Your comment was retracted."),
    )
    .await
}

async fn retract(proof: Proof<'_, '_, RetractComment>, (): ()) -> Result<String> {
    let (tx, comment, _) = proof.into_parts();
    let now = tx.now_utc();
    let story = Story::filter(Story::fields().id().eq(comment.story_id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?;

    Comment::filter(Comment::fields().id().eq(comment.id))
        .update()
        .status(CommentStatus::Retracted)
        .updated_at(now)
        .exec(tx)
        .await?;
    Ok(story.slug)
}

pub async fn comment_report(
    cx: &Cx,
    comment_id: CommentId,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<ReportCommentForm>,
) -> Result<SeeOther> {
    let reason = input.into_inner().reason.trim().to_owned();
    let slug = cx
        .execute(report, auth, &mut db, comment_id, reason)
        .await?;

    Flash::put_redirect(
        cx,
        routes.story.url(slug)?,
        FlashPayload::message("Comment reported for editorial review."),
    )
    .await
}

async fn report(proof: Proof<'_, '_, ReportComment>, reason: String) -> Result<String> {
    let (tx, comment, _) = proof.into_parts();
    let now = tx.now_utc();
    let story = Story::filter(Story::fields().id().eq(comment.story_id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?;

    let next_count = comment.reported_count.saturating_add(1);
    Comment::filter(Comment::fields().id().eq(comment.id))
        .update()
        .reported_count(next_count)
        .last_report_reason(Some(reason))
        .updated_at(now)
        .exec(tx)
        .await?;
    Ok(story.slug)
}

pub async fn comment_moderate(
    cx: &Cx,
    comment_id: CommentId,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<ModerateCommentForm>,
) -> Result<SeeOther> {
    let form = input.into_inner();
    let Moderation { slug, msg } = cx
        .execute(moderate, auth, &mut db, comment_id, form)
        .await?;

    let dest = if let Some(slug) = slug {
        routes.story.url(slug)?
    } else {
        routes.desk.url_static()
    };
    Flash::put_redirect(cx, dest, FlashPayload::message(msg)).await
}

struct Moderation {
    slug: Option<String>,
    msg: &'static str,
}

async fn moderate(
    proof: Proof<'_, '_, ModerateComment>,
    form: ModerateCommentForm,
) -> Result<Moderation> {
    let (tx, comment, actor) = proof.into_parts();
    let editor_id = actor.id;
    let now = tx.now_utc();
    let story = Story::filter(Story::fields().id().eq(comment.story_id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?;

    let note = if form.note.trim().is_empty() {
        None
    } else {
        Some(form.note.trim().to_owned())
    };

    let msg = if form.decision.eq_ignore_ascii_case("dismiss") {
        Comment::filter(Comment::fields().id().eq(comment.id))
            .update()
            .reported_count(0)
            .last_report_reason(None)
            .moderated_by(Some(editor_id))
            .moderation_note(note)
            .updated_at(now)
            .exec(tx)
            .await?;
        "Comment report dismissed."
    } else {
        Comment::filter(Comment::fields().id().eq(comment.id))
            .update()
            .status(CommentStatus::Hidden)
            .reported_count(0)
            .moderated_by(Some(editor_id))
            .moderation_note(note.or_else(|| Some("Moderated by editor".to_owned())))
            .updated_at(now)
            .exec(tx)
            .await?;
        "Comment hidden by editorial moderation."
    };
    Ok(Moderation {
        slug: (story.live_revision_id.is_some() && story.withdrawn_at.is_none())
            .then_some(story.slug),
        msg,
    })
}
