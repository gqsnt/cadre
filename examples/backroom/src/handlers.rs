//! Backroom handlers ported onto `cadre-route` (M1) + `cadre-auth` (M2).
//!
//! Notice what disappeared compared to `examples/backroom-raw/src/handlers.rs`:
//! - Zero hardcoded route URL strings or `parse_path_id` helpers (M1).
//! - Zero `raw_cookie_present`, `resolve_session`, `require_session`, `load_membership` (M2).
//! - Zero manual CSRF checks, zero `CsrfOnlyForm`, zero `_csrf` field on `RefundFormInput` (M2).
//! - Zero manual Bearer parsing, zero duplicated `can_refund` role/status checks, zero
//!   hand-written in-transaction session/bearer/membership recheck boilerplate (M2).
//!
//! Modules #3–#6 (forms/validation/Problem Details, tx/CAS/outbox) remain raw until their turn.

use garde::Validate;
use http::{StatusCode, header};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use toasty_core::driver::operation::TransactionMode;
use topcoat::{
    Result,
    context::{Cx, context},
    router::{
        Body,
        content::{Form, Json},
        error::{SeeOther, bad_request, not_found},
        request::FromRequest,
        response::{IntoResponse, Response},
    },
    view::{BoxView, ViewExt, view},
};

use crate::{
    auth::{AppAuth, RefundOrder},
    models::{Order, OrderId, OrderStatus, OrgId, OutboxJob, Refund, RefundId, User},
    routes::{AppRoutes, OrdersRoutes},
};

#[derive(Clone)]
pub struct AppDb(pub toasty::Db);

#[derive(Deserialize, Validate)]
pub struct LoginForm {
    #[garde(email)]
    pub email: String,
    #[garde(length(min = 1, max = 200))]
    pub password: String,
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RefundFormInput {
    #[garde(range(min = 1))]
    pub amount_cents: i64,
    #[garde(length(min = 3, max = 500))]
    pub reason: String,
}

#[derive(Deserialize, Validate)]
pub struct ApiRefundInput {
    #[garde(range(min = 1))]
    pub amount_cents: i64,
    #[garde(length(min = 3, max = 500))]
    pub reason: String,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct RefundDto {
    pub refund_id: RefundId,
    pub order_id: OrderId,
    pub amount_cents: i64,
    pub status: OrderStatus,
}

#[must_use]
pub fn hash_secret(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    hex::encode(hasher.finalize())
}

fn problem_response(status: StatusCode, code: &str, detail: &str) -> Result<Response> {
    let body = serde_json::json!({
        "status": status.as_u16(),
        "code": code,
        "detail": detail,
    });
    Ok(http::Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/problem+json")
        .body(Body::from(serde_json::to_vec(&body)?))?)
}

pub fn home(cx: &Cx) -> BoxView<'_> {
    let greeting = match AppAuth::try_user(cx) {
        Some(user) => format!("Signed in as {}", user.name),
        None => "Guest".to_string(),
    };
    view! {
        <html>
            <body>
                <h1>"Backroom (Module 2: cadre-auth)"</h1>
                <p>(greeting)</p>
            </body>
        </html>
    }
    .boxed()
}

pub async fn login(cx: &Cx, routes: AppRoutes, body: Body) -> Result<Response> {
    let Form(input) = Form::<LoginForm>::from_request(cx, body).await?;
    if let Err(report) = input.validate() {
        return problem_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
            &report.to_string(),
        );
    }

    let mut db = context::<AppDb>(cx).0.clone();
    let users = User::filter(User::fields().email().eq(input.email))
        .exec(&mut db)
        .await?;
    let Some(user) = users.into_iter().next() else {
        return problem_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_credentials",
            "Email or password is wrong",
        );
    };
    if user.password_hash != hash_secret(&input.password) {
        return problem_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_credentials",
            "Email or password is wrong",
        );
    }

    AppAuth::login(cx, &user).await?;
    routes.home.url_static().see_other().into_response(cx)
}

pub async fn logout(cx: &Cx, routes: AppRoutes, _body: Body) -> Result<SeeOther> {
    AppAuth::logout(cx).await?;
    Ok(routes.home.url_static().see_other())
}

