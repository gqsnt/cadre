# 8. Reference App: Backroom

*Cadre design · chapter 8 · [index](../README.md) · prev: [7. Boundaries](7-boundaries.md)*

Staff open an organization, find an order, refund it and return to the same detail page. The refund transaction records the money movement and queues the receipt together. The same action serves an HTML form and the bearer API. Backroom is the M2 acceptance app, with worker execution and coordinated drain exercised in M3. [Milestone gates](6-contracts.md#64-milestones-m0m4)

The Cadre APIs below are design contracts. Names owned by the app, including its backend, fixtures, provider and configuration, denote ordinary Rust code whose routine implementation is omitted. Where the ledger leaves a Cadre helper's shape open, the example identifies that shape. Pinned upstream surfaces are documented in [seams.md](seams.md).

## 8.1 Layout

```text
backroom/
├── Cargo.toml
├── src/
│   ├── lib.rs            # library modules and shared services factory
│   ├── main.rs           # database, profile, App::build and hosting
│   ├── routes.rs         # root tree and tenant boundary
│   ├── orders_routes.rs  # mounted OrdersRouter
│   ├── ids.rs
│   ├── models.rs
│   ├── access.rs         # Actor, permissions and actions
│   ├── forms.rs
│   ├── handlers/         # orders, pages, session, API, receipts, search and bulk
│   ├── orders.rs         # scoped queries and the write transaction
│   ├── views.rs
│   ├── jobs.rs
│   ├── mail.rs
│   └── tests.rs
└── tests/ui/             # wrong-action proof fixture
```

The mount name `orders` supplies the handle and the stable route name. The fragment owns the `/orders` URL segment and works in a different module or package.

## 8.2 `Cargo.toml`

```toml
[package]
name = "backroom"
version = "0.1.0"
edition = "2024"
rust-version = "1.99"

[dependencies]
cadre   = { version = "0.1", features = ["limit", "jobs"] }
topcoat = { version = "=0.12.1", default-features = false, features = ["asset", "cookie", "router", "runtime", "serve", "session"] }
toasty  = { version = "=0.11.0", features = ["sqlite", "jiff"] }
garde   = { version = "0.22", features = ["derive", "email"] }
serde   = { version = "1", features = ["derive"] }
tokio   = { version = "1", features = ["macros", "rt-multi-thread"] }

[dev-dependencies]
cadre      = { version = "0.1", features = ["testkit"] }
http       = "1"
serde_json = "1"
toasty-core = "=0.11.0"
trybuild   = "1"
```

`cadre 0.1` is a placeholder for the M2 packages. The model timestamp and job duration use `cadre::core::jiff`, on the same 0.2 line as Toasty's `jiff` feature. M0 checks the exact consumer lock on Rust 1.99, including one compatible Garde trait identity and the shared `http 1` types. Topcoat's opt-in feature chain comes from `topcoat-0.12.1/Cargo.toml:58-72,200-222`. Toasty's SQLite/Jiff switches are at `toasty-0.11.0/Cargo.toml:51-59,89`.

## 8.3 Typed IDs — `src/ids.rs`

```rust
use std::{fmt, str::FromStr};

#[derive(Debug)]
pub struct InvalidId;

impl fmt::Display for InvalidId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("expected an ID in SQLite's signed integer range")
    }
}

impl std::error::Error for InvalidId {}

macro_rules! id {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash,
                 serde::Serialize, serde::Deserialize, toasty::Embed)]
        pub struct $name(pub u64);

        impl FromStr for $name {
            type Err = InvalidId;

            fn from_str(s: &str) -> Result<Self, InvalidId> {
                let value: u64 = s.parse().map_err(|_| InvalidId)?;
                Self::try_from(value)
            }
        }

        impl TryFrom<u64> for $name {
            type Error = InvalidId;

            fn try_from(value: u64) -> Result<Self, InvalidId> {
                i64::try_from(value).map_err(|_| InvalidId)?;
                Ok(Self(value))
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, f)
            }
        }
    };
}

id!(UserId);
id!(OrgId);
id!(OrderId);
id!(RefundId);
```

One type travels through the URL, the model and the proof. Only auto-generated keys and checked inputs enter SQLite. Its driver binds a `u64` by casting to `i64`, so Backroom keeps persisted IDs and versions within `i64::MAX` and uses `i64::try_from` at raw SQL binds. Native JSON scalar IDs get the same range check before a repository query. [Toasty field and storage seams](seams.md#field-types)

## 8.4 Toasty models — `src/models.rs`

```rust
use cadre::core::jiff::Timestamp;
use crate::ids::{OrderId, OrgId, RefundId, UserId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, toasty::Embed)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus { Paid, Refunded, Archived }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, toasty::Embed)]
pub enum Role { Admin, Staff }

#[derive(toasty::Model)]
pub struct User {
    #[key] #[auto] pub id: UserId,
    #[unique] pub email: String,
    pub name: String,
    pub password_hash: String,
}

#[derive(Debug, toasty::Model)]
pub struct Org {
    #[key] #[auto] pub id: OrgId,
    pub name: String,
}

#[derive(Debug, toasty::Model)]
#[unique(user_id, org_id)]
pub struct Membership {
    #[key] #[auto] pub id: u64,
    #[index] pub user_id: UserId,
    #[index] pub org_id: OrgId,
    pub role: Role,
}

#[derive(Debug, toasty::Model)]
pub struct Order {
    #[key] #[auto] pub id: OrderId,
    #[index] pub org_id: OrgId,
    pub reference: String,
    pub total_cents: i64,
    pub status: OrderStatus,
    #[version] pub version: u64,
    pub created_at: Timestamp,
}

#[derive(Debug, toasty::Model)]
pub struct Refund {
    #[key] #[auto] pub id: RefundId,
    #[index] pub order_id: OrderId,
    #[index] pub org_id: OrgId,
    pub actor_id: UserId,
    pub amount_cents: i64,
    pub reason: String,
    pub created_at: Timestamp,
}
```

The unique `(user_id, org_id)` membership represents the authoritative tenant grant. A missing row hides the tenant. A role decode failure propagates as a store error. The user verifier stays outside formatted values. The model stores state and a version, and the service computes refundable balance from committed refunds in the same tenant.

## 8.5 Principal, actions and policy — `src/access.rs`

```rust
use cadre::auth::{Action, Decision, Principal, Resource, TenantAction};
use crate::{ids::{OrderId, OrgId, UserId}, models::{self, Order, OrderStatus}};
pub use crate::models::Role;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Perm { OrdersRead, OrdersCreate, OrdersArchive, BillingRefund }

pub struct Actor {
    pub id: UserId,
    pub name: String,
}

impl Principal for Actor {
    type Id = UserId;
    type TenantId = OrgId;
    type Role = Role;
    type Perm = Perm;
    fn id(&self) -> &UserId { &self.id }
}

impl Resource for models::Order {
    type Id = OrderId;
    type TenantId = OrgId;
    fn id(&self) -> &OrderId { &self.id }
    fn tenant_id(&self) -> Option<&OrgId> { Some(&self.org_id) }
}

#[derive(Clone, Copy)] pub struct ViewOrder;
#[derive(Clone, Copy)] pub struct RefundOrder;
#[derive(Clone, Copy)] pub struct ArchiveOrder;
#[derive(Clone, Copy)] pub struct ListOrders;
#[derive(Clone, Copy)] pub struct CreateOrder;

impl Action<Order> for ViewOrder {
    type Actor = Actor;
    const PERMISSION: Perm = Perm::OrdersRead;
    const WRITES: bool = false;

    fn decide(self, _actor: &Actor, order: &Order) -> Decision {
        match order.status {
            OrderStatus::Archived => Decision::Hide,
            OrderStatus::Paid | OrderStatus::Refunded => Decision::Allow,
        }
    }
}

impl Action<Order> for RefundOrder {
    type Actor = Actor;
    const PERMISSION: Perm = Perm::BillingRefund;

    fn decide(self, _actor: &Actor, order: &Order) -> Decision {
        match order.status {
            OrderStatus::Archived => Decision::Hide,
            OrderStatus::Paid => Decision::Allow,
            OrderStatus::Refunded => Decision::Deny,
        }
    }
}

impl Action<Order> for ArchiveOrder {
    type Actor = Actor;
    const PERMISSION: Perm = Perm::OrdersArchive;

    fn decide(self, actor: &Actor, order: &Order) -> Decision {
        ViewOrder.decide(actor, order)
    }
}

impl TenantAction for ListOrders {
    type Actor = Actor;
    const PERMISSION: Perm = Perm::OrdersRead;
}

impl TenantAction for CreateOrder {
    type Actor = Actor;
    const PERMISSION: Perm = Perm::OrdersCreate;
    const WRITES: bool = true;
}
```

`authorize` checks the record's tenant against the bound request tenant, checks membership and intersects the authoritative grants with any bearer scopes and tenant restriction before `decide`. `authorize_owned` carries a read into the lazy view. `authorize_tenant` covers collection operations, including search and a create service that takes `TenantProof<'_, CreateOrder>` and validated proposed state. Recheck a write proof through the transaction before changing rows.

| Role | OrdersRead | OrdersCreate | OrdersArchive | BillingRefund |
|---|---|---|---|---|
| Admin | ✓ | ✓ | ✓ | ✓ |
| Staff | ✓ | ✓ | ✓ | — |

## 8.6 Forms — `src/forms.rs`

```rust
use cadre::{data::PerPage, forms::Form};
use garde::Validate;
use serde::{Deserialize, Serialize};
use crate::models::OrderStatus;

#[derive(Debug, Serialize, Deserialize, Validate, Form)]
pub struct RefundForm {
    #[cadre(flash)]
    #[garde(range(min = 1))]
    pub amount_cents: i64,
    #[cadre(flash)]
    #[garde(length(min = 3, max = 500))]
    pub reason: String,
}

#[derive(Serialize, Deserialize, Validate, Form)]
pub struct LoginForm {
    #[cadre(flash)]
    #[garde(email)]
    pub email: String,
    #[cadre(sensitive)]
    #[garde(length(min = 1, max = 1024))]
    pub password: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Validate)]
#[serde(default)]
pub struct OrderFilter {
    #[garde(skip)]
    pub status: Option<OrderStatus>,
    #[garde(length(min = 1, max = 64))]
    pub reference_prefix: Option<String>,
    #[garde(skip)]
    pub per_page: PerPage<100, 25>,
}
```

`Form` generates redacting `Debug` for `LoginForm`. Only the allowlisted email can be flashed. The URL query is `Paged<OrderFilter>`: Cadre strips `cursor` before decoding the filter, validates the filter and supplies `Validated<Paged<OrderFilter>>`. `PerPage<100, 25>` supplies the default and enforces the bound.

### The two-boundary validation rule

| Boundary | Backroom behavior |
|---|---|
| Wire | `query(q)` runs Garde and reports 400 with collected errors. `query_raw(q)` is the explicit raw binding. Decoded invalid forms use `on_invalid` and recipient-bound flash. Decoded invalid JSON returns a 422 problem with field errors. |
| Domain | The refund transaction checks status, balance, permission and version against current state. An over-refund or stale version gets 409. |

## 8.7 The tree — `src/routes.rs`

```rust
use std::{num::NonZeroU32, time::Duration};
use cadre::{auth::rule, limit::{LimitKey, RateLimit}};
use crate::{access::{Actor, Perm, Role}, forms::*, handlers::*, ids::*, views::layouts};
use cadre::data::Paged;

const LOGIN_PER_MIN: NonZeroU32 = NonZeroU32::new(5).unwrap();
pub(crate) const WRITES_PER_MIN: NonZeroU32 = NonZeroU32::new(30).unwrap();
const API_PER_MIN: NonZeroU32 = NonZeroU32::new(120).unwrap();
const API_BURST: NonZeroU32 = NonZeroU32::new(20).unwrap();

cadre::router! {
    pub router App {
        principal Actor;
        guard session;

        GET livez() "/livez" => pages::livez {
            override guard none;
            access rule::public();
        }
        GET readyz() "/readyz" => pages::readyz {
            override guard none;
            access rule::public();
        }

        scope site {
            access rule::public();
            layout layouts::shell;

            PAGE home() "/" => pages::home;

            scope login {
                path "/login";
                override access rule::guest_only();

                PAGE form() "/" => session::login_page;
                POST submit(input: LoginForm) "/" => session::login {
                    body form(input);
                    on_invalid App::site().login().form();
                    limit RateLimit::per_min(LOGIN_PER_MIN).burst(LOGIN_PER_MIN).by(LimitKey::Ip);
                }
            }

            POST logout() "/logout" => session::logout {
                override access rule::authenticated();
            }
            POST session_reset() "/session/reset" => session::reset_stale {
                override guard none;
            }
        }

        scope receipts {
            path "/receipts";
            override guard none;
            access rule::signed_url();

            PAGE show(order_id: OrderId) "/{order_id}" => receipts::show;
        }

        scope org(org_id: OrgId) {
            path "/orgs/{org_id}";
            tenant org_id;
            access rule::authenticated();
            layout layouts::shell;

            PAGE dashboard() "/" => pages::dashboard;
            mount orders => crate::orders_routes::OrdersRouter;

            scope admin {
                path "/admin";
                access (rule::role(Role::Admin) | rule::perm(Perm::BillingRefund))
                    & rule::recent_auth(Duration::from_secs(15 * 60));
                override layout layouts::bare;

                PAGE members() "/members" => pages::members;
            }
        }

        scope live {
            access rule::authenticated();

            shard search::order_results;
            procedure bulk::archive_orders {
                limit RateLimit::per_min(WRITES_PER_MIN).by(LimitKey::UserOrIp);
            }
        }

        scope api {
            path "/api/v1";
            override guard bearer;
            format Json;
            access rule::authenticated();
            cors crate::partner_cors();
            limit RateLimit::both(
                RateLimit::per_min(API_PER_MIN).burst(API_BURST).by(LimitKey::ApiToken),
                RateLimit::per_min(API_PER_MIN).by(LimitKey::Ip),
            );

            scope tenant_orgs(org_id: OrgId) {
                path "/orgs/{org_id}";
                tenant org_id;

                GET orders(q: Paged<OrderFilter>) "/orders" -> api::OrderPage => api::list_orders {
                    query(q);
                    access rule::perm(Perm::OrdersRead);
                }
                POST refund(order_id: OrderId, input: RefundForm)
                    "/orders/{order_id}/refunds" -> api::RefundDto => api::refund {
                    body json(input);
                    access rule::perm(Perm::BillingRefund);
                }
            }
        }
    }
}
```

`partner_cors` is an app function returning the Cadre `CorsPolicy` for `https://partner.example`. The build lowers that allowlist to the API's effective `OriginPolicy`. It generates `OPTIONS` on those paths with `guard none`, public access and no tenant gate or credential-keyed quota. Preflight validates the requested method and `Authorization` / `Content-Type`; the actual POST still runs bearer and tenant admission. Session and native routes keep their own origin rules. `/livez` checks the process. `/readyz` also checks the drain flag and a bounded database probe.

### Mounted orders — `src/orders_routes.rs`

```rust
// src/orders_routes.rs — self-contained, zero dependency on `crate::routes::App`
use std::{num::NonZeroU32, time::Duration};
use cadre::{auth::rule, data::Paged, limit::{LimitKey, RateLimit}, router::SignedHref, Result};
use topcoat::context::Cx;
use crate::{
    access::{Actor, Perm},
    forms::{OrderFilter, RefundForm},
    handlers::orders as handlers,
    ids::{OrderId, OrgId},
    views::layouts,
};

const WRITES_PER_MIN: NonZeroU32 = NonZeroU32::new(30).unwrap();

/// Explicit cross-tree link dependency injected by the host application via `AppServices::with(...)`.
#[derive(Clone, Copy)]
pub struct ReceiptLinks(pub fn(&Cx, OrderId, Duration) -> Result<SignedHref>);

cadre::subrouter! {
    pub subrouter OrdersRouter {
        principal Actor;
        params(org_id: OrgId);
        requires tenant org_id;

        path "/orders";
        access rule::perm(Perm::OrdersRead);
        layout layouts::org_nav;

        PAGE index(q: Paged<OrderFilter>) "/" => handlers::index { query(q); }
        PAGE show(order_id: OrderId) "/{order_id}" => handlers::show;
        POST refund(order_id: OrderId, input: RefundForm) "/{order_id}/refund" => handlers::refund {
            access rule::perm(Perm::BillingRefund);
            body form(input);
            on_invalid |orders| orders.show(order_id);
            limit RateLimit::per_min(WRITES_PER_MIN).by(LimitKey::UserOrIp);
        }
    }
}
```

`App::org(org_id).orders().show(order_id)` has the same path, name and argument order as the inline version. The fragment declares its own rate constant, the exact ancestor capture and tenant slot, and its sole cross-tree dependency (`ReceiptLinks`, wired by the host application in `services(...)`), while handlers recover their active mount occurrence via `OrdersRouter::nav(cx)?` (`OrdersNav`). Neither `orders_routes.rs`, `handlers/orders.rs`, nor the `orders_table`/`order_detail` views reference `App`, so moving the orders slice to another crate introduces **zero** dependency on `App`, and mounting it twice keeps every redirect and link pointed at its own placement. The root const proves C1/C2/C6/C7 across mounts, and the builder checks C5 across the materialized tree.

| Leaf | Guard | Effective access | Layouts |
|---|---|---|---|
| `site.home` | session | public | shell |
| `site.login.form` | session | guest only | shell |
| `org.orders.show` | session | tenant + authenticated + OrdersRead | shell → org_nav |
| `org.orders.refund` | session | tenant + authenticated + OrdersRead + BillingRefund | — |
| `org.admin.members` | session | tenant + authenticated + (Admin or BillingRefund) + recent auth | bare |
| `receipts.show` | none | signed URL | — |
| `live.archive_orders` | session | authenticated, then explicit proofs in the handler | — |
| `api.tenant_orgs.refund` | bearer | tenant + authenticated + BillingRefund | — |

## 8.8 Plain handlers — `src/handlers/`

The generated adapter passes `&Cx`, the ordered ancestor captures, then the declared inputs. A mounted page and the equivalent inline page call the same function.

```rust
// src/handlers/orders.rs — portable fragment handlers (zero import of `crate::routes::App`)
use cadre::{
    auth::{authorize, authorize_owned, authorize_tenant},
    data::{Paged, next_cursor},
    forms::Validated,
    router::RouteHandle,
    Result,
};
use topcoat::{context::{Cx, try_context}, router::error::SeeOther, view::View};
use crate::{access::*, forms::*, ids::*, orders, orders_routes::{OrdersRouter, ReceiptLinks}, views};

pub async fn index(cx: &Cx, org_id: OrgId, q: Validated<Paged<OrderFilter>>) -> Result<impl View> {
    let scope = authorize_tenant(cx, &org_id, ListOrders).await?;
    let q = q.into_inner();
    let binding = orders::cursor_binding(&scope, &q.filter);
    let page = orders::list(&scope, &q, &binding).await?;
    let next = next_cursor(cx, &binding, &page)?;
    let nav = OrdersRouter::nav(cx)?;
    Ok(views::orders_table(cx, nav, q.filter, page, next))
}

pub async fn show(cx: &Cx, org_id: OrgId, order_id: OrderId) -> Result<impl View> {
    let order = orders::load(cx, org_id, order_id).await?;
    let order = authorize_owned(cx, ViewOrder, order).await?;
    let nav = OrdersRouter::nav(cx)?;
    let receipt_links = try_context::<ReceiptLinks>(cx)
        .ok_or_else(|| topcoat::Error::msg("ReceiptLinks service not registered"))?;
    let receipt_href = (receipt_links.0)(cx, order.id, std::time::Duration::from_secs(900))?;
    Ok(views::order_detail(cx, nav, order, receipt_href))
}

pub async fn refund(cx: &Cx, org_id: OrgId, order_id: OrderId,
                    input: Validated<RefundForm>) -> Result<SeeOther> {
    let order = orders::load(cx, org_id, order_id).await?;
    let proof = authorize(cx, RefundOrder, &order).await?;
    orders::issue_refund(proof, input).await?;
    OrdersRouter::nav(cx)?.show(order_id).see_other(cx)
}
```

```rust
// src/handlers/pages.rs — host-app pages
use cadre::Result;
use topcoat::{context::Cx, router::response::AsyncIntoResponse, view::View};
use crate::{ids::OrgId, orders, routes::App, views};

pub async fn home(cx: &Cx) -> Result<impl View> {
    Ok(views::home(cx))
}

pub async fn dashboard(cx: &Cx, org_id: OrgId) -> Result<impl View> {
    let name = App::user(cx)?.name.clone();
    Ok(views::dashboard(cx, org_id, name))
}

pub async fn members(cx: &Cx, org_id: OrgId) -> Result<impl View> {
    Ok(views::members(cx, orders::members(cx, org_id).await?))
}

pub async fn livez(_cx: &Cx) -> Result<impl AsyncIntoResponse + Send> {
    Ok("ok")
}

pub async fn readyz(cx: &Cx) -> Result<impl AsyncIntoResponse + Send> {
    crate::readiness::check(cx).await?;
    Ok("ready")
}
```

`readiness::check` is an app bridge to the Supervisor drain flag and a bounded database probe through an executor. When draining or the probe fails, it returns `topcoat::router::error::service_unavailable(1).into()` (503 with `Retry-After: 1`). The display name is cloned before the lazy view. The order detail instead owns a `Granted<Order, ViewOrder>`, so the type carries the decision into the view.

```rust
// src/handlers/session.rs
use cadre::{auth::session, core::Problem, forms::Validated, router::RouteHandle, Result};
use topcoat::{context::Cx, router::error::{SeeOther, see_other}, view::View};
use crate::{forms::LoginForm, routes::App, views};

pub async fn login_page(cx: &Cx) -> Result<impl View> {
    Ok(views::login_form(cx))
}

pub async fn login(cx: &Cx, input: Validated<LoginForm>) -> Result<SeeOther> {
    let input = input.into_inner();
    let Some(user) = crate::credentials::verify_password(cx, &input.email, &input.password).await? else {
        return Err(Problem::unprocessable(
            "invalid_credentials", "Login failed", "Email or password is wrong",
        ).into());
    };
    session::start(cx, &user).await?;
    match crate::credentials::safe_next(cx)? {
        Some(local) => Ok(see_other(local)),
        None => App::site().home().see_other(cx),
    }
}

pub async fn logout(cx: &Cx) -> Result<SeeOther> {
    session::stop(cx).await?;
    App::site().home().see_other(cx)
}

pub async fn reset_stale(cx: &Cx) -> Result<SeeOther> {
    session::clear_stale(cx).await?;
    App::site().login().form().see_other(cx)
}
```

The password service budgets Argon2id and runs comparable dummy verification for unknown accounts. `safe_next` returns a parsed same-application local target or asks the handler to use the typed fallback. `session::start` atomically records `reauth_at`. A successful password re-prompt uses `session::reauthenticated`, whose rotation commits the replacement and old-row revocation before staging the cookie. On logout, `AuthLayer` accepts the bounded form-encoded `_csrf` before invoking the bodyless handler.

```rust
// src/handlers/api.rs
use cadre::{
    auth::{authorize, authorize_tenant},
    data::{Paged, next_cursor},
    forms::Validated,
    Result,
};
use serde::{Deserialize, Serialize};
use topcoat::context::Cx;
use crate::{access::*, forms::*, ids::*, models::OrderStatus, orders};

#[derive(Serialize, Deserialize)]
pub struct OrderDto {
    pub id: OrderId,
    pub reference: String,
    pub total_cents: i64,
    pub status: OrderStatus,
}

#[derive(Serialize, Deserialize)]
pub struct OrderPage {
    pub items: Vec<OrderDto>,
    pub next_cursor: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct RefundDto {
    pub id: RefundId,
}

pub async fn list_orders(cx: &Cx, org_id: OrgId, q: Validated<Paged<OrderFilter>>) -> Result<OrderPage> {
    let scope = authorize_tenant(cx, &org_id, ListOrders).await?;
    let q = q.into_inner();
    let binding = orders::cursor_binding(&scope, &q.filter);
    let page = orders::list(&scope, &q, &binding).await?;
    let next_cursor = next_cursor(cx, &binding, &page)?;
    let items = page.items.into_iter().map(|order| OrderDto {
        id: order.id, reference: order.reference, total_cents: order.total_cents, status: order.status,
    }).collect();
    Ok(OrderPage { items, next_cursor })
}

pub async fn refund(cx: &Cx, org_id: OrgId, order_id: OrderId,
                    input: Validated<RefundForm>) -> Result<RefundDto> {
    let order = orders::load(cx, org_id, order_id).await?;
    let proof = authorize(cx, RefundOrder, &order).await?;
    Ok(RefundDto { id: orders::issue_refund(proof, input).await? })
}
```

```rust
// src/handlers/receipts.rs
use cadre::Result;
use topcoat::{context::Cx, view::View};
use crate::{ids::OrderId, orders, views};

pub async fn show(cx: &Cx, order_id: OrderId) -> Result<impl View> {
    let order = orders::load_for_receipt(cx, order_id).await?;
    Ok(views::receipt(cx, order))
}
```

Signed access is a GET/HEAD capability for the specific receipt path. The receipt query screens out archived orders, and the receipt view only shows the reference and amount. The bearer API and member pages need their own admission and proofs.

```rust
// src/handlers/search.rs
use cadre::{auth::authorize_tenant, Result};
use topcoat::{context::Cx, runtime::shard, view::View};
use crate::{access::ListOrders, ids::OrgId, orders, views};

#[shard]
pub async fn order_results(cx: &Cx, org_id: u64, q: String) -> Result<impl View> {
    let org_id = OrgId::try_from(org_id)?;
    let scope = authorize_tenant(cx, &org_id, ListOrders).await?;
    let hits = orders::search(&scope, &q).await?;
    Ok(views::search_hits(cx, org_id, hits))
}
```

```rust
// src/handlers/bulk.rs
use cadre::{auth::{authorize, authorize_tenant}, core::Problem, data::begin_immediate, Result};
use std::collections::BTreeSet;
use topcoat::{context::Cx, runtime::procedure};
use crate::{access::{ArchiveOrder, ListOrders}, ids::{OrderId, OrgId}, orders};

#[procedure]
pub async fn archive_orders(cx: &Cx, org_id: u64, ids: Vec<u64>) -> Result<u32> {
    if ids.is_empty() || ids.len() > 100 {
        return Err(Problem::unprocessable("archive_size", "Invalid archive batch",
            "Choose between 1 and 100 orders").into());
    }
    let org_id = OrgId::try_from(org_id)?;
    let scope = authorize_tenant(cx, &org_id, ListOrders).await?;
    let mut records = Vec::new();
    for id in ids.into_iter().collect::<BTreeSet<_>>() {
        records.push(orders::load(cx, *scope.tenant(), OrderId::try_from(id)?).await?);
    }
    let mut proofs = Vec::with_capacity(records.len());
    for order in &records {
        proofs.push(authorize(cx, ArchiveOrder, order).await?);
    }

    let mut db = cadre::data::db(cx)?;
    let mut tx = begin_immediate(cx, &mut db).await?;
    scope.recheck(&mut tx).await?;
    for proof in proofs {
        orders::archive(&mut tx, proof).await?;
    }
    tx.commit().await?;
    Ok(u32::try_from(records.len())?)
}
```

The batch caps input before deduplication, loads each distinct row in the chosen tenant and mints all record proofs before opening the writer. Inside one transaction it rechecks the grants and credentials, verifies every row's current version and persists the whole batch. A failed item rolls back earlier updates. A no-op outside tenant data would require an explicit `cadre::auth::global_only(cx)`; forgetting all proofs on a successful native POST returns 500.

The native entry points take `u64`, `Vec<u64>` and `String` through Topcoat's `Surrogated` types. The inline search uses the enclosing page's `Cx`. Its independent browser POST requires canonical `Origin` and JSON before either authorization function runs. The procedure has the same native origin/media gate. Use a managed HTTP form such as refund when an explicit session-bound CSRF token is necessary. [Frozen CSRF contract](3-auth.md#the-csrf-contract-frozen)

## 8.9 The mutation and the outbox — `src/orders.rs`, `src/jobs.rs`

Keep visibility and cursor binding with the query. A collection proof supplies the tenant and the fixed active-order visibility scope. All list and search paths apply these before paging, and any count uses the same predicate.

```rust
// src/orders.rs — scoped queries used by pages, API and natives
use cadre::{
    auth::{Authorized, TenantProof},
    data::{self, Paged, open_cursor},
    forms::Validated,
    jobs::{EnqueueOptions, enqueue_in},
    Result,
};
use topcoat::{context::Cx, router::error::not_found};
use toasty::{Executor, Transaction, stmt::Page};
use crate::{access::*, forms::*, ids::*, jobs::NotifyRefund, models::{Order, OrderStatus, Refund}};

type OrderBinding<'a> = (OrgId, &'static str, &'a OrderFilter, &'static str, &'static str, u32);

pub fn cursor_binding<'f>(scope: &TenantProof<'_, ListOrders>, filter: &'f OrderFilter) -> OrderBinding<'f> {
    (*scope.tenant(), "active-orders-v1", filter, "id", "desc", u32::from(filter.per_page))
}

pub async fn load(cx: &Cx, org_id: OrgId, order_id: OrderId) -> Result<Order> {
    let mut db = data::db(cx)?;
    load_order_scoped(&mut db, org_id, order_id).await
}

async fn load_order_scoped(executor: &mut dyn Executor, org_id: OrgId, order_id: OrderId) -> Result<Order> {
    Ok(Order::filter(Order::fields().org_id().eq(org_id))
        .filter(Order::fields().id().eq(order_id))
        .get(executor).await?)
}

pub async fn list(scope: &TenantProof<'_, ListOrders>, q: &Paged<OrderFilter>,
                  binding: &OrderBinding<'_>) -> Result<Page<Order>> {
    let cx = scope.cx();
    let mut db = data::db(cx)?;
    let mut query = Order::filter(Order::fields().org_id().eq(*scope.tenant()))
        .filter(Order::fields().status().ne(OrderStatus::Archived));
    if let Some(status) = q.filter.status {
        query = query.filter(Order::fields().status().eq(status));
    }
    if let Some(prefix) = &q.filter.reference_prefix {
        query = query.filter(Order::fields().reference().starts_with(prefix.clone()));
    }
    let mut page = query.order_by(Order::fields().id().desc())
        .paginate(usize::try_from(u32::from(q.filter.per_page))?);
    if let Some(token) = q.cursor.as_deref() {
        page = page.after(open_cursor(cx, binding, token)?);
    }
    Ok(page.exec(&mut db).await?)
}
```

The cursor binding is a serializable tuple over the tenant, visibility scope, validated filter, sort, direction and effective page size. The example uses `u32::from(PerPage)` as the proposed scalar conversion. The generated field and list APIs follow `toasty-macros-0.11.0/src/model/expand/fields.rs:230-262,466-482`, `src/model/expand/embedded_enum.rs:125-140` and `src/model/expand/query.rs:100-154`. The cursor lives on `Paged<F>`. Unique descending IDs make the order total. `orders::search` uses the same tenant and visibility filter, bounds the search term, and caps returned rows. `orders::load_for_receipt` loads by the signed path's ID and filters out archived rows.

```rust
// src/orders.rs — writes share one SQLite executor
pub async fn issue_refund(proof: Authorized<'_, Order, RefundOrder>,
                          input: Validated<RefundForm>) -> Result<RefundId> {
    let cx = proof.cx();
    let org_id = *proof.tenant_id().ok_or_else(not_found)?;
    let order_id = *proof.resource_id();
    let mut db = data::db(cx)?;
    let mut tx = data::begin_immediate(cx, &mut db).await?;

    proof.recheck(&mut tx).await?;
    let order = load_order_scoped(&mut *tx, org_id, order_id).await?;
    if order.version != proof.resource().version || order.status != OrderStatus::Paid {
        return Err(write_conflict());
    }
    let refunded = refunded_total(&mut *tx, org_id, order_id).await?;
    let new_total = refunded.checked_add(input.amount_cents).ok_or_else(write_conflict)?;
    if new_total > order.total_cents {
        return Err(write_conflict());
    }
    let status = if new_total == order.total_cents { OrderStatus::Refunded } else { OrderStatus::Paid };
    compare_and_set(&mut tx, &order, status).await?;

    let input = input.into_inner();
    let now = cadre::core::now_utc(cx)?;
    let refund = Refund::create()
        .order_id(order_id)
        .org_id(org_id)
        .actor_id(*proof.actor_id())
        .amount_cents(input.amount_cents)
        .reason(input.reason)
        .created_at(now)
        .exec(&mut *tx).await?;

    enqueue_in(cx, &mut tx, NotifyRefund { refund_id: refund.id }, EnqueueOptions::default()).await?;
    tx.commit().await?;
    Ok(refund.id)
}

pub async fn archive(tx: &mut Transaction<'_>, proof: Authorized<'_, Order, ArchiveOrder>) -> Result<()> {
    proof.recheck(tx).await?;
    let org_id = *proof.tenant_id().ok_or_else(not_found)?;
    let order = load_order_scoped(tx, org_id, *proof.resource_id()).await?;
    if order.status == OrderStatus::Archived {
        return Err(not_found().into());
    }
    if order.version != proof.resource().version {
        return Err(write_conflict());
    }
    compare_and_set(tx, &order, OrderStatus::Archived).await
}

async fn compare_and_set(tx: &mut Transaction<'_>, order: &Order, status: OrderStatus) -> Result<()> {
    let version = i64::try_from(order.version)?;
    let next_version = version.checked_add(1).ok_or_else(write_conflict)?;
    let changed = toasty::sql::statement(
        "UPDATE orders SET status = ?1, version = ?2
         WHERE org_id = ?3 AND id = ?4 AND status = ?5 AND version = ?6",
    )
    .bind(status.label())
    .bind(next_version)
    .bind(i64::try_from(order.org_id.0)?)
    .bind(i64::try_from(order.id.0)?)
    .bind(order.status.label())
    .bind(version)
    .exec(tx).await?;
    if changed != 1 {
        return Err(write_conflict());
    }
    Ok(())
}

fn write_conflict() -> cadre::Error {
    cadre::core::Problem::conflict(
        "order_conflict", "Order changed", "Reload the order and check its refundable balance",
    ).into()
}
```

`refunded_total` takes the supplied executor and scopes both tenant and order. The business guard from `begin_immediate(cx, &mut db)` borrows `db` with zero self-reference, supplies mutable access to the Toasty transaction and owns commit/rollback. The shared `AuthBackend` performs transaction-aware rechecks on that executor. SQLite immediate mode serializes writers, and comparing the authorized version plus requiring one affected row fences stale or changed state. The literal CAS uses pinned SQLite column names and the unit enum's lowercase discriminants. A fixture verifies the migrated schema used by that SQL. `now_utc`, the transaction guard's surface and the enqueue options are Cadre implementation obligations. Toasty emits create-builder `exec` at `toasty-macros-0.11.0/src/model/expand/create.rs:27-45`. Raw bind and execution are at `toasty-0.11.0/src/sql.rs:136-175`.

```rust
// src/models.rs — the same names used by SQLite's text discriminants and the view
impl OrderStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Paid => "paid",
            Self::Refunded => "refunded",
            Self::Archived => "archived",
        }
    }
}
```

```rust
// src/jobs.rs
use cadre::{jobs::{Delivery, Job, JobCx}, Result};
use crate::ids::RefundId;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct NotifyRefund {
    pub refund_id: RefundId,
}

impl Job for NotifyRefund {
    const NAME: &'static str = "backroom.notify_refund";
    const VERSION: u32 = 1;
    const MAX_AGE: Option<cadre::core::jiff::SignedDuration> =
        Some(cadre::core::jiff::SignedDuration::from_hours(23));

    async fn run(self, cx: &JobCx, delivery: Delivery) -> Result<()> {
        delivery.ensure_before_deadline(cx)?;
        crate::mail::send_refund_receipt(cx, self.refund_id, delivery).await
    }
}
```

```rust
// src/mail.rs
use cadre::{jobs::{Delivery, JobAuthKind, JobCx}, Result};
use crate::ids::RefundId;

pub async fn send_refund_receipt(cx: &JobCx, refund_id: RefundId, delivery: Delivery) -> Result<()> {
    let JobAuthKind::Service = cx.auth().kind() else {
        return Err(service_authority_required());
    };
    let payload = load_and_render_receipt(cx, refund_id).await?;
    let key = format!("backroom:refund-receipt:{refund_id}");
    // Provider adapter runs `delivery.ensure_before_deadline(cx)?` after any internal client/pool
    // waits, immediately before writing the HTTP request to the transport.
    provider_send_idempotent(cx, &delivery, &key, payload).await
}
```

The registry issues an opaque sealed `JobAuth` (`cx.auth().kind() == JobAuthKind::Service`) for `NotifyRefund`, a service obligation created by a committed refund. Application code cannot construct or forge `JobAuth`. The loader binds the receipt to that persisted refund and tenant, and the audit records both the initiating actor and the service execution. Delegated jobs inspect `JobAuthKind::Delegated` and call `cx.authorize_delegated(...)` to reload current grants.

The provider adapter must qualify a finite idempotency retention window longer than the 23-hour persisted deadline, including safety margin. Use the same key on every attempt. Inside `provider_send_idempotent`, the final `delivery.ensure_before_deadline(cx)?` sits at dispatch after any internal waits (connection checkout, token refresh) and returns a fenced dead-letter outcome on expiry. Retry needs both `now < deadline_utc` and `next_run_at < deadline_utc`. A send confirmed after the cutoff can still acknowledge while the lease holds if it started before the cutoff. M3 exercises replay, direct dead at claim, expiry at the provider dispatch boundary and acknowledgement across the cutoff.

## 8.10 Views — `src/views.rs`

```rust
use cadre::{auth::Granted, data::Paged, forms::csrf_field, router::{RouteHandle, SignedHref}};
use topcoat::{context::Cx, runtime::{Event, link, signal}, view::{view, View}};
use toasty::stmt::Page;
use crate::{access::ViewOrder, forms::OrderFilter, ids::OrgId, models::{Membership, Order}, orders_routes::OrdersNav, routes::App};

pub fn order_detail(cx: &Cx, orders: OrdersNav, order: Granted<Order, ViewOrder>,
                    receipt_href: SignedHref) -> impl View + '_ {
    let back = orders.index().q(first_page());
    let refund = orders.refund(order.id);

    view! {
        link(href: back.href()?, "All orders")
        <h1>(order.reference.as_str())</h1>
        <p>(order.total_cents) " cents · " (order.status.label())</p>

        if refund.can_for(cx, crate::access::RefundOrder, &*order).await? {
            <form method="post" action=(refund.href()?)>
                (csrf_field(cx)?)
                <label>"Amount in cents" <input name="amount_cents" type="number" min="1" required=""> </label>
                <label>"Reason" <input name="reason" required=""> </label>
                <button type="submit">"Refund"</button>
            </form>
        }

        <a href=(receipt_href)>"Open receipt link"</a>
    }
}

fn first_page() -> Paged<OrderFilter> {
    Paged { filter: OrderFilter::default(), cursor: None }
}

pub fn orders_table(cx: &Cx, orders: OrdersNav, filter: OrderFilter,
                    page: Page<Order>, next: Option<String>) -> impl View + '_ {
    view! {
        <h1>"Orders"</h1>
        <table>
            <thead><tr><th>"Reference"</th><th>"Status"</th></tr></thead>
            <tbody>
                for order in page.items.iter() {
                    <tr>
                        <td>link(href: orders.show(order.id).href()?, (order.reference.as_str()))</td>
                        <td>(order.status.label())</td>
                    </tr>
                }
            </tbody>
        </table>
        if let Some(cursor) = next {
            link(href: orders.index().q(Paged { filter, cursor: Some(cursor) }).href()?, "Next")
        }
    }
}

pub fn receipt(cx: &Cx, order: Order) -> impl View + '_ {
    layouts::root(cx, "Receipt", view! {
        <h1>"Receipt " (order.reference.as_str())</h1>
        <p>(order.total_cents) " cents"</p>
    })
}

pub fn home(cx: &Cx) -> impl View + '_ {
    view! {
        <h1>"Backroom"</h1>
        if App::try_user(cx).is_none() {
            link(href: App::site().login().form().href()?, "Log in")
        }
    }
}

pub fn dashboard(cx: &Cx, org_id: OrgId, name: String) -> impl View + '_ {
    view! {
        <h1>"Orders for " (name.as_str())</h1>
        link(href: App::org(org_id).orders().index().q(first_page()).href()?, "Browse orders")
        let query = signal(cx, String::new);
        <label>"Search order references"
            <input type="search" :value=$(query.get()) @input=$(|e: Event| query.set(e.target.value))>
        </label>
        crate::handlers::search::order_results(org_id: org_id.0, q: $(query.get()))
    }
}

pub fn members(cx: &Cx, rows: Vec<Membership>) -> impl View + '_ {
    view! { <h1>"Members"</h1> <ul> for row in rows.iter() { <li>(row.user_id.to_string())</li> } </ul> }
}

pub fn search_hits(cx: &Cx, org_id: OrgId, hits: Vec<Order>) -> impl View + '_ {
    view! {
        <ul>
            for order in hits.iter() {
                <li>link(href: App::org(org_id).orders().show(order.id).href()?, (order.reference.as_str()))</li>
            }
        </ul>
    }
}

pub fn login_form(cx: &Cx) -> impl View + '_ {
    let submit = App::site().login().submit();
    let old_email = cadre::forms::old(cx, "email").unwrap_or_default();
    view! {
        <h1>"Log in"</h1>
        <form method="post" action=(submit.href()?)>
            (csrf_field(cx)?)
            <label>"Email" <input name="email" type="email" value=(old_email) required=""> </label>
            <label>"Password" <input name="password" type="password" required=""> </label>
            <button type="submit">"Log in"</button>
        </form>
    }
}

pub mod layouts {
    use super::*;
    use topcoat::{router::Slot, view::{BoxView, ViewExt}};

    pub fn root<'a>(cx: &'a Cx, title: &'static str, body: impl View + 'a) -> impl View + 'a {
        view! {
            <html>
                <head><title>(title)</title> topcoat::runtime::script()</head>
                <body>(body)</body>
            </html>
        }
    }

    pub fn shell<'a>(cx: &'a Cx, slot: Slot<'a>) -> BoxView<'a> {
        root(cx, "Backroom", view! {
            <nav>
                link(href: App::site().home().href()?, "Backroom")
                if App::try_user(cx).is_some() {
                    <form method="post" action=(App::site().logout().href()?)>
                        (csrf_field(cx)?)
                        <button type="submit">"Log out"</button>
                    </form>
                }
            </nav>
            (slot)
        }).boxed()
    }

    pub fn org_nav<'a>(cx: &'a Cx, slot: Slot<'a>) -> BoxView<'a> {
        view! { <main>(slot)</main> }.boxed()
    }

    pub fn bare<'a>(cx: &'a Cx, slot: Slot<'a>) -> BoxView<'a> {
        root(cx, "Backroom admin", view! { <main>(slot)</main> }).boxed()
    }
}
```

The refund control previews route access and the record decision with one `can_for` call. Actual submission still runs CSRF, quota, validation, proof and the transaction. The mounted index query setter is `.q(...)`, and its `is_current(cx)` uses the leaf's route ID. The logout button displays only to a signed-in user and submits the hidden CSRF field. `forms::old` denotes the flash old-input accessor.

The dashboard's search signal drives the shard argument. The input binding uses Topcoat's runtime grammar (`topcoat-view-grammar-0.12.1/tests/deterministic.rs:20`) and typed event target (`topcoat-runtime-0.12.1/src/surrogate/event.rs:62-68`). The runtime-enabled layout loads Topcoat's browser script. `App::build` also loads the matching `AssetBundle`. For a streaming order region, subscribe before taking the snapshot, re-authorize on each later emission with `.fresh()`, and select on record events, expiry/revocation and shutdown. Cadre returns an ended subscription for `!topcoat::runtime::connected(cx)`. Transport qualification includes the Supervisor's socket drain or the proxy cutoff. [Runtime and shutdown seams](seams.md#9-runtimelayer-and-the-rewrite-loop)

## 8.11 Wiring — `src/main.rs`

```rust
// src/lib.rs — the only services factory
use std::sync::Arc;
use cadre::{app::{AppServices, Site}, core::{Clock, ErrorMapper, Origin, Problem, Profile}, router::RouteHandle};
use toasty::Db;
use topcoat::context::Cx;
use crate::{access::Actor, ids::InvalidId, jobs::NotifyRefund, orders_routes::ReceiptLinks, routes::App};

struct BackroomErrors;
impl ErrorMapper for BackroomErrors {
    fn map(&self, cx: &Cx, error: &topcoat::Error) -> Option<Problem> {
        if error.downcast_ref::<InvalidId>().is_some() {
            return Some(Problem::bad_request("invalid_id", "Invalid identifier", "Identifier out of range"));
        }
        Problem::default_mapper().map(cx, error)
    }
}

pub fn services(db: Db, clock: Arc<dyn Clock>, profile: Profile, origin: Origin, site: Site) -> cadre::Result<AppServices<Actor>> {
    Ok(AppServices::new(db.clone(), backroom_auth(db), clock, profile, origin)
        .site(site)
        .error_mapper(BackroomErrors)
        .with(ReceiptLinks(|cx, id, ttl| App::receipts().show(id).signed(cx, ttl)))
        .job::<NotifyRefund>())
}
```

`backroom_auth` implements `AuthBackend<Actor>` against the same `Db`. It reads sessions, bearer grants and memberships, issues credentials, and rechecks them through the transaction supplied by the proof. `BackroomErrors` maps out-of-range wire `InvalidId` errors to `400 Bad Request` while `ErrorLayer` preserves Topcoat's concrete protocol errors ahead of the mapper. Defaults supply the local limiter.

```rust
// src/main.rs
use backroom::{config, routes::App, services};
use cadre::core::{Profile, SystemClock};
use std::sync::Arc;

#[tokio::main]
async fn main() -> cadre::Result<()> {
    let cfg = config::load()?;
    let profile = Profile::from_env();
    let origin = cfg.origin(&profile)?;
    let models = cadre::data::with_framework_models(toasty::models!(backroom::*))?;
    let db = toasty::Db::builder().models(models).connect(&cfg.database_url).await?;
    let services = services(db, Arc::new(SystemClock), profile, origin, cfg.site()?)?;
    let router = App::build(services)?;
    backroom::hosting::serve(router, cfg).await
}
```

`SystemClock` denotes the system `Clock` implementation. Backroom's hosting adapter wires `cadre::app::Supervisor` and its cancellation token around `Router::handle` and `cadre::http::finalize_response` (applying baseline headers on pre-layer/panic responses and enforcing mandatory signed-leaf headers after Topcoat's `ResponseHeaders::apply`), behind the TLS edge in production. `Production` requires HTTPS and secure `__Host-` cookies. `Development(LoopbackOrigin)` requires a loopback listener and either local HTTPS or the disjoint development cookie store. Tests use production cookie names over `https://backroom.test`. M4 qualifies review and application of migrations separately from serving. `.connect(...)` opens the database with the merged schema. Fixtures create their disposable schema with `push_schema`.

The same shared factory feeds `TestApp::<App>::new`. The library exposes the model, action, form and order-service modules to the external UI fixture. At startup, `App::build` checks the materialized tree's limiter, signing and flash services, model registration, origin/profile consistency and unique service types. Routes added by an integrator can enter through `App::router_builder()?` followed by `cadre::app::build_from(routes, services)`.

## 8.12 Tests — `src/tests.rs`

```rust
use cadre::{core::{Profile, Secret}, data::Paged, router::RouteHandle, testkit::TestApp, Result};
use crate::{access::*, forms::OrderFilter, ids::*, models::OrderStatus, routes::App};
use topcoat::router::{Body, RemoteAddr};

async fn app() -> Result<TestApp<App>> {
    TestApp::<App>::new(toasty::models!(crate::*), |db, clock| {
        crate::services(db, clock, Profile::Test, fixtures::origin(), fixtures::site())
    }).await
}

fn first_page() -> Paged<OrderFilter> {
    Paged { filter: OrderFilter::default(), cursor: None }
}

fn refund_form() -> crate::forms::RefundForm {
    crate::forms::RefundForm { amount_cents: 500, reason: "damaged".into() }
}

#[tokio::test]
async fn refund_happy_path_redirects_and_enqueues() -> Result<()> {
    let app = app().await?;
    let (org, admin, order) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    let client = app.acting_as(&admin).await?;                        // real session credential
    // `call` auto-attaches valid CSRF evidence for `acting_as` clients.
    let res = client.call(App::org(org).orders().refund(order).with_body(refund_form())).await?;
    assert_eq!(res.status(), 303);
    assert_eq!(fixtures::pending_jobs(&app, "backroom.notify_refund").await?, 1);
    Ok(())
}

#[tokio::test]
async fn refund_control_visible_and_csrf_enforced() -> Result<()> {
    let app = app().await?;
    let (org, admin, order) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    let client = app.acting_as(&admin).await?;
    // K07 preview: eligible admin sees the refund control and its `_csrf` input on GET.
    let detail = client.call(App::org(org).orders().show(order).request()).await?;
    assert_eq!(detail.status(), 200);
    let html = detail.text()?;
    assert!(html.contains(r#"name="_csrf""#) && html.contains("/refund"));
    // Dispatch still requires CSRF evidence: missing and forged tokens fail closed with 403.
    let res = client.without_csrf()
        .call(App::org(org).orders().refund(order).with_body(refund_form())).await?;
    assert_eq!(res.status(), 403);
    let raw = http::Request::post(format!("/orgs/{org}/orders/{order}/refund"))
        .header("host", "backroom.test")
        .header("origin", "https://backroom.test")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(topcoat::router::Body::from("amount_cents=500&reason=damaged&_csrf=forged"))?;
    assert_eq!(client.send(raw).await.status(), 403);                // raw `send` returns Response directly
    assert_eq!(fixtures::refund_rows(&app, order).await?, 0);
    Ok(())
}

#[tokio::test]
async fn native_json_origin_and_tenant_enforced() -> Result<()> {
    use topcoat::{
        core::identity::Identity,
        router::request::IDENTITY_HEADER,
        runtime::{Arguments, ShardRequest, Surrogated},
    };
    let app = app().await?;
    let (org, admin, order) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    let (other_org, _, foreign_order) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    let client = app.acting_as(&admin).await?;
    let proc_body = serde_json::to_vec(&Arguments((org.0, vec![order.0]).into_surrogate()))?;

    // 1. Missing `Origin` (both bare AND with `Sec-Fetch-Site: same-origin` — passes Topcoat OriginPolicy,
    //    caught by Cadre's canonical `Origin` check), wrong scheme, wrong port, foreign `Origin` reaching
    //    Cadre's layer (with matching `Host: evil.example` so Topcoat's host-only fallback lets it through),
    //    foreign `Origin` rejected by Topcoat pre-layer, and non-JSON media type all fail closed with 403
    //    and ZERO mutations.
    for req in [
        http::Request::post(App::live().archive_orders().href()?.as_str())
            .header("host", "backroom.test")
            .header("content-type", "application/json")
            .body(topcoat::router::Body::from(proc_body.clone()))?,
        http::Request::post(App::live().archive_orders().href()?.as_str())
            .header("host", "backroom.test")
            .header("sec-fetch-site", "same-origin")                  // no `Origin`: passes Topcoat, Cadre rejects 403
            .header("content-type", "application/json")
            .body(topcoat::router::Body::from(proc_body.clone()))?,
        http::Request::post(App::live().archive_orders().href()?.as_str())
            .header("host", "backroom.test")
            .header("origin", "http://backroom.test")                 // wrong scheme: passes Topcoat, Cadre rejects 403
            .header("content-type", "application/json")
            .body(topcoat::router::Body::from(proc_body.clone()))?,
        http::Request::post(App::live().archive_orders().href()?.as_str())
            .header("host", "backroom.test:8443")
            .header("origin", "https://backroom.test:8443")           // wrong port: passes Topcoat, Cadre rejects 403
            .header("content-type", "application/json")
            .body(topcoat::router::Body::from(proc_body.clone()))?,
        http::Request::post(App::live().archive_orders().href()?.as_str())
            .header("host", "evil.example")
            .header("origin", "https://evil.example")                 // foreign origin reaching Cadre AuthLayer → 403
            .header("content-type", "application/json")
            .body(topcoat::router::Body::from(proc_body.clone()))?,
        http::Request::post(App::live().archive_orders().href()?.as_str())
            .header("host", "backroom.test")
            .header("origin", "https://evil.example")                 // foreign origin caught by Topcoat OriginPolicy → 403
            .header("content-type", "application/json")
            .body(topcoat::router::Body::from(proc_body.clone()))?,
        http::Request::post(App::live().archive_orders().href()?.as_str())
            .header("host", "backroom.test")
            .header("origin", "https://backroom.test")
            .header("content-type", "text/plain")                     // non-JSON: passes Topcoat, Cadre rejects 403
            .body(topcoat::router::Body::from(proc_body.clone()))?,
    ] {
        assert_eq!(client.send(req).await.status(), 403);
    }
    assert_eq!(fixtures::order_status(&app, order).await?, OrderStatus::Paid);

    // 2. Cross-tenant native POST is hidden (404) by tenant proof with zero mutations.
    let cross_body = serde_json::to_vec(&Arguments((other_org.0, vec![foreign_order.0]).into_surrogate()))?;
    let cross_req = http::Request::post(App::live().archive_orders().href()?.as_str())
        .header("host", "backroom.test")
        .header("origin", "https://backroom.test")
        .header("content-type", "application/json")
        .body(topcoat::router::Body::from(cross_body))?;
    assert_eq!(client.send(cross_req).await.status(), 404);
    assert_eq!(fixtures::order_status(&app, foreign_order).await?, OrderStatus::Paid);

    // 3. Valid procedure browser POST: Topcoat `Arguments<Surrogate>` + matching `Host` & exact `Origin` (no `_csrf`).
    let ok_proc = http::Request::post(App::live().archive_orders().href()?.as_str())
        .header("host", "backroom.test")
        .header("origin", "https://backroom.test")
        .header("content-type", "application/json")
        .body(topcoat::router::Body::from(proc_body))?;
    assert_eq!(client.send(ok_proc).await.status(), 200);
    assert_eq!(fixtures::order_status(&app, order).await?, OrderStatus::Archived);

    // 4. Valid shard browser POST: `ShardRequest` surrogate payload + valid wire `Identity` header + exact origin.
    let shard_body = serde_json::to_vec(&serde_json::json!({
        "args": Arguments((org.0, String::from("INV")).into_surrogate()),
        "signals": {}
    }))?;
    let _: ShardRequest<<(u64, String) as Surrogated>::Surrogate> =
        serde_json::from_slice(&shard_body)?;
    let ok_shard = http::Request::post(App::live().order_results().href()?.as_str())
        .header("host", "backroom.test")
        .header("origin", "https://backroom.test")
        .header(IDENTITY_HEADER, Identity::ROOT.to_string())
        .header("content-type", "application/json")
        .body(topcoat::router::Body::from(shard_body))?;
    assert_eq!(client.send(ok_shard).await.status(), 200);
    Ok(())
}

#[tokio::test]
async fn guest_gets_401_on_api() -> Result<()> {
    let app = app().await?;
    let res = app.guest().call(App::api().tenant_orgs(OrgId(1)).orders().q(first_page()).request()).await?;
    assert_eq!(res.status(), 401);
    Ok(())
}

#[tokio::test]
async fn session_cookie_is_not_bearer_fallback() -> Result<()> {
    let app = app().await?;
    let (org, admin, _) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    let session = app.acting_as(&admin).await?;                       // holds ONLY a session cookie
    let res = session.call(App::api().tenant_orgs(org).orders().q(first_page()).request()).await?;
    assert_eq!(res.status(), 401);                                    // guard bearer never reads the cookie
    Ok(())
}

#[tokio::test]
async fn staff_gets_403_on_refund() -> Result<()> {
    let app = app().await?;
    let (org, staff, order) = fixtures::org_with_paid_order(&app, Role::Staff).await?;
    let res = app.acting_as(&staff).await?
        .call(App::org(org).orders().refund(order).with_body(refund_form())).await?;
    assert_eq!(res.status(), 403);                  // route admission: lacks BillingRefund
    Ok(())
}

#[tokio::test]
async fn policy_denial_after_admission_is_403() -> Result<()> {
    let app = app().await?;
    let (org, admin, order) = fixtures::org_with_refunded_order(&app, Role::Admin).await?;   // status "refunded"
    let res = app.acting_as(&admin).await?
        .call(App::org(org).orders().refund(order).with_body(refund_form())).await?;
    assert_eq!(res.status(), 403);                  // admitted, then RefundOrder::decide → Deny
    Ok(())
}

#[tokio::test]
async fn cross_tenant_order_is_hidden_404() -> Result<()> {
    let app = app().await?;
    let (org_a, admin_a, _) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    let (_, _, order_b) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    let res = app.acting_as(&admin_a).await?
        .call(App::org(org_a).orders().show(order_b).request()).await?;  // record substitution
    assert_eq!(res.status(), 404);
    // The record-level check is reached directly too: `authorize` on a foreign record is Hide.
    let foreign = fixtures::load_order(&app, order_b).await?;
    let cx = app.request_cx(&admin_a, App::org(org_a).orders().show(order_b)).await?;   // provisional fixture
    let Err(err) = cadre::auth::authorize(&cx, ViewOrder, &foreign).await else {
        panic!("foreign order unexpectedly authorized");
    };
    assert!(err.downcast_ref::<topcoat::router::error::NotFoundError>().is_some());
    Ok(())
}

#[tokio::test]
async fn invalid_json_refund_is_422() -> Result<()> {
    let app = app().await?;
    let (org, admin, order) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    let token: Secret<String> = fixtures::issue_token(&app, &admin, &[Perm::BillingRefund]).await?;
    let bad = crate::forms::RefundForm { amount_cents: 0, reason: "x".into() };
    let res = app.acting_as_token(&token)
        .call(App::api().tenant_orgs(org).refund(order).with_body(bad)).await?;
    assert_eq!(res.status(), 422);
    assert_eq!(res.header("content-type"), Some("application/problem+json"));
    let body: serde_json::Value = res.json()?;
    assert!(body["errors"]["amount_cents"].is_array());
    assert!(body["errors"]["reason"].is_array());
    Ok(())
}

#[tokio::test]
async fn bearer_scope_narrowing() -> Result<()> {
    let app = app().await?;
    let (org, admin, order) = fixtures::org_with_paid_order(&app, Role::Admin).await?;   // admin HAS BillingRefund
    let read_only = fixtures::issue_token(&app, &admin, &[Perm::OrdersRead]).await?;     // token scope narrows it
    let res = app.acting_as_token(&read_only)
        .call(App::api().tenant_orgs(org).refund(order).with_body(refund_form())).await?;
    assert_eq!(res.status(), 403);                                    // grants ∩ scopes
    let (other_org, _, _) = fixtures::org_with_paid_order_for(&app, &admin).await?;    // admin also member there
    let pinned = fixtures::issue_tenant_token(&app, &admin, org, &[Perm::OrdersRead]).await?;
    let res = app.acting_as_token(&pinned)
        .call(App::api().tenant_orgs(other_org).orders().q(first_page()).request()).await?;
    assert_eq!(res.status(), 404);                                    // ∩ tenant restriction → hidden
    Ok(())
}

#[tokio::test]
async fn refund_rechecks_authority_and_version_in_tx() -> Result<()> {
    // 1. Revocation between admission and the write fails closed inside the transaction.
    let app_a = app().await?;
    let (org_a, admin_a, order_a) = fixtures::org_with_paid_order(&app_a, Role::Admin).await?;
    fixtures::revoke_before_refund_tx(&app_a, &admin_a, org_a).await?;
    let res = app_a.acting_as(&admin_a).await?
        .call(App::org(org_a).orders().refund(order_a).with_body(refund_form())).await?;
    assert_eq!(res.status(), 404);                                    // fresh grants read inside tx
    assert_eq!(fixtures::refund_rows(&app_a, order_a).await?, 0);
    assert_eq!(fixtures::pending_jobs(&app_a, "backroom.notify_refund").await?, 0);

    // 2. Injected version bump inside the active `&mut Transaction` *after* the reload
    //    (in-memory SQLite caps the pool at 1 connection, so mutating via `&mut tx` avoids deadlock
    //    and makes the conditional UPDATE match 0 rows → 409; rollback restores the original version).
    let app_b = app().await?;                                         // fresh isolated app & quota bucket
    let (org_b, admin_b, order_b) = fixtures::org_with_paid_order(&app_b, Role::Admin).await?;
    fixtures::bump_version_after_refund_load(&app_b, order_b).await?;
    let res = app_b.acting_as(&admin_b).await?
        .call(App::org(org_b).orders().refund(order_b).with_body(refund_form())).await?;
    assert_eq!(res.status(), 409);                                    // conditional UPDATE affected 0 rows
    assert_eq!(fixtures::refund_rows(&app_b, order_b).await?, 0);
    assert_eq!(fixtures::pending_jobs(&app_b, "backroom.notify_refund").await?, 0);
    Ok(())
}

#[tokio::test]
async fn next_redirect_rejects_external() -> Result<()> {
    let app = app().await?;
    let _user = fixtures::user(&app, "a@example.test", "correct horse").await?;
    // Explicit HTTPS request context: GET https://backroom.test/login issues `__Host-cadre_guest_csrf` + `_csrf`.
    let get_client = app.guest();
    let raw_get = http::Request::get("https://backroom.test/login")
        .header("host", "backroom.test")
        .body(topcoat::router::Body::empty())?;
    let get_res = get_client.send(raw_get).await;
    assert_eq!(get_res.status(), 200);
    let guest_cookie = fixtures::find_set_cookie(&get_res, "__Host-cadre_guest_csrf")?;
    assert!(guest_cookie.secure && guest_cookie.http_only);
    assert_eq!(guest_cookie.same_site.as_deref(), Some("Lax"));
    assert_eq!(guest_cookie.path.as_deref(), Some("/"));              // exact Path=/ (never accepts Path=/login)
    assert!(guest_cookie.domain.is_none());                           // __Host- forbids Domain
    let html = fixtures::response_text(get_res).await?;
    let csrf_val = fixtures::extract_hidden_input(&html, "_csrf")?;
    let form_body = fixtures::form_urlencoded(&[
        ("email", "a@example.test"),
        ("password", "correct horse"),
        ("_csrf", &csrf_val),
    ]);
    let raw_post = http::Request::post("https://backroom.test/login?next=https%3A%2F%2Fevil.example%2F")
        .header("host", "backroom.test")
        .header("origin", "https://backroom.test")
        .header("cookie", guest_cookie.name_value_pair())
        .header("content-type", "application/x-www-form-urlencoded")
        .body(topcoat::router::Body::from(form_body))?;
    let poster = app.guest();                                         // fresh client: sends ONLY captured cookie + field
    let res = poster.send(raw_post).await;
    assert_eq!(res.status(), 303);
    assert_eq!(
        res.headers().get("location").and_then(|v| v.to_str().ok()),
        Some("/")
    );                                                                // fallback, never off-origin (K14)
    Ok(())
}

#[tokio::test]
async fn sensitive_field_never_flashed_and_consume_once() -> Result<()> {
    let app = app().await?;
    // 1. Explicit HTTPS GET captures the exact guest recipient cookie and `_csrf` hidden field.
    let get_client = app.guest();
    let get_res = get_client.send(
        http::Request::get("https://backroom.test/login")
            .header("host", "backroom.test")
            .body(topcoat::router::Body::empty())?,
    ).await;
    assert_eq!(get_res.status(), 200);
    let guest_cookie = fixtures::find_set_cookie(&get_res, "__Host-cadre_guest_csrf")?;
    let html = fixtures::response_text(get_res).await?;
    let csrf_val = fixtures::extract_hidden_input(&html, "_csrf")?;

    // 2. Submit the invalid form via raw HTTPS POST pinned to that EXACT `guest_cookie` recipient,
    //    so the resulting `__Host-cadre_flash` nonce is guaranteed bound to `guest_cookie`.
    let bad_body = fixtures::form_urlencoded(&[
        ("email", "not-an-email"),
        ("password", "hunter2-secret"),
        ("_csrf", &csrf_val),
    ]);
    let poster = app.guest();
    let post_res = poster.send(
        http::Request::post("https://backroom.test/login")
            .header("host", "backroom.test")
            .header("origin", "https://backroom.test")
            .header("cookie", guest_cookie.name_value_pair())
            .header("content-type", "application/x-www-form-urlencoded")
            .body(topcoat::router::Body::from(bad_body))?,
    ).await;
    assert_eq!(post_res.status(), 303);                               // on_invalid PRG with sealed flash nonce cookie
    let flash_cookie = fixtures::find_set_cookie(&post_res, "__Host-cadre_flash")?;
    let captured_cookies = format!("{}; {}", guest_cookie.name_value_pair(), flash_cookie.name_value_pair());
    let make_get = || http::Request::get("https://backroom.test/login")
        .header("host", "backroom.test")
        .header("cookie", captured_cookies.clone())
        .body(topcoat::router::Body::empty());

    // 3. Bind both stateless clients BEFORE `tokio::join!` (avoiding E0716 on `send(&self, ...)`).
    //    Both concurrent reads present the exact same guest + flash cookies: at most one discloses (K18).
    let (reader_a, reader_b) = (app.guest(), app.guest());
    let (r1, r2) = tokio::join!(reader_a.send(make_get()?), reader_b.send(make_get()?));
    let bodies = [fixtures::response_text(r1).await?, fixtures::response_text(r2).await?];
    assert_eq!(bodies.iter().filter(|h| h.contains("not-an-email")).count(), 1);
    assert!(bodies.iter().all(|h| !h.contains("hunter2-secret")));    // `#[cadre(sensitive)]` stripped
    assert!(!fixtures::flash_store_contains(&app, "hunter2-secret").await?);
    Ok(())
}

#[tokio::test]
async fn prod_500_redacted_and_503_preserved() -> Result<()> {
    let app = TestApp::<App>::new(toasty::models!(crate::*), |db, clock| {
        crate::services(db, clock, Profile::Production, fixtures::origin(), fixtures::site())
    }).await?;
    let (org, admin, order) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    // 1. Concrete Topcoat `ServiceUnavailableError` preserves 503 + Retry-After (K20).
    fixtures::inject_read_failure(&app, || topcoat::router::error::service_unavailable(30).into()).await;
    let res_503 = app.acting_as(&admin).await?
        .call(App::org(org).orders().show(order).request()).await?;
    assert_eq!(res_503.status(), 503);
    assert_eq!(res_503.header("retry-after"), Some("30"));
    fixtures::clear_read_failure(&app).await;
    // 2. Unexpected store error in production yields a redacted 500 with no internals.
    fixtures::break_refunds_table(&app).await?;
    let res = app.acting_as(&admin).await?
        .call(App::org(org).orders().refund(order).with_body(refund_form())).await?;
    assert_eq!(res.status(), 500);
    assert!(res.header("x-request-id").is_some());
    let body = res.text()?;
    assert!(!body.contains("refunds") && !body.contains("SQLITE"));   // no internals (K20)
    Ok(())
}

#[tokio::test]
async fn sixth_login_attempt_is_429() -> Result<()> {
    let app = app().await?;
    app.clock().freeze();                                             // fixed monotonic time: no refill
    let guest = app.guest();
    let get = guest.send(http::Request::get("https://backroom.test/login").body(Body::empty())?).await;
    assert_eq!(get.status(), 200);
    let cookie = fixtures::find_set_cookie(&get, "__Host-cadre_guest_csrf")?;
    let csrf = fixtures::extract_hidden_input(&fixtures::response_text(get).await?, "_csrf")?;
    let form = fixtures::form_urlencoded(&[
        ("email", "unknown@example.test"), ("password", "wrong"), ("_csrf", &csrf),
    ]);
    let peer = RemoteAddr("192.0.2.10:42000".parse()?);
    let request = || http::Request::post("https://backroom.test/login")
        .extension(peer)
        .header("origin", "https://backroom.test")
        .header("cookie", cookie.name_value_pair())
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(form.clone()));
    for _ in 0..5 {
        assert_eq!(guest.send(request()?).await.status(), 422);
    }
    let res = guest.send(request()?).await;
    assert_eq!(res.status(), 429);
    let retry: u64 = res.headers()["retry-after"].to_str()?.parse()?;
    assert!(retry >= 1);                                              // ceiling seconds until next token
    Ok(())
}

