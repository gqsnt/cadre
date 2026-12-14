//! Gazette — an independent magazine built on Cadre, Topcoat SSR, and Toasty SQLite.

pub mod artwork;
pub mod assets;
pub mod auth;
pub mod button;
pub mod editorial;
pub mod error;
pub mod handlers;
pub mod jobs;
pub mod models;
pub mod ops;
pub mod routes;
pub mod rss;
pub mod views;

pub use auth::{GazetteAuth, GazetteIdentity, SESSION_COOKIE_BASE, SessionMeta};
pub use error::GazetteError;
pub use jobs::{
    DeliverStoryEmail, EditorialService, EditorialSettings, FanoutStoryIssue, Mailer,
    PublishScheduledStories, SendConfirmationEmail,
};
pub use ops::{seed_demo, seed_demo_with_db};
pub use routes::AppRoutes;

use std::num::NonZeroU32;

use cadre::{
    Guard, GuestCsrfExt, MigrationFile, MigrationSet, RateLimit, auth::Access, http::LimitKey,
    prelude::*,
};

/// Gazette primary SQLite schema and embedded versioned migrations.
pub const PRIMARY_SCHEMA: cadre::Schema = cadre::Schema::sqlite(|| toasty::models!(crate::*), {
    const INITIAL: MigrationFile =
        MigrationFile::new(1, "initial", include_str!("../migrations/0001_initial.sql"));
    MigrationSet::new(&[INITIAL])
});

fn pre_auth_quota() -> RateLimit {
    RateLimit::per_min(NonZeroU32::new(10).unwrap())
        .burst(NonZeroU32::new(10).unwrap())
        .by(LimitKey::Ip)
}

pub fn app() -> cadre::App {
    cadre::app!()
        .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
        .register::<(
            Service<EditorialService>,
            Concurrency<
                Mailer,
                2,
                (
                    High<SendConfirmationEmail>,
                    High<FanoutStoryIssue>,
                    Normal<DeliverStoryEmail>,
                ),
            >,
        )>()
        .routine::<PublishScheduledStories>(Cadence::every_secs(30).run_on_startup())
        .auth_managed::<GazetteIdentity>()
        .error_type::<GazetteError>()
        .bind_routes(|r: AppRoutes| {
            RouteSet::new(&r.root)
                .mount(r.health.clone().public())
                .mount(
                    r.stylesheet
                        .route(assets::stylesheet)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                // Public reading surfaces
                .mount(
                    r.home
                        .page_with_deps(r.clone(), handlers::public::home)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.story
                        .page_with_deps(r.clone(), handlers::public::story_show)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.topic
                        .page_with_deps(r.clone(), handlers::public::topic_show)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.author
                        .page_with_deps(r.clone(), handlers::public::author_show)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.collection
                        .page_with_deps(r.clone(), handlers::public::collection_show)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.search
                        .page_with_deps(r.clone(), handlers::public::search)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.feed_xml
                        .route_with_deps(r.clone(), handlers::public::feed_xml)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.preview
                        .route_with_deps(r.clone(), handlers::public::preview_show)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                // Newsletter opt-in, confirmation, and revocable unsubscribe
                .mount(
                    r.newsletter
                        .page_with_deps(r.clone(), handlers::public::newsletter_page)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.newsletter_subscribe
                        .route_with_deps(r.clone(), handlers::public::newsletter_subscribe)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .pre_auth_rate_limited("gazette.newsletter_subscribe", pre_auth_quota()),
                )
                .mount(
                    r.newsletter_confirm_page
                        .page_with_deps(r.clone(), handlers::public::newsletter_confirm_page)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.newsletter_confirm_submit
                        .route_with_deps(r.clone(), handlers::public::newsletter_confirm_submit)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.newsletter_unsubscribe_page
                        .page_with_deps(r.clone(), handlers::public::newsletter_unsubscribe_page)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.newsletter_unsubscribe_submit
                        .route_with_deps(r.clone(), handlers::public::newsletter_unsubscribe_submit)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                // Authentication
                .mount(
                    r.login
                        .page_with(r.clone(), handlers::auth::login_page)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.login_submit
                        .route_with_deps(r.clone(), handlers::auth::login_submit)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .pre_auth_rate_limited("gazette.login", pre_auth_quota()),
                )
                .mount(
                    r.signup
                        .page_with(r.clone(), handlers::auth::signup_page)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.signup_submit
                        .route_with_deps(r.clone(), handlers::auth::signup_submit)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .pre_auth_rate_limited("gazette.signup", pre_auth_quota()),
                )
                .mount(
                    r.session_reset
                        .route_with_deps(r.clone(), handlers::auth::session_reset)
                        .csrf_exempt()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.logout
                        .route_with_deps(r.clone(), handlers::auth::logout)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                // Authenticated reader interactions
                .mount(
                    r.saved
                        .page_with_deps(r.clone(), handlers::reader::saved_stories)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.story_save
                        .route_with_deps(r.clone(), handlers::reader::story_save)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.story_unsave
                        .route_with_deps(r.clone(), handlers::reader::story_unsave)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.comment_create
                        .route_with_deps(r.clone(), handlers::reader::comment_create)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.comment_retract
                        .route_with_deps(r.clone(), handlers::reader::comment_retract)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.comment_report
                        .route_with_deps(r.clone(), handlers::reader::comment_report)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.comment_moderate
                        .route_with_deps(r.clone(), handlers::reader::comment_moderate)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                // Editorial desk
                .mount(
                    r.desk
                        .page_with_deps(r.clone(), handlers::desk::desk_home)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_story_new
                        .page_with_deps(r.clone(), handlers::desk::desk_story_new_page)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_story_create
                        .route_with_deps(r.clone(), handlers::desk::desk_story_create)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_story_edit
                        .page_with_deps(r.clone(), handlers::desk::desk_story_edit_page)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_story_edit_submit
                        .route_with_deps(r.clone(), handlers::desk::desk_story_edit_submit)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_story_history
                        .page_with_deps(r.clone(), handlers::desk::desk_story_history)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_story_submit
                        .route_with_deps(r.clone(), handlers::desk::desk_story_submit)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_story_request_changes
                        .route_with_deps(r.clone(), handlers::desk::desk_story_request_changes)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_story_approve
                        .route_with_deps(r.clone(), handlers::desk::desk_story_approve)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_story_schedule
                        .route_with_deps(r.clone(), handlers::desk::desk_story_schedule)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_story_unschedule
                        .route_with_deps(r.clone(), handlers::desk::desk_story_unschedule)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_story_publish
                        .route_with_deps(r.clone(), handlers::desk::desk_story_publish_now)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_story_withdraw
                        .route_with_deps(r.clone(), handlers::desk::desk_story_withdraw)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_story_feature
                        .route_with_deps(r.clone(), handlers::desk::desk_story_toggle_feature)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_preview_create
                        .route_with_deps(r.clone(), handlers::desk::desk_preview_create)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_preview_revoke
                        .route_with_deps(r.clone(), handlers::desk::desk_preview_revoke)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_collections
                        .page_with_deps(r.clone(), handlers::desk::desk_collections_page)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_collection_create
                        .route_with_deps(r.clone(), handlers::desk::desk_collection_create)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_collection_add_item
                        .route_with_deps(r.clone(), handlers::desk::desk_collection_add_item)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_collection_remove_item
                        .route_with_deps(r.clone(), handlers::desk::desk_collection_remove_item)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk_outbox
                        .page_with_deps(r.clone(), handlers::desk::desk_outbox_page)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
        })
}