pub fn orders_index(cx: &Cx, org_id: OrgId, routes: OrdersRoutes) -> BoxView<'_> {
    view! {
        let mut db = context::<AppDb>(cx).0.clone();
        let page = Order::filter(Order::fields().org_id().eq(org_id))
            .filter(Order::fields().status().ne(OrderStatus::Archived))
            .order_by(Order::fields().id().desc())
            .paginate(25)
            .exec(&mut db)
            .await?;

        <html>
            <body>
                <h1>"Orders"</h1>
                <ul>
                    for order in page.items {
                        let show_url = routes.show.url((org_id, order.id))?;
                        <li>
                            <a href=(show_url)>
                                (order.reference) " (" (order.status.label()) ")"
                            </a>
                        </li>
                    }
                </ul>
            </body>
        </html>
    }
    .boxed()
}

pub fn order_show(
    cx: &Cx,
    (org_id, order_id): (OrgId, OrderId),
    routes: OrdersRoutes,
) -> BoxView<'_> {
    view! {
        let mut db = context::<AppDb>(cx).0.clone();
        let order = Order::filter(Order::fields().org_id().eq(org_id))
            .filter(Order::fields().id().eq(order_id))
            .exec(&mut db)
            .await?
            .into_iter()
            .next()
            .ok_or_else(not_found)?;

        let can_refund = AppAuth::can(cx, RefundOrder, &order)?;
        let csrf = AppAuth::csrf_field(cx)?;
        let refund_form = routes.refund_form.url((org_id, order_id))?.form_attrs();

        <html>
            <body>
                <h1>(order.reference)</h1>
                <p>(order.total_cents) " cents - " (order.status.label())</p>
                if can_refund {
                    <form (refund_form)>
                        (csrf)
                        <input name="amount_cents" type="number" min="1">
                        <input name="reason" type="text">
                        <button type="submit">"Refund"</button>
                    </form>
                }
            </body>
        </html>
    }
    .boxed()
}

pub async fn order_refund_form(
    cx: &Cx,
    (org_id, order_id): (OrgId, OrderId),
    routes: OrdersRoutes,
    body: Body,
) -> Result<Response> {
    let Form(input) = Form::<RefundFormInput>::from_request(cx, body).await?;
    if let Err(report) = input.validate() {
        return problem_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
            &report.to_string(),
        );
    }

    let mut db = context::<AppDb>(cx).0.clone();
    let initial_order = Order::filter(Order::fields().org_id().eq(org_id))
        .filter(Order::fields().id().eq(order_id))
        .exec(&mut db)
        .await?
        .into_iter()
        .next()
        .ok_or_else(not_found)?;

    let proof = AppAuth::authorize(cx, RefundOrder, &initial_order)?;

    let mut tx = db
        .transaction_builder()
        .mode(TransactionMode::Immediate)
        .begin()
        .await?;

    // Authoritative in-transaction recheck of session + membership + RefundOrder rule.
    proof.recheck(&mut tx).await?;

    let live_order = Order::filter(Order::fields().org_id().eq(org_id))
        .filter(Order::fields().id().eq(order_id))
        .exec(&mut tx)
        .await?
        .into_iter()
        .next()
        .ok_or_else(not_found)?;

    if live_order.version != initial_order.version || live_order.status != OrderStatus::Paid {
        return problem_response(
            StatusCode::CONFLICT,
            "order_conflict",
            "Order changed before refund could commit",
        );
    }

    let prior_refunds = Refund::filter(Refund::fields().org_id().eq(org_id))
        .filter(Refund::fields().order_id().eq(order_id))
        .exec(&mut tx)
        .await?;
    let already_refunded: i64 = prior_refunds
        .iter()
        .try_fold(0_i64, |acc, r| acc.checked_add(r.amount_cents))
        .ok_or_else(|| bad_request("refund total overflow"))?;
    let new_total = already_refunded
        .checked_add(input.amount_cents)
        .ok_or_else(|| bad_request("refund total overflow"))?;
    if new_total > live_order.total_cents {
        return problem_response(
            StatusCode::CONFLICT,
            "refund_exceeds_total",
            "Refund exceeds order total",
        );
    }

    let next_status = if new_total == live_order.total_cents {
        OrderStatus::Refunded
    } else {
        OrderStatus::Paid
    };
    let next_version = live_order
        .version
        .checked_add(1)
        .ok_or_else(|| bad_request("version overflow"))?;

    let changed = toasty::sql::statement(
        "UPDATE orders SET status = ?1, version = ?2 \
         WHERE org_id = ?3 AND id = ?4 AND status = ?5 AND version = ?6",
    )
    .bind(next_status.label())
    .bind(next_version)
    .bind(org_id.as_i64()?)
    .bind(order_id.as_i64()?)
    .bind(live_order.status.label())
    .bind(live_order.version)
    .exec(&mut tx)
    .await?;
    if changed != 1 {
        return problem_response(
            StatusCode::CONFLICT,
            "order_conflict",
            "Concurrent order update detected",
        );
    }

    let now = Timestamp::now();
    let refund = Refund::create()
        .org_id(org_id)
        .order_id(order_id)
        .actor_id(proof.user().id)
        .amount_cents(input.amount_cents)
        .reason(input.reason)
        .created_at(now)
        .exec(&mut tx)
        .await?;

    OutboxJob::create()
        .job_name("backroom.notify_refund".to_string())
        .payload_json(serde_json::json!({ "refund_id": refund.id }).to_string())
        .created_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit().await?;

    routes
        .show
        .url((org_id, order_id))?
        .see_other()
        .into_response(cx)
}

