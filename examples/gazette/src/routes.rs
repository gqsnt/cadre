//! Single source of truth for every Gazette HTTP route path, method, and typed path capture.

use cadre::{prelude::*, route::UnmountedEndpoints};
use topcoat::router::Router;

use crate::models::{CommentId, PreviewLinkId, StoryId};

const SLUG_PARAM: &str = "slug";
const TOKEN_PARAM: &str = "token";
const COMMENT_ID_PARAM: &str = "comment_id";
const PREVIEW_ID_PARAM: &str = "preview_id";
const STORY_ID_PARAM: &str = "story_id";

/// Complete typed route tree for Gazette.
#[derive(Clone, Debug)]
pub struct AppRoutes {
    pub(crate) root: Scope,
    pub health: HealthRoutes,
    pub stylesheet: Endpoint<Get>,

    // Public reading surfaces (all project strictly the live published revision)
    pub home: Endpoint<Get>,
    pub story: Endpoint<Get, (String,)>,
    pub topic: Endpoint<Get, (String,)>,
    pub author: Endpoint<Get, (String,)>,
    pub collection: Endpoint<Get, (String,)>,
    pub search: Endpoint<Get>,
    pub feed_xml: Endpoint<Get>,
    pub preview: Endpoint<Get, (String,)>,

    // Newsletter opt-in, confirmation, and revocable unsubscribe with confirm form
    pub newsletter: Endpoint<Get>,
    pub newsletter_subscribe: Endpoint<Post>,
    pub newsletter_confirm_page: Endpoint<Get, (String,)>,
    pub newsletter_confirm_submit: Endpoint<Post, (String,)>,
    pub newsletter_unsubscribe_page: Endpoint<Get, (String,)>,
    pub newsletter_unsubscribe_submit: Endpoint<Post, (String,)>,

    // Authentication
    pub login: Endpoint<Get>,
    pub login_submit: Endpoint<Post>,
    pub signup: Endpoint<Get>,
    pub signup_submit: Endpoint<Post>,
    pub session_reset: Endpoint<Post>,
    pub logout: Endpoint<Post>,

    // Authenticated reader interactions
    pub saved: Endpoint<Get>,
    pub story_save: Endpoint<Post, (String,)>,
    pub story_unsave: Endpoint<Post, (String,)>,
    pub comment_create: Endpoint<Post, (String,)>,
    pub comment_retract: Endpoint<Post, (CommentId,)>,
    pub comment_report: Endpoint<Post, (CommentId,)>,
    pub comment_moderate: Endpoint<Post, (CommentId,)>,

    // Editorial desk (writers & editors)
    pub desk: Endpoint<Get>,
    pub desk_story_new: Endpoint<Get>,
    pub desk_story_create: Endpoint<Post>,
    pub desk_story_edit: Endpoint<Get, (String,)>,
    pub desk_story_edit_submit: Endpoint<Post, (String,)>,
    pub desk_story_history: Endpoint<Get, (String,)>,
    pub desk_story_submit: Endpoint<Post, (String,)>,
    pub desk_story_request_changes: Endpoint<Post, (String,)>,
    pub desk_story_approve: Endpoint<Post, (String,)>,
    pub desk_story_schedule: Endpoint<Post, (String,)>,
    pub desk_story_unschedule: Endpoint<Post, (String,)>,
    pub desk_story_publish: Endpoint<Post, (String,)>,
    pub desk_story_withdraw: Endpoint<Post, (String,)>,
    pub desk_story_feature: Endpoint<Post, (String,)>,
    pub desk_preview_create: Endpoint<Post, (String,)>,
    pub desk_preview_revoke: Endpoint<Post, (PreviewLinkId,)>,

    // Editor collections & outbox management
    pub desk_collections: Endpoint<Get>,
    pub desk_collection_create: Endpoint<Post>,
    pub desk_collection_add_item: Endpoint<Post, (String,)>,
    pub desk_collection_remove_item: Endpoint<Post, (String, StoryId)>,
    pub desk_outbox: Endpoint<Get>,
}

impl Default for AppRoutes {
    fn default() -> Self {
        Self::new()
    }
}

