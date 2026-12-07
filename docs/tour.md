# Cadre in ten minutes

*Cadre design · read this first · [index](../README.md) · why: [1. Why](1-why.md) · verified seams: [Seams](seams.md)*

Code first, one idea at a time.

---

## 1. Your app is a tree. Write it as one.

```rust
use cadre::{
    auth::{Access, Authenticated, BearerToken, Public},
    body::{form, json},
    format::Json,
    limit::RateLimit,
    router,
};
use topcoat::cookie::CookieLayer;

router! {
    pub router App {
        layer CookieLayer::new();
        layer cadre::trace::TraceLayer;
        layout ui::root;

        part pagination(page?: u32, per_page?: u32) {
            query { page; per_page; }
        }

        scope public {
            access Public;

            PAGE home() "/" => pages::home;
            PAGE login(next?: String) "/login" => auth::login_page {
                query { next; }
            }
            POST sign_in(input: LoginForm) "/login" => auth::sign_in {
                body form(input);
                limit RateLimit::per_min(10);
            }
        }

        scope admin {
            access Authenticated;
            layout ui::admin_shell;

            PAGE dashboard() "/dashboard" => admin::dashboard;

            scope orders {
                path "/orders";

                PAGE index(status?: OrderStatus, ..pagination) "/" => orders::index {
                    query { status; }
                }
                PAGE show(id: u64) "/{id}" => orders::show;
                POST refund(id: u64, input: RefundForm) "/{id}/refund" => orders::refund {
                    access Perm::BillingRefund;
                    body form(input);
                }

                shard     orders::search_results;
                procedure orders::bulk_archive { access Perm::OrdersWrite; }
            }
        }

        scope api {
            path "/api/v1";
            format Json;
            access BearerToken;
            limit RateLimit::per_min(120);

            GET  list_orders(status?: OrderStatus, ..pagination) "/orders" -> Page<OrderDto> => api::orders::list {
                query { status; }
            }
            POST create_order(input: CreateOrder) "/orders" -> OrderDto => api::orders::create {
                access Perm::OrdersWrite;
                body json(input);
            }
        }
    }
}
```

Read only the scopes and route lines. That is the whole application—pages, APIs, shards, procedures, layouts, layers, permissions, and rate limits—in one place.

- **Shared downward:** `scope admin` sets `access Authenticated` and `layout ui::admin_shell` once; every route underneath inherits them.
- **Shared sideways:** `part pagination(...)` bundles reusable inputs and wire placement; `..pagination` expands them onto any route.
- **Fail-closed:** Leaving out `access` on a route, shard, or procedure with no inherited `access` is a **compile error**.
- **Plain Rust underneath:** `CookieLayer`, `Authenticated`, `Perm::BillingRefund`, `RateLimit`, `form`, `json`, and `orders::show` are ordinary Rust items. The macro owns the tree and nothing else.

---

## 2. Handlers stay plain Rust functions

No `#[page("/...")]`, no `#[route(POST "/...")]`, no `#[query_params]`. Your handlers only receive `cx: &Cx` and the typed inputs declared in `router!`:

```rust
use cadre::data::Page;
use topcoat::{Result, context::Cx, view::{View, view}};

pub async fn index(
    cx: &Cx,
    status: Option<OrderStatus>,
    page: Option<u32>,
    per_page: Option<u32>,
) -> Result<impl View> {
    let orders: Page<Order> = Order::list_filtered(cx, status, page, per_page).await?;
    Ok(view! {
        orders_table(orders: &orders)
    })
}
```

If you rename `/orders` to `/sales/orders` or change `id: u64` to `id: OrderId`, you edit **one line** in `router!`. Every handler signature, link, form action, and test updates—or fails to compile until it does.

---

## 3. One tree, three outputs

From `router! { pub router App { ... } }`, Cadre generates three coordinated APIs:

### A. Backend Router (Topcoat manual `Router`)

```rust
let router: topcoat::router::Router = App::router();
```

Compiles straight to Topcoat's manual `Router::builder()`—never `.discover()`. Same-scope layers execute top-to-bottom as written, and `RuntimeLayer` is installed automatically by `cadre::App`.