#[tokio::test]
async fn outbox_rollback_leaves_no_job() -> Result<()> {
    let app = app().await?;
    let mut db = fixtures::db(&app);                                  // the TestApp's SQLite Db
    let mut tx = db.transaction().await?;
    app.enqueue_in(&mut tx, crate::jobs::NotifyRefund { refund_id: RefundId(1) },
        cadre::jobs::EnqueueOptions::default()).await?;               // explicit TestApp context: supplies TestClock + job registry
    tx.rollback().await?;                                             // outer rollback
    assert_eq!(fixtures::pending_jobs(&app, "backroom.notify_refund").await?, 0);   // K24
    Ok(())
}

#[tokio::test]
async fn over_refund_is_409_without_side_effects() -> Result<()> {
    let app = app().await?;
    let (org, admin, order) = fixtures::org_with_paid_order(&app, Role::Admin).await?;  // total 1000
    let client = app.acting_as(&admin).await?;
    let big = crate::forms::RefundForm { amount_cents: 5_000, reason: "too much".into() };
    let res = client.call(App::org(org).orders().refund(order).with_body(big)).await?;
    assert_eq!(res.status(), 409);                                    // Problem::conflict, not garde
    assert_eq!(fixtures::pending_jobs(&app, "backroom.notify_refund").await?, 0);
    assert_eq!(fixtures::refund_rows(&app, order).await?, 0);
    Ok(())
}
```

The compile-fail fixture checks that the proof belongs to the action the service consumes. The ordinary Rust test runs `trybuild::TestCases::new().compile_fail("tests/ui/wrong_action_proof.rs")` and checks in the expected E0308 output when the executable fixture lands.

```rust
// tests/ui/wrong_action_proof.rs
use backroom::{access::ViewOrder, forms::RefundForm, models::Order, orders};
use cadre::forms::Validated;
use topcoat::context::Cx;