pub async fn api_refund_json(
    cx: &Cx,
    (org_id, order_id): (OrgId, OrderId),
    body: Body,
) -> Result<Response> {
    let Json(input) = Json::<ApiRefundInput>::from_request(cx, body).await?;
    if let Err(report) = input.validate() {
        return problem_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
            &report.to_string(),
        );
    }

    let mut db = context::<AppDb>(cx).0.clone();
    let initial_order = Order::filter(Order::fields().org_id().eq(org_id))
        .filter(Order::fields().id().eq(order_id))
        .exec(&mut db)
        .await?
        .into_iter()
        .next()
        .ok_or_else(not_found)?;

    let proof = AppAuth::authorize(cx, RefundOrder, &initial_order)?;

    let mut tx = db
        .transaction_builder()
        .mode(TransactionMode::Immediate)
        .begin()
        .await?;

    // Authoritative in-transaction recheck of bearer token + scopes + membership + RefundOrder rule.
    proof.recheck(&mut tx).await?;

    let live_order = Order::filter(Order::fields().org_id().eq(org_id))
        .filter(Order::fields().id().eq(order_id))
        .exec(&mut tx)
        .await?
        .into_iter()
        .next()
        .ok_or_else(not_found)?;

    if live_order.status != OrderStatus::Paid {
        return problem_response(
            StatusCode::CONFLICT,
            "order_conflict",
            "Order is not refundable",
        );
    }

    let prior_refunds = Refund::filter(Refund::fields().org_id().eq(org_id))
        .filter(Refund::fields().order_id().eq(order_id))
        .exec(&mut tx)
        .await?;
    let already_refunded: i64 = prior_refunds
        .iter()
        .try_fold(0_i64, |acc, r| acc.checked_add(r.amount_cents))
        .ok_or_else(|| bad_request("refund total overflow"))?;
    let new_total = already_refunded
        .checked_add(input.amount_cents)
        .ok_or_else(|| bad_request("refund total overflow"))?;
    if new_total > live_order.total_cents {
        return problem_response(
            StatusCode::CONFLICT,
            "refund_exceeds_total",
            "Refund exceeds order total",
        );
    }

    let next_status = if new_total == live_order.total_cents {
        OrderStatus::Refunded
    } else {
        OrderStatus::Paid
    };
    let next_version = live_order
        .version
        .checked_add(1)
        .ok_or_else(|| bad_request("version overflow"))?;

    let changed = toasty::sql::statement(
        "UPDATE orders SET status = ?1, version = ?2 \
         WHERE org_id = ?3 AND id = ?4 AND status = ?5 AND version = ?6",
    )
    .bind(next_status.label())
    .bind(next_version)
    .bind(org_id.as_i64()?)
    .bind(order_id.as_i64()?)
    .bind(live_order.status.label())
    .bind(live_order.version)
    .exec(&mut tx)
    .await?;
    if changed != 1 {
        return problem_response(
            StatusCode::CONFLICT,
            "order_conflict",
            "Concurrent order update detected",
        );
    }

    let now = Timestamp::now();
    let refund = Refund::create()
        .org_id(org_id)
        .order_id(order_id)
        .actor_id(proof.user().id)
        .amount_cents(input.amount_cents)
        .reason(input.reason)
        .created_at(now)
        .exec(&mut tx)
        .await?;

    OutboxJob::create()
        .job_name("backroom.notify_refund".to_string())
        .payload_json(serde_json::json!({ "refund_id": refund.id }).to_string())
        .created_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit().await?;

    Json(RefundDto {
        refund_id: refund.id,
        order_id,
        amount_cents: refund.amount_cents,
        status: next_status,
    })
    .into_response(cx)
}
