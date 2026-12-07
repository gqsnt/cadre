# Verified Topcoat `0.12.1` & Toasty `0.11.0` Seams

*Cadre design · ground truth checked against local source before writing code.*

Every claim below was checked directly in Topcoat `0.12.1` (`topcoat-router`, `topcoat-runtime`, `topcoat-runtime-grammar`) and Toasty `0.11.0`. No fork of Topcoat or Toasty is required.

---

## 1. Manual Routing Without Scattered Handler Attributes

**Verified in:** `topcoat-router/src/builder.rs`, `page.rs`, `route.rs`, `layer.rs`.

- `Router::builder()` accepts explicit `.page(impl Page)`, `.route(impl Route)`, `.layout(impl Layout)`, and `.layer(impl Layer)` calls without calling `.discover()` or `module_router!()`.
- `Page`, `Route`, `Layout`, and `Layer` are **public traits**, and Topcoat also provides function-backed wrappers (`PageFn`, `RouteFn`, `LayoutFn`, `LayerFn`).
- **Implication for Cadre:** Handlers stay **plain Rust `async fn`s** with zero `#[page("/...")]`, `#[route("/...")]`, or `#[query_params]` attributes scattered across modules. `cadre::router!` owns the entire surface and implements `Page` / `Route` / `Layout` / `Layer` directly on lightweight generated structs that register into `Router::builder()`.

---

## 2. Mounting `#[shard]` and `#[procedure]` Inside `router!` Scopes (No Silent Auth Bypass)

**Verified in:** `topcoat-runtime/grammar/src/shard.rs`, `procedure.rs`, `topcoat-router/src/builder.rs#L384-L425`.

- Both `#[shard]` and `#[procedure]` generate a marker value implementing `topcoat::router::Route` with method `POST` and a path baked at macro-expansion time:
  - Default shard path: `/_topcoat/runtime/shards/<id>` (or explicit `#[shard("/...")]`).
  - Default procedure path: `/_topcoat/runtime/procedures/<id>` (or explicit `#[procedure("/...")]`).
- Because that URL (`#url`) is embedded directly into the HTML/JS emitted for the browser (`ShardScope::new(..., #url, ...)` and `ProcedureSurrogate::new(..., #url)`), **Cadre must not alter the served HTTP URL of a shard or procedure**.
- **The clean seam in `RouterBuilder::build()`:**
  - Endpoints are keyed by `route.path().to_matchit_path()`, which **strips `(group)` segments**.
  - Layers are matched by `layers_for_path(&layers, route.path())`, which **keeps `(group)` segments**.
- **Implication for Cadre:** Mounting `shard orders::search_results;` inside `scope admin { scope orders { ... } }` wraps the marker in a `ScopedRoute<R>` whose:
  1. `path()` prepends the virtual scope groups—e.g. `/(admin)/(orders)/_topcoat/runtime/shards/<id>`.
     - Served URL stays `/_topcoat/runtime/shards/<id>` (matches browser JS 100%).
     - Every layer registered on `/(admin)` and `/(admin)/(orders)` automatically wraps the shard/procedure POST endpoint!
  2. `context()` merges the scope's `Access`, `RateLimit`, and route context values onto the route.
  3. `handle()` delegates straight to the inner shard/procedure.
- **No `.discover()` is called.** Only shards and procedures explicitly placed in `router!` are exposed.

---

## 3. O(1) `is_current(cx)` and Native `runtime::link` Compatibility

**Verified in:** `topcoat-router/src/route.rs#L86`, `topcoat-runtime/src/link.rs#L72-L107`, `topcoat-router/src/href.rs`.

- `topcoat::runtime::link(href: H, ...)` and `link_attrs(cx, href, prefetch)` accept **any `H: AttributeValueViewParts + Send`**—they are not locked to Topcoat's `href!` macro.
- Topcoat's `Route::is_current(&self, cx)` checks `route(cx).id() == self.id()`.
- **Implication for Cadre:**
  - Each leaf in `router!` owns a shared `RouteId` (allocated once in a `LazyLock<RouteId>` or static). Both the registered Topcoat `Page`/`Route` and the generated frontend handle (`App::admin().orders().index()`) hold that exact `RouteId`, making `.is_current(cx)` an O(1) ID comparison.
  - Every generated route handle implements `AttributeValueViewParts` and `NodeViewParts`, so it passes directly into `<a href=(url)>`, `<form action=(url)>`, and `runtime::link(href: url, ...)` with percent-encoded path segments and serialized query params.

---

## 4. Parameter Extraction Without `path_param!` Boilerplate

**Verified in:** `topcoat-router/src/path_param.rs#L20-L61`, `request.rs#L195-L363`.

- Topcoat exposes `path_param_segment(cx, name)` and `path_param_segments(cx, name)` publicly, plus `request::uri(cx)`, `request::headers(cx)`, and `router::content::{Form, Json}`.
- **Implication for Cadre:** The generated wrapper inside `router!` reads path segments by name, parses them into the declared Rust types (`id: OrderId`, `page?: u32`), deserializes query & body (`form` / `json`), runs `garde` validation, and invokes the user's plain `async fn` handler with typed arguments.

---

## 5. Three Critical Topcoat `0.12.1` Gotchas Caught Upfront

1. **Same-path layer order is LIFO (last-registered runs outermost):**
   - `builder.rs#L163-L166` & `layer.rs#L173-L185`: `.layer(a).layer(b)` at the same path runs `b` outside `a`.
   - **Cadre rule:** `router!` reverses same-scope `layer` statements when emitting `.layer(...)` calls so that top-to-bottom in `router!` matches outermost-to-innermost execution order.
2. **Unused path-scoped layers panic at `RouterBuilder::build()`:**
   - `builder.rs#L461-L468`: any layer with `Some(path)` (other than `/`) that matches zero routes panics.
   - **Cadre rule:** `router!` checks at compile time that any scope declaring a `layer` (or `layout`) contains at least one leaf route/page, turning a runtime panic into a compile error.
3. **`RuntimeLayer` ordering with pathless layers:**
   - `topcoat-runtime/src/layer.rs#L41-L42` & `demos/admin/src/app.rs#L34-L36`: `RuntimeLayer` must be registered *after* application pathless layers (`CookieLayer`, `TraceLayer`, `AuthLayer`) so it runs outermost—rewriting `X-Topcoat-Runtime: true` POSTs and dispatching WebSocket renders *back through* the full application layer stack.
   - **Cadre rule:** `cadre::App` installs `RuntimeLayer` automatically in the right slot; users cannot accidentally misorder it.

---

## 6. Toasty `0.11.0` Seams

**Verified in:** `topcoat/demos/admin/src/db.rs`, `demos/admin/src/features/auth.rs`, `examples/toasty-todo/src/main.rs`.

- `toasty::Db` is cheaply cloneable (`context::<Db>(cx).clone()`) and supports `sqlite::memory:` + `db.push_schema().await?` for instant zero-Docker tests, alongside `toasty::embed_migrations!()` for production.
- `#[derive(toasty::Model)]` works seamlessly across crates when registered with `Db::builder().models(...)`.
- **Implication for Cadre:**
  - Cadre's `auth` crate ships an opinionated Toasty `Session` model (hashed tokens via `topcoat::session`, expiry, rotation) behind an `AuthStore` trait so custom stores remain possible.
  - Cadre's `testkit` spins up `sqlite::memory:` + `db.push_schema()` + Topcoat's `Router::handle(request)` + `topcoat::mail::MemoryTransport` for sub-millisecond full-stack tests.