async fn bad(cx: &Cx, order: &Order, input: Validated<RefundForm>) -> cadre::Result<()> {
    let proof = cadre::auth::authorize(cx, ViewOrder, order).await?;
    orders::issue_refund(proof, input).await?;
    Ok(())
}

fn main() {}
```

The additional integration cases use the same service factory and explicit raw requests where browser wire behavior matters.

```rust
#[tokio::test]
async fn mounted_orders_router_parity() -> Result<()> {
    let mounted = app().await?;
    let inline = fixtures::inline_orders_app().await?;
    let cross_crate = fixtures::cross_crate_orders_app().await?;
    // Snapshot stable names, effective admission/layout chains, URLs, handle preview
    // and real GET/POST responses with equal seeds. Compare semantic descriptors, not allocated IDs.
    let expected = fixtures::orders_dispatch_snapshot(&inline).await?;
    assert_eq!(fixtures::orders_dispatch_snapshot(&mounted).await?, expected);
    assert_eq!(fixtures::orders_dispatch_snapshot(&cross_crate).await?, expected);
    Ok(())
}

#[tokio::test]
async fn native_post_without_proof_is_500() -> Result<()> {
    let (app, path) = fixtures::native_without_proof_app().await?;
    let actor = fixtures::user(&app, "staff@example.test", "correct horse").await?;
    let client = app.acting_as(&actor).await?;
    let res = client.send(http::Request::post(path.as_str())
        .header("host", "backroom.test")
        .header("origin", "https://backroom.test")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&topcoat::runtime::Arguments(()))?))?,
    ).await;
    assert_eq!(res.status(), 500);
    Ok(())
}

