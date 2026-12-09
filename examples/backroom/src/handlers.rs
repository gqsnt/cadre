//! Backroom handlers ported onto `cadre-route` (M1) + `cadre-auth` (M2) + `cadre-forms` (M3)
//! + `cadre-data` (M4).
//!
//! Notice what disappeared compared to `examples/backroom-raw/src/handlers.rs`:
//! - Zero hardcoded route URL strings or `parse_path_id` helpers (M1).
//! - Zero `raw_cookie_present`, `resolve_session`, `require_session`, `load_membership` (M2).
//! - Zero manual CSRF checks, zero `CsrfOnlyForm`, zero `_csrf` field on `RefundFormInput` (M2).
//! - Zero manual Bearer parsing, zero duplicated `can_refund` role/status checks, zero
//!   hand-written in-transaction session/bearer/membership recheck boilerplate (M2).
//! - Zero `problem_response(...)` helper, zero `.validate()` boilerplate, and zero
//!   `Result<Response>` return wrappers forced by manual error responses (M3).
//! - Zero `AppDb`, zero `TransactionMode::Immediate`, zero raw SQLite `?1..6` CAS SQL,
//!   zero `Timestamp::now()`, zero ad-hoc `OutboxJob` rows, and zero duplicated refund
//!   transaction logic across HTML & JSON endpoints (M4).
//!
//! Modules #5–#6 (workers/shutdown, testkit) remain raw until their turn.

use std::fmt;

use cadre_data::{
    OutboxJob, Paged, PerPage, begin_immediate, db, enqueue, next_cursor, open_cursor, sql,
};
use cadre_forms::{Validated, ValidatedForm, ValidatedJson};
use garde::Validate;
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use topcoat::{
    Result,
    context::Cx,
    router::{
        content::Json,
        error::{SeeOther, bad_request, not_found},
    },
    view::{BoxView, ViewExt, view},
};

use crate::{
    auth::{AppAuth, RefundOrder},
    models::{Order, OrderId, OrderStatus, OrgId, Refund, RefundId, User},
    routes::{AppRoutes, OrdersRoutes},
};

/// Pure, HTTP-free domain errors mapped to HTTP Problem Details by `BackroomErrorMapper`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackroomError {
    InvalidCredentials,
    RefundExceedsTotal,
    OrderConflict,
}

impl fmt::Display for BackroomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCredentials => f.write_str("invalid credentials"),
            Self::RefundExceedsTotal => f.write_str("refund exceeds order total"),
            Self::OrderConflict => f.write_str("concurrent order update detected"),
        }
    }
}

impl std::error::Error for BackroomError {}

/// Typed transactional outbox job enqueued atomically with every committed refund.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotifyRefund {
    pub refund_id: RefundId,
}

impl OutboxJob for NotifyRefund {
    const NAME: &'static str = "backroom.notify_refund";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 5;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));
}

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

#[derive(Debug, Default, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct OrderFilter {
    #[serde(default)]
    #[garde(dive)]
    pub per_page: PerPage<50, 25>,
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

pub fn home(cx: &Cx) -> BoxView<'_> {
    let greeting = match AppAuth::try_user(cx) {
        Some(user) => format!("Signed in as {}", user.name),
        None => "Guest".to_string(),
    };
    view! {
        <html>
            <body>
                <h1>"Backroom (Module 4: cadre-data)"</h1>
                <p>(greeting)</p>
            </body>
        </html>
    }
    .boxed()
}

pub async fn login(
    cx: &Cx,
    routes: AppRoutes,
    ValidatedForm(input): ValidatedForm<LoginForm>,
) -> Result<SeeOther> {
    let mut handle = db(cx)?;
    let users = User::filter(User::fields().email().eq(input.email.clone()))
        .exec(&mut handle)
        .await?;
    let Some(user) = users.into_iter().next() else {
        return Err(BackroomError::InvalidCredentials.into());
    };
    if user.password_hash != hash_secret(&input.password) {
        return Err(BackroomError::InvalidCredentials.into());
    }

    AppAuth::login(cx, &user).await?;
    Ok(routes.home.url_static().see_other())
}

pub async fn logout(cx: &Cx, routes: AppRoutes) -> Result<SeeOther> {
    AppAuth::logout(cx).await?;
    Ok(routes.home.url_static().see_other())
}

