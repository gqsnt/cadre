# 2. The `router!` DSL

*Cadre design · chapter 2 · [index](../README.md) · prev: [1. Why](1-why.md) · next: [3. Auth & Permissions](3-auth.md)*

The complete specification of `cadre::router!`: its grammar, inheritance rules, handler contract, the three artifacts it generates, and the compile-time guarantees it enforces.

---

## 2.1 Design rule

Borrowed directly from Concord:
- **The signature is for the human and the caller.** It names the route and its typed inputs (`id: u64`, `status?: OrderStatus`, `input: RefundForm`).
- **The block is for the wire and policy.** It declares where inputs come from (`query`, `body`, `header`, `cookie`) and what governs the route (`access`, `limit`, `layout`, `layer`, `format`, `on_invalid`, `meta`).
- **The macro owns the tree and nothing else.** Every behavior (`CookieLayer`, `Authenticated`, `Perm::BillingRefund`, `RateLimit`, `form`, `json`, `orders::show`) is an ordinary Rust value, type, or function.

---

## 2.2 Grammar

```ebnf
router_block := vis "router" Ident "{" scope_item* "}"

scope_item   := path_stmt
              | layout_stmt
              | layer_stmt
              | access_stmt
              | limit_stmt
              | format_stmt
              | meta_stmt
              | part_def
              | scope_def
              | leaf_def

path_stmt    := "path" StringLit ";"
layout_stmt  := ["override"] "layout" (ExprPath | "none") ";"
layer_stmt   := "layer" Expr ";"
access_stmt  := ["override"] "access" Expr ";"
limit_stmt   := ["override"] "limit" (Expr | "none") ";"
format_stmt  := ["override"] "format" ("Html" | "Json" | Expr) ";"
meta_stmt    := "meta" Expr ";"

part_def     := "part" Ident "(" param_list? ")" "{" wire_item* "}"
scope_def    := "scope" Ident "{" scope_item* "}"

leaf_def     := page_def | route_def | shard_def | proc_def

page_def     := "PAGE" Ident "(" param_list? ")" StringLit "=>" ExprPath (";" | "{" leaf_item* "}")
route_def    := Method Ident "(" param_list? ")" StringLit ("->" Type)? "=>" ExprPath (";" | "{" leaf_item* "}")
shard_def    := "shard" ExprPath (";" | "{" policy_item* "}")
proc_def     := "procedure" ExprPath (";" | "{" policy_item* "}")

Method       := "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"

param_list   := param ("," param)* ","?
param        := Ident "?"? ":" Type
              | ".." Ident                                 // expands a `part`

leaf_item    := wire_item | policy_item
wire_item    := query_stmt | body_stmt | header_stmt | cookie_stmt
policy_item  := access_stmt | limit_stmt | layout_stmt | layer_stmt | format_stmt | meta_stmt | on_invalid_stmt

query_stmt   := "query" "{" (field_map ";")* "}"
header_stmt  := "header" "{" (field_map ";")* "}"
cookie_stmt  := "cookie" "{" (field_map ";")* "}"
field_map    := Ident | StringLit "=" Ident                // e.g. `"q" = search;`

body_stmt    := "body" ("form" | "json" | "form_raw" | "json_raw" | "multipart" | "raw") "(" Ident ")" ";"
on_invalid_stmt := "on_invalid" ExprPath ";"               // explicit fallback route for browser form errors
```

---

## 2.3 Scoping & inheritance semantics

