# 8. Reference App: Backroom

*Cadre design · chapter 8 · [index](../README.md) · prev: [7. Boundaries](7-boundaries.md)*

Backroom is a small multi-tenant back office. Staff of an organization browse orders, refund them, run a live search, bulk-archive, share signed receipt links, and call a JSON API with bearer tokens. It is the **M2 acceptance app** ([6.4](6-contracts.md#64-milestones-m0m4)): every K01–K20 case named there runs against this code.

> **Status.** Cadre has no implementation yet. Everything below is **normative design**: it says what the code *will* look like and what the tests *must* prove. Signatures marked *frozen* come from the Canonical Specification Ledger and match [tour.md](tour.md), [2-dsl.md](2-dsl.md), [3-auth.md](3-auth.md), [4-forms-data.md](4-forms-data.md) and [6-contracts.md](6-contracts.md). Upstream calls (`toasty::*`, `topcoat::*`) come from the pinned `topcoat 0.12.1` / `toasty 0.11.0` source.
>
> **Provisional names.** The ledger does not freeze a few helper names that the app has to call. These are marked `// provisional` in the code: `cadre::data::db`, `cadre::auth::Grants`/`SessionRecord`/`BearerRecord` contents, `Authorized::cx`, `cadre::data::with_framework_models`, `EnqueueOptions::{default, with_deadline}`, `Delivery::is_past_deadline`, `cadre::jobs::{JobRegistry, JobConfig, JobError}`, `cadre::core::{SystemClock, now_utc}`, `cadre::app::serve`, the session lifecycle helpers `cadre::auth::session::{start_for, rotate_for, stop_for, mark_reauthenticated}`, `cadre::data::CursorCodec`, `cadre::auth::CredentialIssuer`, the `AppServices::with_signing` / `with_flash_key` / `with_limiter` / `with_error_mapper` setters, `TestClient::without_csrf`, `cadre::auth::{safe_next, grants_in, recheck_credential}`, `cadre::limit::GovernorLimiter::local`, `cadre::config::load`, `Problem::default_mapper`, `TestClock::freeze`, and the `TestResponse` accessors `status` (as `u16`), `header` and `json`. (`cadre::forms::csrf_field` is **frozen** per [3-auth.md §3.3](3-auth.md#the-csrf-contract-frozen).) Application helpers (`fixtures::*`, `not_found`, `backroom_store`, `mail::send_refund_receipt`) are ordinary app code; fixture bodies are omitted but each fixture's dependency (the `TestApp`'s single `Db` and `TestClock`) is stated where it is used. M2 renames provisional helpers if it has to; it does not change their meaning.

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
    ├── mail.rs        # idempotent refund receipt send (provider key + retry horizon)
    ├── handlers/      # plain async fns: pages, session, api, receipts, search, bulk
    ├── views.rs       # Topcoat view! fragments + layouts::{root, shell, org_nav, bare}
    └── tests.rs       # TestApp suite
```

Everything is ordinary Rust modules. Only `routes.rs` contains the route tree. There is one tree (T2); route-tree composition is a Phase 2+ deferral ([8.14](#814-escape-hatches-used-or-available)).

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
cadre      = { version = "0.1", features = ["testkit"] }
http       = "1"
serde_json = "1"
```

`router`, `auth`, `forms`, `data` and `app` are the proposed default features (T6). `limit` and `jobs` are opt-in batteries. `jiff` stays on the 0.2 line that Toasty's `jiff` feature uses, so models and `Clock::now_utc` share one `jiff::Timestamp`. The `0.1` Cadre version is a placeholder: nothing is published, and compatibility is advertised only after the executable graph passes on stable 1.99. The app's `garde` must be a version compatible with the `garde::Validate` trait Cadre's `Validated<T>` bound depends on (one `garde` in the graph); the app cannot select an independent trait version.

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

#[derive(toasty::Model)]                // no derived Debug: it would print the verifier
pub struct User {
    #[key] #[auto] pub id: u64,
    #[unique] pub email: String,
    pub name: String,
    pub password_hash: String,          // Argon2id PHC string (K11)
}

impl std::fmt::Debug for User {         // redacted: `password_hash` is never formatted
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("User").field("id", &self.id).field("email", &self.email)
            .field("name", &self.name).finish_non_exhaustive()
    }
}

#[derive(Debug, toasty::Model)]
pub struct Org {
    #[key] #[auto] pub id: u64,
    pub name: String,
}

#[derive(Debug, toasty::Model)]
#[unique(user_id, org_id)]              // composite unique: at most one grant per actor/tenant pair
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

`Membership` is fail-closed: the struct-level `#[unique(user_id, org_id)]` (Toasty 0.11.0 composite unique index) makes contradictory rows unrepresentable, and `backroom_store`'s `grants` read maps an unknown `role` string to **no permissions** (a warned, empty grant set), never to a default role. A missing row is "no membership" → `Hide`.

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
#[derive(Clone, Copy)] pub struct ArchiveOrder;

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

impl Action<OrderRecord> for ArchiveOrder {
    type Actor = Actor;
    type Policy = OrderArchivePolicy;
    const PERMISSION: Perm = Perm::OrdersArchive;
}

/// The refund policy. Synchronous, over already-loaded facts.
pub struct OrderPolicy;

impl Policy<OrderRecord> for OrderPolicy {
    type Actor = Actor;
    type Action = RefundOrder;

    fn decide(&self, _actor: &Actor, _action: RefundOrder, order: &OrderRecord) -> Decision {
        match order.status.as_str() {
            "archived" => Decision::Hide,                       // 404: not even its existence
            "paid" if order.refunded_cents < order.total_cents => Decision::Allow,  // remaining balance
            _ => Decision::Deny,                                // 403: refunded, unknown, or fully refunded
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

pub struct OrderArchivePolicy;

impl Policy<OrderRecord> for OrderArchivePolicy {
    type Actor = Actor;
    type Action = ArchiveOrder;

    fn decide(&self, _actor: &Actor, _action: ArchiveOrder, order: &OrderRecord) -> Decision {
        match order.status.as_str() {
            "archived" => Decision::Hide,                       // already gone from the staff view
            "paid" | "refunded" => Decision::Allow,
            _ => Decision::Deny,
        }
    }
}
```

`Policy<R>` has `type Action: Action<R>` and every `Action` names its policy with `Action = Self`, so **each action has exactly one trusted policy type**. Backroom therefore has `OrderPolicy` for `RefundOrder`, `OrderViewPolicy` for `ViewOrder` and `OrderArchivePolicy` for `ArchiveOrder`; all three are registered in [8.11](#811-wiring--srcmainrs). You cannot pass a weaker policy at the call site.

`OrderPolicy` and the write in [8.9](#89-the-mutation-and-the-outbox--srcordersrs-srcjobsrs) agree: only `"paid"` with a remaining refundable balance is refundable, archived is hidden, and every other state is denied. `Policy::decide` returns a `Decision`; `authorize` mints the `Authorized` proof only after `Allow`.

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
use serde::{Deserialize, Serialize};

// `cadre::forms::Form` registers the `#[cadre(...)]` helper attributes:
// `#[cadre(flash)]` = K18 opt-in allowlist for old input; `#[cadre(sensitive)]` = denylist + redaction.
#[derive(Debug, Serialize, Deserialize, Validate, cadre::forms::Form)]
pub struct RefundForm {
    #[cadre(flash)]
    #[garde(range(min = 1))]
    pub amount_cents: i64,
    #[cadre(flash)]
    #[garde(length(min = 3, max = 500))]
    pub reason: String,
}

#[derive(Serialize, Deserialize, Validate, cadre::forms::Form)]   // no derived Debug
pub struct LoginForm {
    #[cadre(flash)]
    #[garde(email)]
    pub email: String,
    #[cadre(sensitive)]                          // never flashed back, never formatted (K18)
    #[garde(length(min = 1, max = 1024))]
    pub password: String,
}

impl std::fmt::Debug for LoginForm {             // redacted: omits `password`
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginForm").field("email", &self.email).finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Default, Deserialize, serde::Serialize)]
pub struct OrderFilter {                         // whole-query binding (T1); not a body, not validated
    pub status: Option<String>,
    pub cursor: Option<String>,
    pub per_page: Option<u32>,                   // clamped to 1..=100 in orders::list
}

/// Shared cursor binding for BOTH `CursorCodec::encode` and `CursorCodec::decode`.
/// Crucially EXCLUDES `cursor` itself, so following page 2 matches the exact binding
/// sealed on page 1 (tenant + normalized filters + sort + direction + effective page size).
#[derive(serde::Serialize)]
pub struct OrderCursorBinding<'a> {
    pub org_id: crate::ids::OrgId,
    pub status: Option<&'a str>,
    pub sort: &'static str,
    pub direction: &'static str,
    pub per_page: u32,
}

impl OrderFilter {
    pub fn effective_per_page(&self) -> u32 { self.per_page.unwrap_or(25).clamp(1, 100) }

    pub fn cursor_binding(&self, org_id: crate::ids::OrgId) -> OrderCursorBinding<'_> {
        OrderCursorBinding {
            org_id,
            status: self.status.as_deref(),
            sort: "id",
            direction: "desc",
            per_page: self.effective_per_page(),
        }
    }

    pub fn with_cursor(&self, cursor: String) -> Self {
        Self { cursor: Some(cursor), ..self.clone() }
    }
}
```

### The two-boundary validation rule

1. **Wire boundary — synchronous, in the router.** `body form(input)` and `body json(input)` decode `T`, run `garde::Validate<Context = ()>`, and pass `Validated<T>` to the handler. Malformed, missing or type-incompatible fields (an empty `amount_cents`, for example) fail *decoding* before Garde runs. A decoded but invalid DTO gets the validator's collected errors: an HTML form is redirected to its `on_invalid` page with only the `#[cadre(flash)]` fields as old input (`#[cadre(sensitive)]` fields are stripped even if allowlisted), and JSON returns 422 with an `errors` field map as `application/problem+json` (K17).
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
                    limit RateLimit::per_min(LOGIN_PER_MIN).burst(LOGIN_PER_MIN).by(LimitKey::Ip);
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
                // native admission stays `Authenticated` (inherited): `live` is global, so a
                // tenant permission cannot be evaluated here. Tenant + record checks: `authorize_in`.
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
| `site.login.submit` | session | `GuestOnly` (override) | — (not a PAGE) | 5/min, burst 5, by IP | Html |
| `receipts.show` | none | `SignedUrl` | `[]` | off | Html |
| `org.orders.show` | session | tenant membership ∧ `Authenticated` ∧ `Perm(OrdersRead)` | `[shell, org_nav]` | off | Html |
| `org.orders.refund` | session | tenant membership ∧ `Authenticated` ∧ `Perm(OrdersRead)` ∧ `Perm(BillingRefund)` | — | 30/min by user-or-IP | Html |
| `org.admin.members` | session | tenant membership ∧ `Authenticated` ∧ `AllOf[Role(Admin), RecentAuth(15m)]` | `[bare]` (override) | off | Html |
| `live.archive_orders` | session | `Authenticated` (tenant `OrdersArchive` + per-record `ArchiveOrder` checked by `authorize_in`) | — (native) | 30/min | Html |
| `api.tenant_orgs.refund` | bearer | tenant membership ∧ `Authenticated` ∧ `Perm(BillingRefund)` | — | `both(token, ip)` | Json |

The tree follows the rules in [2-dsl.md](2-dsl.md):

- **C1.** Every leaf has effective access. Remove `access` from `scope receipts` and expansion fails.
- **Tenant boundary.** `tenant org_id` adds authenticated target membership *apart from* the access expression. An `override access AccessRule::Public` under `org` would still require membership. That is why `receipts` sits outside `org`.
- **C7.** `shard` and `procedure` live in `scope live`, which has no captures and no tenant, so their admission is `Authenticated` only; tenant permission is checked explicitly with `cadre::auth::authorize_in` ([8.8](#88-plain-handlers--srchandlers)). Their baked URLs stay under `/_topcoat/runtime/…`. The scope contributes only virtual groups, admission and layers, never a path prefix.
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
    drop(proof);                                                    // read-only proof: end the `&order` borrow
    Ok(views::order_detail(cx, org_id, order))                      // move the owned OrderRecord into the view
}

pub async fn refund(
    cx: &Cx,
    org_id: OrgId,
    order_id: OrderId,
    input: Validated<RefundForm>,
) -> Result<impl AsyncIntoResponse + Send> {
    let order = orders::load(cx, org_id, order_id).await?;
    let proof = authorize(cx, RefundOrder, &order).await?;
    orders::issue_refund(proof, input).await?;                      // Problem::conflict → 409 (passes ErrorLayer)
    Ok(see_other(App::org(org_id).orders().show(order_id).resolve(cx)?))
}

pub async fn orders_index(cx: &Cx, org_id: OrgId, filter: OrderFilter) -> Result<impl View> {
    let binding = filter.cursor_binding(org_id);                    // excludes `filter.cursor` so page 2 decodes
    let page = orders::list(cx, org_id, &filter, &binding).await?;  // toasty::stmt::Page<Order>
    Ok(views::orders_table(cx, org_id, filter, page))               // owned OrderFilter moves into the view
}

pub async fn home(cx: &Cx) -> Result<impl View> {
    Ok(views::home(cx))                                             // Public; uses `try_user::<Actor>(cx)` if displaying signed-in UI
}

pub async fn healthz(_cx: &Cx) -> Result<impl AsyncIntoResponse + Send> {
    Ok("ok")                                                        // declared leaf, Public (K09)
}

pub async fn dashboard(cx: &Cx, org_id: OrgId) -> Result<impl View> { Ok(views::dashboard(cx, org_id)) }
pub async fn members(cx: &Cx, org_id: OrgId) -> Result<impl View> {
    Ok(views::members(cx, org_id, orders::members(cx, org_id).await?))
}
```

Every view helper takes **owned** inputs: `views::order_detail(cx: &Cx, org_id: OrgId, order: OrderRecord) -> impl View + '_`, `views::receipt(cx: &Cx, order: OrderRecord)` and `views::orders_table(cx: &Cx, org_id: OrgId, filter: OrderFilter, page: toasty::stmt::Page<models::Order>)`. A `view!` renders lazily after the handler returns, so borrowing a handler local would be `E0515`. For reads, `authorize(&order)` then drop the proof and move `order`. Mutations keep `Authorized<'r, R, A>` borrowing `&'r R` and consume it.

Session handlers (provisional lifecycle helpers; see [3-auth.md](3-auth.md)):

```rust
// src/handlers/session.rs
use cadre::{auth::session, core::Problem, forms::Validated, Result};
use topcoat::{context::Cx, router::{error::see_other, response::AsyncIntoResponse}, view::View};
use crate::{forms::LoginForm, routes::App, views};

pub async fn login_page(cx: &Cx) -> Result<impl View> { Ok(views::login_form(cx)) }

pub async fn login(cx: &Cx, input: Validated<LoginForm>) -> Result<impl AsyncIntoResponse + Send> {
    let input = input.into_inner();
    let Some(user) = crate::orders::verify_password(cx, &input.email, &input.password).await? else {
        // Fixed-cost Argon2id verify on miss (K11); returns 422 Problem (password is never flashed).
        return Err(Problem::unprocessable("invalid_credentials", "Login failed", "Email or password is wrong").into());
    };
    session::start_for(cx, &user).await?;                           // provisional: rotate + commit + stage cookie (K19)
    session::mark_reauthenticated(cx).await?;                       // provisional: RecentAuth evidence
    let next = cadre::auth::safe_next(cx, App::site().home())?;     // provisional: same-origin `next` or fallback (K14)
    Ok(see_other(next))
}

pub async fn logout(cx: &Cx) -> Result<impl AsyncIntoResponse + Send> {
    session::stop_for(cx).await?;                                   // provisional: revoke row + clear cookie
    Ok(see_other(App::site().home().resolve(cx)?))
}
```

`session::rotate_for(cx)` wraps Topcoat's `async fn rotate(cx: &Cx)` and commits the replacement and the old-row revocation together.

When a handler needs the user directly it calls `auth::user::<Actor>(cx)?`. Changing a scope's `access` never changes a handler signature. `query(filter)` binds the whole query to `OrderFilter` without validation: query DTOs are not body inputs. `per_page` is clamped in `orders::list`.

The JSON API uses the typed `-> O` surface:

```rust
// src/handlers/api.rs
#[derive(serde::Serialize, serde::Deserialize)] pub struct OrderDto { pub id: OrderId, pub reference: String, pub total_cents: i64, pub status: String }
#[derive(serde::Serialize, serde::Deserialize)] pub struct OrderPage { pub items: Vec<OrderDto>, pub next_cursor: Option<String> }
#[derive(serde::Serialize, serde::Deserialize)] pub struct RefundDto { pub id: RefundId }

pub async fn list_orders(cx: &Cx, org_id: OrgId, filter: OrderFilter) -> Result<OrderPage> {
    let binding = filter.cursor_binding(org_id);                    // excludes `filter.cursor` so page 2 decodes!
    let page = orders::list(cx, org_id, &filter, &binding).await?;  // decodes filter.cursor with `&binding` (400 if invalid)
    let codec = cadre::data::CursorCodec::from_cx(cx)?;             // provisional: registered CursorCodec service
    let next_cursor = match page.next_cursor.as_ref() {
        Some(cursor) => Some(codec.encode(&binding, cursor)?),
        None => None,
    };
    Ok(OrderPage {
        next_cursor,
        items: page.items.into_iter().map(OrderDto::from).collect(),
    })
}

pub async fn refund(cx: &Cx, org_id: OrgId, order_id: OrderId, input: Validated<RefundForm>) -> Result<RefundDto> {
    let order = orders::load(cx, org_id, order_id).await?;
    let proof = authorize(cx, RefundOrder, &order).await?;
    Ok(RefundDto { id: orders::issue_refund(proof, input).await? })   // 200; use the untyped surface for 201
}
```

Public JSON returns an application DTO (`OrderPage`) built from `toasty::stmt::Page`. There is no second generic Cadre `Page<T>`. The cursor is opaque, produced and checked by `cadre::data::CursorCodec` (`encode` / `decode`; a malformed or foreign cursor is 400), and bound to tenant, filter, ordering, direction and page size.

The signed receipt and the natives:

```rust
// src/handlers/receipts.rs — access SignedUrl, guard none
pub async fn show(cx: &Cx, order_id: OrderId) -> Result<impl View> {
    let order = orders::load_for_receipt(cx, order_id).await?;      // read-only, no actor
    Ok(views::receipt(cx, order))                                   // owned OrderRecord
}

// src/handlers/search.rs — Topcoat shard; runs inline AND as an independent POST
#[shard]                                            // Topcoat attribute, unchanged
pub async fn order_results(cx: &Cx, org_id: u64, q: String) -> Result<impl View> {
    let org_id = OrgId(org_id);                                     // wire `u64` (Surrogated) → typed ID at once
    // Both paths (inline render AND independent POST) reach this line, so the tenant check lives here:
    // `tenant_probe` constructs a non-archived OrderRecord witness bound to `org_id` (no DB row).
    let probe = orders::tenant_probe(org_id);
    cadre::auth::authorize_in(cx, &org_id, ViewOrder, &probe).await?;   // membership + OrdersRead in `org_id`
    let hits = orders::search(cx, org_id, &q).await?;               // tenant-filtered query; per-row ViewOrder policy
    Ok(views::search_hits(cx, org_id, hits))
}

// src/handlers/bulk.rs — Topcoat procedure; baked POST URL
#[procedure]                                        // Topcoat attribute, unchanged
pub async fn archive_orders(cx: &Cx, org_id: u64, ids: Vec<u64>) -> Result<u32> {
    let org_id = OrgId(org_id);                                     // wire types are `u64` / `Vec<u64>` (Surrogated)
    let ids: Vec<OrderId> = ids.into_iter().map(OrderId).collect();
    let mut archived = 0u32;
    for id in ids {
        let order = orders::load(cx, org_id, id).await?;            // tenant-scoped load: foreign IDs → 404
        let proof = cadre::auth::authorize_in(cx, &org_id, ArchiveOrder, &order).await?;
        orders::archive(proof).await?;                              // consumes the ArchiveOrder proof, own tx
        archived = archived.saturating_add(1);
    }
    Ok(archived)
}
```

Topcoat `0.12.1` native arguments must implement `Surrogated`, so the wire boundary takes `u64` / `Vec<u64>` and converts to `OrgId` / `OrderId` on the first line; the domain keeps typed IDs. Native admission is `Authenticated` only, because `scope live` is global. Tenant authority comes from `cadre::auth::authorize_in(cx, &org_id, action, &record)`, which evaluates `Target::Tenant(org_id)` grants (memoized per K16) and verifies `record.tenant_id() == Some(&org_id)`.

- **Shard, inline path.** The render runs in the enclosing page's `Cx`; the POST wrapper's admission never runs. `authorize_in(…, ViewOrder, …)` inside `order_results` checks membership and `OrdersRead` for the requested `org_id`.
- **Shard, POST path.** Topcoat's browser shard runtime sends `Content-Type: application/json` + `X-Topcoat-Identity` (without `_csrf` / `X-CSRF-Token`; [3-auth.md §3.3](3-auth.md#the-csrf-contract-frozen)), so the wrapper admits `Authenticated` + canonical `Origin` (`public_origin`, exact scheme + host + port; `Sec-Fetch-Site` alone is never a fallback) + `application/json`; the same `authorize_in` line then checks the tenant, so a forged `org_id` gets 404.
- **Procedure.** Topcoat's browser procedure runtime likewise sends `Content-Type: application/json` without `_csrf` / `X-CSRF-Token`, admitted under `Authenticated` + canonical `Origin` (`public_origin`) + `application/json`. Every record is loaded tenant-scoped and passed through `authorize_in(…, ArchiveOrder, …)`, which applies `OrdersArchive` in that tenant and `OrderArchivePolicy`; the mutation consumes the proof. Sensitive mutations requiring an explicit session-bound CSRF token belong on a managed HTTP leaf (like `org.orders.refund`). The org comes from the native's own arguments, not from a scope capture, because natives cannot live under a parameterized scope (C7).

## 8.9 The mutation and the outbox — `src/orders.rs`, `src/jobs.rs`

```rust
// src/orders.rs
use cadre::{auth::Authorized, forms::Validated, jobs::{enqueue_in, EnqueueOptions}, Result};
use crate::{access::*, forms::RefundForm, ids::*, jobs::NotifyRefund, models};

pub async fn issue_refund(
    proof: Authorized<'_, OrderRecord, RefundOrder>,
    input: Validated<RefundForm>,
) -> Result<RefundId> {
    let cx = proof.cx();                                             // provisional accessor
    let org_id = proof.tenant_id().ok_or_else(not_found)?;           // fallible: never `expect`
    let (actor_id, order_id) = (proof.actor_id(), proof.resource_id());
    let mut db = cadre::data::db(cx)?;                               // provisional: request-bound handle
    let mut tx = db.transaction().await?;

    // K13/K15 freshness: re-read authority inside the SAME transaction.
    let grants = cadre::auth::grants_in(&mut tx, cx, actor_id, org_id).await?;  // provisional: Membership row + role map
    if !grants.allows(Perm::BillingRefund) { return Err(not_found()); }        // revoked since admission → hidden
    cadre::auth::recheck_credential(&mut tx, cx, org_id, Perm::BillingRefund).await?; // provisional: bearer scopes ∩ tenant restriction

    // Reload scoped by BOTH IDs the proof captured (never by order_id alone, never trusting a second record).
    let order = load_order_scoped(&mut tx, org_id, order_id).await?;     // SELECT … WHERE org_id = ?1 AND id = ?2; missing → 404
    let refunded = refunded_total(&mut tx, order.id).await?;
    let new_total = refunded.checked_add(input.amount_cents).ok_or_else(over_refund)?;
    if order.status != "paid" || new_total > order.total_cents { return Err(over_refund()); }
    let next_version = order.version.checked_add(1).ok_or_else(over_refund)?;

    // Conditional update on the full authorized target and expected state: exactly one row.
    let changed = toasty::sql::statement(
        "UPDATE orders SET status = ?1, version = ?2 \
         WHERE org_id = ?3 AND id = ?4 AND status = 'paid' AND version = ?5",
    )
    .bind(if new_total == order.total_cents { "refunded" } else { "paid" })
    .bind(next_version)
    .bind(org_id.0 as i64)
    .bind(order.id as i64)
    .bind(order.version)
    .exec(&mut tx)
    .await?;
    if changed != 1 { return Err(over_refund()); }

    let now = cadre::core::now_utc(cx)?;
    let input = input.into_inner();
    let refund = toasty::create!(models::Refund {
        order_id: order.id, org_id: org_id.0, actor_id: actor_id.0,
        amount_cents: input.amount_cents, reason: input.reason, created_at: now,
    })
    .exec(&mut tx)
    .await?;

    // 23h persisted deadline: strictly inside Resend's 24h `Idempotency-Key` retention with 1h margin (K24).
    let deadline = now.checked_add(jiff::SignedDuration::from_hours(23))?;
    let opts = EnqueueOptions::default().with_deadline(deadline);    // provisional: persists `deadline_utc`
    enqueue_in(&mut tx, NotifyRefund { refund_id: RefundId(refund.id) }, opts).await?;
    tx.commit().await?;                                              // job deliverable only after this
    Ok(RefundId(refund.id))
}

fn over_refund() -> cadre::Error {
    cadre::core::Problem::conflict("refund_conflict", "Refund not possible",
        "The order is not refundable for that amount, or it changed concurrently").into()   // 409
}
```

The ledger's contract says `issue_refund` takes the proof and the validated input and nothing else: no second record, no target ID and no caller-chosen policy. The proof carries the actor, tenant and record IDs; the tenant is extracted fallibly (`ok_or_else`), never with `expect`. Inside the transaction the service re-reads the authoritative `Membership` row and its `BillingRefund` grant, and for bearer requests the token's scopes and tenant restriction (K13), so a revocation between admission and write fails closed. Amount and version arithmetic use `checked_add`. The conditional update carries `(org_id, id, status = 'paid', version)` and requires one changed row before the refund row and job are written. Domain failures are `cadre::core::Problem::conflict(...)`, a declared 409 that `ErrorLayer` passes through in HTML and RFC 9457 JSON (only production 500s are redacted, K20). `not_found`, `load_order_scoped`, `refunded_total`, `cadre::core::now_utc`, `grants_in` and `recheck_credential` are application or provisional helpers; the ledger fixes only that the service gets a request-bound handle internally. `toasty::sql::statement(..).bind(..).exec(executor)` returns `Result<u64>`, and it uses the *same* transaction as the surrounding work. Placeholders are SQLite `?1` style.

```rust
// src/jobs.rs
use cadre::{jobs::{Delivery, Job, JobError}, Result};
use topcoat::context::Cx;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct NotifyRefund { pub refund_id: crate::ids::RefundId }

impl Job for NotifyRefund {
    const NAME: &'static str = "backroom.notify_refund";
    const VERSION: u32 = 1;

    async fn run(self, cx: &Cx, delivery: Delivery) -> Result<()> {
        // Fast fail-closed check before loading DB rows; `mail::send_refund_receipt` repeats the
        // authoritative deadline guard immediately at the provider-call boundary (no awaits between
        // check and HTTP dispatch). Returning `JobError::dead_letter` persists `state = dead` via
        // the worker's fenced terminal transition (`id, generation, running, lease_until > now`,
        // requiring no `next_run_at` and no attempt exhaustion).
        if delivery.is_past_deadline(cadre::core::now_utc(cx)?) {          // provisional
            return Err(JobError::dead_letter("idempotency_window_expired").into()); // provisional
        }
        // At-least-once delivery (K24): NEVER commit a local "sent" marker *before* the external send
        // (a crash or network error after marking would suppress all retries forever). Pass a stable
        // provider idempotency key derived from `self.refund_id` to a qualifying receiver/API.
        let idempotency_key = format!("backroom:refund-receipt:{}", self.refund_id);
        crate::mail::send_refund_receipt(cx, self.refund_id, &idempotency_key, delivery).await
    }
}
```

```rust
// src/mail.rs — provider-call boundary contract
use cadre::{jobs::{Delivery, JobError}, Result};
use topcoat::context::Cx;

pub async fn send_refund_receipt(
    cx: &Cx,
    refund_id: crate::ids::RefundId,
    idempotency_key: &str,
    delivery: Delivery,
) -> Result<()> {
    let payload = load_and_render_receipt(cx, refund_id).await?;            // private app helper: DB load + render
    // Final authoritative pre-send guard AT the provider-call boundary (no awaits before send):
    if delivery.is_past_deadline(cadre::core::now_utc(cx)?) {               // provisional
        return Err(JobError::dead_letter("idempotency_window_expired").into());
    }
    provider_send_idempotent(cx, idempotency_key, payload).await            // private app helper: confirmed send may still `ack` after cutoff while lease holds
}
```

If the transaction rolls back, no deliverable job exists (K24). Workers claim only committed rows. Because a local DB marker and an external HTTP/SMTP call cannot share one transaction, Backroom never writes a pre-send local suppression row (which would permanently lose the email on a failure between insert and send). Instead it requires either durable receiver-side deduplication or a provider idempotency key whose retention window strictly bounds automatic retries via a persisted `deadline_utc` with explicit safety margin (23h persisted at enqueue and configured on `JobRegistry` for Resend's 24h `Idempotency-Key` window, enforced at claim, renew, retry, and immediately at the provider-call boundary in `mail::send_refund_receipt`; `now >= deadline_utc` before send persists `state = dead` via claim or the worker's fenced terminal transition without needing `next_run_at`; a confirmed send initiated before `deadline_utc` can still `ack -> done` if the cutoff passes before `ack` while `lease_until > now`; providers without idempotency keys such as raw SMTP cannot guarantee deduplication under crash-before-ack). M3 verifies all three `deadline_utc` paths against `fixtures::idempotent_mailer(&app)`: replay inside `deadline_utc`, fenced `dead` persistence at claim and at the provider-call boundary (`now >= deadline_utc` with zero sends), and `ack -> done` across the cutoff for a confirmed pre-cutoff send.

## 8.10 Views — `src/views.rs`

```rust
use cadre::forms::csrf_field;                                     // frozen helper ([3-auth.md §3.3])
use topcoat::{context::Cx, runtime::link, view::{view, View}};
use crate::{access::OrderRecord, forms::OrderFilter, ids::OrgId, models, routes::App};

pub fn order_detail(cx: &Cx, org_id: OrgId, order: OrderRecord) -> impl View + '_ {   // owned record
    let back = App::org(org_id).orders().index().filter(OrderFilter::default());   // whole-query setter
    let refund = App::org(org_id).orders().refund(order.id);      // path-only handle

    view! {
        link(href: back.href()?, "All orders")
        <h1>(order.reference.as_str())</h1>

        // Route rule preview AND record policy: both must allow (K07).
        if refund.can(cx).await? && cadre::auth::can(cx, crate::access::RefundOrder, &order).await? {
            <form method=(refund.method().as_str()) action=(refund.href()?)>
                (csrf_field(cx)?)                                   // hidden `_csrf`, verified by AuthLayer
                <input name="amount_cents" type="number" min="1" required="">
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

- `refund.can(cx)` evaluates the target leaf's registered `access` expression, target membership, and identity evidence valid for the target guard (K07). `SignedUrl` evaluates as unknown (`false`); credentials from a different guard are unknown and never reused. CSRF, `RateLimit` and body extraction are independent dispatch checks, **not** `.can(cx)` conjuncts, so an eligible admin sees the form and the POST still needs the `_csrf` field. `auth::can` adds the record policy (archived → hidden; only `"paid"` with remaining balance allowed). Dispatch checks everything again on its own.
- `cadre::forms::csrf_field(cx)?` renders `<input type="hidden" name="_csrf" value="…">` with the session-bound token. URL-encoded forms may use the field; `multipart` / `raw` bodies must send `X-CSRF-Token` so streaming bodies are not buffered.
- `href()` returns an encoded `RouteUrl` for Topcoat's `link` and attributes. `method().as_str()` gives the form method. Native HTML forms only submit GET or POST.
- `signed(cx, ttl)` uses the configured audience and origin. It is a safe read link (K27), and replay stays possible until expiry.
- Active navigation uses `App::org(org_id).orders().index().is_current(cx)`, an O(1) `RouteId` comparison (K08).
- `view!` bodies here show structure. Exact Topcoat control-flow spelling follows Topcoat 0.12.1.

The remaining views and the layouts the tree names. Every input is owned; layouts match Topcoat 0.12.1's `LayoutRenderFn = for<'a> fn(&'a Cx, Slot<'a>) -> BoxView<'a>` (boxing spelling follows Topcoat):

```rust
pub fn receipt(cx: &Cx, order: OrderRecord) -> impl View + '_ {
    view! { <h1>"Receipt " (order.reference.as_str())</h1> <p>(order.total_cents) " cents"</p> }
}

pub fn orders_table(cx: &Cx, org_id: OrgId, filter: OrderFilter, page: toasty::stmt::Page<models::Order>)
    -> impl View + '_
{
    view! {
        <table> for o in page.items.iter() {
            <tr><td>link(href: App::org(org_id).orders().show(crate::ids::OrderId(o.id)).href()?, o.reference.as_str())</td>
                <td>(o.status.as_str())</td></tr>
        } </table>
        if page.has_next() {
            if let Some(cursor) = page.next_cursor.as_ref() {
                let binding = filter.cursor_binding(org_id);
                let token = cadre::data::CursorCodec::from_cx(cx)?.encode(&binding, cursor)?;
                link(href: App::org(org_id).orders().index().filter(filter.with_cursor(token)).href()?, "Next")
            }
        }
    }
}

pub fn home(cx: &Cx) -> impl View + '_ { view! { <h1>"Backroom"</h1> link(href: App::site().login().form().href()?, "Log in") } }
pub fn dashboard(cx: &Cx, org_id: OrgId) -> impl View + '_ { view! { link(href: App::org(org_id).orders().index().filter(OrderFilter::default()).href()?, "Orders") } }
pub fn members(cx: &Cx, org_id: OrgId, rows: Vec<models::Membership>) -> impl View + '_ { view! { <ul> for m in rows.iter() { <li>(m.role.as_str())</li> } </ul> } }
pub fn search_hits(cx: &Cx, org_id: OrgId, hits: Vec<OrderRecord>) -> impl View + '_ { view! { <ul> for h in hits.iter() { <li>(h.reference.as_str())</li> } </ul> } }

pub fn login_form(cx: &Cx) -> impl View + '_ {
    let submit = App::site().login().submit();
    let old_email = cadre::forms::old(cx, "email").unwrap_or_default();   // provisional helper; K18 allowlisted field
    view! {
        <form method=(submit.method().as_str()) action=(submit.href()?)>
            (csrf_field(cx)?)                                             // pre-auth guest CSRF cookie + field (§3.3)
            <input name="email" type="email" value=(old_email) required=""> // `#[cadre(flash)]`: old input refilled
            <input name="password" type="password" required="">           // `#[cadre(sensitive)]`: never refilled
            <button type="submit">"Log in"</button>
        </form>
    }
}

pub mod layouts {
    use super::*;
    use topcoat::{router::Slot, view::{BoxView, ViewExt}};                // Topcoat 0.12.1 public paths

    /// The shared HTML document; `shell` and `bare` both render inside it.
    pub fn root<'a>(cx: &'a Cx, title: &'static str, body: impl View + 'a) -> impl View + 'a {
        view! { <html><head><title>(title)</title></head><body>(body)</body></html> }
    }
    pub fn shell<'a>(cx: &'a Cx, slot: Slot<'a>) -> BoxView<'a> {
        let logout = App::site().logout();
        let signed_in = cadre::auth::try_user::<crate::access::Actor>(cx).is_some();
        root(cx, "Backroom", view! {
            <nav>
                if signed_in {
                    <form method="post" action=(logout.href()?)>(csrf_field(cx)?)<button>"Log out"</button></form>
                }
            </nav>
            (slot)
        }).boxed()
    }
    pub fn org_nav<'a>(cx: &'a Cx, slot: Slot<'a>) -> BoxView<'a> { view! { <aside>"Orders"</aside> (slot) }.boxed() }
    pub fn bare<'a>(cx: &'a Cx, slot: Slot<'a>) -> BoxView<'a> { root(cx, "Backroom admin", view! { (slot) }).boxed() }
}
```

`OrderFilter::with_cursor` copies the filter with the sealed cursor token produced by `CursorCodec::from_cx(cx)?.encode(...)`. The logout control in `shell` is gated behind `try_user::<Actor>(cx).is_some()`, so guest pages (`GET /`, `GET /login`) never render it; when signed in, it is a `POST` with `_csrf`.

## 8.11 Wiring — `src/main.rs`

```rust
use std::sync::Arc;
use cadre::{app::AppServices, auth::AuthStore, core::Clock, limit::GovernorLimiter};
use crate::{access::*, routes::App};

#[tokio::main]
async fn main() -> cadre::Result<()> {
    let db = toasty::Db::builder()
        .models(cadre::data::with_framework_models(toasty::models!(crate::*)))   // provisional: adds session/token/outbox models
        .connect(&std::env::var("DATABASE_URL")?)
        .await?;

    let store: Arc<dyn AuthStore<Actor>> = Arc::new(backroom_store(db.clone()));   // three reads: session, bearer, grants
    let clock: Arc<dyn Clock> = Arc::new(cadre::core::SystemClock);              // provisional name
    let cfg = cadre::config::load()?;                                            // provisional: figment-backed

    let services = AppServices::new(store, clock.clone())
        .with_signing(cfg.signing_keys()?, cfg.public_origin()?, "backroom")     // provisional: kid-keyed keys, origin, audience (K27)
        .with_flash_key(cfg.flash_key()?)                                        // provisional: AEAD key for flash nonce cookie (K18/K19)
        .with_limiter(GovernorLimiter::local(clock.clone()))                     // provisional: deterministic local governor over Clock::monotonic
        .with_error_mapper(cadre::core::Problem::default_mapper())               // provisional: 4xx pass through, prod 500 redacted (K20)
        .with(cadre::auth::CredentialIssuer::<Actor>::toasty(db.clone()))        // provisional: session start/rotate/stop persistence
        .with(cadre::data::CursorCodec::new(cfg.cursor_key()?))                  // provisional: opaque cursor sealing
        .with(cadre::jobs::JobRegistry::new().register::<crate::jobs::NotifyRefund>( // provisional: 23h max-age inside Resend's 24h key retention
            cadre::jobs::JobConfig::default().with_max_age(jiff::SignedDuration::from_hours(23)),
        ))
        .with(db)
        .with(OrderPolicy)
        .with(OrderViewPolicy)
        .with(OrderArchivePolicy);
    // CSRF needs no extra service: `AuthLayer` derives the token from the session row (guard session).

    let router = cadre::App::builder(App::router_builder()?, services).build()?;
    cadre::app::serve(router).await                                               // provisional: or host `router.handle` directly
}
```

The one production construction expression is `cadre::App::builder(App::router_builder()?, services).build()?`.

- `App::router_builder() -> Result<topcoat::router::RouterBuilder>` preflights native marker paths, IDs and methods (C5 opaque identities). It returns `Err` on a conflict.
- `build()` installs the managed layers. In **registration order** (Topcoat reverses each tier at execution; see [seams.md](seams.md)): `LimitLayer`, `AuthLayer`, `FlashLayer`, native `CookieLayer`, `TraceLayer`, `ErrorLayer`, `RuntimeLayer`. It also installs the generated `ManagedAdmissionLayer` on the reserved `/(cadre_managed)` group (K01).
- `build()` returns a `topcoat::router::Router`.

Policies are services, so `authorize` finds the configured policy by type. A missing one is a startup or request error, never an allow.

## 8.12 Tests — `src/tests.rs`

```rust
use cadre::{app::AppServices, auth::CredentialIssuer, core::Secret, testkit::{TestApp, TestClock}, Result};
use crate::{access::*, ids::*, routes::App};

/// Deferred factory: `TestApp::new` creates ONE isolated SQLite `Db` and ONE `TestClock`, then calls this
/// closure with exactly those, so the auth store, limiter, fixtures and transactional rechecks share them.
async fn app() -> Result<TestApp<Actor>> {
    TestApp::new(App::router_builder()?, toasty::models!(crate::*), |db, clock: std::sync::Arc<TestClock>| {
        let store = std::sync::Arc::new(crate::backroom_store(db.clone()));          // same Db
        Ok(AppServices::new(store.clone(), clock.clone())
            .with_signing(fixtures::signing_keys(), "https://backroom.test", "backroom")
            .with_flash_key(fixtures::flash_key())
            .with_limiter(cadre::limit::GovernorLimiter::local(clock.clone()))       // TestClock-driven
            .with_error_mapper(cadre::core::Problem::default_mapper())               // same 4xx/500 contract as prod
            .with(CredentialIssuer::<Actor>::toasty(db.clone()))                      // acting_as writes real rows here
            .with(cadre::data::CursorCodec::new(fixtures::cursor_key()))              // opaque cursor sealing
            .with(cadre::jobs::JobRegistry::new().register::<crate::jobs::NotifyRefund>(
                cadre::jobs::JobConfig::default().with_max_age(jiff::SignedDuration::from_hours(23)),
            ))
            .with(db)
            .with(OrderPolicy).with(OrderViewPolicy).with(OrderArchivePolicy))
    }).await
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
        runtime::{Arguments, Surrogated},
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
    assert_eq!(fixtures::order_status(&app, order).await?, "paid");

    // 2. Cross-tenant native POST is hidden (404) via `authorize_in` with zero mutations.
    let cross_body = serde_json::to_vec(&Arguments((other_org.0, vec![foreign_order.0]).into_surrogate()))?;
    let cross_req = http::Request::post(App::live().archive_orders().href()?.as_str())
        .header("host", "backroom.test")
        .header("origin", "https://backroom.test")
        .header("content-type", "application/json")
        .body(topcoat::router::Body::from(cross_body))?;
    assert_eq!(client.send(cross_req).await.status(), 404);
    assert_eq!(fixtures::order_status(&app, foreign_order).await?, "paid");

    // 3. Valid procedure browser POST: Topcoat `Arguments<Surrogate>` + matching `Host` & exact `Origin` (no `_csrf`).
    let ok_proc = http::Request::post(App::live().archive_orders().href()?.as_str())
        .header("host", "backroom.test")
        .header("origin", "https://backroom.test")
        .header("content-type", "application/json")
        .body(topcoat::router::Body::from(proc_body))?;
    assert_eq!(client.send(ok_proc).await.status(), 200);
    assert_eq!(fixtures::order_status(&app, order).await?, "archived");

    // 4. Valid shard browser POST: `ShardRequest` surrogate payload + valid wire `Identity` header + exact origin.
    let shard_body = serde_json::to_vec(&serde_json::json!({
        "args": Arguments((org.0, String::from("INV")).into_surrogate()),
        "signals": {}
    }))?;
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
    let res = app.guest().call(App::api().tenant_orgs(OrgId(1)).orders().filter(Default::default()).request()).await?;
    assert_eq!(res.status(), 401);
    Ok(())
}

#[tokio::test]
async fn session_cookie_is_not_bearer_fallback() -> Result<()> {
    let app = app().await?;
    let (org, admin, _) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    let session = app.acting_as(&admin).await?;                       // holds ONLY a session cookie
    let res = session.call(App::api().tenant_orgs(org).orders().filter(Default::default()).request()).await?;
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
    assert_eq!(res.status(), 403);                  // admitted, then OrderPolicy::decide → Deny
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
    let foreign = fixtures::order_record(&app, order_b).await?;
    let cx = app.request_cx(&admin_a, App::org(org_a).orders().show(order_b)).await?;   // provisional fixture
    let err = cadre::auth::authorize(&cx, ViewOrder, &foreign).await.unwrap_err();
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
        .call(App::api().tenant_orgs(other_org).orders().filter(Default::default()).request()).await?;
    assert_eq!(res.status(), 404);                                    // ∩ tenant restriction → hidden
    Ok(())
}

#[tokio::test]
async fn refund_rechecks_authority_and_version_in_tx() -> Result<()> {
    // 1. Revocation between admission and the write fails closed inside the transaction.
    let app_a = app().await?;
    let (org_a, admin_a, order_a) = fixtures::org_with_paid_order(&app_a, Role::Admin).await?;
    fixtures::before_refund_tx(&app_a, |db| fixtures::revoke_membership(db, &admin_a, org_a)).await;
    let res = app_a.acting_as(&admin_a).await?
        .call(App::org(org_a).orders().refund(order_a).with_body(refund_form())).await?;
    assert_eq!(res.status(), 404);                                    // fresh grants read inside tx
    assert_eq!(fixtures::refund_rows(&app_a, order_a).await?, 0);
    assert_eq!(fixtures::pending_jobs(&app_a, "backroom.notify_refund").await?, 0);

    // 2. Concurrent version bump inside the active `&mut Transaction` *after* the reload
    //    (in-memory SQLite caps the pool at 1 connection, so mutating via `&mut tx` avoids deadlock
    //    and makes the conditional UPDATE match 0 rows → 409; rollback restores the original version).
    let app_b = app().await?;                                         // fresh isolated app & quota bucket
    let (org_b, admin_b, order_b) = fixtures::org_with_paid_order(&app_b, Role::Admin).await?;
    fixtures::after_refund_load_before_update(&app_b, |tx| fixtures::bump_version_in(tx, order_b)).await;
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
    let app = app().await?.with_profile(cadre::app::Profile::Production);   // provisional
    let (org, admin, order) = fixtures::org_with_paid_order(&app, Role::Admin).await?;
    // 1. Concrete Topcoat `ServiceUnavailableError` preserves 503 + Retry-After (K20).
    fixtures::inject_service_unavailable(&app, std::time::Duration::from_secs(30)).await;
    let res_503 = app.acting_as(&admin).await?
        .call(App::org(org).orders().show(order).request()).await?;
    assert_eq!(res_503.status(), 503);
    assert_eq!(res_503.header("retry-after"), Some("30"));
    fixtures::clear_service_unavailable(&app).await;
    // 2. Unexpected store error in production yields a redacted 500 with no internals.
    fixtures::break_refunds_table(&app).await?;
    let res = app.acting_as(&admin).await?
        .call(App::org(org).orders().refund(order).with_body(refund_form())).await?;
    assert_eq!(res.status(), 500);
    let body = res.text()?;
    assert!(!body.contains("refunds") && !body.contains("SQLITE"));   // no internals (K20)
    Ok(())
}

#[tokio::test]
async fn sixth_login_attempt_is_429() -> Result<()> {
    let app = app().await?;
    app.clock().freeze();                                             // fixed monotonic time: no refill
    let guest = app.guest();
    assert_eq!(guest.call(App::site().login().form().request()).await?.status(), 200);  // pre-auth guest CSRF cookie
    for _ in 0..5 {                                                   // burst = 5: all five reach the handler
        let res = guest.call(App::site().login().submit().with_body(fixtures::bad_login())).await?;
        assert_eq!(res.status(), 422);                                // login failure, not 429
    }
    let res = guest.call(App::site().login().submit().with_body(fixtures::bad_login())).await?;
    assert_eq!(res.status(), 429);
    let retry: u64 = res.header("retry-after").expect("Retry-After").parse().expect("numeric seconds");
    assert!(retry >= 1);                                              // ceiling seconds until next token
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
    assert_eq!(res.status(), 409);                                    // Problem::conflict, not garde
    assert_eq!(fixtures::pending_jobs(&app, "backroom.notify_refund").await?, 0);
    assert_eq!(fixtures::refund_rows(&app, order).await?, 0);
    Ok(())
}
```

`wrong_action_proof_fails_compile` (K15) is a `trybuild` compile-fail case, not a `#[tokio::test]`:

```rust
// tests/ui/wrong_action_proof.rs — expected: E0308 mismatched types
async fn bad(cx: &Cx, order: &OrderRecord, input: Validated<RefundForm>) -> cadre::Result<()> {
    let proof = cadre::auth::authorize(cx, ViewOrder, order).await?;   // Authorized<'_, OrderRecord, ViewOrder>
    backroom::orders::issue_refund(proof, input).await?;               // wants Authorized<'_, OrderRecord, RefundOrder>
    Ok(())
}
```

| Case | Proves |
|---|---|
| happy | Session credential, auto-attached CSRF, admission, `Validated<T>`, proof, transaction and outbox enqueue run end to end through the real router |
| refund control & CSRF | Eligible admin sees refund form + `_csrf` on GET (K07); `.without_csrf()` and raw `send` with forged `_csrf` get 403; no refund row |
| native JSON origin | Topcoat procedure (`Arguments<Surrogate>`) and shard (`ShardRequest` + valid `Identity` header) browser POSTs pass with canonical `Origin` + `Host` + `application/json`; missing `Origin` (bare or with `Sec-Fetch-Site: same-origin`), wrong scheme, wrong port, foreign `Origin` (both pre-layer and reaching `AuthLayer`), and non-JSON get 403; cross-tenant gets 404 — all with zero unintended mutations |
| 401 | An absent credential on a bearer leaf is unauthenticated |
| session-cookie-only on bearer | A valid session cookie is never a bearer fallback (K10, K16) |
| 403 admission | Route permission (`BillingRefund`) denies `Staff` |
| 403 policy | An admitted admin is denied by `OrderPolicy::decide` on a refunded order |
| 404 Hide | Cross-tenant substitution is hidden both via the route and at the record check (K15) |
| 422 | Decoded-but-invalid JSON returns `application/problem+json` with per-field `errors` (K17) |
| bearer narrowing | Effective set = target grants ∩ token scopes ∩ token tenant restriction (K13) |
| tx freshness | Revocation after admission and a version bump inside `&mut Transaction` after reload both fail inside the transaction with 0 refund/outbox rows (K13, K15) |
| open redirect & guest CSRF | Explicit HTTPS `GET`/`POST` round-trip parses `__Host-cadre_guest_csrf` by name (`Secure`, `HttpOnly`, `SameSite=Lax`, exact `Path=/`, no `Domain`), form-encodes `_csrf`, and falls back an external `next` to `/` (K14) |
| sensitive & consume-once flash | `#[cadre(sensitive)]` is never stored or re-rendered; explicit HTTPS invalid POST pinned to the captured guest cookie emits `__Host-cadre_flash`, and replaying both cookies across two concurrent reads discloses `#[cadre(flash)]` email at most once (K18) |
| prod 500 & 503 | Concrete Topcoat `ServiceUnavailableError` preserves 503 + `Retry-After`; production 500s carry no internals (K20); 4xx `Problem`s pass through |
| 429 | With time frozen and `burst(5)`, five attempts reach the handler and the sixth gets 429 with numeric `Retry-After` |
| outbox rollback | Outer rollback of the business transaction leaves no deliverable job (K24) |
| 409 domain | `Problem::conflict` under the transaction; no job and no refund row |
| wrong action (`trybuild`) | A `ViewOrder` proof cannot feed `issue_refund` (K15) |

Fixtures (`fixtures::*`, `app.request_cx`, `before_refund_tx`, `after_refund_load_before_update`, `with_profile`, `TestResponse::{text, json}`) are provisional test helpers; every one reads and writes the `TestApp`'s single `Db` and `TestClock`. K08 (`is_current`), K11–K12 (credential hashing), K16 (memoization) and K19 (cookie staging) are covered by the named M2 batteries in [6.4](6-contracts.md#64-milestones-m0m4).

`TestApp::new(routes, models, |db, clock| -> Result<AppServices<U>>)` creates one isolated SQLite database. It registers the supplied and framework models, calls `push_schema`, installs `TestClock`, calls the deferred factory with that exact `Db` and `TestClock`, and goes through the same managed build path as production. `acting_as` issues a real credential through the registered `CredentialIssuer<U>` into that `Db`, and `call` serializes through the router, auto-attaching CSRF evidence for session clients (`.without_csrf()` opts out). Use `send` with a raw `topcoat::router::request::Request` for malformed bodies. These tests do not prove production migrations, PostgreSQL behavior or distributed limits (M4).

## 8.13 `app routes`

`App::describe(&router)` reads the materialized registrations. The CLI prints the `RouteDescriptor` fields `name`, `method`, `public_path`, `format`, `access_label` and `limit_label`. A sample of the **intended** output (not produced by any binary yet):

```text
$ backroom routes
NAME                       METHOD  PATH                                    FORMAT  ACCESS                                   LIMIT
site.home                  GET     /                                       html    public                                   -
site.healthz               GET     /healthz                                html    public                                   -
site.login.form            GET     /login                                  html    guest-only                               -
site.login.submit          POST    /login                                  html    guest-only                               5/min b5 ip
site.logout                POST    /logout                                 html    authenticated                            -
receipts.show              GET     /receipts/{order_id}                    html    signed-url                               -
org.dashboard              GET     /orgs/{org_id}                          html    tenant ∧ authenticated                   -
org.orders.index           GET     /orgs/{org_id}/orders                   html    tenant ∧ perm(OrdersRead)                -
org.orders.show            GET     /orgs/{org_id}/orders/{order_id}        html    tenant ∧ perm(OrdersRead)                -
org.orders.refund          POST    /orgs/{org_id}/orders/{order_id}/refund html    tenant ∧ perm(OrdersRead) ∧ perm(BillingRefund) 30/min user|ip
org.admin.members          GET     /orgs/{org_id}/admin/members            html    tenant ∧ role(Admin) ∧ recent-auth(15m)         -
live.order_results         POST    /_topcoat/runtime/shards/<hash>         html    authenticated                                   -
live.archive_orders        POST    /_topcoat/runtime/procedures/<hash>     html    authenticated                                   30/min user|ip
api.tenant_orgs.orders     GET     /api/v1/orgs/{org_id}/orders            json    tenant ∧ perm(OrdersRead)                       120/min token+ip
api.tenant_orgs.refund     POST    /api/v1/orgs/{org_id}/orders/{order_id}/refunds json tenant ∧ perm(BillingRefund)              120/min token+ip
```

Labels are for display only and carry no security or schema meaning. `HEAD` aliases each `GET` route automatically unless an explicit `HEAD` leaf exists; that aliasing and the runtime transport endpoints are documented separately (K09).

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
| Modular routing | Split handlers/policies/views into modules or crates. Route-tree composition (`subrouter!`/`mount`) is a **Phase 2+ deferral**, not Day 1 syntax | — |
