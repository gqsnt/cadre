# Cadre in ten minutes

*Cadre design · tour · [index](../README.md) · next: [The rules](rules.md) · then: [1. Why](1-why.md)*

Code first, one idea per section. Every snippet is **normative design**: Cadre has no implementation yet. The complete, self-contained version of this app is [8. Reference App: Backroom](8-reference-app.md).

Pins: stable Rust 1.99, Edition 2024, `topcoat = "=0.12.1"`, `toasty = "=0.11.0"`.

---

## 1. Your app is one tree

```rust
use cadre::auth::rule;

cadre::router! {
    pub router App {
        principal Actor;
        guard session;
        layout layouts::root;

        PAGE home() "/" => pages::home { access rule::public(); }

        scope org(org_id: OrgId) {
            path "/orgs/{org_id}";
            tenant org_id;
            access rule::authenticated();

            mount orders => crate::orders::OrdersRouter;
        }

        scope api(org_id: OrgId) {
            path "/api/orgs/{org_id}";
            tenant org_id;
            override guard bearer;
            format Json;
            cors config::partner_cors();
            body_limit 64 * 1024;
            access rule::perm(Perm::OrdersRead);

            GET orders(q: Paged<OrderFilter>) "/orders" => api::list_orders { query(q); }
        }
    }
}
```

- `principal Actor;` appears once and fixes the user type for the whole tree.
- **Lists add, values set once.** `path`, `access`, `layout`, `layer` and `meta` add up on the way down. `guard`, `format`, `limit`, `body_limit` and `cors` hold one value, and changing one is spelled `override` (`override guard bearer;`).
- `tenant org_id;` binds the request's tenant. Membership is required separately from `access`, so no `override` can erase it.
- A leaf with no effective `access` does not compile (C1). `rule::public()` is how you say "anyone".
- `mount orders => …;` plugs in a module. There is no discovery: everything reachable is written in this tree or mounted into it (K09).

## 2. A module is a `subrouter!`

```rust
// src/orders/mod.rs
use std::time::Duration;
use cadre::{auth::rule, limit::{LimitKey, RateLimit}};

cadre::subrouter! {
    pub subrouter OrdersRouter {
        principal Actor;
        params(org_id: OrgId);          // the ancestor captures, in order
        requires tenant org_id;         // an ancestor already bound the tenant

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

        POST archive(order_id: OrderId) "/{order_id}/archive" => handlers::archive {
            access rule::role(Role::Admin) & rule::recent_auth(Duration::from_secs(15 * 60));
        }
    }
}
```

- A mounted fragment behaves **exactly like an inline scope**. The handle is `App::org(org_id).orders().show(order_id)` either way. `refund` needs membership ∧ `authenticated()` ∧ `OrdersRead` ∧ `BillingRefund`.
- `params(org_id: OrgId)` must match the parent's captures by name, type and order, and `principal` must match. That check runs **at compile time, across crates**: the fragment exports a `const fn` check and the root evaluates it (C1, C2, C6, C7). See [2.9](2-dsl.md#29-modular-composition-subrouter-and-mount).
- `on_invalid |orders| orders.show(order_id);` re-renders through PRG at a page of this fragment, through its own nav handle. The fragment never has to name `App`, so there is no crate cycle.
- `rule::*` reads as English and combines with `&` and `|`.

## 3. Models carry typed IDs

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, toasty::Embed)] pub struct OrgId(pub u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, toasty::Embed)] pub struct OrderId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, toasty::Embed)]
pub enum OrderStatus { Paid, Refunded, Archived }

#[derive(Debug, toasty::Model)]
pub struct Order {
    #[key] #[auto] pub id: OrderId,
    #[index] pub org_id: OrgId,
    pub status: OrderStatus,
    pub total_cents: i64,
    pub refunded_cents: i64,
}

