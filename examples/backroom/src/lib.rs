//! Backroom reference app adopting Cadre modules one at a time.
//!
//! Currently on **Module #1 (`cadre-route`)**: typed path scopes, compile-time
//! checked URLs, links, forms, and redirects, reusable double-mounted
//! `OrdersRoutes`, startup mount verification, and strict wire capture decoding
//! over Topcoat 0.12.1 + Toasty 0.11.0.

pub mod handlers;
pub mod models;
pub mod routes;

use std::path::Path;

use cadre_route::RouterBuilderExt;
use topcoat::{cookie::CookieLayer, router::Router};

use crate::{handlers::AppDb, routes::AppRoutes};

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
    let routes = AppRoutes::new();
    let router = Router::builder()
        .with(AppDb(db))
        .layer(CookieLayer::new())
        .mount(&routes)
        .build();
    routes.assert_all_mounted(&router);
    (router, routes)
}