impl AppRoutes {
    #[must_use]
    pub fn new() -> Self {
        let root = Scope::root();
        let stories = root.lit("stories");
        let one_story = stories.param::<String>(SLUG_PARAM);
        let comments = root.lit("comments").param::<CommentId>(COMMENT_ID_PARAM);

        let newsletter = root.lit("newsletter");
        let newsletter_confirm = newsletter.lit("confirm").param::<String>(TOKEN_PARAM);
        let newsletter_unsub = newsletter.lit("unsubscribe").param::<String>(TOKEN_PARAM);

        let desk = root.lit("desk");
        let desk_stories = desk.lit("stories");
        let desk_story = desk_stories.param::<String>(SLUG_PARAM);
        let desk_previews = desk
            .lit("previews")
            .param::<PreviewLinkId>(PREVIEW_ID_PARAM);
        let desk_collections = desk.lit("collections");
        let desk_collection = desk_collections.param::<String>(SLUG_PARAM);

        Self {
            health: HealthRoutes::under(&root),
            stylesheet: root.lit("assets").lit("app.css").get(),

            home: root.get(),
            story: one_story.get(),
            topic: root.lit("topics").param::<String>(SLUG_PARAM).get(),
            author: root.lit("authors").param::<String>(SLUG_PARAM).get(),
            collection: root.lit("collections").param::<String>(SLUG_PARAM).get(),
            search: root.lit("search").get(),
            feed_xml: root.lit("feed.xml").get(),
            preview: root.lit("preview").param::<String>(TOKEN_PARAM).get(),

            newsletter: newsletter.get(),
            newsletter_subscribe: newsletter.lit("subscribe").post(),
            newsletter_confirm_page: newsletter_confirm.get(),
            newsletter_confirm_submit: newsletter_confirm.post(),
            newsletter_unsubscribe_page: newsletter_unsub.get(),
            newsletter_unsubscribe_submit: newsletter_unsub.post(),

            login: root.lit("login").get(),
            login_submit: root.lit("login").post(),
            signup: root.lit("signup").get(),
            signup_submit: root.lit("signup").post(),
            session_reset: root.lit("session").lit("reset").post(),
            logout: root.lit("logout").post(),

            saved: root.lit("saved").get(),
            story_save: one_story.lit("save").post(),
            story_unsave: one_story.lit("unsave").post(),
            comment_create: one_story.lit("comments").post(),
            comment_retract: comments.lit("retract").post(),
            comment_report: comments.lit("report").post(),
            comment_moderate: comments.lit("moderate").post(),

            desk: desk.get(),
            desk_story_new: desk_stories.lit("new").get(),
            desk_story_create: desk_stories.post(),
            desk_story_edit: desk_story.lit("edit").get(),
            desk_story_edit_submit: desk_story.lit("edit").post(),
            desk_story_history: desk_story.lit("history").get(),
            desk_story_submit: desk_story.lit("submit").post(),
            desk_story_request_changes: desk_story.lit("request-changes").post(),
            desk_story_approve: desk_story.lit("approve").post(),
            desk_story_schedule: desk_story.lit("schedule").post(),
            desk_story_unschedule: desk_story.lit("unschedule").post(),
            desk_story_publish: desk_story.lit("publish").post(),
            desk_story_withdraw: desk_story.lit("withdraw").post(),
            desk_story_feature: desk_story.lit("feature").post(),
            desk_preview_create: desk_story.lit("previews").post(),
            desk_preview_revoke: desk_previews.lit("revoke").post(),

            desk_collections: desk_collections.get(),
            desk_collection_create: desk_collections.post(),
            desk_collection_add_item: desk_collection.lit("items").post(),
            desk_collection_remove_item: desk_collection
                .lit("items")
                .param::<StoryId>(STORY_ID_PARAM)
                .lit("remove")
                .post(),
            desk_outbox: desk.lit("outbox").get(),

            root,
        }
    }

    pub fn verify_mounted(&self, router: &Router) -> Result<(), UnmountedEndpoints> {
        self.root.verify_mounted(router)
    }
}
