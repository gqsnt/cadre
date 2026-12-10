//! Backroom handlers ported onto `cadre-route` (M1) + `cadre-auth` (M2) + `cadre-forms` (M3)
//! + `cadre-data` (M4).
//!
//! Notice what disappeared compared to `examples/backroom-raw/src/handlers.rs`:
//! - Zero hardcoded route URL strings or `parse_path_id` helpers (M1).
//! - Zero `raw_cookie_present`, `resolve_session`, `require_session`, `load_membership` (M2).
//! - Zero manual session CSRF checks, zero `CsrfOnlyForm`, zero `_csrf` field on `RefundFormInput` (M2).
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

use cadre::{
    FlashPayload, Paged, PerPage,
    auth::{BearerHash, LoginOptions, PasswordHashError, VerifyOutcome},
    data::{ToastyErrorExt, next_cursor, open_cursor, sql},
    forms::{FlashOldInput, Flashable, flash_field_errors, flash_message, flash_old},
    password_hasher,
    prelude::*,
    public_origin,
    route::SafeRedirect,
};
use garde::Validate;
use http::header;
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use topcoat::{
    router::{
        content::Json,
        error::{SeeOther, bad_request, not_found},
        request::headers,
        response::Response,
    },
    view::{BoxView, ViewExt, view},
};

use crate::{
    auth::{AppAuth, BackroomIdentity, RefundOrder, SessionMeta},
    jobs::{NotifyRefund, SendWelcomeEmail},
    models::{
        AuditEvent, Membership, Order, OrderId, OrderStatus, Org, OrgId, Refund, RefundId, Role,
        User,
    },
    routes::{AppRoutes, OrdersRoutes},
};

/// Pure, HTTP-free domain errors mapped to HTTP Problem Details by `BackroomErrorMapper`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackroomError {
    EmailTaken,
    InvalidCredentials,
    RefundExceedsTotal,
    OrderConflict,
}

impl fmt::Display for BackroomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmailTaken => f.write_str("email is already registered"),
            Self::InvalidCredentials => f.write_str("invalid credentials"),
            Self::RefundExceedsTotal => f.write_str("refund exceeds order total"),
            Self::OrderConflict => f.write_str("concurrent order update detected"),
        }
    }
}

impl std::error::Error for BackroomError {}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct SignupForm {
    #[serde(default, rename = "_csrf")]
    #[garde(skip)]
    pub csrf: String,
    #[garde(email)]
    pub email: String,
    #[garde(length(min = 1, max = 120))]
    pub name: String,
    #[garde(length(min = 1, max = 120))]
    pub org_name: String,
    #[garde(length(min = 8, max = 200))]
    pub password: String,
}

#[derive(Deserialize, Validate)]
pub struct LoginForm {
    #[serde(default, rename = "_csrf")]
    #[garde(skip)]
    pub csrf: String,
    #[garde(email)]
    pub email: String,
    #[garde(length(min = 1, max = 200))]
    pub password: String,
    #[serde(default)]
    #[garde(skip)]
    pub remember_me: bool,
    #[serde(default)]
    #[garde(skip)]
    pub next: Option<String>,
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RefundFormInput {
    #[garde(range(min = 1))]
    pub amount_cents: i64,
    #[garde(length(min = 3, max = 500))]
    pub reason: String,
}

impl Flashable for RefundFormInput {
    const ALLOWED_RAW_FIELDS: &'static [&'static str] = &["amount_cents", "reason"];

    fn write_flash_old_input(&self, out: &mut FlashOldInput) {
        // Exhaustive destructure (no `..`): adding a field to `RefundFormInput` forces a compile
        // error here so sensitive fields are never accidentally flashed or forgotten.
        let Self {
            amount_cents,
            reason,
        } = self;
        out.insert("amount_cents", amount_cents.to_string());
        out.insert("reason", reason);
    }
}

#[derive(Deserialize, Serialize, Validate)]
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

/// Hashes a high-entropy bearer token for storage.
#[must_use]
pub fn hash_secret(raw: &str) -> String {
    BearerHash::from_raw(raw).to_hex()
}

pub fn home(cx: &Cx, routes: AppRoutes) -> BoxView<'_> {
    view! {
        let identity = AppAuth::try_identity(cx)?;
        <html>
            <body>
                <h1>"Backroom (Module 4: cadre-data)"</h1>
                if let Some(identity) = identity {
                    <p>"Signed in as " (identity.user().name.as_str())</p>
                } else {
                    <p>"Guest"</p>
                    <a href=(routes.login.url_static())>"Sign in or create an account"</a>
                }
            </body>
        </html>
    }
    .boxed()
}

