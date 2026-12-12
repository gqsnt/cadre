//! Backroom reference app built on the Cadre facade.

pub mod auth;
pub mod branding;
pub mod handlers;
pub mod jobs;
pub mod models;
pub mod ops;
pub mod routes;

pub use auth::{
    AppAuth, ArchiveOrderAction, BackroomAuth, BackroomIdentity, BearerScopes, RefundOrder,
    SessionMeta,
};
pub use branding::{BrandConfig, BrandService};
pub use handlers::{BackroomError, login_page, order_receipt, session_reset};
pub use jobs::{ArchiveOrder, MailConfig, MailProvider, Mailer};
pub use ops::seed_demo;

use cadre::{MigrationFile, MigrationSet, Priority};

use crate::{
    jobs::{NotifyRefund, SendWelcomeEmail},
    routes::AppRoutes,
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

pub fn app() -> cadre::App {
    cadre::app!()
        .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
        .service::<MailProvider>()
        .service::<BrandService>()
        .job::<ArchiveOrder>()
        .share::<Mailer>(2, |mail| {
            mail.job::<NotifyRefund>(Priority::High)
                .job::<SendWelcomeEmail>(Priority::Normal)
        })
        .auth_managed::<BackroomIdentity>()
        .error_type::<BackroomError>()
        .routes_typed::<AppRoutes, _>()
}
