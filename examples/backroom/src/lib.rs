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
pub use jobs::{ArchiveOrder, MailConfig, MailProvider, MailQueue};
pub use ops::seed_demo;

use cadre::{DefaultQueue, Housekeeping, MigrationFile, MigrationSet, On};

use crate::{
    jobs::{NotifyRefund, SendWelcomeEmail},
    routes::AppRoutes,
};

pub type BackroomWork = (
    On<DefaultQueue, (ArchiveOrder,)>,
    On<MailQueue, (NotifyRefund, SendWelcomeEmail)>,
);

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
        .work::<BackroomWork>(Housekeeping::Enabled)
        .auth_managed::<BackroomIdentity>()
        .error_type::<BackroomError>()
        .routes(|_| Ok(AppRoutes::new()))
}
