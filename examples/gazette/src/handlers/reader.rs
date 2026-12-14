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
    let mut tx = db.begin().await?;
    let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = auth.authorize_in_tx(cx, &mut tx, SaveStory, &story).await?;
    let user_id = proof.user().id;
    let now = tx.now_utc();

    let exists = Bookmark::filter(Bookmark::fields().user_id().eq(user_id))
        .filter(Bookmark::fields().story_id().eq(story.id))
        .first()
        .exec(&mut tx)
        .await?
        .is_some();
    if !exists {
        match Bookmark::create()
            .user_id(user_id)
            .story_id(story.id)
            .created_at(now)
            .exec(&mut tx)
            .await
        {
            Ok(_) => {}
            Err(err) if err.is_unique_violation() => {}
            Err(err) => return Err(err.into()),
        }
    }
    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.story.url(slug)?,
        FlashPayload::message("Saved to your reading list."),
    )
    .await
}

pub async fn story_unsave(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = auth.authorize_in_tx(cx, &mut tx, SaveStory, &story).await?;
    let user_id = proof.user().id;

    Bookmark::filter(Bookmark::fields().user_id().eq(user_id))
        .filter(Bookmark::fields().story_id().eq(story.id))
        .delete()
        .exec(&mut tx)
        .await?;
    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.story.url(slug)?,
        FlashPayload::message("Removed from your reading list."),
    )
    .await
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
    let mut tx = db.begin().await?;
    let story = Story::filter(Story::fields().slug().eq(slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, PostComment, &story)
        .await?;
    let now = tx.now_utc();

    Comment::create()
        .story_id(story.id)
        .author_id(proof.user().id)
        .body(body)
        .status(CommentStatus::Visible)
        .reported_count(0)
        .last_report_reason(None)
        .moderated_by(None)
        .moderation_note(None)
        .created_at(now)
        .updated_at(now)
        .exec(&mut tx)
        .await?;
    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.story.url(slug)?,
        FlashPayload::message("Comment posted."),
    )
    .await
}

pub async fn comment_retract(
    cx: &Cx,
    comment_id: CommentId,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let comment = Comment::filter(Comment::fields().id().eq(comment_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    // Strictly enforced: ONLY the comment author can retract (even editors get 403).
    let _proof = auth
        .authorize_in_tx(cx, &mut tx, RetractComment, &comment)
        .await?;
    let now = tx.now_utc();
    let story = Story::filter(Story::fields().id().eq(comment.story_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;

    Comment::filter(Comment::fields().id().eq(comment.id))
        .update()
        .status(CommentStatus::Retracted)
        .updated_at(now)
        .exec(&mut tx)
        .await?;
    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.story.url(story.slug)?,
        FlashPayload::message("Your comment was retracted."),
    )
    .await
}

pub async fn comment_report(
    cx: &Cx,
    comment_id: CommentId,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<ReportCommentForm>,
) -> Result<SeeOther> {
    let reason = input.into_inner().reason.trim().to_owned();
    let mut tx = db.begin().await?;
    let comment = Comment::filter(Comment::fields().id().eq(comment_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let _proof = auth
        .authorize_in_tx(cx, &mut tx, ReportComment, &comment)
        .await?;
    let now = tx.now_utc();
    let story = Story::filter(Story::fields().id().eq(comment.story_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;

    let next_count = comment.reported_count.saturating_add(1);
    Comment::filter(Comment::fields().id().eq(comment.id))
        .update()
        .reported_count(next_count)
        .last_report_reason(Some(reason))
        .updated_at(now)
        .exec(&mut tx)
        .await?;
    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.story.url(story.slug)?,
        FlashPayload::message("Comment reported for editorial review."),
    )
    .await
}

pub async fn comment_moderate(
    cx: &Cx,
    comment_id: CommentId,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    ValidatedForm(input): ValidatedForm<ModerateCommentForm>,
) -> Result<SeeOther> {
    let form = input.into_inner();
    let mut tx = db.begin().await?;
    let comment = Comment::filter(Comment::fields().id().eq(comment_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    // Strictly Editor-only moderation.
    let proof = auth
        .authorize_in_tx(cx, &mut tx, ModerateComment, &comment)
        .await?;
    let editor_id = proof.user().id;
    let now = tx.now_utc();
    let story = Story::filter(Story::fields().id().eq(comment.story_id))
        .first()
        .exec(&mut tx)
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
            .exec(&mut tx)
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
            .exec(&mut tx)
            .await?;
        "Comment hidden by editorial moderation."
    };

    tx.commit().await?;

    let dest = if story.live_revision_id.is_some() && story.withdrawn_at.is_none() {
        routes.story.url(story.slug)?
    } else {
        routes.desk.url_static()
    };
    Flash::put_redirect(cx, dest, FlashPayload::message(msg)).await
}
