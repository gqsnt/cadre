# 1. Why

*Cadre design · chapter 1 · [index](../README.md) · next: [Tour](tour.md)*

Why Cadre exists: the gap between sharp Tokio building blocks (Topcoat + Toasty) and a complete, cohesive web application stack—and why an application's HTTP surface belongs in one tree.

---

## 1.1 The idea

1. **Topcoat** (SSR views, `$(...)` no-WASM signals, shards, procedures) and **Toasty** (async SQL + NoSQL ORM) are deliberately focused Tokio foundations. They will keep strict boundaries around what they own.
2. Building a real product still needs everything *around* them: route locality, authentication, roles & resource policies, form validation & flash state, pagination, file storage, background jobs, caching, rate limiting, config, observability, a CLI, and fast full-stack tests.
3. An application's HTTP surface is a **tree**: layouts, middlewares, authentication, permissions, rate limits, and error formats apply from the root to the leaf.
4. Scattered attributes on handlers (`#[page]`, `#[route]`, `#[layer]`, `.discover()`) lose locality and hide security boundaries. Writing manual builders by hand loses ergonomics and lets frontend links, permission checks, and backend routes drift apart.
5. So Cadre puts the surface in one nested `cadre::router!` description and generates **three things** from it:
   - the **Topcoat backend router** (via Topcoat's manual `Router::builder()`, never `.discover()`),
   - the **frontend route handles** (typed URLs, query builders, form actions, `is_current`, and `.can(cx)` permission checks using the exact same backend rule), and
   - **route utilities** (`describe()`, `app routes`, OpenAPI, sitemaps, and typed `TestApp` calls).
6. **Cadre does not reinvent wheels.** It owns the tree, the integration seams, and the conventions. Topcoat, Toasty, and battle-tested Rust crates (`garde`, `argon2`, `opendal`, `governor`, `moka`, `apalis`, `tracing`, `figment`) do the heavy lifting—and stay directly reachable below.

Two levels follow:
- **Level 1** is the true representation of the application surface (one readable tree) and clean boundaries between inputs, domain rules, and storage.
- **Level 2** is everything Cadre can guarantee because it can reason about Level 1: fail-closed security at compile time, zero-drift UI/API permission checks, zero unguarded shards or procedures, and automatic introspection.

---

## 1.2 The friction in scattered routing

Look at what an application surface actually is:

```text
/                                   CookieLayer, TraceLayer, ui::root
├─ (public)                         Access: Public
│  ├─ GET  /                        pages::home
│  ├─ GET  /login?next              auth::login_page
│  └─ POST /login                   auth::sign_in        [form, 10/min]
├─ (admin)                          Access: Authenticated, ui::admin_shell
│  ├─ GET  /dashboard               admin::dashboard
│  └─ /orders
│     ├─ GET  /                     orders::index        [query: status, page]
│     ├─ GET  /{id}                 orders::show
│     ├─ POST /{id}/refund          orders::refund       [Perm::BillingRefund, form]
│     ├─ SHARD orders::search       orders::search       [inherits admin + orders]
│     └─ PROC  orders::bulk_archive orders::bulk_archive [Perm::OrdersWrite]
└─ /api/v1                          Format: Json, Access: BearerToken, 120/min
   ├─ GET  /orders                  api::orders::list    [query: status, page]
   └─ POST /orders                  api::orders::create  [Perm::OrdersWrite, json]
```

Now compare the two ways people wire this today:

| | Scattered attributes (`#[page]`, `.discover()`) | Manual builder (`Router::builder()`) | Nested tree (`cadre::router!`) |
|---|---|---|---|
| **Locality** | Poor. Surface spread across 40 files. | Medium. Flat list; shared rules repeated or buried in prefix math. | High. Whole app readable in one file. |
| **Security audit** | Hard. Must grep every handler, shard, and procedure. | Hard. Easy to forget a guard on a new route. | Compile-time. Missing `access` fails the build. |
| **Shards & procedures** | Bypass page/layout guards silently via `.discover()`. | Easy to mis-wire paths or forget layers. | Mounted inside their `scope`; inherit `access` & layers automatically. |
| **Frontend ↔ Backend sync** | Links (`href!`) exist, but query/body/permission checks are manual and drift. | Completely manual. | One source of truth: URLs, query params, form methods, and `.can(cx)` come from the same tree. |
| **Handlers** | Coupled to URL/method attributes. | Plain Rust functions, lots of wiring glue. | Plain Rust `async fn`s; zero routing macros on handlers. |

In a nested tree, structure costs indentation—not boilerplate types or directory contortions. Everything that applies to an endpoint sits visibly around it.

---

## 1.3 Validation, newtypes, and the database boundary

A classic Rust trap is collapsing **untrusted input validation** and **database deserialization** into the same type (`email: Email` everywhere). Both extremes fail in production:

1. **Validating inside `serde::Deserialize` on HTTP inputs breaks UX:** serde aborts on the first invalid field. A 5-field form with two mistakes returns a generic parse error instead of a full field-error bag, and drops the user's input before you can re-render the form. Standalone newtypes also cannot express cross-field rules (`password_confirm == password`) or async checks (uniqueness in DB).
2. **Putting validated newtypes (`email: Email`) on Toasty models creates a lose-lose trap:**
   - Validate on every DB read → wasted CPU on large `SELECT`s, *and* one legacy row or a tightened validation rule crashes reads across the app.
   - Skip validation on DB read (`Email::new_unchecked`) → a **lying type** whose invariant is false.

Cadre enforces an honest **two-boundary rule**:

| Boundary | Representation | Why |
|---|---|---|
| **Untrusted HTTP input** (`LoginForm`, `CreateOrder`) | Raw fields + `#[derive(Validate)]` (`garde`), e.g. `#[garde(email)] email: String` | Always deserializes so old input is preserved; collects **all** field errors in one pass; supports cross-field & context rules. `router!` validates before calling the handler. |
| **Database storage** (`#[derive(toasty::Model)]`) | Honest structural types (`email: String`, `id: u64`, `Timestamp`, DB-checked enums) | Fast reads, resilient to evolving rules, zero lying types. |
| **Hard security / protocol sinks** | Real validated newtypes (`Secret`, `topcoat::mail::Mailbox`, `SafeUrl`, `NonZeroU32`, `Money`) | Parsed **once** where violating the invariant is genuinely dangerous. Never constructed via `new_unchecked` from storage. |

---

## 1.4 Strict ownership boundaries

A test for any feature proposed for Cadre: *Does Topcoat or Toasty own it? Does a mature Rust crate already solve the engine?* If yes, Cadre does not rewrite it—Cadre provides the clean seam into `Cx`, `router!`, config, and `TestApp`.

| Owner | What it owns |
|---|---|
| **Topcoat** | `view!`, `#[component]`, `$(...)` signals, `#[shard]`, `#[procedure]`, `Cx`, `#[memoize]`, `Router` engine, `runtime::link`, assets, Tailwind, `topcoat ui`, cookies, session token crypto, mail transport, Fluent l10n, metadata, OpenAPI primitives. |
| **Toasty** | `#[derive(Model)]`, SQL/NoSQL drivers, relations, `.include(...)`, transactions, schema diffing & embedded migrations. |
| **Best-in-class Rust crates** | `garde` (validation), `argon2` (password hashing), `oauth2`/`openidconnect` (SSO), `opendal` (storage), `image` (media), `apalis` (jobs), `moka`/`fred` (cache), `governor` (rate limits), `figment` (config), `tracing` (observability), `clap` (CLI). |
| **Cadre** | 1. **`cadre-router`**: `router!` macro + Topcoat manual-router backend + typed front handles (`.href()`, `.can(cx)`, `.is_current(cx)`) + `describe()` utilities.<br>2. **`cadre-auth`**: Toasty `Session` store, `Access` rules, `Policy<R>`, unforgeable `Auth<P>` capability proofs, password/token/OIDC flows.<br>3. **`cadre-forms`**: `ValidatedForm`/`ValidatedJson`, flash & old-input over `cookie_store`, HTML vs RFC 9457 JSON error negotiation.<br>4. **`cadre-data` & `cadre-testkit`**: Toasty `Page<T>` pagination, factories/seeders, and zero-Docker full-stack `TestApp`.<br>5. **Opt-in batteries**: thin `Cx`-wired crates for `storage`, `jobs`, `cache`, `limit`, and the `App` shell + CLI. |

---

## 1.5 Requirements

| # | Requirement |
|---|---|
| R1 | The entire application surface (pages, APIs, shards, procedures) is visible as one tree in code. |
| R2 | Any endpoint can be understood by reading it and its enclosing `scope`s. |
| R3 | Adding an endpoint is a few lines; scope rules (`access`, `layout`, `layer`, `limit`, `format`) apply automatically. |
| R4 | Every exception to an inherited rule is explicit, never silent. |
| R5 | Security is fail-closed at compile time: no page, route, shard, or procedure can exist without an explicit or inherited `access`. |
| R6 | Frontend links, query builders, form actions, and `.can(cx)` permission checks come from the same tree as the backend router—zero drift. |
| R7 | Handlers are plain Rust `async fn`s with typed arguments—no scattered route/method/query attributes. |
| R8 | Zero fork of Topcoat or Toasty; `router!` compiles directly to Topcoat's manual `Router::builder()`. |
| R9 | Every full-stack feature (HTTP, Toasty DB, Mail, Auth, Storage, Jobs) can be tested in milliseconds via `TestApp` with no Docker and no network. |
| R10 | Every layer has a plain-Rust door down: to Topcoat `RouterBuilder`/`Cx`/`Layer`, to Toasty `Db`, and to each underlying crate. |

---

## 1.6 The bar

> Cadre should feel like it has 40 years of living experience: nothing clever for its own sake, no magic you cannot trace, and no fast-found problem left unanswered.

- **Verified before built:** Every assumption about Topcoat `0.12.1` and Toasty `0.11.0` is checked against their real source ([seams.md](seams.md)) and proven in compiling code before expanding scope.
- **Explicit doors down:** Every opinionated default (Toasty `Session` table, `garde` validation, RFC 9457 JSON errors, `opendal` storage) can be replaced with a plain Rust trait implementation—never a fork of Cadre.