impl Resource for Order {
    type Id = OrderId;
    type TenantId = OrgId;
    fn id(&self) -> &OrderId { &self.id }
    fn tenant_id(&self) -> Option<&OrgId> { Some(&self.org_id) }
}
```

There is one `Order`: the Toasty model is the resource. IDs are `toasty::Embed` newtypes with no invariant, so they are fine to read straight from storage. `OrderStatus` is an enum, so a policy that forgets a state does not compile. SQLite stores integers as signed `i64`: convert with `i64::try_from`, never with `as` ([4.4](4-forms-data.md#44-toasty-data-integration-cadre-data)).

## 4. Actions decide

```rust
#[derive(Clone, Copy)] pub struct ViewOrder;
#[derive(Clone, Copy)] pub struct RefundOrder;
#[derive(Clone, Copy)] pub struct ListOrders;

impl Action<Order> for ViewOrder {
    type Actor = Actor;
    const PERMISSION: Perm = Perm::OrdersRead;
    const WRITES: bool = false;
    fn decide(self, _: &Actor, _: &Order) -> Decision { Decision::Allow }
}

impl Action<Order> for RefundOrder {
    type Actor = Actor;
    const PERMISSION: Perm = Perm::BillingRefund;
    fn decide(self, _: &Actor, order: &Order) -> Decision {
        match order.status {
            OrderStatus::Archived => Decision::Hide,
            OrderStatus::Paid if order.refunded_cents < order.total_cents => Decision::Allow,
            OrderStatus::Paid | OrderStatus::Refunded => Decision::Deny,
        }
    }
}

impl TenantAction for ListOrders {
    type Actor = Actor;
    const PERMISSION: Perm = Perm::OrdersRead;
}
```

An action is a zero-sized marker, and `decide` sits right on it: there is no `Policy` type to write or register. `decide` is synchronous and pure over loaded facts. Before it runs, Cadre checks grants in the record's tenant and, on a tenant-bound route, that the record belongs to the request's tenant. `Deny` is `403`, `Hide` is `404`, and a cross-tenant record is always `404`. Read actions set `WRITES = false`. A write proof minted on `GET` is a loud `500` ([rules](rules.md#build--startup-b)).

`TenantAction` covers what has no single record yet: lists, searches, creates (`ListOrders`, `CreateOrder`). See [3.5](3-auth.md#35-action-proofs-and-tenantproof).

## 5. Handlers are plain functions

```rust
pub async fn index(cx: &Cx, org_id: OrgId, q: Validated<Paged<OrderFilter>>) -> Result<impl View> {
    let proof = authorize_tenant(cx, &org_id, ListOrders).await?;   // TenantProof<'_, ListOrders>
    let page = orders::list(&proof, &q).await?;
    Ok(views::order_list(cx, org_id, page))
}

pub async fn show(cx: &Cx, org_id: OrgId, order_id: OrderId) -> Result<impl View> {
    let order = orders::find(cx, org_id, order_id).await?;
    let nav = OrdersRouter::nav(cx)?;
    let can_refund = nav.refund(order_id).can_for(cx, RefundOrder, &order).await?;
    let order = authorize_owned(cx, ViewOrder, order).await?;       // Granted<Order, ViewOrder>
    Ok(views::order_detail(cx, nav, order, can_refund))             // the proof moves into the view
}

