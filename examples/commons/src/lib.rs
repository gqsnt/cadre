//! Commons: local discussion groups on Cadre.
//!
//! Neighbours use one account across independent groups. Public groups are readable by
//! anyone; private groups (and everything about them, including counts) are visible only
//! to active members.

pub mod actions;
pub mod assets;
pub mod auth;
pub mod button;
pub mod data;
pub mod jobs;
pub mod models;
pub mod pages;
pub mod routes;
pub mod seed;
pub mod views;

use std::num::NonZeroU32;

use cadre::{
    Guard, GuestCsrfExt, HttpExtension, HttpPolicies, MigrationFile, MigrationSet, RateLimit,
    auth::Access, http::LimitKey, prelude::*,
};

pub use auth::{CommonsAuth, CommonsError, CommonsIdentity};
pub use jobs::{DeliverNotifications, ExpireInvites};
pub use routes::AppRoutes;
pub use seed::{DEMO_PASSWORD, seed_demo};

/// Commons' primary SQLite database.
pub const PRIMARY_SCHEMA: cadre::Schema = cadre::Schema::sqlite(|| toasty::models!(crate::*), {
    const INITIAL: MigrationFile =
        MigrationFile::new(1, "initial", include_str!("../migrations/0001_initial.sql"));
    MigrationSet::new(&[INITIAL])
});

fn ip_quota() -> RateLimit {
    RateLimit::per_min(NonZeroU32::new(10).expect("non-zero"))
        .burst(NonZeroU32::new(10).expect("non-zero"))
        .by(LimitKey::Ip)
}

struct CommonsHttp;

impl HttpExtension for CommonsHttp {
    type Inputs = ();

    fn install((): (), policies: &mut HttpPolicies) -> Result<()> {
        policies
            .html_unauthorized_redirect(AppRoutes::new().login_page.url_static())
            .html_error_renderer(views::CommonsErrorPage);
        Ok(())
    }
}

pub fn app() -> cadre::App {
    cadre::app!()
        .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
        .register::<(Job<DeliverNotifications>,)>()
        .routine::<ExpireInvites>(Cadence::every_hours(1))
        .auth_managed::<CommonsIdentity>()
        .error_type::<CommonsError>()
        .extend::<CommonsHttp>()
        .bind_routes(|r: AppRoutes| {
            RouteSet::new(&r.root)
                .mount(r.health.clone().public())
                .mount(
                    r.stylesheet
                        .route(assets::stylesheet)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                // Public reading: a session is used when present, never required.
                .mount(
                    r.home
                        .page_with_deps(r.clone(), pages::home)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.search
                        .page_with_deps(r.clone(), pages::search_page)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.person
                        .page_with_deps(r.clone(), pages::person_page)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.group
                        .page_with_deps(r.clone(), pages::group_page)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.thread
                        .page_with_deps(r.clone(), pages::thread_page)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.login_page
                        .page_with_deps(r.clone(), pages::login_page)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.signup_page
                        .page_with_deps(r.clone(), pages::signup_page)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                // Guest forms: guest CSRF, per-IP rate limit.
                .mount(
                    r.signup
                        .route_with_deps(r.clone(), actions::signup)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .pre_auth_rate_limited("commons.signup", ip_quota()),
                )
                .mount(
                    r.login
                        .route_with_deps(r.clone(), actions::login)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .pre_auth_rate_limited("commons.login", ip_quota()),
                )
                // Signed-in pages.
                .mount(
                    r.join_page
                        .page_with_deps(r.clone(), pages::join_page)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.manage
                        .page_with_deps(r.clone(), pages::manage_page)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.edit_page
                        .page_with_deps(r.clone(), pages::edit_page)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.inbox
                        .page_with_deps(r.clone(), pages::inbox_page)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.invitation
                        .page_with_deps(r.clone(), pages::invitation_page)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                // Signed-in mutations: session CSRF, authorization inside the transaction.
                .mount(
                    r.logout
                        .route_with_deps(r.clone(), actions::logout)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.join
                        .route_with_deps(r.clone(), actions::join)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.leave
                        .route_with_deps(r.clone(), actions::leave)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.preferences
                        .route_with_deps(r.clone(), actions::preferences)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.new_thread
                        .route_with_deps(r.clone(), actions::new_thread)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.reply
                        .route_with_deps(r.clone(), actions::reply)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.lock
                        .route_with_deps(r.clone(), actions::lock)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.mute
                        .route_with_deps(r.clone(), actions::mute)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.mark_read
                        .route_with_deps(r.clone(), actions::mark_read)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.edit
                        .route_with_deps(r.clone(), actions::edit)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.retract
                        .route_with_deps(r.clone(), actions::retract)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.react
                        .route_with_deps(r.clone(), actions::react)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.report
                        .route_with_deps(r.clone(), actions::report)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.invite
                        .route_with_deps(r.clone(), actions::invite)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.remove_member
                        .route_with_deps(r.clone(), actions::remove_member)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.set_role
                        .route_with_deps(r.clone(), actions::set_role)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.resolve_report
                        .route_with_deps(r.clone(), actions::resolve_report)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.inbox_read
                        .route_with_deps(r.clone(), actions::inbox_read)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.inbox_read_all
                        .route_with_deps(r.clone(), actions::inbox_read_all)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.accept_invitation
                        .route_with_deps(r.clone(), actions::accept_invitation)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
        })
}
