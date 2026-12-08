# 1. Why

*Cadre design · chapter 1 · [index](../README.md) · prev: [The rules](rules.md) · next: [2. DSL](2-dsl.md)*

Topcoat (`=0.12.1`) and Toasty (`=0.11.0`) are deliberately focused Tokio foundations. A product needs more around them: one place that says who may reach which endpoint, how input becomes trusted, how records are authorized, and how side effects survive a rollback. Cadre is that frame and nothing else. Everything here is **normative design** until an executable gate in [6.4](6-contracts.md#64-milestones-m0m4) passes.

---

## 1.1 The idea

An application's HTTP surface is a **tree**. Guards, access rules, layouts, layers, limits and formats flow from the root to each leaf. Cadre writes that tree once in `cadre::router!`. Modules contribute their branches with `cadre::subrouter!` and `mount`. From the tree, Cadre derives three things:

1. **The backend:** `App::build(services)?` returns a `topcoat::router::Router`. For raw additions, `App::router_builder()?` returns the Topcoat `RouterBuilder` and `cadre::app::build_from(routes, services)?` finishes it. Neither ever calls `.discover()` (K09).
2. **Handles:** typed, path-only URL handles with `href()`, `method()`, `is_current(cx)`, `can(cx)`, `can_for(cx, action, &record)`, `see_other(cx)`, `signed(cx, ttl)` and `with_body(dto)`.
3. **Utilities:** `App::describe(&router)` returns `Vec<RouteDescriptor>` for `app routes`, sitemaps and the optional OpenAPI bridge.

Cadre's design rests on four counts: **one** tree (inline or mounted), **one** build function (`App::build(services)?`), **one** effective access rule per leaf, and **one** proof type per action.

**One name, one meaning.** The `App` you write in `pub router App { … }` is the only `App`. Earlier drafts had a second `cadre::App<U>` builder type with the same name, which made `use cadre::App` break the program. That type is retired. The tree implements `cadre::router::Tree`, and `router!` generates `App::build`, `App::router_builder`, `App::describe`, `App::user`, `App::try_user` and `App::auth` on it.

## 1.2 Why scattered routing fails

| | Attributes + `.discover()` | Hand-written `Router::builder()` | `cadre::router!` + `mount` |
|---|---|---|---|
| Locality | Surface spread across files | A flat list; shared rules repeated | One tree; rules sit around their leaves; modules mount explicitly |
| Fail-closed | Grep every handler | Easy to forget a guard | Missing `access` does not compile (C1), across mounts too |
| Shards/procedures | Discovered POSTs skip page guards | Easy to mis-wire | Wrapped in scope admission and layers (K06) |
| UI ↔ server parity | Manual role checks drift | Manual | `.can(cx)` / `.can_for(…)` read the registered rule (K07) |
| Handlers | Coupled to routing attributes | Plain, with glue | Plain `async fn`s |

**Mount without discovery.** `subrouter!` is first-class on Day 1. A fragment declares the ancestor captures it expects (`params(org_id: OrgId)`) and the tenant it relies on (`requires tenant org_id;`). The parent names it once: `mount orders => crate::orders::OrdersRouter;`. The fragment cannot see its parent at expansion time, so it exports a `const fn` check that the root evaluates. Access holes, explicitness, dead layers and misplaced natives (C1, C2, C6, C7) stay **compile errors**, even across crates. Only the cross-fragment endpoint conflict check (C5) waits for `App::router_builder()?`. A mounted fragment produces the same handles as an inline scope ([2.9](2-dsl.md#29-modular-composition-subrouter-and-mount)).

## 1.3 The two-boundary validation rule

> **Every whole DTO decoded by `router!` is `Validated<T>` unless spelled `_raw`.**

`query(q)`, `body form(input)` and `body json(input)` all yield `Validated<T>`. `query_raw(q)`, `body form_raw(input)` and `body json_raw(input)` yield the raw `T`. There are no exceptions: a query DTO is no longer quietly unvalidated.

A validated DTO is checked at **exactly two boundaries**. Neither one stands in for the other.

| Boundary | Where | Mechanism | Produces |
|---|---|---|---|
| **1. Wire** | The router, before the handler runs | Deserialize `T`, then run synchronous `garde::Validate<Context = ()>` | `Validated<T>`, or collected field errors (`on_invalid` PRG redirect, inline HTML `422`, JSON `422`, or `400` for a query) |
| **2. Domain** | The service, under its transaction | An explicit fallible check over authoritative data (uniqueness, balance, state) | A domain `Result` error that the handler maps to a response |

**IDs are not validated DTOs.** Two kinds of value cross the boundary, and they are treated differently on purpose:

| | Zero-invariant ID newtypes | Values with invariants |
|---|---|---|
| Examples | `OrderId(pub u64)`, `OrgId`, `RefundId` | `RefundForm`, `OrderFilter` |
| Derive | `toasty::Embed` (+ serde for the wire) | `garde::Validate` (+ `cadre::forms::Form`) |
| From storage | Read directly: any stored value is a valid ID | Never re-validated on read |
| From the wire | Parsed as a path capture before the handler runs | Decoded, then checked, then wrapped as `Validated<T>` |
| Authority | None. An ID names a record, and `authorize*` decides | Proves only that the wire check passed |

Consequences:

- **Wire DTOs are not models.** `RefundForm` is the wire shape, and `Order` is the Toasty model. Garde collects every field error in one pass. A missing or type-incompatible field fails *decoding* before Garde runs, which is a decode error, not a collected validation error.
- **No async validation magic.** Cadre has no async validation trait and never runs database checks during extraction (T4). Database facts can change between a UI check and a write, so the check belongs where the write happens.
- **The proof is honest.** `Validated<T>` has no public constructor, no `Deserialize`, no `From<T>` and no `DerefMut`. It proves the wire check passed, and nothing about the database. It cannot see interior mutability inside `T` ([rule S6](rules.md#silent-rules-s)).
- **Real invariants only at hard sinks.** `Secret<T>` and `NonZeroU32` are parsed once, where breaking the invariant is dangerous. Typed IDs carry no invariant, which is why Toasty can store them directly.

## 1.4 Strict boundaries

The test for any proposed feature: *does Topcoat or Toasty own it? Does a mature crate already own the engine?* If yes, Cadre adds at most a seam into `Cx`, `router!`, `AppServices` or `TestApp`.

| Owner | Owns — Cadre never re-implements or hides it |
|---|---|
| **Topcoat** | `Cx`, `view!`, `#[component]`, `#[shard]`, `#[procedure]`, `runtime::link`, the `Router` engine, `OriginPolicy`, `CookieLayer`, `RuntimeLayer`, session token crypto, mail, l10n, assets |
| **Toasty** | `#[derive(toasty::Model)]`, `#[derive(toasty::Embed)]`, drivers, queries, `paginate` → `toasty::stmt::Page`, `toasty::sql`, transactions, migrations |
| **Rust / Tokio** | Modules, traits, `From`, iterators, `tokio::task::spawn_blocking`, `std::num::NonZeroU32` |
| **Engine crates** | `garde`, `argon2`, `governor`, `moka`/`fred`, `opendal`, `tracing`, `figment`, `clap`, `jiff` |
| **Cadre** | The tree, `subrouter!`/`mount` and their three outputs; `Principal`/`Guard`/`rule::*`/`Action`/`TenantAction` and the proofs `Authorized`, `Granted`, `TenantProof`; `Validated<T>`, flash and error presentation; `Paged<F>` and cursor transport; the transactional outbox and `JobCx`; `Clock` and `Profile`; `HeadersLayer`; `App::build`; `TestApp` |

The full ownership matrix is [7-boundaries.md](7-boundaries.md). The 7 physical packages that carry this by M2 are mapped in [6.3](6-contracts.md#63-workspace-crate-map-and-document-map).

What Cadre **refuses** to do:

- Fork or patch Topcoat or Toasty.
- Wrap `Db`, `Cx`, `view!` or `Model` behind its own abstractions.
- Add a second generic `Page<T>` next to `toasty::stmt::Page`.
- Add hidden global query scopes, ORM lifecycle hooks, facades, or route discovery.
- Let a format select a guard, or let a credential fall back to another transport.
- Let an error, a timeout or a missing service ever produce an allow.

## 1.5 The Rust soul

- **Types carry authority.** `Validated<T>` means "the wire check passed". `Authorized<'r, R, A>` borrows a record that `A` allowed. `Granted<R, A>` **owns** it and moves into a view. `TenantProof<'cx, A>` covers lists and creates where no record exists yet. A function that needs authority takes the proof, so the compiler rejects the wrong action. Only `cadre-auth` can mint a proof (K15).
- **Actions are zero-sized markers that decide.** `#[derive(Clone, Copy)] pub struct RefundOrder;` costs nothing at runtime. `impl Action<Order> for RefundOrder` fixes the actor, the permission, `WRITES`, and the synchronous `decide`. There is no separate policy type to register, so none can be missing.
- **Decisions are pure.** `decide(self, actor, resource) -> Decision` is synchronous over facts that are already loaded. Fallible I/O happens before it, in `authorize*`.
- **Explicit beats implicit.** Guards are declared. `Profile` has no default. `AppServices::new(db, auth, clock, profile, origin)` takes its required services positionally. And there is one inheritance rule:

  > **Lists add, values set once. Every replacement is spelled `override`; `override X none;` clears.**

  `path`, `access` (∧), `layout`, `layer` and `meta` add. `guard`, `format`, `limit`, `body_limit` and `cors` are set once. There are no exceptions: repeating a `meta` key lower in the tree is `override meta`, like everything else ([2.3](2-dsl.md#23-inheritance-table)).
- **Doors down are real.** `App::router_builder()?` returns the actual upstream builder. `toasty::sql` runs on the same transaction. Handlers can return any `AsyncIntoResponse`.
- **Honest claims.** A documentation example is not a gate. Benchmarks, CLI flags and cross-driver behavior are accepted only from executable evidence. What Cadre cannot check is written down as a silent rule in [the rules](rules.md#silent-rules-s).

## 1.6 Requirements

| ID | Requirement | Guaranteed by |
|---|---|---|
| **R1** | The whole managed surface (pages, HTTP routes, shards, procedures) is visible as one tree: written inline or mounted with an explicit `mount`, never discovered. | K09, C1 |
| **R2** | Any leaf can be understood by reading it, its enclosing scopes, and the `mount` lines above it. | K02 |
| **R3** | Adding a leaf takes a few lines, and the inherited `guard`/`access`/`layout`/`layer`/`limit`/`format`/`body_limit`/`cors` apply to it. | K02, K05 |
| **R4** | Lists add, values set once. Every replacement is spelled `override`, including `override meta`. A bare re-declaration is an error. | C2, K02 |
| **R5** | Fail-closed: no leaf exists without effective access (inline or mounted), and no failure path produces an allow. | C1, K01 |
| **R6** | Links, forms, `.can(cx)`, `.can_for(…)` and the backend all come from the same tree. | K07, K08 |
| **R7** | Handlers are plain `async fn`s with typed positional arguments and no route attributes. | T1, C8 |
| **R8** | No fork: the tree lowers to Topcoat's `RouterBuilder` and Toasty's own `Db`. | T3 |
| **R9** | Full-stack behavior is testable in-process via `TestApp::<App>` on SQLite with no Docker, through the same `services(...)` function as production. Production backends have separate gates. | K26, M4 |
| **R10** | Every layer has a door down: `App::router_builder()?` + `cadre::app::build_from`, `Cx`, Topcoat layers, `toasty::sql`, `_raw` and `raw`/`multipart` bodies. | T3, T4 |

The tradeoffs behind these are [6.2](6-contracts.md#62-tradeoffs-t1t6).

## 1.7 The bar

A reviewer should be able to read [the tour](tour.md) and [the rules](rules.md), then [the reference app](8-reference-app.md), and predict the status code of every test in it without running anything.
