//! Raw, flat, zero-Cadre-abstraction handlers directly over Topcoat 0.12.1 + Toasty 0.11.0.
//!
//! Deliberately un-abstracted: every cookie check, CSRF check, bearer lookup,
//! membership check, validation step, `BEGIN IMMEDIATE` transaction, recheck,
//! versioned CAS update, and outbox insert is written inline so real friction
//! and repeating bug surfaces are visible in full daylight.

use std::str::FromStr;

use garde::Validate;
use http::{StatusCode, header};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use toasty::Executor;
use toasty_core::driver::operation::TransactionMode;
use topcoat::{
    Result,
    context::{Cx, context},
    cookie::{Cookie, Cookies, SameSite, cookies},
    router::{
        Body, RawPathParamValue, RouteFuture,
        content::{Form, Json},
        error::{bad_request, forbidden, not_found, see_other, unauthorized},
        raw_path_params,
        request::{FromRequest, headers},
        response::{IntoResponse, Response},
    },
    session::Token,
    view::{BoxView, ViewExt, view},
};

use crate::models::{
    BearerTokenRow, Membership, Order, OrderId, OrderStatus, OrgId, OutboxJob, Refund, RefundId,
    Role, SessionRow, User,
};

pub const SESSION_COOKIE: &str = "__Host-backroom_session";

#[derive(Clone)]
pub struct AppDb(pub toasty::Db);

#[derive(Deserialize, Validate)]
pub struct LoginForm {
    #[garde(email)]
    pub email: String,
    #[garde(length(min = 1, max = 200))]
    pub password: String,
}

#[derive(Deserialize)]
pub struct CsrfOnlyForm {
    pub _csrf: Option<String>,
}

#[derive(Deserialize, Validate)]
pub struct RefundFormInput {
    #[garde(skip)]
    pub _csrf: Option<String>,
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

fn raw_cookie_present(cx: &Cx, name: &str) -> bool {
    headers(cx)
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
        .any(|part| {
            let trimmed = part.trim();
            trimmed
                .split_once('=')
                .map(|(k, _)| k.trim() == name)
                .unwrap_or(trimmed == name)
        })
}

fn parse_path_id<T: FromStr>(cx: &Cx, name: &str) -> Result<T> {
    let raw = raw_path_params(cx)
        .find_map(|(k, v)| match v {
            RawPathParamValue::Segment(seg) if k == name => Some(seg.to_owned()),
            _ => None,
        })
        .ok_or_else(|| bad_request(format!("missing path parameter `{name}`")))?;
    raw.parse::<T>()
        .map_err(|_| bad_request(format!("invalid path parameter `{name}`")).into())
}

async fn resolve_session(cx: &Cx, db: &mut toasty::Db) -> Result<Option<(SessionRow, User)>> {
    let present = raw_cookie_present(cx, SESSION_COOKIE);
    let cookie = cookies(cx).get(SESSION_COOKIE);
    if !present && cookie.is_none() {
        return Ok(None);
    }
    let Some(cookie) = cookie else {
        return Err(unauthorized().into());
    };
    let token = Token::decode(cookie.value()).map_err(|_| unauthorized())?;
    let hash = hex::encode(*token.hash());
    let now = Timestamp::now();

    let rows = SessionRow::filter(SessionRow::fields().token_hash().eq(hash))
        .exec(db)
        .await?;
    let Some(session) = rows.into_iter().next() else {
        return Err(unauthorized().into());
    };
    if session.revoked_at.is_some() || now >= session.expires_at {
        return Err(unauthorized().into());
    }

    let users = User::filter(User::fields().id().eq(session.user_id))
        .exec(db)
        .await?;
    let Some(user) = users.into_iter().next() else {
        return Err(unauthorized().into());
    };
    Ok(Some((session, user)))
}

async fn require_session(cx: &Cx, db: &mut toasty::Db) -> Result<(SessionRow, User)> {
    resolve_session(cx, db)
        .await?
        .ok_or_else(|| unauthorized().into())
}

async fn load_membership(
    exec: &mut dyn Executor,
    org_id: OrgId,
    user_id: crate::models::UserId,
) -> Result<Option<Membership>> {
    let rows = Membership::filter(Membership::fields().org_id().eq(org_id))
        .filter(Membership::fields().user_id().eq(user_id))
        .exec(exec)
        .await?;
    Ok(rows.into_iter().next())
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

pub fn home(cx: &Cx, _body: Body) -> BoxView<'_> {
    view! {
        let mut db = context::<AppDb>(cx).0.clone();
        let current = resolve_session(cx, &mut db).await?;
        let greeting = match current {
            Some((_, user)) => format!("Signed in as {}", user.name),
            None => "Guest".to_string(),
        };
        <html>
            <body>
                <h1>"Backroom Raw (M0)"</h1>
                <p>(greeting)</p>
            </body>
        </html>
    }
    .boxed()
}

pub fn login(cx: &Cx, body: Body) -> RouteFuture<'_> {
    Box::pin(async move {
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

        let token = Token::random();
        let token_hash = hex::encode(*token.hash());
        let csrf_token = Token::random().encode();
        let expires_at = Timestamp::now() + SignedDuration::from_hours(24);

        SessionRow::create()
            .token_hash(token_hash)
            .user_id(user.id)
            .csrf_token(csrf_token)
            .expires_at(expires_at)
            .exec(&mut db)
            .await?;

        let cookie = Cookie::build((SESSION_COOKIE, token.encode()))
            .path("/")
            .http_only(true)
            .secure(true)
            .same_site(SameSite::Lax)
            .build();
        cookies(cx).add(cookie);

        see_other("/").into_response(cx)
    })
}