Every `scope foo { ... }` creates:
1. A **logical grouping** in the generated frontend handle tree (`App::foo()`).
2. A **Topcoat virtual group segment** `/(foo)` prepended to all paths inside it. Topcoat strips `(foo)` from the public HTTP URL (`to_matchit_path`) while preserving it for `layers_for_path` and `layouts_for_path`.
3. An optional **URL path prefix** if `path "/orders";` is written inside the scope. A `scope` without `path` adds zero URL segments (like Topcoat's `_group` convention, without forcing directory structure).

### How each directive inherits downward

| Directive | Default behavior in child scope / leaf | Replacing / opting out |
|---|---|---|
| `path` | Concatenated onto parent path (`"/orders"` + `"/{id}"` → `"/orders/{id}"`). | Always relative to parent (no silent root reset). |
| `access` | **Conjunctive (`AND`)** with parent `access`. Adding `access Perm::BillingRefund;` inside `access Authenticated;` evaluates `Authenticated AND Perm::BillingRefund`. | **`override access Public;`** explicitly replaces the inherited chain. Loosening security can never happen silently. |
| `layout` | **Nests inside** parent layout (root → admin_shell → page). Applies to `PAGE` leaves only; HTTP routes, shards, and procedures skip layouts. | **`override layout none;`** or **`override layout ui::bare;`** replaces inherited layouts for this subtree. |
| `layer` | **Appends** inside parent layers. Within one scope, top-to-bottom order equals outermost-to-innermost execution order (the macro reverses same-path registrations to counteract Topcoat's LIFO rule). | Layers do not silently drop; move a route to a sibling scope if it should not run an outer layer. |
| `limit` | Inherited from parent; a child `limit` replaces the parent limit **only with `override limit ...;`** (or stacks if explicitly composed via `RateLimit::both(...)`). | **`override limit none;`** disables an inherited rate limit (e.g. a signed webhook). |
| `format` | Inherited from parent (default `Html` at root). Controls error negotiation (`Html` error page/redirect vs RFC 9457 `Json` problem details) and default `-> T` serialization. | **`override format Json;`** or **`override format Html;`**. |
| `meta` | Inherited and merged (Topcoat `Metadata` / OpenAPI tags & summaries); closest wins per field. | Shadowed per field naturally. |

---

## 2.4 Handler signature contract

Handlers remain **ordinary Rust `async fn`s** with zero routing macros:

```rust
// Declared in router!:
// PAGE index(status?: OrderStatus, ..pagination) "/" => orders::index { query { status; } }
// where pagination has (page?: u32, per_page?: u32)

pub async fn index(
    cx: &Cx,
    status: Option<OrderStatus>,
    page: Option<u32>,
    per_page: Option<u32>,
) -> Result<impl View> { ... }
```

### Strict binding rules
1. **First parameter is always `cx: &Cx`** (matches Topcoat).
2. **Remaining parameters follow exact declaration order** from the `router!` signature (with `..part` expanded in place).
3. **Optional params (`name?: T`)** become `Option<T>` in the handler signature. Required params (`name: T`) become `T`.
4. **Every signature parameter must map to exactly one wire source:**
   - `{name}` or `{*name}` in the URL path (`FromStr` or `CatchAllSegments`), OR
   - `query { ... }` (`serde::Deserialize`), OR
   - `body form(x)` / `body json(x)` (`Deserialize + garde::Validate`), OR
   - `body form_raw(x)` / `body json_raw(x)` (`Deserialize` only — explicit opt-out), OR
   - `body multipart(x)` (`topcoat::router::content::Multipart`) / `body raw(x)` (`topcoat::router::Body`), OR
   - `header { ... }` / `cookie { ... }`.
5. **Authentication is read from `cx`**, not injected as a fragile positional parameter:
   - `cadre::auth::user::<User>(cx)` returns `&User` synchronously inside any `Authenticated` route (guaranteed loaded & memoized by `AuthLayer`), or `cadre::auth::try_user::<User>(cx) -> Option<&User>` on `Public` routes.
   - Changing a scope's `access` never breaks handler parameter lists.
6. **Return types:**
   - `PAGE` handlers return `Result<impl View>`.
   - `GET`/`POST`/etc. without `-> OutTy` return `Result<impl AsyncIntoResponse>` (e.g. `SeeOther`, `Response`, `StatusCode`, `Json<T>`).
   - `GET`/`POST`/etc. with `-> OutTy` return `Result<OutTy>` and Cadre serializes `OutTy` according to the scope's `format` (e.g. `Json(out)` when `format Json`), while also capturing `OutTy` for OpenAPI 3.1 and typed `TestApp` response decoding!

---

## 2.5 The three generated outputs

Given `router! { pub router App { ... } }`, the macro emits one module/struct family providing three coordinated surfaces:

### Output 1 — Backend Topcoat Router

```rust
impl App {
    /// Full built Topcoat Router (manual registration, never `.discover()`).
    pub fn router() -> topcoat::router::Router { ... }

    /// Door down: obtain the pre-populated Topcoat RouterBuilder before `.build()`.
    pub fn router_builder() -> topcoat::router::RouterBuilder { ... }
}
```

How each node lowers onto Topcoat `0.12.1` ([seams.md](seams.md)):
- `PAGE` → generated `impl topcoat::router::Page` holding a static `LazyLock<RouteId>`, path with virtual groups, merged `ContextMap` (`Access`, `RateLimit`, `Format`, `RouteMeta`), and wrapper invoking path/query extraction → handler.
- `GET`/`POST`/etc. → generated `impl topcoat::router::Route` with the same `RouteId` and path/query/body/validation wrapper.
- `layout` → `LayoutFn` registered at the scope's virtual-group path prefix (or `override layout none` handled via a layout-boundary marker on `CadrePage` so outer layouts are skipped cleanly!).
  - *Important verified detail:* Topcoat's `layouts_for_path` matches all layouts whose path prefixes `page.path()`. Therefore, for `override layout none` (or `override layout ui::bare`) to skip an outer root layout, Cadre scopes the root layout under a virtual group (or registers explicit per-scope layout wrappers) rather than attaching a raw `/` layout that cannot be escaped! That keeps `override layout` 100% honest without hacking Topcoat.
- `shard` / `procedure` → `ScopedRoute<R>` prepending the scope's virtual groups `/(admin)/(orders)` onto `R::path()` so the served HTTP URL stays untouched while layers & `Access` apply.

### Output 2 — Frontend Route Handles (Links, Forms, Active State & `.can(cx)`)

Every `scope` generates a zero-sized accessor (`App::admin().orders()`). Every leaf generates a typed handle:

- **Crucial separation of URL handle vs Body:**
  - Constructing a route handle takes **only required path parameters**:
    `let refund = App::admin().orders().refund(order.id);`
  - You do **not** pass a `RefundForm` body just to render `<form action=(refund.href())>`!
  - Optional query parameters are chainable builder methods:
    `let url = App::admin().orders().index().status(OrderStatus::Open).page(2);`
- **Methods on every generated route handle:**
  - Implements `topcoat::view::AttributeValueViewParts` and `topcoat::view::NodeViewParts` → passes directly into `<a href=(url)>`, `<form action=(refund)>`, and `topcoat::runtime::link(href: url, ...)`.
  - `.method() -> http::Method` (for `<form method=(refund.method())>`).
  - `.resolve(cx: &Cx) -> String` (for `see_other(url.resolve(cx))`, emails, headers).
  - `.absolute()` / `.fragment("details")` (matching Topcoat `Href` capabilities).
  - `.is_current(cx: &Cx) -> bool` (O(1) `RouteId` comparison via `topcoat::router::route(cx).id()`).
  - **`async fn can(&self, cx: &Cx) -> Result<bool>`** — evaluates the **exact same `Access` rule** attached to this route in the tree!
  - **For `POST`/`PUT`/`PATCH`/`DELETE` routes with a `body`:** `.with_body(input)` returns a `TypedRequest<Input, Output>` consumed by `TestApp::call(...)` (and optional Rust API clients).
- **For `shard` and `procedure` leaves:**
  - `App::admin().orders().search_results().can(cx).await?` lets a page check whether to render a shard or button using the exact same `Access` rule that protects the shard's POST endpoint!

### Output 3 — Route Utilities (`App::describe()`, CLI, OpenAPI, Sitemap)

```rust
pub struct RouteDescriptor {
    pub id: RouteId,
    pub name: &'static str,              // e.g. "admin.orders.refund"
    pub kind: RouteKind,                 // Page | Route | Shard | Procedure
    pub method: Method,
    pub public_path: &'static str,       // "/orders/{id}/refund"
    pub scoped_path: &'static str,       // "/(admin)/(orders)/orders/{id}/refund"
    pub format: FormatKind,              // Html | Json | Custom
    pub access_label: &'static str,      // "Authenticated && Perm::BillingRefund"
    pub limit_label: Option<&'static str>,
    pub has_body: bool,
    pub query_params: &'static [&'static str],
}
```

From `App::describe()`:
- `cargo run -- routes` prints a complete, color-coded route & security table.
- `App::openapi("Backroom", "1.0.0")` feeds `topcoat_openapi` automatically for `format Json` routes (types implementing `schemars::JsonSchema`).
- `App::sitemap(cx)` collects `Public` `PAGE` routes without required path params, plus user-supplied dynamic entries.

---

## 2.6 Compile-time rules & diagnostics

Every mistake below is rejected **at compile time** with a span pointing to the exact line in `router!`:

| Rule | Caught at compile time |
|---|---|
| **C1 (Fail-closed access)** | Any leaf (`PAGE`, HTTP route, `shard`, `procedure`) with no inherited or local `access` fails to compile: *"route `admin.orders.refund` has no `access` rule; add `access Public;` or inherit one from a parent `scope`."* |
| **C2 (No silent weakening)** | Replacing an inherited `access`, `limit`, or `format` without `override` is a compile error (except `access`, which composes via `AND` unless `override` is written). |
| **C3 (Complete parameter binding)** | Every `{param}` in the path must appear in the signature; every signature parameter must be bound to exactly one wire source (`path`, `query`, `body`, `header`, or `cookie`). |
| **C4 (Single body)** | At most one `body` directive per route; `GET`/`HEAD` routes with `body` are rejected. |
| **C5 (No duplicate endpoints)** | Two leaves resolving to the same `(Method, public_path)`—even across different virtual `scope`s—fail at compile time instead of panicking at `RouterBuilder::build()`. |
| **C6 (No dead scopes)** | A `scope` declaring a `layer` or `layout` with zero descendant leaves fails at compile time (preventing Topcoat's runtime panic on unused layers). |
| **C7 (Shard/procedure URL safety)** | Declaring a `path`, `query`, or `body` override on a `shard` or `procedure` leaf is a compile error explaining that Topcoat owns the runtime endpoint wire format and Cadre scopes its layers and `access`. |
| **C8 (Handler signature mismatch)** | Generated typed function pointer coercion ensures the Rust compiler points directly at any mismatch between `router!` inputs/return type and the handler `async fn`. |

---

## 2.7 Signed URLs & Future Modularity

- **Signed URLs (Day 1):** Any route handle provides `.signed(cx, Duration::from_hours(1))` (appending HMAC-SHA256 signature + expiry query parameters), paired with `access SignedUrl;` in `router!` for stateless email verification, unsubscribe, and private download links.
- **Multi-file `subrouter!` / `mount` (Explicitly deferred — Phase 2+):** Day 1 intentionally keeps a single root `router!` tree so the macro sees the entire application surface in one invocation and catches 100% of duplicate paths, dead layers, and access holes at compile time. Modular `subrouter!`/`mount` across files or crates is deferred until after M1–M3 prove the core single-tree DSL.