pub async fn refund(cx: &Cx, org_id: OrgId, order_id: OrderId, input: Validated<RefundForm>)
    -> Result<impl AsyncIntoResponse + Send>
{
    let order = orders::find(cx, org_id, order_id).await?;           // load & authorize BEFORE opening tx
    let proof = authorize(cx, RefundOrder, &order).await?;           // Authorized<'_, Order, RefundOrder>
    orders::issue_refund(proof, input).await?;                       // opens begin_immediate, proof.recheck(&mut tx), writes + enqueues
    OrdersRouter::nav(cx)?.show(order_id).see_other(cx)              // occurrence-bound nav (portable across mounts)
}
```

- Arguments are `&Cx`, then captures from outer to inner, then leaf inputs in order (C8). No route attributes.
- `authorize_owned` returns `Granted<Order, ViewOrder>`. It **owns** the order and derefs to it, so it moves straight into a lazy view. No `drop(proof)`, no borrow error.
- `authorize` runs *before* opening `begin_immediate(cx, &mut db)` (so a 1-connection `:memory:` SQLite pool never deadlocks). Inside `issue_refund`, `proof.recheck(&mut tx)` re-reads grants and bearer scopes inside the same transaction. `issue_refund` takes the proof, so passing a `ViewOrder` proof does not compile.
- `App::user(cx)?` gives `&Actor`, and `App::try_user(cx)` gives `Option<&Actor>`. No turbofish.
- After `begin_immediate(cx, &mut db)`, a stray `cadre::data::db(cx)` or a second `begin(cx, …)` is a `500`, not a silent escape from the transaction.

## 6. Input is validated by type

```rust
#[derive(serde::Deserialize, garde::Validate, cadre::forms::Form)]
pub struct RefundForm {
    #[cadre(flash)] #[garde(range(min = 1))] pub amount_cents: i64,
    #[cadre(flash)] #[garde(length(min = 3, max = 500))] pub reason: String,
}

#[derive(serde::Deserialize, garde::Validate, Default)]
pub struct OrderFilter {
    #[garde(inner(length(max = 100)))] pub search: Option<String>,
}
```

**Every whole DTO decoded by `router!` is `Validated<T>` unless spelled `_raw`:** `query(q)`, `body form(input)` and `body json(input)` all run `garde::Validate<Context = ()>` first. `query_raw`, `form_raw` and `json_raw` hand you the raw `T`. `Paged<OrderFilter>` strips `cursor` before decoding the filter, so the cursor can never land in `F`. A bad form re-renders `on_invalid` with flash and old input; with no `on_invalid` it is an inline `422`. Checks that need the database are explicit service calls under the transaction ([1.3](1-why.md#13-the-two-boundary-validation-rule)).

## 7. Handles in views

```rust
pub fn order_detail(cx: &Cx, orders: OrdersNav, order: Granted<Order, ViewOrder>, can_refund: bool) -> impl View + '_ {
    let refund = orders.refund(order.id);

    view! {
        link(href: orders.index().q(Paged::default()).href()?, "All orders")

        if can_refund {
            <form method=(refund.method().as_str()) action=(refund.href()?)>
                (cadre::forms::csrf_field(cx)?)
                <input name="amount_cents" type="number" min="1" required="">
                <input name="reason" required="">
                <button type="submit">"Refund"</button>
            </form>
        }
    }
}
```

Handles hold path data only. `href()` returns a `RouteUrl`. `is_current(cx)` is an O(1) route-ID comparison. `can(cx)` previews the leaf's `access` and tenant membership, and `can_for(cx, action, &record)` adds the action's `decide`. Both are conservative previews: dispatch rechecks everything, and CSRF, `limit` and body checks stay at dispatch (K07). `see_other(cx)` builds the PRG redirect. `signed(cx, ttl)` mints a safe, expiring read link for a `rule::signed_url()` leaf.

## 8. Natives stay in the tree

```rust
scope live {                         // in `App`: global, no captures (C7)
    access rule::authenticated();
    shard search::order_results;
    procedure bulk::archive_orders;
}
```

```rust
#[procedure]
pub async fn archive_orders(cx: &Cx, org_id: u64, ids: Vec<u64>) -> Result<u32> {
    let org_id = OrgId::try_from(org_id)?;            // checked conversion from wire `u64` (400 if out of range)
    let mut records = Vec::new();
    for id in ids {
        records.push(orders::find(cx, org_id, OrderId::try_from(id)?).await?);
    }
    let mut proofs = Vec::with_capacity(records.len());
    for order in &records {
        proofs.push(authorize(cx, ArchiveOrder, order).await?);   // authorize BEFORE opening writer tx
    }
    let mut db = cadre::data::db(cx)?;
    let mut tx = cadre::data::begin_immediate(cx, &mut db).await?;
    for proof in proofs {
        proof.recheck(&mut tx).await?;
        orders::archive(&mut tx, proof).await?;
    }
    tx.commit().await?;
    Ok(u32::try_from(records.len())?)
}
```

Cadre keeps Topcoat's baked `/_topcoat/runtime/…` URL and wraps it in its scope's admission and layers (K06). A native POST that returns `Ok` without minting a proof is a `500` (the tripwire), unless it calls `cadre::auth::global_only(cx)`. A shard's **inline** render runs under the page and skips that wrapper, so a sensitive shard authorizes inside itself.

## 9. Wiring: one `services` function

```rust
// src/lib.rs — shared by main.rs and tests.rs
pub fn services(db: toasty::Db, clock: Arc<dyn Clock>, profile: Profile, origin: Origin, site: Site)
    -> cadre::Result<AppServices<Actor>>
{
    let auth = backend::Backend::new(&db);            // your AuthBackend<Actor>, same persistence as `db`
    Ok(AppServices::new(db, auth, clock, profile, origin)
        .site(site)
        .job::<NotifyRefund>())
}