pub fn logout(cx: &Cx, body: Body) -> RouteFuture<'_> {
    Box::pin(async move {
        let mut db = context::<AppDb>(cx).0.clone();
        let (session, _) = require_session(cx, &mut db).await?;

        let header_csrf = headers(cx)
            .get("x-csrf-token")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let form_csrf = if header_csrf.is_none() {
            match Form::<CsrfOnlyForm>::from_request(cx, body).await {
                Ok(Form(form)) => form._csrf,
                Err(_) => None,
            }
        } else {
            None
        };
        let submitted = header_csrf.or(form_csrf);
        if submitted.as_deref() != Some(session.csrf_token.as_str()) {
            return Err(forbidden().into());
        }

        let now = Timestamp::now();
        let mut tx = db
            .transaction_builder()
            .mode(TransactionMode::Immediate)
            .begin()
            .await?;
        let changed = toasty::sql::statement(
            "UPDATE sessions SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
        )
        .bind(now.to_string())
        .bind(session.id.as_i64()?)
        .exec(&mut tx)
        .await?;
        if changed != 1 {
            return Err(unauthorized().into());
        }
        tx.commit().await?;

        let expired = Cookie::build((SESSION_COOKIE, ""))
            .path("/")
            .http_only(true)
            .secure(true)
            .same_site(SameSite::Lax)
            .max_age(topcoat::cookie::time::Duration::ZERO)
            .build();
        cookies(cx).add(expired);

        see_other("/").into_response(cx)
    })
}