#[tokio::test]
async fn headers_cover_authenticated_page_and_signed_receipt() -> Result<()> {
    let app = app().await?;
    let (org, admin, order) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    let page = app.acting_as(&admin).await?
        .call(App::org(org).orders().show(order).request()).await?;
    assert_eq!(page.status(), 200);
    assert_eq!(page.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(page.header("cache-control"), Some("private, no-store"));
    assert_eq!(page.header("content-security-policy"), Some("frame-ancestors 'none'"));
    assert_eq!(page.header("x-frame-options"), Some("DENY"));

    let href = fixtures::signed_receipt_href(&app, order)?;
    let response = app.guest().send(http::Request::get(href.as_str()).body(Body::empty())?).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        response.headers().get_all("referrer-policy").iter().collect::<Vec<_>>(),
        vec!["no-referrer"],
    );
    assert_eq!(
        response.headers().get_all("cache-control").iter().collect::<Vec<_>>(),
        vec!["private, no-store"],
    );

    // Even when a signed leaf's handler BOTH returns conflicting Response headers (`public, max-age=3600`,
    // `unsafe-url`) AND appends conflicting headers via `topcoat::router::response::try_response_headers(cx)`
    // (which Topcoat applies after layers at `router.rs:202`), HeadersLayer + `cadre::http::finalize_response`
    // enforce exact singleton `private, no-store` and `no-referrer` values on the final response—verified
    // both in-process via `TestApp` and over a real loopback socket through `Supervisor`'s managed serving adapter.
    let (conflict_app, signed_url) = fixtures::signed_route_with_conflicting_headers_app().await?;
    let enforced = conflict_app.guest().send(http::Request::get(signed_url.as_str()).body(Body::empty())?).await;
    assert_eq!(enforced.status(), 200);
    assert_eq!(
        enforced.headers().get_all("referrer-policy").iter().collect::<Vec<_>>(),
        vec!["no-referrer"],
    );
    assert_eq!(
        enforced.headers().get_all("cache-control").iter().collect::<Vec<_>>(),
        vec!["private, no-store"],
    );
    let served = fixtures::get_via_supervisor_loopback(&conflict_app, signed_url.as_str()).await?;
    assert_eq!(served.status(), 200);
    assert_eq!(
        served.headers().get_all("referrer-policy").iter().collect::<Vec<_>>(),
        vec!["no-referrer"],
    );
    assert_eq!(
        served.headers().get_all("cache-control").iter().collect::<Vec<_>>(),
        vec!["private, no-store"],
    );
    Ok(())
}