// src/main.rs
let db = toasty::Db::builder()
    .models(cadre::data::with_framework_models(toasty::models!(crate::*))?)
    .connect(&config::database_url()?)
    .await?;
let profile = Profile::from_env();
let origin = config::origin(&profile)?;
let router = App::build(services(db, Arc::new(cadre::core::SystemClock), profile, origin, config::site()?)?)?;
```

`AppServices::new` takes the five required services positionally. Everything else has a default (local limiter over `clock`, `Problem::default_mapper()`). `App::build(services)?` checks the services against the tree before serving: a `limit` with no limiter, `signed_url()` with no keys, `on_invalid` with no flash key, missing framework models, or a non-HTTPS `Production` origin all refuse to start (`B-SVC-*`). It installs the layer stack, including `HeadersLayer` (`nosniff`, `frame-ancestors 'none'`, `no-store` on authenticated pages), and returns a `topcoat::router::Router`. `Profile` has no default, and an unset environment means `Production`.

## 10. Tests go through the real router

```rust
#[tokio::test]
async fn staff_cannot_refund() -> cadre::Result<()> {
    let app = TestApp::<App>::new(toasty::models!(crate::*), |db, clock| {
        crate::services(db, clock, Profile::Test, fixtures::origin(), fixtures::site())
    }).await?;
    let client = app.acting_as(&staff).await?;
    let res = client.call(App::org(org).orders().refund(order).with_body(form)).await?;
    assert_eq!(res.status(), 403);
    Ok(())
}
```

`TestApp::<App>` builds an isolated SQLite database, installs `TestClock`, and runs the **same** `crate::services(...)` and `App::build` as `main.rs`. A startup check that would fail in production fails here first. `acting_as` issues a real credential, and `client.call` attaches CSRF evidence (opt out with `.without_csrf()`). `handle.with_body(dto)` builds a typed request, bodyless leaves use `handle.request()`, and `send` takes raw, malformed requests. See [4.5](4-forms-data.md#45-zero-docker-testing-cadre-testkit).

## 11. Doors down

| Need | Door |
|---|---|
| A route `router!` cannot express | `let routes = App::router_builder()?;` add raw Topcoat routes, then `cadre::app::build_from(routes, services)?`. They are **your** policy boundary. |
| A response the typed path cannot give | `impl AsyncIntoResponse + Send` (a typed `-> O` is always `200`) |
| A query Toasty does not model | `cadre::data::sql(&tenant_proof, "…")`, or `toasty::sql::*` on the same transaction |
| Unvalidated input | `query_raw` / `form_raw` / `json_raw`, or `raw` / `multipart` with an explicit `body_limit` |

Next: [the rules](rules.md) lists everything you cannot guess from this page. [1. Why](1-why.md) explains the reasons, and [6. Contracts](6-contracts.md) lists what must be proven.
