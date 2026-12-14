//! Borrow: a library of things with two neighborhood desks.

pub mod art;
pub mod assets;
pub mod auth;
pub mod button;
pub mod calendar;
pub mod domain;
pub mod errors;
pub mod handlers;
pub mod jobs;
pub mod models;
pub mod routes;
pub mod seed;
pub mod ui;

pub use auth::{BorrowAuth, BorrowIdentity};
pub use jobs::{LendingSweep, OverdueReminder, SendNotice};
pub use routes::AppRoutes;

use std::num::NonZeroU32;

use cadre::{
    Cadence, Guard, GuestCsrfExt, MigrationFile, MigrationSet, RateLimit, auth::Access,
    http::LimitKey, prelude::*,
};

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
        .register::<(Job<SendNotice>, Job<OverdueReminder>)>()
        .routine::<LendingSweep>(Cadence::every_minutes(5))
        .auth_managed::<BorrowIdentity>()
        .extend::<errors::BorrowHttp>()
        .bind_routes(|r: AppRoutes| {
            RouteSet::new(&r.root)
                .mount(r.health.clone().public())
                .mount(
                    r.stylesheet
                        .route(assets::stylesheet)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.login
                        .page_with(r.clone(), handlers::account::login_page)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.signup_page
                        .page_with(r.clone(), handlers::account::signup_page)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.login_submit
                        .route_with_deps(r.clone(), handlers::account::login)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .pre_auth_rate_limited("borrow.login", pre_auth_quota()),
                )
                .mount(
                    r.signup
                        .route_with_deps(r.clone(), handlers::account::signup)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .pre_auth_rate_limited("borrow.signup", pre_auth_quota()),
                )
                .mount(
                    r.home
                        .page_with_deps(r.clone(), handlers::catalog::home)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.catalog
                        .page_with_deps(r.clone(), handlers::catalog::catalog)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.item
                        .page_with_deps(r.clone(), handlers::catalog::item)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.reserve
                        .route_with_deps(r.clone(), handlers::member::reserve)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.loans
                        .page_with_deps(r.clone(), handlers::member::loans)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.cancel
                        .route_with_deps(r.clone(), handlers::member::cancel)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.desk
                        .page_with_deps(r.clone(), handlers::desk::desk)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.checkout
                        .route_with_deps(r.clone(), handlers::desk::checkout)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.return_loan
                        .route_with_deps(r.clone(), handlers::desk::return_loan)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.resolve
                        .route_with_deps(r.clone(), handlers::desk::resolve)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.inventory
                        .page_with_deps(r.clone(), handlers::inventory::inventory)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.unit
                        .page_with_deps(r.clone(), handlers::inventory::unit)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.add_unit
                        .route_with_deps(r.clone(), handlers::inventory::add_unit)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.update_location
                        .route_with_deps(r.clone(), handlers::inventory::update_location)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.schedule_maintenance
                        .route_with_deps(r.clone(), handlers::inventory::schedule_maintenance)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.complete_maintenance
                        .route_with_deps(r.clone(), handlers::inventory::complete_maintenance)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.logout
                        .route_with_deps(r.clone(), handlers::account::logout)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
        })
}
