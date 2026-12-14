//! Starter Kit — a minimal, complete personal-account foundation built on Cadre.

pub mod assets;
pub mod auth;
pub mod button;
pub mod handlers;
pub mod mail;
pub mod models;
pub mod ops;
pub mod routes;
pub mod ui;

pub use auth::{SESSION_COOKIE_BASE, SessionMeta, StarterAuth, StarterIdentity};
pub use handlers::StarterError;
pub use mail::{DeliverAccountMail, MailConfig, MailboxMessage, MailboxService, Mailer};
pub use models::{
    Account, AccountId, AuthChallenge, ChallengeId, ChallengePurpose, ChallengeToken,
    InertTenantId, SessionParam, Theme, normalize_email,
};
pub use ops::seed_demo;
pub use routes::AppRoutes;

use std::num::NonZeroU32;

use cadre::{
    Guard, GuestCsrfExt, HttpPolicies, MigrationFile, MigrationSet, RateLimit, auth::Access,
    http::LimitKey, prelude::*,
};

/// Starter Kit's primary SQLite schema and embedded migrations.
pub const PRIMARY_SCHEMA: cadre::Schema = cadre::Schema::sqlite(|| toasty::models!(crate::*), {
    const INITIAL: MigrationFile =
        MigrationFile::new(1, "initial", include_str!("../migrations/0001_initial.sql"));
    MigrationSet::new(&[INITIAL])
});

struct StarterHttpExtension;

impl HttpExtension for StarterHttpExtension {
    type Inputs = ();

    fn install(_: (), policies: &mut HttpPolicies) -> Result<()> {
        let routes = AppRoutes::new();
        policies
            .html_unauthorized_redirect(routes.login.url_static())
            .html_error_renderer(ui::StarterHtmlErrorRenderer);
        Ok(())
    }
}

fn ip_quota(per_min: u32, burst: u32) -> RateLimit {
    RateLimit::per_min(NonZeroU32::new(per_min).expect("non-zero rate limit"))
        .burst(NonZeroU32::new(burst).expect("non-zero burst"))
        .by(LimitKey::Ip)
}

fn user_quota(per_min: u32, burst: u32) -> RateLimit {
    RateLimit::per_min(NonZeroU32::new(per_min).expect("non-zero rate limit"))
        .burst(NonZeroU32::new(burst).expect("non-zero burst"))
        .by(LimitKey::UserOrIp)
}

/// Builds the complete Cadre application declaration for Starter Kit.
pub fn app() -> cadre::App {
    cadre::app!()
        .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
        .register::<(
            Service<MailboxService>,
            Concurrency<Mailer, 2, (Normal<DeliverAccountMail>,)>,
        )>()
        .auth_managed::<StarterIdentity>()
        .error_type::<StarterError>()
        .extend::<StarterHttpExtension>()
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
                    r.home
                        .page_with_deps(r.clone(), handlers::home)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.register
                        .page_with_deps(r.clone(), handlers::register_page)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.register_submit
                        .route_with_deps(r.clone(), handlers::register_submit)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .pre_auth_rate_limited("starter_kit.register", ip_quota(10, 10)),
                )
                .mount(
                    r.login
                        .page_with_deps(r.clone(), handlers::login_page)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.login_submit
                        .route_with_deps(r.clone(), handlers::login_submit)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .pre_auth_rate_limited("starter_kit.login", ip_quota(10, 10)),
                )
                .mount(
                    r.session_reset
                        .route_with_deps(r.clone(), handlers::session_reset)
                        .csrf_exempt()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.forgot_password
                        .page_with_deps(r.clone(), handlers::forgot_password_page)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.forgot_password_submit
                        .route_with_deps(r.clone(), handlers::forgot_password_submit)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .pre_auth_rate_limited("starter_kit.forgot_password", ip_quota(5, 5)),
                )
                .mount(
                    r.reset_password
                        .page_with_deps(r.clone(), handlers::reset_password_page)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.reset_password_submit
                        .route_with_deps(r.clone(), handlers::reset_password_submit)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .pre_auth_rate_limited("starter_kit.reset_password", ip_quota(10, 10)),
                )
                .mount(
                    r.verify_confirm
                        .page_with_deps(r.clone(), handlers::verify_confirm_page)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.verify_consume
                        .route_with_deps(r.clone(), handlers::verify_consume)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .pre_auth_rate_limited("starter_kit.verify_consume", ip_quota(10, 10)),
                )
                .mount(
                    r.verify_email
                        .page_with_deps(r.clone(), handlers::verify_email_page)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.verify_email_resend
                        .route_with_deps(r.clone(), handlers::verify_email_resend)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html)
                        .rate_limited("starter_kit.verify_resend", user_quota(5, 5)),
                )
                .mount(
                    r.verify_email_update
                        .route_with_deps(r.clone(), handlers::verify_email_update)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html)
                        .rate_limited("starter_kit.verify_email_update", user_quota(5, 5)),
                )
                .mount(
                    r.logout
                        .route_with_deps(r.clone(), handlers::logout)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.dashboard
                        .page_with_deps(r.clone(), handlers::dashboard_page)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.account
                        .page_with_deps(r.clone(), handlers::account_page)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.account_profile
                        .route_with_deps(r.clone(), handlers::account_profile_submit)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.account_email
                        .route_with_deps(r.clone(), handlers::account_email_submit)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html)
                        .rate_limited("starter_kit.account_email", user_quota(5, 5)),
                )
                .mount(
                    r.account_password
                        .route_with_deps(r.clone(), handlers::account_password_submit)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html)
                        .rate_limited("starter_kit.account_password", user_quota(5, 5)),
                )
                .mount(
                    r.account_appearance
                        .route_with_deps(r.clone(), handlers::account_appearance_submit)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.account_session_revoke
                        .route_with_deps(r.clone(), handlers::account_session_revoke)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.account_delete
                        .route_with_deps(r.clone(), handlers::account_delete_submit)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html)
                        .rate_limited("starter_kit.account_delete", user_quota(5, 5)),
                )
        })
}