pub fn orders_index(cx: &Cx, _body: Body) -> BoxView<'_> {
    view! {
        let org_id: OrgId = parse_path_id(cx, "org_id")?;
        let mut db = context::<AppDb>(cx).0.clone();
        let (_, user) = require_session(cx, &mut db).await?;

        let _membership = load_membership(&mut db, org_id, user.id)
            .await?
            .ok_or_else(not_found)?;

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
                        <li>
                            <a href=(format!("/orgs/{}/orders/{}", org_id, order.id))>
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

pub fn order_show(cx: &Cx, _body: Body) -> BoxView<'_> {
    view! {
        let org_id: OrgId = parse_path_id(cx, "org_id")?;
        let order_id: OrderId = parse_path_id(cx, "order_id")?;
        let mut db = context::<AppDb>(cx).0.clone();
        let (session, user) = require_session(cx, &mut db).await?;

        let membership = load_membership(&mut db, org_id, user.id)
            .await?
            .ok_or_else(not_found)?;

        let order = Order::filter(Order::fields().org_id().eq(org_id))
            .filter(Order::fields().id().eq(order_id))
            .exec(&mut db)
            .await?
            .into_iter()
            .next()
            .ok_or_else(not_found)?;

        let can_refund = membership.role == Role::Admin && order.status == OrderStatus::Paid;
        let csrf = session.csrf_token;
        let action_url = format!("/orgs/{org_id}/orders/{order_id}/refund");

        <html>
            <body>
                <h1>(order.reference)</h1>
                <p>(order.total_cents) " cents - " (order.status.label())</p>
                if can_refund {
                    <form method="post" action=(action_url)>
                        <input type="hidden" name="_csrf" value=(csrf)>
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

pub fn order_refund_form(cx: &Cx, body: Body) -> RouteFuture<'_> {
    Box::pin(async move {
        let org_id: OrgId = parse_path_id(cx, "org_id")?;
        let order_id: OrderId = parse_path_id(cx, "order_id")?;
        let mut db = context::<AppDb>(cx).0.clone();
        let (session, user) = require_session(cx, &mut db).await?;

        let Form(input) = Form::<RefundFormInput>::from_request(cx, body).await?;
        let header_csrf = headers(cx)
            .get("x-csrf-token")
            .and_then(|v| v.to_str().ok());
        let submitted_csrf = header_csrf.or(input._csrf.as_deref());
        if submitted_csrf != Some(session.csrf_token.as_str()) {
            return Err(forbidden().into());
        }

        if let Err(report) = input.validate() {
            return problem_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation_failed",
                &report.to_string(),
            );
        }

        let Some(membership) = load_membership(&mut db, org_id, user.id).await? else {
            return Err(not_found().into());
        };
        if membership.role != Role::Admin {
            return Err(forbidden().into());
        }

        let initial_orders = Order::filter(Order::fields().org_id().eq(org_id))
            .filter(Order::fields().id().eq(order_id))
            .exec(&mut db)
            .await?;
        let Some(initial_order) = initial_orders.into_iter().next() else {
            return Err(not_found().into());
        };

        let mut tx = db
            .transaction_builder()
            .mode(TransactionMode::Immediate)
            .begin()
            .await?;

        // Re-check session + membership inside the immediate writer transaction.
        let now = Timestamp::now();
        let live_sessions = SessionRow::filter(SessionRow::fields().id().eq(session.id))
            .exec(&mut tx)
            .await?;
        let Some(live_session) = live_sessions.into_iter().next() else {
            return Err(unauthorized().into());
        };
        if live_session.revoked_at.is_some() || now >= live_session.expires_at {
            return Err(unauthorized().into());
        }

        let Some(live_membership) = load_membership(&mut tx, org_id, user.id).await? else {
            return Err(not_found().into());
        };
        if live_membership.role != Role::Admin {
            return Err(forbidden().into());
        }

        let live_orders = Order::filter(Order::fields().org_id().eq(org_id))
            .filter(Order::fields().id().eq(order_id))
            .exec(&mut tx)
            .await?;
        let Some(order) = live_orders.into_iter().next() else {
            return Err(not_found().into());
        };
        if order.version != initial_order.version || order.status != OrderStatus::Paid {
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
        if new_total > order.total_cents {
            return problem_response(
                StatusCode::CONFLICT,
                "refund_exceeds_total",
                "Refund exceeds order total",
            );
        }

        let next_status = if new_total == order.total_cents {
            OrderStatus::Refunded
        } else {
            OrderStatus::Paid
        };
        let next_version = order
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
        .bind(order.status.label())
        .bind(order.version)
        .exec(&mut tx)
        .await?;
        if changed != 1 {
            return problem_response(
                StatusCode::CONFLICT,
                "order_conflict",
                "Concurrent order update detected",
            );
        }

        let refund = Refund::create()
            .org_id(org_id)
            .order_id(order_id)
            .actor_id(user.id)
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

        see_other(format!("/orgs/{org_id}/orders/{order_id}")).into_response(cx)
    })
}

pub fn api_refund_json(cx: &Cx, body: Body) -> RouteFuture<'_> {
    Box::pin(async move {
        let org_id: OrgId = parse_path_id(cx, "org_id")?;
        let order_id: OrderId = parse_path_id(cx, "order_id")?;

        // Explicit Bearer transport ONLY — session cookies are ignored on API routes.
        let raw_bearer = headers(cx)
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or_else(unauthorized)?;
        let token_hash = hash_secret(raw_bearer);

        let mut db = context::<AppDb>(cx).0.clone();
        let tokens = BearerTokenRow::filter(BearerTokenRow::fields().token_hash().eq(token_hash))
            .exec(&mut db)
            .await?;
        let Some(bearer) = tokens.into_iter().next() else {
            return Err(unauthorized().into());
        };
        if bearer.revoked_at.is_some() {
            return Err(unauthorized().into());
        }
        if !bearer.can_refund {
            return Err(forbidden().into());
        }

        let Json(input) = Json::<ApiRefundInput>::from_request(cx, body).await?;
        if let Err(report) = input.validate() {
            return problem_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation_failed",
                &report.to_string(),
            );
        }

        let mut tx = db
            .transaction_builder()
            .mode(TransactionMode::Immediate)
            .begin()
            .await?;

        let live_tokens = BearerTokenRow::filter(BearerTokenRow::fields().id().eq(bearer.id))
            .exec(&mut tx)
            .await?;
        let Some(live_token) = live_tokens.into_iter().next() else {
            return Err(unauthorized().into());
        };
        if live_token.revoked_at.is_some() || !live_token.can_refund {
            return Err(forbidden().into());
        }

        let Some(membership) = load_membership(&mut tx, org_id, bearer.user_id).await? else {
            return Err(not_found().into());
        };
        if membership.role != Role::Admin {
            return Err(forbidden().into());
        }

        let live_orders = Order::filter(Order::fields().org_id().eq(org_id))
            .filter(Order::fields().id().eq(order_id))
            .exec(&mut tx)
            .await?;
        let Some(order) = live_orders.into_iter().next() else {
            return Err(not_found().into());
        };
        if order.status != OrderStatus::Paid {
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
        if new_total > order.total_cents {
            return problem_response(
                StatusCode::CONFLICT,
                "refund_exceeds_total",
                "Refund exceeds order total",
            );
        }

        let next_status = if new_total == order.total_cents {
            OrderStatus::Refunded
        } else {
            OrderStatus::Paid
        };
        let next_version = order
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
        .bind(order.status.label())
        .bind(order.version)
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
            .actor_id(bearer.user_id)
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
    })
}