### B. Frontend Handles (URLs, forms, active nav & UI permission checks)

Every scope and leaf generates a typed handle you call directly inside Topcoat `view!` and `runtime::link`:

```rust
use topcoat::{runtime::link, view::{class, view}};

let orders_url = App::admin().orders().index().status(OrderStatus::Open).page(2);
let active = orders_url.is_current(cx); // O(1) RouteId check

view! {
    link(
        href: orders_url,
        attrs: attributes! { class=(class!("nav-link", "active" if active)) },
        "Open orders"
    )
}
```

And **front-side permission checks** run the exact same rule the backend enforces:

```rust
let refund = App::admin().orders().refund(order.id);

if refund.can(cx).await? {
    view! {
        <form method=(refund.method()) action=(refund.href())>
            <input name="reason" required="">
            <button type="submit">"Refund"</button>
        </form>
    }
}
```

No duplicated role checks in templates. Change `access Perm::BillingRefund` in `router!`, and both the button visibility and the `POST` guard update together.

### C. Route Utilities (`App::describe()`)

```rust
// CLI: `cargo run -- routes`
// Prints: METHOD | PATH | KIND | ACCESS | LIMIT | FORMAT
for entry in App::describe() {
    println!("{:<6} {:<24} {:?} {:?}", entry.method, entry.path, entry.kind, entry.access);
}
```

The same manifest feeds startup audits, automatic OpenAPI 3.1 generation (no repeated `Operation::new()` boilerplate), sitemaps, and typed `TestApp` calls.

---

## 4. Shards and procedures stay inside the tree

In raw Topcoat, `#[shard]` and `#[procedure]` register `POST` endpoints that bypass page/layout guards. In Cadre, `.discover()` is never called:

```rust
scope orders {
    path "/orders";
    access Authenticated;

    shard     orders::search_results;
    procedure orders::bulk_archive { access Perm::OrdersWrite; }
}
```

Cadre wraps each shard/procedure in a `ScopedRoute` that prepends Topcoat's virtual group segments (`/(admin)/(orders)/_topcoat/runtime/shards/...`):
- The served URL matches the URL Topcoat baked into the browser JS (zero breakage).
- Every layer on `admin` and `orders` wraps the `POST` endpoint automatically.
- `AuthLayer` enforces `Authenticated` / `Perm::OrdersWrite` before the shard or procedure body runs.

---

## 5. Resource policies and compile-time capability proofs

Route-level `access` checks who may call an endpoint. For record-level ownership or domain rules, implement `Policy<R>`:

```rust
use cadre::auth::{Auth, Policy, authorize, can};

pub enum OrderAction { View, Refund }

pub struct OrderPolicy;

impl Policy<Order> for OrderPolicy {
    type Action = OrderAction;

    fn allows(&self, actor: &User, action: OrderAction, order: &Order) -> bool {
        match action {
            OrderAction::View => actor.is_admin() || order.customer_id == actor.id,
            OrderAction::Refund => actor.has_perm(Perm::BillingRefund) && order.is_refundable(),
        }
    }
}
```

Inside a handler or domain function, `authorize` returns an **unforgeable proof token** (`Authorized<Order, OrderAction>`), so sensitive service methods require proof in their Rust signature:

```rust
pub async fn refund(cx: &Cx, id: u64, input: Validated<RefundForm>) -> Result<SeeOther> {
    let order = Order::get_by_id(&mut db(cx), &id).await.ok_or_not_found()?;
    let proof = authorize(cx, &OrderPolicy, OrderAction::Refund, &order).await?;

    billing::issue_refund(cx, &proof, &order, &input.reason).await?;
    flash(cx, Toast::success("Refund issued"))?;
    Ok(see_other(App::admin().orders().show(id).resolve(cx)))
}
```

And in `view!`: `if can(cx, &OrderPolicy, OrderAction::Refund, &order).await? { ... }`.

---

## 6. Forms, `garde` validation, flash & honest Toasty models