pub fn login_page(cx: &Cx, routes: AppRoutes) -> BoxView<'_> {
    view! {
        let csrf = guest_csrf_token(cx, routes.profile)?;
        <html>
            <body>
                <h1>"Sign in"</h1>
                <form (routes.login_submit.url_static().form_attrs())>
                    <input type="hidden" name="_csrf" value=(&csrf)>
                    <label>"Email" <input type="email" name="email" required=(true)></label>
                    <label>"Password" <input type="password" name="password" required=(true)></label>
                    <label><input type="checkbox" name="remember_me" value="true"> "Remember me"</label>
                    <button type="submit">"Sign in"</button>
                </form>
                <h2>"Create an account"</h2>
                <form (routes.signup.url_static().form_attrs())>
                    <input type="hidden" name="_csrf" value=(&csrf)>
                    <label>"Name" <input name="name" required=(true)></label>
                    <label>"Organization" <input name="org_name" required=(true)></label>
                    <label>"Email" <input type="email" name="email" required=(true)></label>
                    <label>"Password" <input type="password" name="password" minlength="8" required=(true)></label>
                    <button type="submit">"Sign up"</button>
                </form>
                <form (routes.session_reset.url_static().form_attrs())>
                    <button type="submit">"Clear a stale session"</button>
                </form>
            </body>
        </html>
    }
    .boxed()
}

pub async fn session_reset(cx: &Cx, routes: AppRoutes) -> Result<Response> {
    clear_stale_session_response::<BackroomIdentity>(cx, routes.login.url_static()).await
}

fn request_user_agent(cx: &Cx) -> String {
    headers(cx)
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("unknown")
        .chars()
        .take(200)
        .collect()
}

/// Realistic atomic signup: creates User (enforcing DB UNIQUE email -> field-level 422),
/// default Org, Admin Membership, session with custom `SessionMeta { user_agent }` via
/// `AppAuth::login_in_tx_with`, AuditEvent, and welcome Outbox entry in ONE `IMMEDIATE`
/// transaction — staging the session cookie ONLY after `tx.commit()`.
pub async fn signup(
    cx: &Cx,
    routes: AppRoutes,
    ValidatedForm(input): ValidatedForm<SignupForm>,
) -> Result<SeeOther> {
    let input = input.into_inner();
    verify_guest_csrf(cx, routes.profile, &input.csrf)?;
    let user_agent = request_user_agent(cx);
    let password_hash = password_hasher(cx)
        .ok_or_else(|| topcoat::Error::msg("Backroom password hasher is missing"))?
        .hash_password(&input.password)
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;

    let mut handle = db(cx)?;
    let mut tx = begin_immediate(cx, &mut handle).await?;
    let now = tx.now_utc();

    let user = match User::create()
        .email(input.email)
        .name(input.name)
        .password_hash(password_hash)
        .last_login_at(Some(now))
        .exec(&mut tx)
        .await
    {
        Ok(u) => u,
        Err(err) if err.is_unique_violation() => return Err(BackroomError::EmailTaken.into()),
        Err(err) => return Err(err.into()),
    };

    let org = Org::create().name(input.org_name).exec(&mut tx).await?;
    Membership::create()
        .org_id(org.id)
        .user_id(user.id)
        .role(Role::Admin)
        .exec(&mut tx)
        .await?;

    let cookie = AppAuth::login_in_tx_with(
        cx,
        &mut tx,
        &user,
        LoginOptions::with_meta(SessionMeta {
            user_agent: user_agent.clone(),
        }),
    )
    .await?;

    AuditEvent::create()
        .user_id(user.id)
        .org_id(Some(org.id))
        .action("signup".to_owned())
        .detail(format!("ua={user_agent}"))
        .created_at(now)
        .exec(&mut tx)
        .await?;

    enqueue_in(
        cx,
        &mut tx,
        SendWelcomeEmail {
            user_id: user.id,
            org_id: org.id,
        },
        JobEnqueueOptions::default(),
    )
    .await?;

    tx.commit_and(cookie).await?;

    Flash::put_redirect(
        cx,
        routes.orders.index.url(org.id)?,
        FlashPayload::message("Welcome to Backroom!"),
    )
    .await
}

