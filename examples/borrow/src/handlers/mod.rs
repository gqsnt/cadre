//! HTTP handlers grouped by caller: public catalog, accounts, members and staff.

pub mod account;
pub mod catalog;
pub mod desk;
pub mod inventory;
pub mod member;

use std::collections::HashMap;

use cadre::{Result, prelude::*};
use toasty::Executor;
use topcoat::router::error::forbidden;

use crate::{
    auth::BorrowAuth,
    models::{ItemModel, ItemModelId, Location, LocationId, Role, User},
    ui::Viewer,
};

/// The header viewer for the current request, if signed in.
pub fn viewer(cx: &Cx, auth: &Auth<BorrowAuth>) -> Result<Option<Viewer>> {
    let Some(identity) = auth.try_identity(cx)? else {
        return Ok(None);
    };
    let user = identity.user();
    Ok(Some(Viewer {
        name: user.name.clone(),
        staff: user.role == Role::Staff,
        csrf: identity.csrf_token()?.to_owned(),
    }))
}

/// The desk assigned to the signed-in staff member. Members get `403`.
pub async fn assigned_desk(exec: &mut dyn Executor, user: &User) -> Result<Location> {
    let Some(desk) = user.desk_id.filter(|_| user.role == Role::Staff) else {
        return Err(forbidden().into());
    };
    Location::filter(Location::fields().id().eq(desk))
        .first()
        .exec(exec)
        .await?
        .ok_or_else(|| forbidden().into())
}

pub async fn locations(exec: &mut dyn Executor) -> Result<Vec<Location>> {
    Ok(Location::all()
        .order_by(Location::fields().id().asc())
        .exec(exec)
        .await?)
}

pub async fn models_by_id(exec: &mut dyn Executor) -> Result<HashMap<ItemModelId, ItemModel>> {
    Ok(ItemModel::all()
        .exec(exec)
        .await?
        .into_iter()
        .map(|m| (m.id, m))
        .collect())
}

pub async fn locations_by_id(exec: &mut dyn Executor) -> Result<HashMap<LocationId, Location>> {
    Ok(locations(exec)
        .await?
        .into_iter()
        .map(|l| (l.id, l))
        .collect())
}

/// Staff mutations require an explicit confirmation box.
#[must_use]
pub fn confirmed(value: Option<&str>) -> bool {
    value == Some("yes")
}

/// The injected request clock (a `TestClock` in tests).
pub fn now(cx: &Cx) -> Result<jiff::Timestamp> {
    cadre::data::now_utc(cx)
}