pub fn orders_index(cx: &Cx, org_id: OrgId, routes: OrdersRoutes) -> BoxView<'_> {
    view! {
        let q: Validated<Paged<OrderFilter>> = Validated::from_query(cx)?;
        let q = q.into_inner();
        let binding = (org_id, "active-orders-v1", &q.filter, "id", "desc");

        let mut handle = db(cx)?;
        let query = Order::filter(Order::fields().org_id().eq(org_id))
            .filter(Order::fields().status().ne(OrderStatus::Archived))
            .order_by(Order::fields().id().desc())
            .paginate(q.filter.per_page.as_usize());
        let page = match q.cursor.as_deref() {
            Some(token) => query.after(open_cursor(cx, &binding, token)?).exec(&mut handle).await?,
            None => query.exec(&mut handle).await?,
        };
        let next = next_cursor(cx, &binding, &page)?;
        let index_base = routes.index.url(org_id)?.to_string();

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
                if let Some(cursor_token) = next {
                    let next_href = format!(
                        "{index_base}?per_page={}&cursor={cursor_token}",
                        q.filter.per_page.as_u32()
                    );
                    <a rel="next" href=(next_href)>"Next"</a>
                }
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
        let mut handle = db(cx)?;
        let order = Order::filter(Order::fields().org_id().eq(org_id))
            .filter(Order::fields().id().eq(order_id))
            .exec(&mut handle)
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

/// Shared atomic refund domain service used by both HTML form and JSON API handlers.
async fn refund_order(
    cx: &Cx,
    org_id: OrgId,
    order_id: OrderId,
    amount_cents: i64,
    reason: String,
) -> Result<RefundDto> {
    let mut handle = db(cx)?;
    let mut tx = begin_immediate(cx, &mut handle).await?;

    let live_order = Order::filter(Order::fields().org_id().eq(org_id))
        .filter(Order::fields().id().eq(order_id))
        .exec(&mut tx)
        .await?
        .into_iter()
        .next()
        .ok_or_else(not_found)?;

    // Authoritative 1-step in-transaction check of live session/bearer + membership + order.
    let proof = AppAuth::authorize_in_tx(cx, &mut tx, RefundOrder, &live_order).await?;

    let prior_refunds = Refund::filter(Refund::fields().org_id().eq(org_id))
        .filter(Refund::fields().order_id().eq(order_id))
        .exec(&mut tx)
        .await?;
    let already_refunded: i64 = prior_refunds
        .iter()
        .try_fold(0_i64, |acc, r| acc.checked_add(r.amount_cents))
        .ok_or_else(|| bad_request("refund total overflow"))?;
    let new_total = already_refunded
        .checked_add(amount_cents)
        .ok_or_else(|| bad_request("refund total overflow"))?;
    if new_total > live_order.total_cents {
        return Err(BackroomError::RefundExceedsTotal.into());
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

    sql(
        &proof,
        "UPDATE orders SET status = {1}, version = {2} \
         WHERE org_id = {tenant} AND id = {3} AND status = {4} AND version = {5}",
    )
    .bind(next_status.label())
    .bind(next_version)
    .bind(order_id.as_i64()?)
    .bind(live_order.status.label())
    .bind(live_order.version)
    .exec_one_or(&mut tx, || BackroomError::OrderConflict)
    .await?;

    let now = tx.now_utc();
    let refund = Refund::create()
        .org_id(org_id)
        .order_id(order_id)
        .actor_id(proof.user().id)
        .amount_cents(amount_cents)
        .reason(reason)
        .created_at(now)
        .exec(&mut tx)
        .await?;

    enqueue(
        &mut tx,
        &NotifyRefund {
            refund_id: refund.id,
        },
    )
    .await?;

    tx.commit().await?;

    Ok(RefundDto {
        refund_id: refund.id,
        order_id,
        amount_cents: refund.amount_cents,
        status: next_status,
    })
}

pub async fn order_refund_form(
    cx: &Cx,
    (org_id, order_id): (OrgId, OrderId),
    routes: OrdersRoutes,
    ValidatedForm(input): ValidatedForm<RefundFormInput>,
) -> Result<SeeOther> {
    let input = input.into_inner();
    refund_order(cx, org_id, order_id, input.amount_cents, input.reason).await?;
    Ok(routes.show.url((org_id, order_id))?.see_other())
}

pub async fn api_refund_json(
    cx: &Cx,
    (org_id, order_id): (OrgId, OrderId),
    ValidatedJson(input): ValidatedJson<ApiRefundInput>,
) -> Result<Json<RefundDto>> {
    let input = input.into_inner();
    let dto = refund_order(cx, org_id, order_id, input.amount_cents, input.reason).await?;
    Ok(Json(dto))
}
