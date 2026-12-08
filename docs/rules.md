# Cadre Rules (What You Cannot Guess)

*Cadre design · reference · [index](../README.md) · prev: [Tour](tour.md) · next: [1. Why](1-why.md) · the grammar: [2. DSL](2-dsl.md) · the messages: [2b. Diagnostics](2b-diagnostics.md)*

> **Inheritance.** Lists add, values set once. Every replacement is spelled `override`; `override X none;` clears.
>
> **Validation.** Every whole DTO decoded by `router!` is `Validated<T>` unless spelled `_raw`.

This page lists only what a Rust developer could **not** guess from one example and their Rust habits. Anything you can guess is left out. Every row is **normative design** until its milestone gate in [6.4](6-contracts.md#64-milestones-m0m4) passes. The register of what the code must prove is [6.1](6-contracts.md#61-frozen-contract-register-k01k27).

Each row has a mark that says what happens when you guess wrong:

| Mark | A wrong guess… |
|---|---|
| **C** | …does not compile. The message says what to write ([2b](2b-diagnostics.md)). |
| **B** | …is refused by `App::router_builder()?` or `App::build(services)?`. The process does not start. |
| **T** | …is a tripwire: the first request that hits it fails closed with `500` so tests go red immediately (note: Rule 19 checks after a native POST handler returns, so write services still require action proofs before committing side effects). |
| **S** | …is silent. **Learn these 8.** |

---

## Compile-time (C)

These hold inline and **across `mount`**. A `subrouter!` cannot see its parent at expansion time. Instead it generates `pub const fn __check(parent: StructuralState) -> Reach`, and the root runs it inside an unconditional `const _: () = { … };`. Cross-crate mounts are therefore still compile errors, not startup surprises ([2.9](2-dsl.md#29-modular-composition-subrouter-and-mount), [2.11](2-dsl.md#211-compile-time-guarantees-and-phases)).

| # | | Rule |
|---|---|---|
| 1 | C | **No leaf without `access` (C1).** Every `PAGE`, HTTP route, `shard` and `procedure` needs an effective `access`, inherited or its own. Child `access` **conjoins** (`∧`) with the parent's. Use `rule::public()` to say "anyone" out loud. |
| 2 | C | **Two kinds of inherited statement (C2).** *Lists add:* `path`, `access` (`∧`), `layout`, `layer`, `meta`. *Values set once:* `guard`, `format`, `limit`, `body_limit`, `cors`. Re-declaring a value lower down, or repeating a `meta` key, needs `override` (`override meta …;` too). `override X none;` clears. A bare re-declaration is an error. See the [inheritance table](2-dsl.md#23-inheritance-table). |
| 3 | C | **Guards are explicit.** `guard session;`, `guard bearer;` or `guard none;`. A format never picks a guard, and one credential never falls back to another transport. |
| 4 | C | **A mount must line up with its parent (C2).** `params(org_id: OrgId)` lists the ancestor captures in order, with their exact names, types, and scalar or `*rest` kind. With no captures, leave `params` out (`()`). The `principal` must be the parent's. `requires tenant org_id;` must name a capture an ancestor already bound with `tenant`, and a fragment can never bind the tenant again. |
| 5 | C | **Mounts keep C1, C6 and C7.** An access hole, a dead `layer`/`layout`, or a native leaf under a captured or tenant-bound ancestor is caught through any depth of nested `mount`, across crates. |
| 6 | C | **Natives live under global scopes (C7).** A `shard` or `procedure` cannot sit under any captured or tenant-bound ancestor. Topcoat bakes its URL, and that URL cannot carry a capture. Wire IDs arrive as `u64`, and the handler converts them at once. |
| 7 | C | **Handler arguments are positional (C8).** `&Cx`, then the captures from outer to inner (mount `params` included), then the leaf inputs in declaration order. A mismatch is an ordinary type error. Handlers have no route attributes. |
| 8 | C | **A whole DTO is `Validated<T>` (C3).** `query(q)`, `body form(input)` and `body json(input)` need `garde::Validate<Context = ()>` and hand you `Validated<T>`. `query_raw`, `form_raw` and `json_raw` hand you the raw `T`. Wrap a query DTO in `Paged<F>` and `cursor` can never leak into `F`. |
| 9 | C | **Bodies only where HTTP allows them (C4).** A body is allowed only on `POST`, `PUT`, `PATCH` and `DELETE`, at most once, and never on a `PAGE` or a native leaf. **`body raw(…)` and `body multipart(…)` need an explicit `body_limit`.** Topcoat's silent 2 MiB default is not inherited by accident. |
| 10 | C | **`on_invalid` only on HTML forms.** It needs a `body form(..)` leaf with effective `format Html`. Its target is either a `PAGE` handle expression or a 1-arg closure over the fragment's nav handle (`on_invalid \|orders\| orders.show(order_id);`). A non-page target fails the `PageHandle` bound. |
| 11 | C | **Reserved names (C3-16, C3-17).** Handle methods `href`, `method`, `is_current`, `can`, `can_for`, `resolve`, `see_other`, `signed`, `with_body` and `request`, and root names `build`, `router_builder`, `describe`, `user`, `try_user` and `auth`, cannot be leaf, scope, mount or setter names. `kid`, `exp` and `sig` are reserved query names ([C3-16](2b-diagnostics.md#c3-16-generated-method-name-collision), [C3-17](2b-diagnostics.md#c3-17-reserved-signed-url-query-name)). |
| 12 | C | **Proofs pick the action.** A function that needs `Granted<Order, RefundOrder>` or `Authorized<'_, Order, RefundOrder>` refuses a `ViewOrder` proof. Proofs have no public constructor and are minted only by `cadre-auth` (K15). `decide` lives on `Action<R>`, and there is no `Policy` trait to register. |

## Build & startup (B)

`App::router_builder()?` checks what only a materialized tree can show. `App::build(services)?` then checks the services against the tree. Both run inside `TestApp::<App>::new(…)`, so the first test catches them ([Startup and materialization checks](2b-diagnostics.md#startup-and-materialization-checks)).

| # | | Rule |
|---|---|---|
| 13 | B | **No duplicate or conflicting endpoints across mounts (C5).** `matchit 0.9.2` checks every method across every fragment, including the native marker paths. Mounting an ordinary fragment twice is safe: each occurrence gets its own `RouteId`s. Mounting a fragment that holds a native **twice** is refused. |
| 14 | B | **`rule::signed_url()` is GET/HEAD only.** A literal on an unsafe method fails at expansion. A materialized rule that allows `signed_url()` on `POST`/`PUT`/`PATCH`/`DELETE`/`OPTIONS` is refused at startup ([B-K27-1](2b-diagnostics.md#startup-and-materialization-checks)). |
| 15 | B | **`B-SVC-*`: services match the tree.** Any `limit` needs a limiter (the default is a local `GovernorLimiter` over the clock). Any `signed_url()` needs signing keys. Any `on_invalid` needs a flash key. Cadre's framework models must be registered in the `Db` (`cadre::data::with_framework_models(…)`). Registering the same type twice with `.with::<T>()` is refused. |
| 16 | B | **`Profile` has no default.** `Profile::from_env()` maps unset or unknown values to `Production`. `Production` refuses any `origin` that is not `https://` and uses `__Host-` + `Secure` cookies (`__Host-cadre_guest_csrf`, `__Host-cadre_flash`, Topcoat's `__Host-` session). `Development(LoopbackOrigin)` refuses a non-loopback origin and `serve` refuses a non-loopback bind. It uses either local HTTPS or the disjoint `cadre_dev_*` cookie names, which `Production` never reads. `Test` uses the production names over `https://…test`. |

### Tripwires (T): loud on the first request

| # | | Rule |
|---|---|---|
| 17 | T | **Write proofs refuse safe methods.** `Action::WRITES` defaults to `true`. Minting a write proof on `GET`, `HEAD` or `OPTIONS` fails closed with `500`. Read actions (`ViewOrder`) set `const WRITES: bool = false;`. |
| 18 | T | **One transaction per frame.** After `cadre::data::begin(cx, &mut db)` or `begin_immediate(cx, &mut db)`, a stray `cadre::data::db(cx)` or a nested `begin*(cx, …)` fails with `500`. It does not escape atomicity or deadlock SQLite. (Watches `db(cx)` / `begin*` while `Tx` is live; a `Db` cloned beforehand escapes — see **S8**.) |
| 19 | T | **A native POST must prove something.** A `#[shard]` or `#[procedure]` POST that returns `Ok` without minting at least one proof (`authorize*` or `authorize_tenant`) becomes a `500` on return (response backstop; write services still consume proofs before committing), unless it calls `cadre::auth::global_only(cx)`. |

## Silent rules (S)

These are the 8 rules a reader can get wrong with no message at all. Read them first.

| # | | Rule |
|---|---|---|
| S1 | S | **No `on_invalid`, no redirect.** A failed `body form(input)` without `on_invalid` answers inline: an HTML error page, status `422`, with the collected field errors. There is no PRG redirect and no flash ([4.2](4-forms-data.md#42-prg-flash-old-input-and-the-cookie)). |
| S2 | S | **A shard's inline render skips the POST wrapper.** The first render runs inside its page under the **page's** admission, not the shard's scope. A sensitive shard authorizes inside the shard body, so both paths are covered (K06). |
| S3 | S | **Raw routes are outside the tree's policy.** A route you add to `App::router_builder()?` yourself (then `cadre::app::build_from(routes, services)`) gets no `access`, `guard`, CSRF, `limit` or `.can(cx)` from `router!`. It is your boundary. |
| S4 | S | **A successful typed `-> O` route always answers `200`.** For `201`, `204` or a `Location`, return `impl AsyncIntoResponse + Send` instead. |
| S5 | S | **A signed link can be replayed until it expires, and GET ≠ HEAD.** `signed(cx, ttl)` is a bearer capability for a safe read. It is not single-use. The signature covers the method, so a GET link does not authorize HEAD ([2.8](2-dsl.md#28-signed-urls-k27)). |
| S6 | S | **`Validated<T>` cannot see interior mutability.** It has no `DerefMut`, but a `Cell`, `RefCell`, `Mutex` or atomic inside `T` can still change after the check. Keep form DTOs plain data. |
| S7 | S | **A cursor needs a unique tiebreaker.** `paginate` over an order that is not total (for example `created_at` alone) can skip or repeat rows across pages. End every sort with a unique column ([4.4](4-forms-data.md#44-toasty-data-integration-cadre-data)). |
| S8 | S | **`db.clone()` bypasses the frame guard.** Rule 18 watches `cadre::data::db(cx)`. A `toasty::Db` you cloned into a service or a closure runs outside the open transaction, and nothing stops it. Pass `&mut tx`. |

### The silent ones, in short

| # | In short |
|---|---|
| S1 | No `on_invalid` → inline `422`, no redirect. |
| S2 | Shard inline render = page admission. Authorize inside the shard. |
| S3 | Raw Topcoat routes = your policy, not the tree's. |
| S4 | Successful `-> O` is always `200`. |
| S5 | Signed links replay until expiry; GET ≠ HEAD. |
| S6 | `Validated<T>` + `Cell`/`Mutex` = unchecked change. |
| S7 | Cursor sort ends in a unique column. |
| S8 | A cloned `Db` escapes the transaction. |