Cadre keeps **untrusted HTTP inputs** and **Toasty DB models** strictly separate ([1. Why §1.3](1-why.md#13-validation-newtypes-and-the-database-boundary)):

```rust
use garde::Validate;
use serde::Deserialize;

// 1. Untrusted HTTP input: raw types + garde -> collects ALL field errors, keeps old input.
#[derive(Debug, Deserialize, Validate)]
pub struct SignupForm {
    #[garde(email)]
    pub email: String,
    #[garde(length(min = 12))]
    pub password: String,
    #[garde(matches(password))]
    pub password_confirm: String,
}

// 2. Toasty DB model: honest structural types -> fast reads, never crashes on legacy rows.
#[derive(Debug, toasty::Model)]
pub struct User {
    #[key]
    #[auto]
    pub id: u64,
    #[unique]
    pub email: String,
    pub password_hash: String,
}
```

When `body form(input)` fails validation on a browser route:
- `cadre-forms` flashes the structured field errors + old input (excluding `#[sensitive]` fields like passwords!) into a signed cookie (`topcoat::cookie::cookie_store`) and redirects back (`303 See Other`).
- On `scope api { format Json; }`, the exact same `garde::Report` renders as an **RFC 9457 Problem Details** `422 Unprocessable Entity` JSON response automatically.
- At true security/protocol sinks (e.g. sending mail), parse once into a real validated type (`topcoat::mail::Mailbox::new(&user.email)?`).

---

## 7. Full-stack tests in milliseconds, zero Docker

Like Concord's `concord::fake`, `cadre::testkit` runs your real router, real layers, real Toasty schema (in-memory SQLite), and real mail templates—with zero network and zero Docker:

```rust
use cadre::testkit::TestApp;

#[tokio::test]
async fn non_billing_user_cannot_refund_order() {
    let app = TestApp::new(App::router())
        .with_sqlite_memory(toasty::models!(crate::*))
        .await;

    let user = app.factory(UserFactory::member()).create().await;
    let order = app.factory(OrderFactory::paid(&user)).create().await;

    let res = app
        .acting_as(&user)
        .call(App::admin().orders().refund(order.id, RefundForm { reason: "oops".into() }))
        .await;

    assert_eq!(res.status(), 403);
    assert!(app.mailbox().is_empty());
}
```

---

## 8. Batteries & one binary (`cadre::App`)

Opt-in crates wire battle-tested Rust engines into Topcoat's `Cx` and graceful shutdown:

```rust
#[tokio::main]
async fn main() -> cadre::Result<()> {
    cadre::App::from_env()?
        .db(db::connect().await?, db::MIGRATIONS)
        .auth::<User>(cadre::auth::ToastySessions)
        .storage(cadre::storage::from_config()?)   // Apache OpenDAL (local / S3 / R2 / GCS)
        .cache(cadre::cache::moka_default())       // moka or Redis (fred)
        .jobs(jobs::registry())                    // background worker + cron
        .router(App::router())
        .run_cli()                                 // `serve`, `migrate`, `seed`, `worker`, `routes`
        .await
}
```

---

## 9. When it does not fit (Doors down)

Every layer steps cleanly down to plain Topcoat, Toasty, or Rust—never a fork:

| You need | You write |
|---|---|
| Custom Topcoat middleware / Tower service | `layer MyLayer;` or `layer TowerLayer::new(...)` directly in `router!` |
| Hand-crafted Topcoat `RouterBuilder` tweaks | `App::router_builder().trusted_proxies(...).build()` |
| Custom session / token storage (Redis, JWT) | Implement `cadre::auth::AuthStore` |
| Direct Toasty queries & transactions | `let mut db = cadre::db(cx);` — it is plain `toasty::Db` |
| Direct OpenDAL / Moka / Governor access | `cadre::storage::operator(cx)` / `context::<T>(cx)` |
| Escape validation on one raw endpoint | `body raw(body);` (hands you `topcoat::router::Body`) |
| Skip `cadre::App` CLI and host on Cloudflare Workers | Call `App::router().handle(req)` directly |
