# Cadre in ten minutes

*Cadre design · tour · [index](../README.md) · next: [1. Why](1-why.md)*

This tour is code first and introduces one idea per section. Every snippet is **normative design**: Cadre has no implementation yet. The identifiers match the Canonical Specification Ledger and the chapters it links to. The complete, self-contained version of this code is [8. Reference App: Backroom](8-reference-app.md).

Pins: stable Rust 1.99, Edition 2024, `topcoat = "=0.12.1"`, `toasty = "=0.11.0"`.

---

## 1. Your app is one tree

```rust
use cadre::{auth::AccessRule, limit::{LimitKey, RateLimit}, router};

router! {
    pub router App {
        principal Actor;

        scope site {
            guard session;
            access AccessRule::Public;
            layout layouts::shell;

            PAGE home() "/" => pages::home;
        }

        scope org(org_id: OrgId) {
            path "/orgs/{org_id}";
            tenant org_id;
            guard session;
            access AccessRule::Authenticated;
            layout layouts::shell;

            scope orders {
                path "/orders";
                access AccessRule::Perm(Perm::OrdersRead);

                PAGE index(filter: OrderFilter) "/" => pages::orders_index { query(filter); }
                PAGE show(order_id: OrderId) "/{order_id}" => pages::order_show;

                POST refund(order_id: OrderId, input: RefundForm) "/{order_id}/refund" => pages::refund {
                    body form(input);
                    on_invalid App::org(org_id).orders().show(order_id);
                    access AccessRule::Perm(Perm::BillingRefund);
                    limit RateLimit::per_min(WRITES_PER_MIN).by(LimitKey::UserOrIp);
                }
            }
        }
    }
}
```

- `principal Actor;` appears once, at the root, and binds the tree's `U: Principal`.
- `scope org(org_id: OrgId)` is a **parameterized scope**. The capture is declared once, appears once in the handle chain (`App::org(org_id)`), and once in each handler's arguments.
- `tenant org_id;` binds the target tenant. It requires authenticated membership *apart from* `access`, so no `override access` can erase it.
- Child `access` **conjoins** with the parent's. `refund` needs membership ∧ `Authenticated` ∧ `Perm(OrdersRead)` ∧ `Perm(BillingRefund)`.
- **Guards are explicit**: `guard session;`, `guard bearer;` or `guard none;`. The format never picks a guard.
- A leaf with no effective `access` does not compile (C1).

There is one tree on Day 1. `subrouter!` and `mount` are deferred to Phase 2+ (T2). The full grammar and the inheritance table are in [2-dsl.md](2-dsl.md); compile-time diagnostics are in [2b-diagnostics.md](2b-diagnostics.md).

## 2. Handlers are plain functions

```rust
pub async fn order_show(cx: &Cx, org_id: OrgId, order_id: OrderId) -> Result<impl View> {
    let order = orders::load(cx, org_id, order_id).await?;
    let proof = authorize(cx, ViewOrder, &order).await?; // borrows `&order`
    drop(proof);                                          // read-only proof: end the borrow
    Ok(views::order_detail(cx, org_id, order))           // move the owned `OrderRecord` into the view
}
```

`views::order_detail(cx: &Cx, org_id: OrgId, order: OrderRecord) -> impl View + '_` takes the record **by value**. The returned view renders lazily after the handler returns, so it must not borrow a handler local (that would be `E0515`).

The arguments are `&Cx`, then the scope captures from outer to inner, then the leaf inputs in declaration order (T1). A `PAGE` returns `Result<impl topcoat::view::View>`. An untyped HTTP route returns `Result<impl AsyncIntoResponse + Send>`. A typed route `-> O` must be `Json` and returns `Result<O>`. Handlers have no route attributes. To read the user, call `cadre::auth::user::<Actor>(cx)?`.

## 3. Validated input is a type: `Validated<T>`

```rust
#[derive(Debug, serde::Serialize, serde::Deserialize, garde::Validate, cadre::forms::Form)]
pub struct RefundForm {
    #[cadre(flash)] #[garde(range(min = 1))] pub amount_cents: i64,
    #[cadre(flash)] #[garde(length(min = 3, max = 500))] pub reason: String,
}

pub async fn refund(cx: &Cx, org_id: OrgId, order_id: OrderId, input: Validated<RefundForm>)
    -> Result<impl AsyncIntoResponse + Send> { /* … */ }
```

