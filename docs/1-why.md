# 1. Why

*Cadre design · chapter 1 · [index](../README.md) · prev: [Tour](tour.md) · next: [2. DSL](2-dsl.md)*

Topcoat (`=0.12.1`) and Toasty (`=0.11.0`) are deliberately focused Tokio foundations. A product needs more around them: one place that states who may reach which endpoint, how input becomes trusted, how records are authorized, and how side effects survive a rollback. Cadre is that frame and nothing else. Everything here is **normative design** until an executable gate in [6.4](6-contracts.md#64-milestones-m0m4) passes.

---

## 1.1 The idea

An application's HTTP surface is a **tree**. Guards, access rules, layouts, layers, limits and formats flow from the root to each leaf. Cadre writes that tree once in `cadre::router!` and derives three things from it:

1. **The backend:** `App::router_builder() -> Result<topcoat::router::RouterBuilder>`; `App::router_builder()?` yields the Topcoat `RouterBuilder`. It never calls `.discover()`.
2. **Handles:** typed, path-only URL handles with `href()`, `method()`, `is_current(cx)`, `can(cx)`, `signed(cx, ttl)` and `with_body(dto)`.
3. **Utilities:** `App::describe(&router)` returns `Vec<RouteDescriptor>` for `app routes`, sitemaps and the optional OpenAPI bridge.

Cadre's design rests on four counts: **one** `router!` tree, **one** lifecycle owner (`cadre::App`), **one** effective access rule per leaf, and **one** proof type per action (`Authorized<'r, R, A>`).

## 1.2 Why scattered routing fails

| | Attributes + `.discover()` | Hand-written `Router::builder()` | `cadre::router!` |
|---|---|---|---|
| Locality | Surface spread across files | A flat list; shared rules repeated | One tree; rules sit around their leaves |
| Fail-closed | Grep every handler | Easy to forget a guard | Missing `access` fails expansion (C1) |
| Shards/procedures | Discovered POSTs skip page guards | Easy to mis-wire | Wrapped in scope admission and layers (K06) |
| UI ↔ server parity | Manual role checks drift | Manual | `.can(cx)` reads the registered leaf rule (K07) |
| Handlers | Coupled to routing attributes | Plain, with glue | Plain `async fn`s |

## 1.3 The two-boundary validation rule

A **validated mutation DTO** (a `body form(input)` / `body json(input)` leaf) is checked at **exactly two boundaries**. Neither one stands in for the other. Other untrusted input (path captures, query DTOs, `*_raw` / `multipart` / `raw` bodies) is decoded or handed to the handler as described in [4-forms-data.md](4-forms-data.md).

| Boundary | Where | Mechanism | Produces |
|---|---|---|---|
| **1. Wire** | The router, before the handler runs | `body form(input)` / `body json(input)` deserialize `T` and run synchronous `garde::Validate<Context = ()>` | `Validated<T>`, or collected field errors (HTML `on_invalid` redirect, or JSON 422) |
| **2. Domain** | The service, under its transaction | An explicit fallible check over authoritative data (uniqueness, balance, state) | A domain `Result` error that the handler maps to a response |

Consequences:

- **Wire DTOs are not models.** When `RefundForm { amount_cents: i64, reason: String }` deserializes, Garde collects every field error in one pass. Malformed, missing or type-incompatible fields (for example an empty or non-numeric `amount_cents`) can fail *decoding* before Garde runs; that is a decode error, not a collected validation error. Toasty models keep honest structural types (`u64`, `String`, `jiff::Timestamp`) and their own invariants (K17). Validating on every database read would be both slow and brittle.
- **No async validation magic.** Cadre has no async validation trait and never runs database checks during extraction (T4). Database facts can change between a UI check and a write, so the check belongs where the write happens.
- **The proof is honest.** `Validated<T>` has no public constructor, no `Deserialize`, no `From<T>` and no `DerefMut`. It proves the wire check passed, and nothing about the database.
- **Real newtypes only at hard sinks.** `Secret<T>`, typed IDs and `NonZeroU32` are parsed once where breaking the invariant is dangerous. They are never minted unchecked from storage.

## 1.4 Strict boundaries

The test for any proposed feature: *does Topcoat or Toasty own it? Does a mature crate already own the engine?* If yes, Cadre adds at most a seam into `Cx`, `router!`, config or `TestApp`.

| Owner | Owns — Cadre never re-implements or hides it |
|---|---|
| **Topcoat** | `Cx`, `view!`, `#[component]`, `#[shard]`, `#[procedure]`, `runtime::link`, the `Router` engine, `OriginPolicy`, `CookieLayer`, `RuntimeLayer`, session token crypto, mail, l10n, assets |
| **Toasty** | `#[derive(toasty::Model)]`, drivers, queries, `paginate` → `toasty::stmt::Page`, `toasty::sql`, `Db::transaction`, migrations |
| **Rust / Tokio** | Modules, traits, `From`, iterators, `tokio::task::spawn_blocking`, `std::num::NonZeroU32` |
| **Engine crates** | `garde`, `argon2`, `governor`, `moka`/`fred`, `opendal`, `tracing`, `figment`, `clap`, `jiff` |
| **Cadre** | The tree and its three outputs; `Principal`/`Guard`/`AccessRule`/`Policy<R>`/proofs; `Validated<T>`, flash and error presentation; cursor transport; the transactional outbox; `Clock`; `cadre::App`; `TestApp` |

The full 66-row matrix is [7-boundaries.md](7-boundaries.md).

What Cadre **refuses** to do:

- Fork or patch Topcoat or Toasty.
- Wrap `Db`, `Cx`, `view!` or `Model` behind its own abstractions.
- Add a second generic `Page<T>` next to `toasty::stmt::Page`.
- Add hidden global query scopes, ORM lifecycle hooks or facades.
- Let a format select a guard, or let a credential fall back to another transport.
- Let an error, a timeout or a missing service ever produce an allow.

## 1.5 The Rust soul

- **Types carry authority.** `Validated<T>` means "the wire check passed". `Authorized<'r, R, A>` means "this action's policy allowed this record for this actor". A function that needs authority takes the proof, so the compiler rejects the wrong action. Proofs are not cloneable and cannot be built publicly.
- **Actions are zero-sized markers.** `#[derive(Clone, Copy)] pub struct RefundOrder;` costs nothing at runtime. It fixes the actor, the permission and the single trusted policy type.
- **Decisions are pure.** `Policy::decide(&self, actor, action, resource) -> Decision` is synchronous over already-loaded facts. Fallible I/O happens before it, in `authorize`.
- **Explicit beats implicit.** Guards are declared (`guard session;`). Every replacement of an inherited value says `override`. The services `AppServices::new(store, clock)` needs are positional.
- **Doors down are real.** `App::router_builder()` returns the actual upstream builder. `toasty::sql` runs on the same transaction. Handlers can return any `AsyncIntoResponse`.
- **Honest claims.** A documentation example is not a gate. Benchmarks, CLI flags and cross-driver behavior are accepted only from executable evidence.

## 1.6 Requirements

| ID | Requirement | Guaranteed by |
|---|---|---|
| **R1** | The whole managed surface (pages, HTTP routes, shards, procedures) is visible as one `router!` tree. | T2, K09 |
| **R2** | Any leaf can be understood by reading it and its enclosing scopes. | K02 |
| **R3** | Adding a leaf takes a few lines, and scope `guard`/`access`/`layout`/`layer`/`limit`/`format` apply to it. | K02, K05 |
| **R4** | Every replacement of an explicit inherited value is spelled `override`; a bare redeclaration is an error. | C2, K02 |
| **R5** | Fail-closed: no leaf exists without effective access, and no failure path produces an allow. | C1, K01 |
| **R6** | Links, forms, `.can(cx)` and the backend all come from the same tree. | K07, K08 |
| **R7** | Handlers are plain `async fn`s with typed positional arguments and no route attributes. | T1, C8 |
| **R8** | No fork: the tree lowers to Topcoat's `RouterBuilder` and Toasty's own `Db`. | T3 |
| **R9** | Full-stack behavior is testable in-process via `TestApp` on SQLite, with no Docker. Production backends have separate gates. | K26, M4 |
| **R10** | Every layer has a door down: `App::router_builder()`, `Cx`, Topcoat layers, `toasty::sql`, raw body modes. | T3, T4 |

## 1.7 The bar

A reviewer should be able to read [the tour](tour.md), then [the reference app](8-reference-app.md), and predict the status code of every test in it without running anything.
