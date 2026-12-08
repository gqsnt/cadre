//! Backroom reference app adopting Cadre modules one at a time.
//!
//! Currently on **Module #1 (`cadre-route`) + Module #2 (`cadre-auth`) + Module #3 (`cadre-forms`)**:
//! typed path scopes, compile-time checked URLs/links/forms/redirects, reusable
//! double-mounted `OrdersRoutes`, deny-by-default route policies, explicit
//! session/bearer guards, constant-time CSRF with `_csrf` stripping, unforgeable
//! single-step transactional authorization proofs, `Validated<T>` input proofs,
//! and format-aware `ErrorLayer` (HTML + RFC 9457 Problem Details + 500 redaction)
//! over Topcoat 0.12.1 + Toasty 0.11.0.

pub mod auth;
pub mod handlers;
pub mod models;
pub mod routes;

use std::path::Path;

use cadre_auth::{Clock, Profile, SystemClock};
use cadre_forms::{ErrorLayer, ErrorMapper, Problem};
use cadre_route::RouterBuilderExt;
use topcoat::{Error, context::Cx, router::Router};

use crate::{
    auth::{AppAuth, BackroomAuth, SESSION_COOKIE_BASE},
    handlers::{AppDb, BackroomError},
    routes::AppRoutes,
};

struct BackroomErrorMapper;

impl ErrorMapper for BackroomErrorMapper {
    fn map(&self, _cx: &Cx, error: &Error) -> Option<Problem> {
        match error.downcast_ref::<BackroomError>()? {
            BackroomError::InvalidCredentials => Some(Problem::unprocessable(
                "invalid_credentials",
                "Email or password is wrong",
            )),
            BackroomError::RefundExceedsTotal => Some(Problem::conflict(
                "refund_exceeds_total",
                "Refund exceeds order total",
            )),
            BackroomError::OrderConflict => Some(Problem::conflict(
                "order_conflict",
                "Concurrent order update detected",
            )),
        }
    }
}

pub async fn connect_memory() -> toasty::Result<toasty::Db> {
    let db = toasty::Db::builder()
        .models(toasty::models!(crate::*))
        .connect("sqlite::memory:")
        .await?;
    db.push_schema().await?;
    Ok(db)
}

pub async fn connect_file(path: &Path) -> toasty::Result<toasty::Db> {
    let url = format!("sqlite://{}", path.display());
    let db = toasty::Db::builder()
        .models(toasty::models!(crate::*))
        .connect(&url)
        .await?;
    db.push_schema().await?;
    Ok(db)
}

pub fn build_app(db: toasty::Db) -> (Router, AppRoutes) {
    build_app_with(db, Profile::Test, SystemClock)
}

pub fn build_app_with<C: Clock>(db: toasty::Db, profile: Profile, clock: C) -> (Router, AppRoutes) {
    let routes = AppRoutes::new();
    let errors = ErrorLayer::new(profile).with_mapper(BackroomErrorMapper);
    let auth =
        AppAuth::new(BackroomAuth::new(db.clone()), profile, SESSION_COOKIE_BASE).with_clock(clock);
    let router = Router::builder()
        .with(AppDb(db))
        .mount(&errors)
        .mount(&auth)
        .mount(&routes)
        .build();
    routes.assert_all_mounted(&router);
    auth.assert_policies_valid(&router);
    errors.assert_formats_valid(&router);
    (router, routes)
}