/// Realistic atomic login: updates `last_login_at`, persists session with custom `SessionMeta`
/// and optional `remember_me` TTL (30 days vs default 24h) via `AppAuth::login_in_tx_with`,
/// and writes an `AuditEvent` inside ONE transaction before staging the session cookie.
pub async fn login(
    cx: &Cx,
    routes: AppRoutes,
    ValidatedForm(input): ValidatedForm<LoginForm>,
) -> Result<SeeOther> {
    let input = input.into_inner();
    verify_guest_csrf(cx, routes.profile, &input.csrf)?;
    let user_agent = request_user_agent(cx);

    let mut handle = db(cx)?;
    let user = User::filter(User::fields().email().eq(input.email))
        .exec(&mut handle)
        .await?
        .into_iter()
        .next();
    let hasher = password_hasher(cx)
        .ok_or_else(|| topcoat::Error::msg("Backroom password hasher is missing"))?;
    let (outcome, upgraded_hash) = hasher
        .verify_and_upgrade(
            &input.password,
            user.as_ref().map(|user| user.password_hash.as_str()),
        )
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let VerifyOutcome::Valid { .. } = outcome else {
        return Err(BackroomError::InvalidCredentials.into());
    };
    let verified_user = user.ok_or(BackroomError::InvalidCredentials)?;

    // Recheck the verified hash under the writer lock in case the password was reset.
    let mut tx = begin_immediate(cx, &mut handle).await?;
    let now = tx.now_utc();
    let mut user = User::filter(User::fields().id().eq(verified_user.id))
        .filter(
            User::fields()
                .password_hash()
                .eq(verified_user.password_hash),
        )
        .first()
        .exec(&mut tx)
        .await?
        .ok_or(BackroomError::InvalidCredentials)?;
    let mut update = user.update().last_login_at(Some(now));
    if let Some(hash) = upgraded_hash {
        update = update.password_hash(hash);
    }
    update.exec(&mut tx).await?;

    let mut options = LoginOptions::with_meta(SessionMeta {
        user_agent: user_agent.clone(),
    });
    if input.remember_me {
        options = options.with_ttl(SignedDuration::from_hours(24 * 30));
    }
    let cookie = AppAuth::login_in_tx_with(cx, &mut tx, &user, options).await?;

    AuditEvent::create()
        .user_id(user.id)
        .org_id(None)
        .action("login".to_owned())
        .detail(format!("remember_me={} ua={user_agent}", input.remember_me))
        .created_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit_and(cookie).await?;

    let next = input
        .next
        .and_then(|target| SafeRedirect::parse(&target, public_origin(cx)));
    Ok(SafeRedirect::or_fallback(next, routes.home.url_static()).into_see_other())
}

/// Realistic atomic logout: revokes the active session via `Identity::logout_in` and records
/// an `AuditEvent` inside ONE transaction, staging the expired cookie ONLY after commit confirms
/// revocation via `tx.commit_and(cookie)`.
pub async fn logout(cx: &Cx, routes: AppRoutes) -> Result<SeeOther> {
    let identity = AppAuth::identity(cx)?;
    let user_id = identity.user().id;
    let mut handle = db(cx)?;
    let mut tx = begin_immediate(cx, &mut handle).await?;
    let now = tx.now_utc();

    let cookie = identity.logout_in(&mut tx).await?;

    AuditEvent::create()
        .user_id(user_id)
        .org_id(None)
        .action("logout".to_owned())
        .detail("session_revoked".to_owned())
        .created_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit_and(cookie).await?;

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
        let banner = flash_message(cx).map(str::to_owned);

        <html>
            <body>
                <h1>"Orders"</h1>
                if let Some(msg) = banner {
                    <p data-flash="message">(msg)</p>
                }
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
                    let next_href = routes.index.url(org_id)?.with_query(&Paged {
                        cursor: Some(cursor_token),
                        filter: OrderFilter {
                            per_page: q.filter.per_page,
                        },
                    })?;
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

        let identity = AppAuth::identity(cx)?;
        let can_refund = identity.can(RefundOrder, &order)?;
        let receipt = AppAuth::sign_url(
            cx,
            &routes.receipt.url((org_id, order_id))?,
            routes.receipt_leaf_name(),
            SignedDuration::from_mins(15),
        )?;
        let csrf = identity.csrf_field()?;
        let refund_form = routes.refund_form.url((org_id, order_id))?.form_attrs();
        let banner = flash_message(cx).map(str::to_owned);
        let old_amount = flash_old(cx, "amount_cents").to_owned();
        let old_reason = flash_old(cx, "reason").to_owned();
        let amount_errs: Vec<String> = flash_field_errors(cx, "amount_cents")
            .into_iter()
            .map(str::to_owned)
            .collect();
        let reason_errs: Vec<String> = flash_field_errors(cx, "reason")
            .into_iter()
            .map(str::to_owned)
            .collect();

        <html>
            <body>
                <h1>(order.reference)</h1>
                if let Some(msg) = banner {
                    <p data-flash="message">(msg)</p>
                }
                <p>(order.total_cents) " cents - " (order.status.label())</p>
                <a href=(receipt)>"View receipt"</a>
                if can_refund {
                    <form (refund_form)>
                        (csrf)
                        for err in amount_errs {
                            <p data-flash-error="amount_cents">(err)</p>
                        }
                        <input name="amount_cents" type="number" min="1" value=(old_amount)>
                        for err in reason_errs {
                            <p data-flash-error="reason">(err)</p>
                        }
                        <input name="reason" type="text" value=(old_reason)>
                        <button type="submit">"Refund"</button>
                    </form>
                }
            </body>
        </html>
    }
    .boxed()
}

