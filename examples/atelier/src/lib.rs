//! Atelier: a neighbourhood workshop studio running free small-group classes in Paris.

pub mod art;
pub mod assets;
pub mod auth;
pub mod booking;
pub mod button;
pub mod catalog;
pub mod error;
pub mod handlers;
pub mod jobs;
pub mod models;
pub mod routes;
pub mod seed;
pub mod time;
pub mod views;

pub use auth::{AtelierAuth, AtelierIdentity};
pub use error::AtelierError;
pub use routes::AppRoutes;
pub use seed::seed_demo;

use std::num::NonZeroU32;

use cadre::{
    Guard, GuestCsrfExt, HttpExtension, HttpPolicies, MigrationFile, MigrationSet, RateLimit,
    auth::Access, http::LimitKey, prelude::*,
};

use crate::handlers::{account, manage, member, public, teach};

/// Atelier's primary (and only) database.
pub const PRIMARY_SCHEMA: cadre::Schema = cadre::Schema::sqlite(|| toasty::models!(crate::*), {
    const INITIAL: MigrationFile =
        MigrationFile::new(1, "initial", include_str!("../migrations/0001_initial.sql"));
    MigrationSet::new(&[INITIAL])
});

/// How often the reminder sweep looks for classes starting within 24 hours.
pub const REMINDER_CADENCE_MINUTES: u64 = 15;

fn guest_quota() -> RateLimit {
    RateLimit::per_min(NonZeroU32::new(10).unwrap())
        .burst(NonZeroU32::new(10).unwrap())
        .by(LimitKey::Ip)
}

/// Branded HTML errors, and guests sent to sign in instead of a bare 401.
pub struct AtelierHttp;

impl HttpExtension for AtelierHttp {
    type Inputs = ();

    fn install((): (), policies: &mut HttpPolicies) -> cadre::Result<()> {
        policies
            .html_unauthorized_redirect(AppRoutes::new().login.url_static())
            .html_error_renderer(views::AtelierErrorPage);
        Ok(())
    }
}

pub fn app() -> cadre::App {
    cadre::app!()
        .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
        .register::<(Job<jobs::SendNotice>,)>()
        .routine::<jobs::ReminderSweep>(Cadence::every_minutes(REMINDER_CADENCE_MINUTES))
        .auth_managed::<AtelierIdentity>()
        .error_type::<AtelierError>()
        .extend::<AtelierHttp>()
        .bind_routes(|r: AppRoutes| {
            // Public pages load the session when present (personalised actions); members,
            // instructors and managers share `Authenticated` and are told apart by actions.
            let html = Format::Html;
            RouteSet::new(&r.root)
                .mount(r.health.clone().public())
                .mount(
                    r.stylesheet
                        .route(assets::stylesheet)
                        .protected(Guard::None, Access::Public)
                        .format(html),
                )
                .mount(
                    r.home
                        .page_with_deps(r.clone(), public::home)
                        .protected(Guard::Session, Access::Public)
                        .format(html),
                )
                .mount(
                    r.workshops
                        .page_with_deps(r.clone(), public::workshops)
                        .protected(Guard::Session, Access::Public)
                        .format(html),
                )
                .mount(
                    r.workshop
                        .page_with_deps(r.clone(), public::workshop)
                        .protected(Guard::Session, Access::Public)
                        .format(html),
                )
                .mount(
                    r.instructor
                        .page_with_deps(r.clone(), public::instructor)
                        .protected(Guard::Session, Access::Public)
                        .format(html),
                )
                .mount(
                    r.login
                        .page_with_deps(r.clone(), account::login_page)
                        .protected(Guard::Session, Access::Public)
                        .format(html),
                )
                .mount(
                    r.signup
                        .page_with_deps(r.clone(), account::signup_page)
                        .protected(Guard::Session, Access::Public)
                        .format(html),
                )
                .mount(
                    r.login_submit
                        .route_with_deps(r.clone(), account::login)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(html)
                        .pre_auth_rate_limited("atelier.login", guest_quota()),
                )
                .mount(
                    r.signup_submit
                        .route_with_deps(r.clone(), account::signup)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(html)
                        .pre_auth_rate_limited("atelier.signup", guest_quota()),
                )
                .mount(
                    r.logout
                        .route_with_deps(r.clone(), account::logout)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.reserve
                        .route_with_deps(r.clone(), member::reserve)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.waitlist
                        .route_with_deps(r.clone(), member::waitlist)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.cancel_booking
                        .route_with_deps(r.clone(), member::cancel_booking)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.leave_queue
                        .route_with_deps(r.clone(), member::leave_queue)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.bookings
                        .page_with_deps(r.clone(), member::bookings)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.mailbox
                        .page_with_deps(r.clone(), member::mailbox)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.teach
                        .page_with_deps(r.clone(), teach::teach)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.roster
                        .page_with_deps(r.clone(), teach::roster)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.attendance
                        .route_with_deps(r.clone(), teach::attendance)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.cancel_class
                        .route_with_deps(r.clone(), teach::cancel_class)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.manage
                        .page_with_deps(r.clone(), manage::manage)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.create_instructor
                        .route_with_deps(r.clone(), manage::create_instructor)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.edit_instructor
                        .page_with_deps(r.clone(), manage::edit_instructor)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.update_instructor
                        .route_with_deps(r.clone(), manage::update_instructor)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.create_workshop
                        .route_with_deps(r.clone(), manage::create_workshop)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.edit_workshop
                        .page_with_deps(r.clone(), manage::edit_workshop)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.update_workshop
                        .route_with_deps(r.clone(), manage::update_workshop)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.create_class
                        .route_with_deps(r.clone(), manage::create_class)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.edit_class
                        .page_with_deps(r.clone(), manage::edit_class)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
                .mount(
                    r.update_class
                        .route_with_deps(r.clone(), manage::update_class)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(html),
                )
        })
}