#[tokio::test]
async fn bearer_cors_preflight_and_post() -> Result<()> {
    let app = app().await?;
    let (org, admin, order) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    let token = fixtures::issue_token(&app, &admin, &[Perm::BillingRefund]).await?;
    let path = App::api().tenant_orgs(org).refund(order).href()?;
    let uri = format!("https://backroom.test{}", path.as_str());
    let origin = "https://partner.example";
    let preflight = |origin: &str, headers: &str| http::Request::builder()
        .method(http::Method::OPTIONS)
        .uri(uri.as_str())
        .header("origin", origin)
        .header("access-control-request-method", "POST")
        .header("access-control-request-headers", headers)
        .body(Body::empty());

    let guest = app.guest();
    let pre = guest.send(preflight(origin, "authorization, content-type")?).await;
    assert_eq!(pre.status(), 204);
    assert_eq!(pre.headers()["access-control-allow-origin"], origin);
    assert!(fixtures::header_has_token(&pre, "vary", "Origin"));
    assert!(fixtures::header_has_token(&pre, "access-control-allow-methods", "POST"));
    for header in ["authorization", "content-type"] {
        assert!(fixtures::header_has_token(&pre, "access-control-allow-headers", header));
    }
    assert!(pre.headers().get("access-control-allow-credentials").is_none());
    let denied = guest.send(preflight(origin, "x-unlisted")?).await;
    assert_eq!(denied.status(), 403);
    assert!(denied.headers().get("access-control-allow-origin").is_none());

    let request = http::Request::post(uri.as_str())
        .header("origin", origin)
        .header("sec-fetch-site", "cross-site")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&refund_form())?))?;
    let response = app.acting_as_token(&token).send(request).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["access-control-allow-origin"], origin);
    assert!(fixtures::header_has_token(&response, "vary", "Origin"));
    assert_eq!(fixtures::refund_rows(&app, order).await?, 1);

    // Distinct per-method CORS policies sharing one path: GET trusts reader.example, POST trusts partner.example.
    let multi = fixtures::multi_method_cors_app().await?;
    let check_opt = |orig: &str, method: &str| http::Request::builder()
        .method(http::Method::OPTIONS)
        .uri("https://backroom.test/api/v1/items")
        .header("origin", orig)
        .header("access-control-request-method", method)
        .header("access-control-request-headers", "authorization")
        .body(Body::empty());
    let get_ok = multi.guest().send(check_opt("https://reader.example", "GET")?).await;
    assert_eq!(get_ok.status(), 204);
    assert_eq!(get_ok.headers()["access-control-allow-origin"], "https://reader.example");
    assert_eq!(multi.guest().send(check_opt("https://reader.example", "POST")?).await.status(), 403);
    let post_ok = multi.guest().send(check_opt("https://partner.example", "POST")?).await;
    assert_eq!(post_ok.status(), 204);
    assert_eq!(post_ok.headers()["access-control-allow-origin"], "https://partner.example");
    assert_eq!(multi.guest().send(check_opt("https://partner.example", "GET")?).await.status(), 403);

    // Valid RFC 6455 WebSocket upgrade aimed at the GET CORS leaf (whose route OriginPolicy::trust_origins
    // ADMITS `https://partner.example`): must pass Topcoat's pre-layer OriginPolicy and fail at Cadre's
    // outermost RuntimeUpgradeOriginLayer with 403 `application/problem+json` (not Topcoat's plain-text 403).
    let orders_uri = format!("https://backroom.test{}", App::api().tenant_orgs(org).orders().q(first_page()).href()?.as_str());
    let ws_upgrade = http::Request::get(orders_uri.as_str())
        .header("host", "backroom.test")
        .header("origin", origin)
        .header("connection", "upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("sec-websocket-protocol", topcoat::runtime::RUNTIME_PROTOCOL)
        .body(Body::empty())?;
    let ws_res = guest.send(ws_upgrade).await;
    assert_eq!(ws_res.status(), 403);
    assert_eq!(ws_res.headers()["content-type"], "application/problem+json");
    assert_eq!(fixtures::problem_code(&ws_res).await?, "runtime_upgrade_origin_denied");
    assert!(ws_res.headers().get("sec-websocket-accept").is_none());
    Ok(())
}