`body form(input)` / `body json(input)` decode the wire DTO and run `garde::Validate<Context = ()>`. Only then does the handler get `Validated<RefundForm>`. The proof derefs to `&T` and has `into_inner()`. It has no public constructor, `Deserialize`, `From<T>` or `DerefMut`. Checks that need the database are explicit service calls under the transaction. Cadre has no async validation trait (T4). This is the **two-boundary rule** from [1-why.md](1-why.md#13-the-two-boundary-validation-rule).

## 4. Actions are ZST markers and `Policy::decide` is synchronous

```rust
#[derive(Clone, Copy)] pub struct RefundOrder;

impl Action<OrderRecord> for RefundOrder {
    type Actor = Actor;
    type Policy = OrderPolicy;
    const PERMISSION: Perm = Perm::BillingRefund;
}

impl Policy<OrderRecord> for OrderPolicy {
    type Actor = Actor;
    type Action = RefundOrder;
    fn decide(&self, _actor: &Actor, _action: RefundOrder, order: &OrderRecord) -> Decision {
        match order.status.as_str() {
            "archived" => Decision::Hide,
            "paid" if order.refunded_cents < order.total_cents => Decision::Allow, // remaining refundable balance
            _ => Decision::Deny, // fully refunded, pending, unknown, …
        }
    }
}
```

`authorize(cx, RefundOrder, &order).await?` resolves the actor and checks target membership, record tenancy and `PERMISSION`. Only then does it call `decide`. `Allow` mints `Authorized<'_, OrderRecord, RefundOrder>`. `Deny` becomes 403 and `Hide` becomes 404, and cross-tenant records are always hidden. The mutation consumes the proof:

```rust
pub async fn issue_refund(proof: Authorized<'_, OrderRecord, RefundOrder>, input: Validated<RefundForm>) -> Result<RefundId>;
```

The mutation gets no second record and no target ID. Passing a `ViewOrder` proof is a compile error. The write reloads the record by the proof's IDs and requires exactly one changed row. See [3-auth.md](3-auth.md).

## 5. One tree, three outputs

```rust
let routes: topcoat::router::RouterBuilder = App::router_builder()?;          // 1. backend
let refund = App::org(org_id).orders().refund(order_id);                      // 2. handles
let table: Vec<cadre::router::RouteDescriptor> = App::describe(&router);      // 3. utilities
```

1. **`App::router_builder() -> Result<topcoat::router::RouterBuilder>`** is the hand-off to upstream. `App::router_builder()?` yields a Topcoat `RouterBuilder` with the managed tree registered and native marker identities preflighted. You may add raw Topcoat routes to it; they are your policy boundary.
2. **Handles hold path data only.** Constructors take path arguments at the scope or leaf that declares them. Query fields have consuming setters. `query(filter)` generates one setter named `filter`.
3. **`App::describe(&router)`** reads the materialized registrations. `app routes`, sitemaps and the optional OpenAPI bridge build on it.

## 6. Handles in views

```rust
let refund = App::org(org_id).orders().refund(order.id);

view! {
    link(href: App::org(org_id).orders().index().filter(OrderFilter::default()).href()?, "All orders")

    if refund.can(cx).await? && cadre::auth::can(cx, RefundOrder, &order).await? {
        <form method=(refund.method().as_str()) action=(refund.href()?)>
            (csrf_field(cx)?)
            <input name="amount_cents" type="number" min="1" required="">
            <input name="reason" required="">
            <button type="submit">"Refund"</button>
        </form>
    }
}
```

`href()` returns an encoded `RouteUrl` for Topcoat `runtime::link`. `is_current(cx)` is an O(1) `RouteId` comparison. `cadre::forms::csrf_field(cx)?` renders the session-bound `<input type="hidden" name="_csrf" …>` that `AuthLayer` verifies on unsafe `guard session` requests. `.can(cx)` previews the leaf's registered `access` expression, target membership, and identity evidence valid for the target guard. It is `true` only when that expression is *definitely* allowed; `SignedUrl` evaluates as unknown (`false`), and credentials from a different guard are unknown and never reused. CSRF, `RateLimit` and body extraction are independent dispatch checks, **not** `.can(cx)` conjuncts, so an eligible admin sees the control and the submission still needs CSRF evidence. `auth::can` adds the record policy. Dispatch rechecks everything (K07). For a safe read link, call `App::receipts().show(id).signed(cx, ttl)?`; the leaf must declare `access AccessRule::SignedUrl;`.

## 7. Natives stay in the tree

```rust
scope live {
    guard session;
    access AccessRule::Authenticated;

    shard search::order_results;
    procedure bulk::archive_orders;   // admission stays `Authenticated`: `live` is global
}
```

```rust
#[procedure]
pub async fn archive_orders(cx: &Cx, org_id: u64, ids: Vec<u64>) -> Result<u32> {
    let org_id = OrgId(org_id);                     // wire `u64` / `Vec<u64>` are Topcoat `Surrogated`
    for id in ids.into_iter().map(OrderId) {
        let order = orders::load(cx, org_id, id).await?;
        let proof = cadre::auth::authorize_in(cx, &org_id, ArchiveOrder, &order).await?;
        orders::archive(proof).await?;
    }
    /* … */
}
```

Topcoat bakes each `#[shard]`/`#[procedure]` POST URL under `/_topcoat/runtime/…`. Cadre keeps that URL and its ID, and wraps the endpoint in its scope's admission and layers. Natives cannot sit under a parameterized or tenant-bound scope (C7). A shard's inline render runs inside its page and skips the POST wrapper, so sensitive shard reads authorize inside the shard on both paths (K06). Tenant permission (`OrdersArchive`) and the per-record `OrderArchivePolicy` run through `cadre::auth::authorize_in(cx, &org_id, action, &record)`, which checks `Target::Tenant(org_id)` grants and the record's tenant.

## 8. Wiring

```rust
let services = AppServices::new(store, clock).with(db).with(OrderPolicy).with(OrderViewPolicy);
let router = cadre::App::builder(App::router_builder()?, services).build()?;
```

`AppServices::new(store: Arc<dyn AuthStore<U>>, clock: Arc<dyn Clock>)` takes the two required services. `.with(service)` adds any `Send + Sync + 'static` value, including policies. `build()` installs, in **registration order** (Topcoat reverses each tier at execution; see [seams.md](seams.md)), `LimitLayer`, `AuthLayer`, `FlashLayer`, Topcoat's `CookieLayer`, `TraceLayer`, `ErrorLayer` and `RuntimeLayer`, then returns a `topcoat::router::Router`.

## 9. Tests go through the real router

```rust
#[tokio::test]
async fn staff_cannot_refund() -> cadre::Result<()> {
    let app = TestApp::new(App::router_builder()?, toasty::models!(crate::*), |db, clock| fixtures::services(db, clock)).await?;
    let client = app.acting_as(&staff).await?;
    let res = client.call(App::org(org).orders().refund(order).with_body(form)).await?;
    assert_eq!(res.status(), 403);
    Ok(())
}
```

`TestApp` creates an isolated SQLite database, calls `push_schema`, installs `TestClock`, then calls the deferred `|db, clock| -> Result<AppServices<U>>` factory with that exact `Db` and `TestClock`, and goes through the production build path. `client.call` auto-attaches valid CSRF evidence for `acting_as` clients (opt out with `.without_csrf()`). `acting_as` issues a real credential, and `acting_as_token(&secret)` uses a bearer token. `handle.with_body(dto)` builds a `TypedRequest` from the wire DTO, and bodyless leaves use `handle.request()`. Use `send` for raw, malformed requests. These tests do not prove production migrations or distributed behavior. `TestResponse` accessor names (`status`, `header`) are provisional; see [8.12](8-reference-app.md#812-tests--srctestsrs).

## 10. Doors down

| Need | Door |
|---|---|
| Something `router!` cannot express | Add raw Topcoat routes to `App::router_builder()?` |
| A response the typed path cannot give | `impl AsyncIntoResponse + Send` |
| A query Toasty does not model | `toasty::sql::statement` / `toasty::sql::query` on the same executor |
| Cursor pages | `paginate(per_page)` → `toasty::stmt::Page`, mapped to your own DTO |
| Unvalidated input | `body form_raw` / `json_raw` / `multipart` / `raw` |

Next: [1. Why](1-why.md) explains the reasons; [6. Contracts](6-contracts.md) lists what must be proven.
