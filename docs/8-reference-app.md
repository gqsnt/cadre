# 8. Reference App: Backroom

*Cadre design · chapter 8 · [index](../README.md) · prev: [7. Boundaries](7-boundaries.md)*

Backroom is a small multi-tenant back office. Staff of an organization browse orders, refund them, run a live search, bulk-archive, share signed receipt links, and call a JSON API with bearer tokens. It is the **M2 acceptance app** ([6.4](6-contracts.md#64-milestones-m0m4)): every K01–K20 case named there runs against this code.

> **Status.** Cadre has no implementation yet. Everything below is **normative design**: it says what the code *will* look like and what the tests *must* prove. Signatures marked *frozen* come from the Canonical Specification Ledger and match [tour.md](tour.md), [2-dsl.md](2-dsl.md), [3-auth.md](3-auth.md), [4-forms-data.md](4-forms-data.md) and [6-contracts.md](6-contracts.md). Upstream calls (`toasty::*`, `topcoat::*`) come from the pinned `topcoat 0.12.1` / `toasty 0.11.0` source.
>
> **Provisional names.** The ledger does not freeze a few helper names that the app has to call. These are marked `// provisional` in the code: `cadre::data::db`, `cadre::auth::Grants`/`SessionRecord`/`BearerRecord` contents, `Authorized::cx`, `cadre::data::with_framework_models`, `EnqueueOptions::default`, `cadre::core::SystemClock`, `cadre::app::serve`, and the `TestResponse` accessors `status` (as `u16`) and `header`. Application helpers (`fixtures::*`, `not_found`, `refund_conflict`, `backroom_store`) are ordinary app code whose bodies are omitted. M2 renames them if it has to; it does not change their meaning.

---

## 8.1 Layout

```text
backroom/
├── Cargo.toml
└── src/
    ├── main.rs        # App::builder wiring and serve
    ├── routes.rs      # the single router! tree
    ├── models.rs      # Toasty models
    ├── ids.rs         # typed IDs for paths, Principal and Resource
    ├── access.rs      # Principal, Role, Perm, Action markers, policies
    ├── forms.rs       # garde wire DTOs
    ├── orders.rs      # domain services: refund, archive
    ├── jobs.rs        # outbox job
    ├── handlers/      # plain async fns: pages, api, receipts, search, bulk
    ├── views.rs       # Topcoat view! fragments
    └── tests.rs       # TestApp suite
```

Everything is ordinary Rust modules. Only `routes.rs` contains the route tree. There is one tree (T2); no `subrouter!` and no `mount`.

## 8.2 `Cargo.toml`

```toml
[package]
name = "backroom"
version = "0.1.0"
edition = "2024"
rust-version = "1.99"

[dependencies]
cadre   = { version = "0.1", features = ["router", "auth", "forms", "data", "app", "limit", "jobs"] }
topcoat = "=0.12.1"
toasty  = { version = "=0.11.0", features = ["sqlite", "jiff"] }
garde   = { version = "0.22", features = ["derive", "email"] }
serde   = { version = "1", features = ["derive"] }
jiff    = "0.2"
tokio   = { version = "1", features = ["macros", "rt-multi-thread"] }

[dev-dependencies]
cadre = { version = "0.1", features = ["testkit"] }
```

`router`, `auth`, `forms`, `data` and `app` are the proposed default features (T6). `limit` and `jobs` are opt-in batteries. `jiff` stays on the 0.2 line that Toasty's `jiff` feature uses, so models and `Clock::now_utc` share one `jiff::Timestamp`. The `0.1` Cadre version is a placeholder: nothing is published, and compatibility is advertised only after the executable graph passes on stable 1.99. The `garde` version is the app's choice; Cadre has not selected one.

## 8.3 Typed IDs — `src/ids.rs`

```rust
use std::{fmt, str::FromStr};

macro_rules! id {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
        pub struct $name(pub u64);

        impl FromStr for $name {               // inbound path parsing
            type Err = std::num::ParseIntError;
            fn from_str(s: &str) -> Result<Self, Self::Err> { s.parse().map(Self) }
        }
        impl fmt::Display for $name {          // outbound URL formatting
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.fmt(f) }
        }
    };
}

id!(UserId);
id!(OrgId);
id!(OrderId);
id!(RefundId);
```

A scalar path capture needs inbound parsing and outbound formatting; these two impls are the whole contract. The Toasty models below store raw `u64` keys. Whether Toasty 0.11.0 can store these newtypes directly was not verified, so Backroom converts at the domain boundary.

## 8.4 Toasty models — `src/models.rs`

```rust
use jiff::Timestamp;

#[derive(Debug, toasty::Model)]
pub struct User {
    #[key] #[auto] pub id: u64,
    #[unique] pub email: String,
    pub name: String,
    pub password_hash: String,          // Argon2id PHC string (K11)
}

#[derive(Debug, toasty::Model)]
pub struct Org {
    #[key] #[auto] pub id: u64,
    pub name: String,
}

#[derive(Debug, toasty::Model)]
pub struct Membership {                 // the authoritative tenant grant
    #[key] #[auto] pub id: u64,
    #[index] pub user_id: u64,
    #[index] pub org_id: u64,
    pub role: String,                   // "admin" | "staff" | "viewer"
}

#[derive(Debug, toasty::Model)]
pub struct Order {
    #[key] #[auto] pub id: u64,
    #[index] pub org_id: u64,
    pub reference: String,
    pub total_cents: i64,
    pub status: String,                 // "paid" | "refunded" | "archived"
    pub version: i64,                   // optimistic concurrency for writes
    pub created_at: Timestamp,
}

#[derive(Debug, toasty::Model)]
pub struct Refund {
    #[key] #[auto] pub id: u64,
    #[index] pub order_id: u64,
    pub org_id: u64,
    pub actor_id: u64,
    pub amount_cents: i64,
    pub reason: String,
    pub created_at: Timestamp,
}
```

The models are honest persistence rows. They are not the wire DTOs in [8.6](#86-forms--srcformsrs), and they keep their own invariants (K17). Sessions, bearer tokens, the job outbox and schedule ticks are framework models that `cadre-auth` and `cadre-jobs` register.

## 8.5 Principal, actions and policy — `src/access.rs`

```rust
use cadre::auth::{Action, Decision, Policy, Principal, Resource};
use crate::ids::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role { Admin, Staff, Viewer }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Perm { OrdersRead, OrdersArchive, BillingRefund }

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

/// The resource as policies see it: already loaded, already typed.
pub struct OrderRecord {
    pub id: OrderId,
    pub org_id: OrgId,
    pub reference: String,
    pub total_cents: i64,
    pub refunded_cents: i64,
    pub status: String,
    pub version: i64,
}

impl Resource for OrderRecord {
    type Id = OrderId;
    type TenantId = OrgId;
    fn id(&self) -> &OrderId { &self.id }
    fn tenant_id(&self) -> Option<&OrgId> { Some(&self.org_id) }
}

/// ZST action markers. Each fixes its actor, its permission and its policy type.
#[derive(Clone, Copy)] pub struct ViewOrder;
#[derive(Clone, Copy)] pub struct RefundOrder;

impl Action<OrderRecord> for ViewOrder {
    type Actor = Actor;
    type Policy = OrderViewPolicy;
    const PERMISSION: Perm = Perm::OrdersRead;
}

impl Action<OrderRecord> for RefundOrder {
    type Actor = Actor;
    type Policy = OrderPolicy;
    const PERMISSION: Perm = Perm::BillingRefund;
}

/// The refund policy. Synchronous, over already-loaded facts.
pub struct OrderPolicy;

impl Policy<OrderRecord> for OrderPolicy {
    type Actor = Actor;
    type Action = RefundOrder;

    fn decide(&self, _actor: &Actor, _action: RefundOrder, order: &OrderRecord) -> Decision {
        match order.status.as_str() {
            "archived" => Decision::Hide,                       // 404: not even its existence
            "refunded" => Decision::Deny,                       // 403
            _ if order.refunded_cents >= order.total_cents => Decision::Deny,
            _ => Decision::Allow,
        }
    }
}

pub struct OrderViewPolicy;

impl Policy<OrderRecord> for OrderViewPolicy {
    type Actor = Actor;
    type Action = ViewOrder;

    fn decide(&self, _actor: &Actor, _action: ViewOrder, order: &OrderRecord) -> Decision {
        if order.status == "archived" { Decision::Hide } else { Decision::Allow }
    }
}
```

`Policy<R>` has `type Action: Action<R>` and every `Action` names its policy with `Action = Self`, so **each action has exactly one trusted policy type**. Backroom therefore has `OrderPolicy` for `RefundOrder` and `OrderViewPolicy` for `ViewOrder`. You cannot pass a weaker policy at the call site.

`authorize` does the work in a fixed order before `decide` runs: it resolves the actor, checks target membership, checks that the record's tenant matches, and checks `A::PERMISSION` against the effective grants. Missing membership and cross-tenant records are `Hide`. `decide` only adds record-specific rules.

Roles map to permissions in the auth store's `grants` read:

| Role | `OrdersRead` | `OrdersArchive` | `BillingRefund` |
|---|---|---|---|
| `Admin` | ✓ | ✓ | ✓ |
| `Staff` | ✓ | ✓ | — |
| `Viewer` | ✓ | — | — |

A bearer token carries **permissions only**. Its effective set is the actor's grants for the target ∩ the token's scopes ∩ its tenant restriction (K13).

## 8.6 Forms — `src/forms.rs`

```rust
use garde::Validate;
use serde::Deserialize;

#[derive(Debug, Deserialize, Validate)]
pub struct RefundForm {
    #[garde(range(min = 1))]
    pub amount_cents: i64,
    #[garde(length(min = 3, max = 500))]
    pub reason: String,
}

#[derive(Debug, Deserialize, Validate)]
pub struct LoginForm {
    #[garde(email)]
    pub email: String,
    #[garde(length(min = 1, max = 1024))]
    #[cadre(sensitive)]                          // never flashed back (K18)
    pub password: String,
}

#[derive(Debug, Default, Deserialize, serde::Serialize)]
pub struct OrderFilter {                         // whole-query binding (T1); not a body, not validated
    pub status: Option<String>,
    pub cursor: Option<String>,
    pub per_page: Option<u32>,                   // clamped to 1..=100 in orders::list
}
```

### The two-boundary validation rule

1. **Wire boundary — synchronous, in the router.** `body form(input)` and `body json(input)` decode `T`, run `garde::Validate<Context = ()>`, and pass `Validated<T>` to the handler. A decoded but invalid DTO gets the validator's collected errors: an HTML form is redirected to its `on_invalid` page with allowlisted old input, and JSON returns 422 (K17).
2. **Domain boundary — explicit, in the service.** Checks that need the database or other async work ("is this amount still refundable?") run inside the service and under its transaction. Cadre has **no `AsyncValidate` trait** and runs no async validation for you (T4). A domain failure is an ordinary `Result` error that the handler turns into a response.

`Validated<T>` has no public constructor, no `Deserialize`, no `From<T>` and no `DerefMut`. Holding one proves that the wire check passed. It proves nothing about the database.

## 8.7 The tree — `src/routes.rs`

```rust
use std::num::NonZeroU32;
use cadre::{auth::AccessRule, limit::{LimitKey, RateLimit}, router};
use crate::{access::{Actor, Perm, Role}, forms::*, handlers::*, ids::*, views::layouts};

const LOGIN_PER_MIN: NonZeroU32 = NonZeroU32::new(5).unwrap();
const WRITES_PER_MIN: NonZeroU32 = NonZeroU32::new(30).unwrap();
const API_PER_MIN: NonZeroU32 = NonZeroU32::new(120).unwrap();
const API_BURST: NonZeroU32 = NonZeroU32::new(20).unwrap();

router! {
    pub router App {
        principal Actor;

        // ── public & guest ─────────────────────────────────────────────
        scope site {
            guard session;
            access AccessRule::Public;
            layout layouts::shell;

            PAGE home() "/" => pages::home;
            GET healthz() "/healthz" => pages::healthz;

            scope login {
                override access AccessRule::GuestOnly;
                path "/login";

                PAGE form() "/" => session::login_page;
                POST submit(input: LoginForm) "/" => session::login {
                    body form(input);
                    on_invalid App::site().login().form();
                    limit RateLimit::per_min(LOGIN_PER_MIN).by(LimitKey::Ip);
                }
            }

            POST logout() "/logout" => session::logout {
                override access AccessRule::Authenticated;
            }
        }

        // ── signed receipt links: no session, no tenant scope ──────────
        scope receipts {
            path "/receipts";
            guard none;
            access AccessRule::SignedUrl;

            PAGE show(order_id: OrderId) "/{order_id}" => receipts::show;
        }

        // ── staff app, one tenant per URL ───────────────────────────────
        scope org(org_id: OrgId) {
            path "/orgs/{org_id}";
            tenant org_id;
            guard session;
            access AccessRule::Authenticated;
            layout layouts::shell;

            PAGE dashboard() "/" => pages::dashboard;

            scope orders {
                path "/orders";
                access AccessRule::Perm(Perm::OrdersRead);
                layout layouts::org_nav;

                PAGE index(filter: OrderFilter) "/" => pages::orders_index {
                    query(filter);
                }
                PAGE show(order_id: OrderId) "/{order_id}" => pages::order_show;

                POST refund(order_id: OrderId, input: RefundForm) "/{order_id}/refund" => pages::refund {
                    body form(input);
                    on_invalid App::org(org_id).orders().show(order_id);
                    access AccessRule::Perm(Perm::BillingRefund);
                    limit RateLimit::per_min(WRITES_PER_MIN).by(LimitKey::UserOrIp);
                }
            }

            scope admin {
                path "/admin";
                access AccessRule::AllOf(vec![
                    AccessRule::Role(Role::Admin),
                    AccessRule::RecentAuth(std::time::Duration::from_secs(15 * 60)),
                ]);
                override layout layouts::bare;

                PAGE members() "/members" => pages::members;
            }
        }

        // ── Topcoat natives: unparameterized scope only (C7) ────────────
        scope live {
            guard session;
            access AccessRule::Authenticated;

            shard search::order_results;
            procedure bulk::archive_orders {
                access AccessRule::Perm(Perm::OrdersArchive);
                limit RateLimit::per_min(WRITES_PER_MIN).by(LimitKey::UserOrIp);
            }
        }

        // ── JSON API, bearer only ───────────────────────────────────────
        scope api {
            path "/api/v1";
            guard bearer;
            format Json;
            access AccessRule::Authenticated;
            limit RateLimit::both(
                RateLimit::per_min(API_PER_MIN).burst(API_BURST).by(LimitKey::ApiToken),
                RateLimit::per_min(API_PER_MIN).by(LimitKey::Ip),
            );

            scope tenant_orgs(org_id: OrgId) {
                path "/orgs/{org_id}";
                tenant org_id;

                GET orders(filter: OrderFilter) "/orders" -> api::OrderPage => api::list_orders {
                    query(filter);
                    access AccessRule::Perm(Perm::OrdersRead);
                }
                POST refund(order_id: OrderId, input: RefundForm) "/orders/{order_id}/refunds" -> api::RefundDto => api::refund {
                    body json(input);
                    access AccessRule::Perm(Perm::BillingRefund);
                }
            }
        }
    }
}
```

How the inheritance table resolves a few leaves:

| Leaf | Guard | Effective access | Layouts | Limit | Format |
|---|---|---|---|---|---|
| `site.home` | session | `Public` | `[shell]` | off | Html |
| `site.healthz` | session | `Public` | — (not a PAGE) | off | Html |
| `site.login.submit` | session | `GuestOnly` (override) | — (not a PAGE) | 5/min by IP | Html |
| `receipts.show` | none | `SignedUrl` | `[]` | off | Html |
| `org.orders.show` | session | tenant membership ∧ `Authenticated` ∧ `Perm(OrdersRead)` | `[shell, org_nav]` | off | Html |
| `org.orders.refund` | session | tenant membership ∧ `Authenticated` ∧ `Perm(OrdersRead)` ∧ `Perm(BillingRefund)` | — | 30/min by user-or-IP | Html |
| `org.admin.members` | session | tenant membership ∧ `Authenticated` ∧ `AllOf[Role(Admin), RecentAuth(15m)]` | `[bare]` (override) | off | Html |
| `live.archive_orders` | session | `Authenticated` ∧ `Perm(OrdersArchive)` | — (native) | 30/min | Html |
| `api.tenant_orgs.refund` | bearer | tenant membership ∧ `Authenticated` ∧ `Perm(BillingRefund)` | — | `both(token, ip)` | Json |

The tree follows the rules in [2-dsl.md](2-dsl.md):

- **C1.** Every leaf has effective access. Remove `access` from `scope receipts` and expansion fails.
- **Tenant boundary.** `tenant org_id` adds authenticated target membership *apart from* the access expression. An `override access AccessRule::Public` under `org` would still require membership. That is why `receipts` sits outside `org`.
- **C7.** `shard` and `procedure` live in `scope live`, which has no captures and no tenant. Their baked URLs stay under `/_topcoat/runtime/…`. The scope contributes only virtual groups, admission and layers, never a path prefix.
- **C4.** Bodies appear only on `POST`. `PAGE` and native leaves take none.
- **`override`.** It always replaces an *explicit* inherited value: `override access` on login and logout, `override layout` on admin. A bare `limit` on `api.tenant_orgs` would be an error, because `api` already set one.
- **Leaf `"/"` under a scope path.** Backroom follows the `index "/"` convention in [2-dsl.md](2-dsl.md): the leaf serves the scope path itself (`/login`, `/orgs/{org_id}/orders`). The managed trailing-slash policy is `Strict`. The ledger fixes `path` as "append literal segments to parent", and the exact normalization of a bare `"/"` is defined by 2-dsl.md.
- **One `layout` per node.** Only `layer` and `meta` may repeat at a node. The second layout (`org_nav`) is declared on `orders`, where a nested ordinary layout *appends*.
- **`on_invalid`.** It builds a local GET page handle from already-decoded path captures (`org_id`, `order_id`). It never uses the invalid form.

## 8.8 Plain handlers — `src/handlers/`

Arguments are `&Cx`, then scope captures from outer to inner, then leaf inputs in declaration order. Handlers are plain `async fn`s with no route attributes.

```rust
// src/handlers/pages.rs
use cadre::{auth::{self, authorize}, forms::Validated, Result};
use topcoat::{context::Cx, router::{error::see_other, response::AsyncIntoResponse}, view::View};
use crate::{access::*, forms::*, ids::*, orders, routes::App, views};

pub async fn order_show(cx: &Cx, org_id: OrgId, order_id: OrderId) -> Result<impl View> {
    let order = orders::load(cx, org_id, order_id).await?;          // Toasty not-found → 404
    let proof = authorize(cx, ViewOrder, &order).await?;            // Deny → 403, Hide → 404
    Ok(views::order_detail(cx, org_id, proof.resource()))
}

pub async fn refund(
    cx: &Cx,
    org_id: OrgId,
    order_id: OrderId,
    input: Validated<RefundForm>,
) -> Result<impl AsyncIntoResponse + Send> {
    let order = orders::load(cx, org_id, order_id).await?;
    let proof = authorize(cx, RefundOrder, &order).await?;
    orders::issue_refund(proof, input).await?;                      // domain errors → 409 via app error type
    Ok(see_other(App::org(org_id).orders().show(order_id).resolve(cx)?))
}

pub async fn orders_index(cx: &Cx, org_id: OrgId, filter: OrderFilter) -> Result<impl View> {
    let page = orders::list(cx, org_id, &filter).await?;            // toasty::stmt::Page<Order>
    Ok(views::orders_table(cx, org_id, &filter, page))
}
```

`order_show` reads the actor through the proof; when it needs the user directly it calls `auth::user::<Actor>(cx)?`. Changing a scope's `access` never changes a handler signature. `query(filter)` binds the whole query to `OrderFilter` without validation: query DTOs are not body inputs. `per_page` is clamped in `orders::list`.

The JSON API uses the typed `-> O` surface:

```rust
// src/handlers/api.rs
#[derive(serde::Serialize)] pub struct OrderDto { pub id: OrderId, pub reference: String, pub total_cents: i64, pub status: String }
#[derive(serde::Serialize)] pub struct OrderPage { pub items: Vec<OrderDto>, pub next_cursor: Option<String> }
#[derive(serde::Serialize)] pub struct RefundDto { pub id: RefundId }

pub async fn list_orders(cx: &Cx, org_id: OrgId, filter: OrderFilter) -> Result<OrderPage> {
    let page = orders::list(cx, org_id, &filter).await?;
    Ok(OrderPage {
        next_cursor: orders::encode_cursor(cx, org_id, &filter, &page)?,   // tenant/filter/order/size-bound
        items: page.items.into_iter().map(OrderDto::from).collect(),
    })
}

pub async fn refund(cx: &Cx, org_id: OrgId, order_id: OrderId, input: Validated<RefundForm>) -> Result<RefundDto> {
    let order = orders::load(cx, org_id, order_id).await?;
    let proof = authorize(cx, RefundOrder, &order).await?;
    Ok(RefundDto { id: orders::issue_refund(proof, input).await? })   // 200; use the untyped surface for 201
}
```

Public JSON returns an application DTO (`OrderPage`) built from `toasty::stmt::Page`. There is no second generic Cadre `Page<T>`. The cursor is opaque and bound to tenant, filter, ordering, direction and page size.

The signed receipt and the natives:

```rust
// src/handlers/receipts.rs — access SignedUrl, guard none
pub async fn show(cx: &Cx, order_id: OrderId) -> Result<impl View> {
    let order = orders::load_for_receipt(cx, order_id).await?;      // read-only, no actor
    Ok(views::receipt(cx, &order))
}

// src/handlers/search.rs — Topcoat shard; runs inline AND as an independent POST
#[shard]                                            // Topcoat attribute, unchanged
pub async fn order_results(cx: &Cx, org_id: OrgId, q: String) -> Result<impl View> {
    let actor = auth::user::<Actor>(cx)?;
    let hits = orders::search(cx, actor, org_id, &q).await?;        // authorizes inside the service (K06)
    Ok(views::search_hits(cx, org_id, hits))
}

// src/handlers/bulk.rs — Topcoat procedure; baked POST URL
#[procedure]                                        // Topcoat attribute, unchanged
pub async fn archive_orders(cx: &Cx, org_id: OrgId, ids: Vec<OrderId>) -> Result<u32> {
    orders::archive_many(cx, org_id, &ids).await                    // per-record authorize + tx
}
```

The shard's inline render runs in the enclosing page's `Cx`, so its POST wrapper's admission never runs on that path. That is why `orders::search` authorizes membership and permission itself, on both paths. The org comes from the shard's own arguments, not from a scope capture, because natives cannot live under a parameterized scope (C7).

## 8.9 The mutation and the outbox — `src/orders.rs`, `src/jobs.rs`

```rust
// src/orders.rs
use cadre::{auth::Authorized, forms::Validated, jobs::{enqueue_in, EnqueueOptions}, Result};
use crate::{access::*, forms::RefundForm, ids::*, jobs::NotifyRefund, models};

pub async fn issue_refund(
    proof: Authorized<'_, OrderRecord, RefundOrder>,
    input: Validated<RefundForm>,
) -> Result<RefundId> {
    let mut db = cadre::data::db(proof.cx())?;                       // provisional: request-bound handle
    let mut tx = db.transaction().await?;

    // Reload with the IDs the proof captured. Never trust a second record.
    let order = models::Order::get_by_id(&mut tx, &proof.resource_id().0).await?;
    if order.org_id != proof.tenant_id().expect("tenant-bound").0 { return Err(not_found()); }
    let refunded = refunded_total(&mut tx, order.id).await?;
    if order.status != "paid" || refunded + input.amount_cents > order.total_cents {
        return Err(refund_conflict());                               // domain boundary, not garde
    }

    // Conditional update on the expected version: exactly one row must change.
    let changed = toasty::sql::statement(
        "UPDATE orders SET status = ?1, version = version + 1 WHERE id = ?2 AND version = ?3",
    )
    .bind(if refunded + input.amount_cents == order.total_cents { "refunded" } else { "paid" })
    .bind(order.id as i64)
    .bind(order.version)
    .exec(&mut tx)
    .await?;
    if changed != 1 { return Err(refund_conflict()); }

    let input = input.into_inner();
    let refund = toasty::create!(models::Refund {
        order_id: order.id, org_id: order.org_id, actor_id: proof.actor_id().0,
        amount_cents: input.amount_cents, reason: input.reason, created_at: now(&tx),
    })
    .exec(&mut tx)
    .await?;

    enqueue_in(&mut tx, NotifyRefund { refund_id: RefundId(refund.id) }, EnqueueOptions::default()).await?;
    tx.commit().await?;                                              // job deliverable only after this
    Ok(RefundId(refund.id))
}
```

The ledger's contract says `issue_refund` takes the proof and the validated input and nothing else: no second record, no target ID and no caller-chosen policy. The proof carries the actor, tenant and record IDs. `not_found`, `refund_conflict`, `refunded_total` and `now` are application or provisional helpers; the ledger fixes only that the service gets a request-bound handle internally. `toasty::sql::statement(..).bind(..).exec(executor)` returns `Result<u64>`, and it uses the *same* transaction as the surrounding work. Placeholders are SQLite `?1` style.

```rust
// src/jobs.rs
use cadre::{jobs::{Delivery, Job}, Result};
use topcoat::context::Cx;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct NotifyRefund { pub refund_id: crate::ids::RefundId }

impl Job for NotifyRefund {
    const NAME: &'static str = "backroom.notify_refund";
    const VERSION: u32 = 1;

    async fn run(self, cx: &Cx, delivery: Delivery) -> Result<()> {
        // At-least-once: the mail provider dedupes on a stable key derived from the job ID.
        crate::mail::send_refund_receipt(cx, self.refund_id, delivery).await
    }
}
```

If the transaction rolls back, no deliverable job exists (K24). Workers claim only committed rows. Delivery is at least once, so the external send uses a stable idempotency key.

## 8.10 Views — `src/views.rs`

```rust
use topcoat::{context::Cx, runtime::link, view::{view, View}};
use crate::{access::OrderRecord, forms::OrderFilter, ids::OrgId, routes::App};

pub fn order_detail<'a>(cx: &'a Cx, org_id: OrgId, order: &'a OrderRecord) -> impl View + 'a {
    let back = App::org(org_id).orders().index().filter(OrderFilter::default());   // whole-query setter
    let refund = App::org(org_id).orders().refund(order.id);      // path-only handle

    view! {
        link(href: back.href()?, "All orders")
        <h1>(order.reference.as_str())</h1>

        // Route rule preview AND record policy: both must allow (K07).
        if refund.can(cx).await? && cadre::auth::can(cx, crate::access::RefundOrder, order).await? {
            <form method=(refund.method().as_str()) action=(refund.href()?)>
                <input name="amount_cents" type="number" min="1">
                <input name="reason" required="">
                <button type="submit">"Refund"</button>
            </form>
        }

        // A safe read link for the customer, valid for 7 days.
        <a href=(App::receipts().show(order.id).signed(cx, std::time::Duration::from_secs(7 * 86_400))?)>
            "Copy receipt link"
        </a>
    }
}
```

- `refund.can(cx)` evaluates the target leaf's registered rule, the target tenant and the selected guard. It cannot know request-only evidence such as a valid signature or a fresh CSRF origin, so only a *definitely allowed* branch is `true`. `auth::can` adds the record policy (archived → hidden, refunded → denied). Dispatch checks everything again on its own.
- `href()` returns an encoded `RouteUrl` for Topcoat's `link` and attributes. `method().as_str()` gives the form method. Native HTML forms only submit GET or POST.
- `signed(cx, ttl)` uses the configured audience and origin. It is a safe read link (K27), and replay stays possible until expiry.
- Active navigation uses `App::org(org_id).orders().index().is_current(cx)`, an O(1) `RouteId` comparison (K08).
- `view!` bodies here show structure. Exact Topcoat control-flow spelling follows Topcoat 0.12.1.

## 8.11 Wiring — `src/main.rs`

```rust
use std::sync::Arc;
use cadre::{app::AppServices, auth::AuthStore, core::Clock};
use crate::{access::*, routes::App};

#[tokio::main]
async fn main() -> cadre::Result<()> {
    let db = toasty::Db::builder()
        .models(cadre::data::with_framework_models(toasty::models!(crate::*)))   // provisional: adds session/token/outbox models
        .connect(&std::env::var("DATABASE_URL")?)
        .await?;

    let store: Arc<dyn AuthStore<Actor>> = Arc::new(backroom_store(db.clone()));   // three reads: session, bearer, grants
    let clock: Arc<dyn Clock> = Arc::new(cadre::core::SystemClock);              // provisional name

    let services = AppServices::new(store, clock)
        .with(db)
        .with(OrderPolicy)
        .with(OrderViewPolicy);

    let router = cadre::App::builder(App::router_builder()?, services).build()?;
    cadre::app::serve(router).await                                               // provisional: or host `router.handle` directly
}
```

The one production construction expression is `cadre::App::builder(App::router_builder()?, services).build()?`.

- `App::router_builder()` preflights native marker paths, IDs and methods (C5 opaque identities). It returns an error on a conflict.
- `cadre::App::builder` installs the managed layers in this order: `LimitLayer`, `AuthLayer`, `FlashLayer`, native `CookieLayer`, `TraceLayer`, `ErrorLayer`, `RuntimeLayer`.
- `build()` returns a `topcoat::router::Router`.

Policies are services, so `authorize` finds the configured policy by type. A missing one is a startup or request error, never an allow.

## 8.12 Tests — `src/tests.rs`

```rust
use cadre::{app::AppServices, core::Secret, testkit::TestApp, Result};
use crate::{access::*, ids::*, routes::App};

async fn app() -> Result<TestApp<Actor>> {
    let (store, clock) = fixtures::store_and_clock();                 // one shared SQLite store
    let services = AppServices::new(store, clock).with(OrderPolicy).with(OrderViewPolicy);
    TestApp::new(App::router_builder()?, toasty::models!(crate::*), services).await
}

fn refund_form() -> crate::forms::RefundForm {
    crate::forms::RefundForm { amount_cents: 500, reason: "damaged".into() }
}

#[tokio::test]
async fn refund_happy_path_redirects_and_enqueues() -> Result<()> {
    let app = app().await?;
    let (org, admin, order) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    let client = app.acting_as(&admin).await?;                        // real session credential

    let res = client.call(App::org(org).orders().refund(order).with_body(refund_form())).await?;
    assert_eq!(res.status(), 303);
    assert_eq!(fixtures::pending_jobs(&app, "backroom.notify_refund").await?, 1);
    Ok(())
}

#[tokio::test]
async fn guest_gets_401_on_api() -> Result<()> {
    let app = app().await?;
    let res = app.guest().call(App::api().tenant_orgs(OrgId(1)).orders().filter(Default::default()).request()).await?;
    assert_eq!(res.status(), 401);
    Ok(())
}

#[tokio::test]
async fn staff_gets_403_on_refund() -> Result<()> {
    let app = app().await?;
    let (org, staff, order) = fixtures::org_with_paid_order(&app, Role::Staff).await?;
    let res = app.acting_as(&staff).await?
        .call(App::org(org).orders().refund(order).with_body(refund_form())).await?;
    assert_eq!(res.status(), 403);                  // lacks BillingRefund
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
    assert_eq!(res.status(), 422);       // RFC 9457 body
    Ok(())
}

#[tokio::test]
async fn sixth_login_attempt_is_429() -> Result<()> {
    let app = app().await?;
    let guest = app.guest();
    for _ in 0..5 {
        guest.call(App::site().login().submit().with_body(fixtures::bad_login())).await?;
    }
    let res = guest.call(App::site().login().submit().with_body(fixtures::bad_login())).await?;
    assert_eq!(res.status(), 429);
    assert!(res.header("retry-after").is_some());
    Ok(())
}

#[tokio::test]
async fn outbox_rollback_leaves_no_job() -> Result<()> {
    let app = app().await?;
    let mut db = fixtures::db(&app);                                  // the TestApp's SQLite Db
    let mut tx = db.transaction().await?;
    cadre::jobs::enqueue_in(&mut tx, crate::jobs::NotifyRefund { refund_id: RefundId(1) },
        cadre::jobs::EnqueueOptions::default()).await?;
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
    assert_eq!(res.status(), 409);                                    // domain boundary, not garde
    assert_eq!(fixtures::pending_jobs(&app, "backroom.notify_refund").await?, 0);
    assert_eq!(fixtures::refund_rows(&app, order).await?, 0);
    Ok(())
}
```

| Case | Proves |
|---|---|
| happy | Session credential, admission, `Validated<T>`, proof, transaction and outbox enqueue run end to end through the real router |
| 401 | An absent credential on a bearer leaf is unauthenticated; the session is not used as a fallback |
| 403 | `Policy`/permission `Deny` maps to 403 |
| 404 Hide | Cross-tenant record substitution is hidden (K15) |
| 422 | Decoded-but-invalid JSON returns collected validator errors (K17) |
| 429 | Quota rejection with `Retry-After` (ceiling seconds) |
| outbox rollback | Outer rollback of the business transaction leaves no deliverable job (K24) |
| 409 domain | The domain check runs under the transaction; a failure leaves no job and no refund row |

`TestApp::new` creates one isolated SQLite database. It registers the supplied and framework models, calls `push_schema`, installs `TestClock`, and goes through the same managed build path as production. `acting_as` issues a real credential and `call` serializes through the router. Use `send` with a raw `topcoat::router::request::Request` for malformed bodies. These tests do not prove production migrations, PostgreSQL behavior or distributed limits (M4).

## 8.13 `app routes`

`App::describe(&router)` reads the materialized registrations. The CLI prints the `RouteDescriptor` fields `name`, `method`, `public_path`, `format`, `access_label` and `limit_label`. A sample of the **intended** output (not produced by any binary yet):

```text
$ backroom routes
NAME                       METHOD  PATH                                    FORMAT  ACCESS                                   LIMIT
site.home                  GET     /                                       html    public                                   -
site.healthz               GET     /healthz                                html    public                                   -
site.login.form            GET     /login                                  html    guest-only                               -
site.login.submit          POST    /login                                  html    guest-only                               5/min ip
site.logout                POST    /logout                                 html    authenticated                            -
receipts.show              GET     /receipts/{order_id}                    html    signed-url                               -
org.dashboard              GET     /orgs/{org_id}                          html    tenant ∧ authenticated                   -
org.orders.index           GET     /orgs/{org_id}/orders                   html    tenant ∧ perm(OrdersRead)                -
org.orders.show            GET     /orgs/{org_id}/orders/{order_id}        html    tenant ∧ perm(OrdersRead)                -
org.orders.refund          POST    /orgs/{org_id}/orders/{order_id}/refund html    tenant ∧ perm(BillingRefund)             30/min user|ip
org.admin.members          GET     /orgs/{org_id}/admin/members            html    tenant ∧ role(Admin) ∧ recent-auth(15m)  -
live.order_results         POST    /_topcoat/runtime/shards/<hash>         html    authenticated                            -
live.archive_orders        POST    /_topcoat/runtime/procedures/<hash>     html    perm(OrdersArchive)                      30/min user|ip
api.tenant_orgs.orders     GET     /api/v1/orgs/{org_id}/orders            json    tenant ∧ perm(OrdersRead)                120/min token+ip
api.tenant_orgs.refund     POST    /api/v1/orgs/{org_id}/orders/{order_id}/refunds json tenant ∧ perm(BillingRefund)    120/min token+ip
```

Labels are for display only and carry no security or schema meaning. Explicit HEAD aliasing of GET routes and the runtime transport endpoints are documented separately (K09).

## 8.14 Escape hatches used or available

| Need | Door | Where |
|---|---|---|
| Raw Topcoat routes beside the tree | Add to the `RouterBuilder` from `App::router_builder()?` before `cadre::App::builder`. These routes are outside managed admission and are the integrator's policy boundary (K09). | `main.rs` |
| Topcoat primitives | `Cx`, `view!`, `runtime::link`, `#[shard]`, `#[procedure]`, `OriginPolicy`, `CookieLayer` are used directly and never wrapped | handlers, views |
| Untyped responses | Return `impl AsyncIntoResponse + Send` for 201, 303, custom headers or SSE | `pages::refund` |
| Toasty queries | Generated `get_by_id` / `paginate(per_page)` → `toasty::stmt::Page` | `orders.rs` |
| Raw SQL | `toasty::sql::statement` / `toasty::sql::query` on the same executor (`Db`, `Connection` or `Transaction`) | `issue_refund` |
| Async/DB validation | An explicit service check under the transaction; Cadre has no `AsyncValidate` | `issue_refund` |
| Large filters | `query(filter);` whole-query DTO (T1) | `orders.index`, `api.orders` |
| Raw input | `body form_raw` / `json_raw` / `multipart` / `raw` (weaker, declared contract) | — |
| Plain Rust | Typed IDs, `From<Order>` DTOs, `tokio` concurrency, `std::num::NonZeroU32` consts | everywhere |
| Modular routing | Split handlers/policies/views into modules or crates. `subrouter!`/`mount` are **Phase 2+ deferrals**, not Day 1 syntax | — |