/// Renders the order details granted by this signed receipt URL.
pub fn order_receipt(cx: &Cx, (org_id, order_id): (OrgId, OrderId)) -> BoxView<'_> {
    view! {
        let mut handle = db(cx)?;
        let order = Order::filter(Order::fields().org_id().eq(org_id))
            .filter(Order::fields().id().eq(order_id))
            .exec(&mut handle)
            .await?
            .into_iter()
            .next()
            .ok_or_else(not_found)?;

        <html>
            <body>
                <h1>"Receipt for " (order.reference)</h1>
                <p>(order.total_cents) " cents - " (order.status.label())</p>
            </body>
        </html>
    }
    .boxed()
}

/// Shared atomic refund transaction used by both HTML form and JSON API handlers.
async fn refund_order(
    cx: &Cx,
    org_id: OrgId,
    order_id: OrderId,
    input: ApiRefundInput,
    key: Option<IdempotencyKey>,
) -> Result<RefundDto> {
    let mut handle = db(cx)?;
    let mut tx = begin_immediate(cx, &mut handle).await?;
    let amount_cents = input.amount_cents;
    let reason = input.reason.as_str();
    let dto = if let Some(key) = key {
        let actor_id = AppAuth::user(cx)?.id;
        let input = (actor_id, org_id, order_id, &input);
        tx.idempotent(cx, key, &input, async move |tx| {
            apply_refund(cx, tx, org_id, order_id, amount_cents, reason).await
        })
        .await?
    } else {
        apply_refund(cx, &mut tx, org_id, order_id, amount_cents, reason).await?
    };
    tx.commit().await?;
    Ok(dto)
}

async fn apply_refund(
    cx: &Cx,
    tx: &mut Tx<'_>,
    org_id: OrgId,
    order_id: OrderId,
    amount_cents: i64,
    reason: &str,
) -> Result<RefundDto> {
    let live_order = Order::filter(Order::fields().org_id().eq(org_id))
        .filter(Order::fields().id().eq(order_id))
        .exec(tx)
        .await?
        .into_iter()
        .next()
        .ok_or_else(not_found)?;

    // Authoritative 1-step in-transaction check of live session/bearer + membership + order.
    let proof = AppAuth::identity(cx)?
        .authorize_in(tx, RefundOrder, &live_order)
        .await?;

    let prior_refunds = Refund::filter(Refund::fields().org_id().eq(org_id))
        .filter(Refund::fields().order_id().eq(order_id))
        .exec(tx)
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
    .exec_one_or(tx, || BackroomError::OrderConflict)
    .await?;

    let now = tx.now_utc();
    let refund = Refund::create()
        .org_id(org_id)
        .order_id(order_id)
        .actor_id(proof.user().id)
        .amount_cents(amount_cents)
        .reason(reason)
        .created_at(now)
        .exec(tx)
        .await?;

    enqueue_in(
        cx,
        tx,
        NotifyRefund {
            refund_id: refund.id,
        },
        JobEnqueueOptions::default(),
    )
    .await?;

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
    let RefundFormInput {
        amount_cents,
        reason,
    } = input.into_inner();
    let input = ApiRefundInput {
        amount_cents,
        reason,
    };
    refund_order(cx, org_id, order_id, input, None).await?;
    Flash::put_redirect(
        cx,
        routes.show.url((org_id, order_id))?,
        FlashPayload::message("Refund recorded."),
    )
    .await
}

pub async fn api_refund_json(
    cx: &Cx,
    (org_id, order_id): (OrgId, OrderId),
    ValidatedJson(input): ValidatedJson<ApiRefundInput>,
) -> Result<Json<RefundDto>> {
    let key = try_idempotency_key(cx)?;
    let dto = refund_order(cx, org_id, order_id, input.into_inner(), key).await?;
    Ok(Json(dto))
}