#[tokio::test]
async fn logout_accepts_bounded_csrf_only_form() -> Result<()> {
    let app = app().await?;
    let (org, actor, order) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    let client = app.acting_as(&actor).await?;
    let html = client.call(App::site().home().request()).await?.text()?;
    let csrf = fixtures::extract_hidden_input(&html, "_csrf")?;
    let post = |body: String| http::Request::post("https://backroom.test/logout")
        .header("origin", "https://backroom.test")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(body));

    assert_eq!(client.send(post(String::new())?).await.status(), 403);
    let form = fixtures::form_urlencoded(&[("_csrf", &csrf)]);
    assert_eq!(client.send(post(form)?).await.status(), 303);
    // Replay the original credential, so a client-side cookie clear alone cannot pass.
    let replay = fixtures::client_with_original_session(&app, &client)?;
    let denied = replay.call(App::org(org).orders().show(order).request()).await?;
    assert!(matches!(denied.status(), 401 | 303));
    Ok(())
}

#[tokio::test]
async fn sqlite_two_connection_revocation_and_version_contention() -> Result<()> {
    for case in [fixtures::CompetingWrite::RevokeGrant, fixtures::CompetingWrite::BumpVersion] {
        let fixture = fixtures::file_backed_two_connection_app().await?;
        let (org, admin, order) = fixtures::org_with_paid_order(&fixture.app, Role::Admin).await?;
        {
            let probe_db = fixture.lock_probe_db().await?;
            assert_immediate_writer_exclusion(&probe_db).await?;
        }
        // Pause B after proof minting. A commits before B begins the refund transaction.
        let status = fixture.commit_while_refund_waits(&case, org, &admin, order).await?;
        assert_eq!(status, match case {
            fixtures::CompetingWrite::RevokeGrant => 404,
            fixtures::CompetingWrite::BumpVersion => 409,
        });
        assert_eq!(fixtures::refund_rows(&fixture.app, order).await?, 0);
        assert_eq!(fixtures::pending_jobs(&fixture.app, "backroom.notify_refund").await?, 0);
    }
    Ok(())
}

