//! Backroom reference app built on the Cadre facade.

pub mod auth;
pub mod branding;
pub mod handlers;
pub mod jobs;
pub mod models;
pub mod ops;
pub mod routes;

pub use auth::{
    ArchiveOrderAction, BackroomAuth, BackroomIdentity, BearerScopes, RefundOrder, SessionMeta,
};
pub use branding::{BrandConfig, BrandService};
pub use handlers::{BackroomError, login_page, order_receipt, session_reset};
pub use jobs::{ArchiveOrder, MailConfig, MailProvider, Mailer};
pub use ops::seed_demo;

use cadre::{
    Guard, GuestCsrfExt, MigrationFile, MigrationSet, RateLimit, auth::Access, http::LimitKey,
    prelude::*,
};
use std::num::NonZeroU32;

use crate::{
    jobs::{NotifyRefund, SendWelcomeEmail},
    routes::{AppRoutes, PublicHealth},
};

/// Backroom's primary database.
pub const PRIMARY_SCHEMA: cadre::Schema = cadre::Schema::sqlite(
    || {
        // Toasty 0.11 discovers models by crate. Backroom's models all live in `models`.
        toasty::models!(crate::*)
    },
    {
        const INITIAL: MigrationFile =
            MigrationFile::new(1, "initial", include_str!("../migrations/0001_initial.sql"));
        MigrationSet::new(&[INITIAL])
    },
);

fn pre_auth_quota() -> RateLimit {
    RateLimit::per_min(NonZeroU32::new(5).unwrap())
        .burst(NonZeroU32::new(5).unwrap())
        .by(LimitKey::Ip)
}

pub fn app() -> cadre::App {
    cadre::app!()
        .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
        .service::<MailProvider>()
        .service::<BrandService>()
        .job::<ArchiveOrder>()
        .concurrency::<Mailer>(2, |mail| {
            mail.job::<NotifyRefund>(Priority::High)
                .job::<SendWelcomeEmail>(Priority::Normal)
        })
        .auth_managed::<BackroomIdentity>()
        .error_type::<BackroomError>()
        .bind_routes(|r: AppRoutes| {
            RouteSet::new(&r.root)
                .mount(PublicHealth(r.health.clone()))
                .mount(
                    r.home
                        .page_with_deps(r.clone(), handlers::home)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.signup
                        .route_with_deps(r.clone(), handlers::signup)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .pre_auth_rate_limited("backroom.signup", pre_auth_quota()),
                )
                .mount(
                    r.login
                        .page_with(r.clone(), handlers::login_page)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.session_reset
                        .route_with_deps(r.clone(), handlers::session_reset)
                        .csrf_exempt()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.login_submit
                        .route_with_deps(r.clone(), handlers::login)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .pre_auth_rate_limited("backroom.login", pre_auth_quota()),
                )
                .mount(
                    r.logout
                        .route_with_deps(r.clone(), handlers::logout)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(r.orders)
                .mount(r.legacy_orders)
                .mount(
                    r.api_refund_json
                        .route_deps(handlers::api_refund_json)
                        .body_limit(16 * 1024)
                        .protected(Guard::Bearer, Access::tenant(&r.api_tenant))
                        .format(Format::Json),
                )
        })
}
