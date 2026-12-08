//! M0 raw, zero-abstraction Backroom vertical slice over Topcoat 0.12.1 + Toasty 0.11.0.
//!
//! No `cadre` crates, no `router!` macro, no premature abstractions—just plain
//! Topcoat `RouterBuilder` + `RouteFn` + `CookieLayer` + `toasty::Db` so we can
//! feel the real grain and friction of the stack firsthand.

pub mod handlers;
pub mod models;

use std::path::Path;

use topcoat::{
    cookie::CookieLayer,
    router::{Method, PageFn, RouteFn, Router},
};

use crate::handlers::AppDb;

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

pub fn build_router(db: toasty::Db) -> Router {
    Router::builder()
        .with(AppDb(db))
        .layer(CookieLayer::new())
        .page(PageFn::new(Method::GET, "/", handlers::home))
        .route(RouteFn::new(Method::POST, "/login", handlers::login))
        .route(RouteFn::new(Method::POST, "/logout", handlers::logout))
        .page(PageFn::new(
            Method::GET,
            "/orgs/{org_id}/orders",
            handlers::orders_index,
        ))
        .page(PageFn::new(
            Method::GET,
            "/orgs/{org_id}/orders/{order_id}",
            handlers::order_show,
        ))
        .route(RouteFn::new(
            Method::POST,
            "/orgs/{org_id}/orders/{order_id}/refund",
            handlers::order_refund_form,
        ))
        .route(RouteFn::new(
            Method::POST,
            "/api/v1/orgs/{org_id}/orders/{order_id}/refunds",
            handlers::api_refund_json,
        ))
        .build()
}