async fn assert_immediate_writer_exclusion(db: &toasty::Db) -> Result<()> {
    use toasty_core::driver::operation::TransactionMode::Immediate;

    let mut a = db.connection().await?;
    let mut b = db.connection().await?;
    toasty::sql::query("PRAGMA busy_timeout = 0").exec(&mut b).await?;
    let held = a.transaction_builder().mode(Immediate).begin().await?;
    match b.transaction_builder().mode(Immediate).begin().await {
        Err(err) => assert!(err.is_driver_operation_failed()),
        Ok(tx) => {
            tx.rollback().await?;
            panic!("second SQLite connection acquired the writer");
        }
    }
    held.rollback().await?;
    b.transaction_builder().mode(Immediate).begin().await?.rollback().await?;
    Ok(())
}
```

The parity fixture also mounts `OrdersRouter` twice under two valid parent placements (`scope org(org_id: OrgId)` at `/orgs/{org_id}` with `mount orders => OrdersRouter` and `scope legacy_org(org_id: OrgId)` at `/legacy/orgs/{org_id}` with `mount legacy_orders => OrdersRouter`, yielding `/orgs/{org_id}/orders/...` and `/legacy/orgs/{org_id}/orders/...`) and asserts distinct route IDs AND that `OrdersRouter::nav(cx)?` renders links and `POST .../refund` 303 `Location` redirects pointing to **each mount's own prefix**. A native marker mounted twice must return the C5 error from `App::router_builder()?`. The tripwire fixture mounts a procedure that returns `Ok(())` without a proof; its paired control runs the same native wire request with an explicitly global handler that calls `global_only(cx)`. Out-of-range native wire IDs (`u64::MAX`) map through `BackroomErrors` to `400 Bad Request`. The `can_for` destination-isolation fixture tests both directions: a page in org A previewing an eligible org B record on org B's handle returns `true`, and pairing an org A record with org B's handle returns `false`. The session-hardening fixtures test (a) four distinct stale/bad session cases—malformed raw `Cookie` header, well-formed token with no matching row, known expired session row, and terminally revoked (`stop`, `replaced_by = None`) session row—each failing closed with `401` and **no `Set-Cookie` header** rather than degrading to guest, followed by explicit same-origin `POST /session/reset` emitting an explicit expired `Set-Cookie` (`Max-Age=0`) and redirecting `303` to `/login`, after which `GET /login` returns `200` (while `POST /session/reset` with an active valid session or a rotated session with an active `replaced_by` successor refuses with `409` and no `Set-Cookie` header), (b) concurrent rotation of the same session admitting at most one winner (`0`-row loser gets `401` with no `Set-Cookie` header), plus BOTH out-of-order late stale-cookie `401` arrival (checked independently for **no `Set-Cookie` header**) AND out-of-order concurrent `POST /session/reset` carrying the old pre-rotation cookie—ordered via barrier so `POST /session/reset`'s lineage lookup runs **after rotation commits** (proving the `replaced_by` active-successor `409` fires rather than a pre-commit active-row `409`), checked independently for **no `Set-Cookie` header**—each applied to the client cookie jar **after** the rotation response and asserting the new replacement session still authenticates (`200`), and (c) a pre-commit rotation failure leaving the old session valid and staging nothing. The read fixture compiles the detail helper with `Granted<Order, ViewOrder>` and rejects a call with a bare `Order`. The query fixture submits a decoded overlong `reference_prefix` and checks 400 with a collected field error. A cross-tenant cursor likewise fails with 400 before page rows are returned.

The contention fixture opens a workspace-local SQLite file with two simultaneously checked-out connections. Connection A holds `BEGIN IMMEDIATE`. The real refund handler on B is paused after minting its request proof. First verify lock contention with a zero busy timeout on B. In the outcome run, a barrier lets A commit revocation or a version bump before B begins, preserving B's original proof. Bound the fixture pool and hook waits. The separate probe pool is dropped before dispatch, so the route pool keeps its own busy policy. Assert the winner's change persisted and the rejected refund wrote no row or outbox entry. This covers real writer exclusion and stale authority/version rejection in addition to the single-transaction zero-row CAS injection.

`TestApp::<App>::new` registers app and framework models, calls `push_schema` for the disposable database, supplies the same `Db` and `TestClock` to the factory, and builds through `App::build`. `acting_as` issues a real session into that database. Typed `call` supplies CSRF for unsafe session leaves and `.without_csrf()` skips it. Raw `send` attaches a client's credential without generating CSRF. Response accessors (`TestResponse::status` as `u16`) and `fixtures::*` are fixture interfaces. The native wire uses `topcoat-runtime-0.12.1/src/arguments.rs:3-34` and `shard.rs:10-23`, with the identity header at `topcoat-router-0.12.1/src/request.rs:718,744-754`. The quota fixture sets the upstream `RemoteAddr` extension (`topcoat-router-0.12.1/src/connection.rs:3-15`). Requests use `http-1.4.0/src/request.rs:226,270,762,807,895,965,1030`. Tokio's test macros and flash replay join come from `tokio-1.51.1/src/lib.rs:661-673` and `src/macros/join.rs:110-121`. M3 runs `jobcx_service_and_delegated_authority`: a committed `NotifyRefund` remains deliverable as a service obligation after the initiating actor loses membership. A delegated control reloads the same actor's grants and denies without a provider call. The SIGTERM fixture holds an HTTP request, WebSocket, worker and cron tick open, verifies readiness drops and new work stops, and observes lease renewal until the drain cutoff and recovery from the last committed cursor. [Milestone gates](6-contracts.md#64-milestones-m0m4)

## 8.13 `app routes`

`App::describe(&router)` reads the materialized registrations. The CLI prints the `RouteDescriptor` fields `name`, `method`, `public_path`, `format`, `access_label` and `limit_label`. The expected application-leaf output is below.

```text
$ backroom routes
NAME                       METHOD  PATH                                    FORMAT  ACCESS                                   LIMIT
site.home                  GET     /                                       html    public                                   -
livez                      GET     /livez                                  html    public                                   -
readyz                     GET     /readyz                                 html    public                                   -
site.login.form            GET     /login                                  html    guest-only                               -
site.login.submit          POST    /login                                  html    guest-only                               5/min b5 ip
site.logout                POST    /logout                                 html    authenticated                            -
site.session_reset         POST    /session/reset                          html    public                                   -
receipts.show              GET     /receipts/{order_id}                    html    signed-url                               -
org.dashboard              GET     /orgs/{org_id}                          html    tenant ∧ authenticated                   -
org.orders.index           GET     /orgs/{org_id}/orders                   html    tenant ∧ perm(OrdersRead)                -
org.orders.show            GET     /orgs/{org_id}/orders/{order_id}        html    tenant ∧ perm(OrdersRead)                -
org.orders.refund          POST    /orgs/{org_id}/orders/{order_id}/refund html    tenant ∧ perm(OrdersRead) ∧ perm(BillingRefund) 30/min user|ip
org.admin.members          GET     /orgs/{org_id}/admin/members            html    tenant ∧ (role(Admin) ∨ perm(BillingRefund)) ∧ recent-auth(15m)         -
live.order_results         POST    /_topcoat/runtime/shards/<hash>         html    authenticated                                   -
live.archive_orders        POST    /_topcoat/runtime/procedures/<hash>     html    authenticated                                   30/min user|ip
api.tenant_orgs.orders     GET     /api/v1/orgs/{org_id}/orders            json    tenant ∧ perm(OrdersRead)                       120/min token+ip
api.tenant_orgs.refund     POST    /api/v1/orgs/{org_id}/orders/{order_id}/refunds json tenant ∧ perm(BillingRefund)              120/min token+ip
```

Labels describe the materialized tree. Topcoat aliases `HEAD` to `GET` when no explicit HEAD endpoint is registered. K27 still binds signatures to the actual method. The build describes generated API preflights separately from application leaves and distinguishes Topcoat transport endpoints. [Registration and HEAD behavior](seams.md#6-endpoints-duplicates-and-head)

## 8.14 Escape hatches used or available

| Need | Door | Where |
|---|---|---|
| Raw Topcoat routes beside the tree | Add to the `RouterBuilder` from `App::router_builder()?` before `cadre::app::build_from(routes, services)`. These routes are outside managed admission and are the integrator's policy boundary (K09). | `main.rs` |
| Topcoat primitives | `Cx`, `view!`, `runtime::link`, `#[shard]`, `#[procedure]`, `OriginPolicy`, `CookieLayer` are used directly and never wrapped | handlers, views |
| Untyped responses | Return an `AsyncIntoResponse` such as `SeeOther`, or a response carrying an explicit status and headers | `orders::refund` |
| Toasty queries | Generated `get_by_id` / `paginate(per_page)` → `toasty::stmt::Page` | `orders.rs` |
| Raw SQL | `toasty::sql::statement` / `toasty::sql::query` on the same executor (`Db`, `Connection` or `Transaction`) | `issue_refund` |
| Async/DB validation | An explicit service check under the transaction; Cadre has no `AsyncValidate` | `issue_refund` |
| Large filters | `query(q);` validates `Paged<OrderFilter>` | `orders.index`, `api.orders` |
| Raw input | `body form_raw` / `json_raw` / `multipart` / `raw` (weaker, declared contract) | — |
| Plain Rust | Typed IDs, explicit response DTOs, `tokio` concurrency, `std::num::NonZeroU32` consts | everywhere |
| Modular routing | Mount a `subrouter!` from a module or another crate. The composed tree retains one root. | `OrdersRouter` |
