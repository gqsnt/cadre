# Verified Topcoat `0.12.1` & Toasty `0.11.0` Seams

*Cadre design · upstream ground truth · DSL: [2. The `router!` DSL](2-dsl.md) · checks: [2b. Diagnostics](2b-diagnostics.md)*

This page records how Cadre attaches to its two pinned dependencies: `topcoat = "=0.12.1"` and `toasty = "=0.11.0"`, on stable Rust 1.99, Edition 2024.

- **Observed** facts were read from the unpacked registry sources and carry a `file:line` anchor.
- **Cadre rules** are normative design. Nothing on the Cadre side has been implemented or executed.

Neither upstream needs a fork.

Paths are relative to `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`. `TR` = `topcoat-router-0.12.1/src`, `RG` = `topcoat-runtime-grammar-0.12.1/src`, `TS` = `topcoat-session-0.12.1/src`, `TY` = `toasty-0.11.0/src`.

---

## 0. Exact managed layer stack

**Registration order, first to last** (Cadre design obligation):

1. Generated `ManagedAdmissionLayer` at the reserved prefix `/(cadre_managed)` (K01), then generated scoped layers at their longer virtual-group prefixes, with equal-prefix declarations reversed.
2. `LimitLayer`, path `Some("/")` (Cadre).
3. `AuthLayer`, path `Some("/")` (Cadre).
4. `FlashLayer`, path `Some("/")` (Cadre).
5. Native `CookieLayer`, path `Some("/")` (Topcoat).
6. `TraceLayer`, path `None` (Cadre).
7. `ErrorLayer`, path `None` (Cadre). Topcoat has no `ErrorLayer`.
8. `RuntimeLayer`, path `None` (Topcoat).

**Execution order for an ordinary matched request, outside to inside:**

```text
request identity initialization and endpoint/method matching
→ effective OriginPolicy::verify
→ RuntimeLayer → ErrorLayer → TraceLayer
→ CookieLayer → FlashLayer → AuthLayer → LimitLayer
→ ManagedAdmissionLayer at /(cadre_managed)
→ managed scope layers → leaf layers → handler/page with effective layouts
```

Two upstream rules turn the registration order into this execution order (§2, §3):

- Pathless layers run outside all path-bound layers, and among themselves the last registered runs first. Registering Trace, Error, Runtime gives Runtime → Error → Trace.
- Path-bound layers nest from least to most specific prefix, and only ties run last-registered first. The four `/` layers registered Limit, Auth, Flash, Cookie therefore run Cookie → Flash → Auth → Limit. Scope-group prefixes are longer than `/`, so scope layers run inside them.

On **404/405** only pathless layers run (Runtime, Error, Trace), and only after the router-level `OriginPolicy::verify` succeeds; an origin rejection returns upstream's built-in response before any pathless layer (§2). There is no cookie jar, flash, auth frame or limiter.

`ManagedAdmissionLayer` (Cadre rule, K01) is path-bound at `/(cadre_managed)`. Every managed leaf's registered path starts with that group, and it is shorter than every scope, leaf and layout group, so it runs outside all user scope layers, leaf layers and layouts. It requires the private request frame installed by `AuthLayer`; under a raw `RouterBuilder::build()` of `App::router_builder()` the frame is absent and the layer fails closed before any user code runs. Raw routes registered outside `/(cadre_managed)` are unaffected (K09).

---

## 1. Manual registration, no discovery

- `RouterBuilder::layer` is at `TR/builder.rs:168`, `RouterBuilder::build(self) -> Router` at `TR/builder.rs:338`, and the hosting entry `Router::handle(&self, request)` at `TR/router.rs:74`.
- `Page`, `Route`, `Layout` and `Layer` are public traits. `RouteFuture<'cx> = Pin<Box<dyn Future<Output = Result<Response>> + Send + 'cx>>` is defined at `TR/route.rs:31`.
- **Cadre rule:**
  - `App::router_builder() -> Result<RouterBuilder>` registers generated `Page`/`Route`/`Layout`/`Layer` values explicitly. It never calls `.discover()` (K09).
  - `cadre::App::builder(App::router_builder()?, services).build()?` appends the managed layers of §0 and then calls the consuming upstream `build()`.
  - Layer stacks are frozen inside `build()` (`TR/builder.rs:338-490`).

---

## 2. Dispatch and the `OriginPolicy` pre-layer

- `Router::dispatch` (`TR/router.rs:217`) matches the endpoint and method first (`:220-247`). A matched route's shared context is installed between router values and request values (`:236-239`).
- **The origin check runs before every route and pathless layer** (`TR/router.rs:249-255`):

  ```rust
  let result = match origin_policy(&cx).verify(&cx) {
      Ok(()) => next.run(&cx, body).await,
      Err(error) => Err(error.into()),
  };
  ```

  The policy is read from context, so a matched route's policy shadows the router's. `OriginPolicy::verify` returns `Result<(), ForbiddenError>` (`TR/origin.rs:125-130`). `OriginPolicy` is declared at `TR/origin.rs:48`, with `Default` at `:198`.
- **Consequences:**
  - An origin rejection never enters `next.run`, so no layer, including Cadre's `ErrorLayer`, sees it. It always gets upstream's built-in response. Early identity failures and the router panic fallback likewise bypass Cadre's error layer (K20).
  - The default policy can allow an unsafe request with missing origin evidence. **Cadre rule:** unsafe cookie-authenticated operations require an explicit CSRF check.
- **Unmatched requests:** 404 uses `Next::new(&inner.always_layers, Terminal::NotFound)` (`:246`). 405 uses `Terminal::MethodNotAllowed` (`:242`). Only pathless layers run, and only when the router's `OriginPolicy::verify` succeeds (`:249-255`).

---

## 3. Layer selection: specificity first, LIFO only on ties

- `layers_for_path` (`TR/layer.rs:166-185`) keeps layers whose path is `None` or a prefix of the route path, reverses registration order, and then stable-sorts by `path.len() + 1`, with pathless layers counted as 0. So:
  1. pathless layers wrap path-bound layers;
  2. shorter (less specific) prefixes run outside longer ones;
  3. only layers at the **same** path run last-registered first.

  The builder doc states this at `TR/builder.rs:160-167`.
- `always_layers` (pathless only, reversed) is built at `TR/builder.rs:477-482`.
- Route layers are resolved against the **grouped** route path, `layers_for_path(&layers, route.path())` (`TR/builder.rs:397`).
- **Unused-layer panic.** `TR/builder.rs:459-468` asserts `used || path == Path::ROOT`, with the message ``layer with path `{path}` did not match any route, this is likely a mistake``. Layers at `/` are exempt. Group-prefix layers are not.
- **Cadre rules:**
  - Same-node DSL layers execute top-to-bottom, so the macro reverses equal-prefix registrations (K05).
  - C6 rejects dead layers at expansion, so the upstream panic is unreachable for managed layers.
  - Scope layers are registered at scope-group prefixes, never at static public paths. A layer at static `/admin` would not prefix a grouped page path that begins with `/(…)`.

---

## 4. `CookieLayer` is path `/`, not pathless

- Observed at `topcoat-cookie-0.12.1/src/layer.rs:38-40`:

  ```rust
  fn path(&self) -> Option<&Path> { Some(Path::new("/")) }
  ```

  Its `handle` installs a fresh `CookieJarCell` (`:42-44`).
- **Consequences:**
  - `CookieLayer` is **not** in `always_layers`, so the jar does not exist on 404/405.
  - `CookieLayer` runs **inside** every pathless layer, so Trace, Error and Runtime cannot read cookies through it.
  - Cookie changes made on early error paths need the jar to be writable (K19).
- **Cadre rule:** Limit, Auth and Flash are also `Some("/")` and are registered before Cookie, so Cookie runs outermost of the `/` tier and they can use the jar. Session refresh, flash consumption and cookie writes are staged on matched requests while the jar is writable.

---

## 5. Layouts, virtual groups and override lowering

- `layouts_for_path` (`TR/page.rs:279-290`) keeps layouts where `path.starts_with(layout.path())`, then stable-sorts by path length. Among equal paths, the **earlier** registration is outside (`:272-275`). Topcoat has no layout opt-out.
- Layout selection and wrapping: `layouts_for_path(&layouts, page.path())` selects the matched layouts, their context is installed, and the page is wrapped as `PageWithLayouts` (`TR/builder.rs:368-381`).
- `Path::to_matchit_path` strips group segments for the public URL (`TR/path.rs:170-182`). An all-group path normalizes to `/`. `Path::starts_with` compares segment-wise, with groups kept (`TR/path.rs:204`).
- `Path::join` (`TR/path.rs:211-234`): joining the root path onto either side leaves the other path unchanged (`"/settings"` + `"/"` → `/settings`), and a trailing slash on the left side is dropped when segments follow it (`"/settings/"` + `"/export"` → `/settings/export`). Cadre's scope/leaf path joining uses exactly these semantics ([2 §2.5](2-dsl.md#binding-rules)).
- Segment validation `validate_segment` (`TR/path.rs:818`) requires a capture `{name}` / `{*name}` to occupy the whole segment, rejects empty segments and checks the closing brace. **Cadre rule:** the macro applies the same rules at expansion before the `matchit` check (C3-15).
- **Cadre rule (T3)** ([2 §2.7](2-dsl.md#27-lowering-onto-topcoat)):
  1. The page path is the root group, then the scope groups, then a unique leaf group, then one group per element of the **effective** layout chain, then the public path.
  2. Each layout is registered at its page-specific prefix.
  3. Scope layers are registered at scope-group prefixes, and leaf layers at the leaf prefix.

  `override layout ui::bare` and `override layout none` therefore drop outer layouts without dropping any ancestor layer. A raw `/` layout is never registered.

---

## 6. Endpoints, duplicates and HEAD

- Endpoints are keyed by the group-stripped path. Duplicates are `assert!`ed: ``duplicate any-method route registered for `…` ``, ``route `…` registers no methods``, and a per-method duplicate check (`TR/builder.rs:425-448`). **Raw duplicates panic.**
- After registration, every endpoint calls `alias_head_to_get` (`TR/builder.rs:470-472`). That function points HEAD at GET unless an explicit HEAD exists (`TR/endpoint.rs:125-130`).
- The locked matcher is `matchit` 0.9.2 (`topcoat-router-0.12.1/Cargo.lock:444`).
- Topcoat's default trailing-slash policy is `TrailingSlash::Redirect` (`TR/trailing_slash.rs:36-37`, `Strict` at `:43`), set through `RouterBuilder::trailing_slash` (`TR/builder.rs:239`).
- **Cadre rule (C5/K04):** expansion checks stripped literal endpoints and matcher-spelling conflicts across all methods. `App::router_builder()` preflights opaque native identities and returns `Err` instead of panicking. `cadre::App::build()` installs `TrailingSlash::Strict`; `App::router_builder()` alone leaves Topcoat's `Redirect` default.

---

## 7. `RouteId`, `is_current` and links

- `Route::is_current` is `route(cx).id() == self.id()` (`TR/route.rs:86-88`). `route(cx)` (`TR/router.rs:378`) **panics** when no route matched (404/405). `try_route(cx) -> Option<&dyn Route>` is at `TR/router.rs:389`.
- **Cadre rule (K08):** generated handles share the leaf's `RouteId` with the registered page or route, and implement `is_current` through `try_route(cx)`. A missing match returns `false`.
- `link_attrs(cx, href: impl AttributeValueViewParts, prefetch)` is at `topcoat-runtime-0.12.1/src/link.rs:72`. The `link` component separately requires `H: AttributeValueViewParts + Send` (`link.rs:102`). **Cadre rule:** `RouteUrl` from `href()` and `SignedHref` from `signed()` implement `AttributeValueViewParts + Send`, so both plug into either.
- Path parameters are read with `path_param_segment(cx, name)` (`TR/path_param.rs:47`) and catch-alls with `path_param_segments(cx, name) -> CatchAllSegments` (`TR/path_param.rs:61`).
- Body types are `content::multipart::Multipart` (`TR/content/multipart.rs:61`) and `content::Form<T>` (`TR/content/form.rs:57`). `AsyncIntoResponse` is declared at `TR/response.rs:87`. `see_other` is at `TR/error/redirect.rs:161`.

---

- **Feature gates.** The plain `topcoat = "=0.12.1"` pin does not enable `multipart`, `tower` or `sse` by default (`topcoat-0.12.1/Cargo.toml:191`, `:227`, `:232`). `body multipart(..)` requires `topcoat/multipart`; Tower service/layer adapters require `topcoat/tower`; server-sent-event responses require `topcoat/sse`. **Cadre rule:** the proposed Cadre features `multipart`, `tower` and `sse` forward exactly these upstream features, and docs that use them name the feature at the use site.

---

## 8. Shard and procedure: two execution paths

**`#[shard]` (`RG/shard.rs`):**

- Default prefix `const SHARD_ROUTE_PREFIX: &str = "/_topcoat/runtime/shards"` (`:19`).
- **Path (a), inline.** The component face returns `ShardScope::new(…, #url, …)` (`:116-135`, call at `:126`). It runs the handler in the **enclosing page's** `Cx`, layers and context, and its POST wrapper never runs.
- **Path (b), re-render POST.** An `impl Route` with `Methods::Only(&[Method::POST])` (`:156-166`, at `:164`) is dispatched independently through the router.
- The stable ID is `static ID: LazyLock<RouteId>` (`:224-225`).

**`#[procedure]` (`RG/procedure.rs`):**

- Prefix `/_topcoat/runtime/procedures` (`:20`).
- POST-only at `:159`. The surrogate is `ProcedureSurrogate::new(#ident, #url)` at `:197`.
- `LazyLock` ID at `:212-213`.

**Default suffix.** `EndpointPath::resolve` (`RG/common/endpoint_path.rs:25-33`) formats `{prefix}/{:016x}`, a 16-hex-digit hash of source file, line, column and identifier. A declared static path is preferable when the URL must stay stable across releases.

**Cadre rule (K06), `ScopedRoute<R>`:**

1. `path()` prefixes **only virtual groups**, so the stripped path equals the baked `#url`. Static public scope prefixes are **not** prepended.
2. `id()` delegates.
3. `handle()` delegates.
4. Native context is installed before managed metadata.

Path (b) then receives the scope's group-prefix layers and managed admission, and startup verifies POST-only, ID and URL (C7-04). Path (a) only ever sees the page's admission. **Sensitive shared reads and writes therefore authorize inside the service on both paths.** A running sensitive subscription must reauthorize before disclosure, or terminate on expiry or revocation.

---

## 9. `RuntimeLayer` and the rewrite loop

- `impl Layer for RuntimeLayer` has `path() -> None` (`topcoat-runtime-0.12.1/src/layer.rs:96-99`). Its doc says "Add it after your application's pathless layers so they receive the rewritten `GET`" (`:41-42`).
- A rewrite bubbling out of the chain discards that dispatch and redispatches with a fresh context (`TR/router.rs:156-199`, comment at `:186`). The redispatch repeats the origin check and admission.
- **Cadre rule:** `cadre::App` registers `RuntimeLayer` last, so it runs outermost. Rewrite control errors are passed through untouched.
- **WebSocket handshake ordering.** `RuntimeLayer` is pathless and runs outside the `/` tier, so its WebSocket upgrade handshake (socket handshake context, `topcoat-runtime-0.12.1/src/layer/socket.rs:116`) is handled **before** `AuthLayer` and `LimitLayer` run for that request. Per-render runs inside the socket are dispatched through the router and do pass the managed layers (and the socket run allowlist at `socket.rs:108` excludes `X-CSRF-Token`, just as `browser/src/surrogate/procedure.ts:13` and `browser/src/render/shard.ts:58` send `Content-Type: application/json` without `_csrf` or `X-CSRF-Token`). **Cadre rule:** the handshake itself is not an admission point; a sensitive `live!` region authorizes **before** the first emission with `authorize` and reauthorizes **before each later emission** with the un-memoized `cadre::auth::reauthorize` / `reauthorize_in` ([3. Auth](3-auth.md), [5. System](5-system.md)).

---

## 10. Final response conversion; no upstream `ErrorLayer`

- `respond` (`TR/error.rs:40`) and the private `error_into_response` (`TR/error.rs:55`) perform final conversion after the layer chain. Unrecognized error types become 500.
- Topcoat performs final response conversion, applies pending headers, then optionally compresses.
- **Cadre rule (K20):** Cadre's own pathless `ErrorLayer` inspects `Next::run`'s `Result`. A matched error uses the effective format. An unmatched 404/405 negotiates from `Accept`, with HTML as the fallback for an absent or wildcard header.
- Cadre preserves `Allow`, `Location`, challenges, `Retry-After` and pending cookies.
- A committed stream cannot acquire a new status, redirect header or cookie.

---

## 11. Session rotation and clock

- `async fn rotate(cx: &Cx) -> Result<Option<Rotation>>` (`TS/session.rs:93-110`), observed order:
  1. read the old token (`:94`);
  2. `Token::random()` (`:97`);
  3. build `Rotation { revoked: old.hash(), session }` (`:98-104`);
  4. `token_store(cx).write(cx, token.clone(), lifetime(cx))` (`:105-107`);
  5. `state(cx).set(Some(token))` (`:108`).

  The doc says the caller must revoke the old record (`:86-89`).
- Native expiry is `SystemTime::now() + lifetime(cx)` (`TS/session.rs:125-127`). It is hard-coded, with no injection.
- Token API: `Token::new(bytes: [u8; 32])` (`TS/token.rs:19`), `Token::random()` (`:30`) and `Token::hash(&self) -> TokenHash` (`:67`).
- **Cadre rule:** the managed protocol uses fallible randomness with `Token::new` and `Token::hash`, and commits the replacement and the revocation together in one Toasty transaction. It then stages the cookie while the jar is writable. Persisted deadlines come from Cadre's `Clock`, and native `Session.expires_at` is not trusted for expiry. A failed delivery can require a fresh login, because a database commit and browser receipt cannot be atomic. Only SHA‑256 token hashes are persisted (K10).

---

## 12. Toasty `0.11.0`

### Cursor pagination: `toasty::stmt::Page`

- The generated model method `fn paginate(self, per_page: usize) -> toasty::stmt::Paginate<M>` is emitted at `toasty-macros-0.11.0/src/model/expand/query.rs:140`.
- `Paginate<M>` is declared at `TY/stmt/paginate.rs:46`. `async fn exec(mut self, executor: &mut dyn Executor) -> Result<Page<M::Output>>` is at `:213`.
- `Page<M>` is declared at `TY/stmt/page.rs:28`, with `pub items: Vec<M>` at `:30` and `pub next_cursor: Option<stmt::Value>` at `:36`. Methods include `has_next()` (`:58`) and `next(&self, executor)` (`:85`). The page also exposes `prev_cursor`, `has_prev` and `prev`.
- A short page may still have a cursor, and a full SQL page can lead to an empty next page. Backward traversal depends on the backend's `backward_pagination` capability.
- **Cadre rule:** use a positive bounded size and a stable total ordering on an unlimited base query. The HTTP cursor is opaque and bound to tenant, filter, ordering, direction and page size. Numbered admin pages use limit/offset with a separately scoped count. **There is no second generic Cadre `Page<T>`.**

### Raw SQL: `toasty::sql`

- `toasty::sql::statement(sql)` (`TY/sql.rs:102`) and `toasty::sql::query(sql)` (`TY/sql.rs:121`) construct **builders**; neither returns a result itself. Values are added with `.bind(v)`, and the awaited `.exec(executor).await` yields the result: `Result<u64>` affected rows for a statement builder, `Result<Vec<toasty::stmt::Value>>` for a query builder.
- Bind syntax: SQLite `?1`, PostgreSQL `$1`, MySQL `?`. DynamoDB has no SQL placeholder capability.
- **Cadre rule:** use the same `Db`, `Connection` or `Transaction` executor as the surrounding operation.

### Transactions

- `async fn transaction(&mut self) -> Result<Transaction<'_>>` on `Db` is at `TY/db.rs:140`.
- `commit(mut self)` (`TY/db/tx.rs:183`) and `rollback(mut self)` (`:199`) consume the transaction. `impl Drop` rolls back an uncommitted transaction (`:219`). Nested transactions use savepoints.
- **Cadre rule:** `cadre::jobs::enqueue_in(tx: &mut toasty::Transaction<'_>, …)` writes through the business transaction (K24). Never reacquire a pooled connection for an atomic sub-operation.

### Test database and models

- `Db::push_schema(&self)` is at `TY/db.rs:103`. `DbBuilder::models(&mut self, ModelSet)` is at `TY/db/builder.rs:78`.
- The in-memory SQLite pool caps at one connection: `max_connections` → `matches!(self, Self::InMemory).then_some(1)` (`toasty-driver-sqlite-0.11.0/src/lib.rs:124-126`).
- Toasty's `record_not_found` discriminator is `is_record_not_found(&self)` (`toasty-core-0.11.0/src/error/record_not_found.rs:51`). It is the only Toasty error Cadre maps to 404.

### Field types

The `Vec<u8>` byte field is implemented at `TY/schema/field.rs:172-207`, and scalar lists such as `Vec<String>` through `impl_scalar!` at `TY/schema/field.rs:368-384`. `jiff::Timestamp` is behind the `jiff` feature (`TY/schema/jiff.rs:60`) and depends on the **jiff 0.2** line (`jiff = "0.2.23"`, optional, `toasty-0.11.0/Cargo.toml:165-166`). Cadre's `Clock::now_utc() -> jiff::Timestamp` must use that same type.

### Locking

The typed statement surface has no public `FOR UPDATE SKIP LOCKED`. Row locking appears only inside the optimistic-update planner (`TY/engine/plan/statement.rs:1338`). Day‑1 SQLite claims use a short immediate writer transaction, a conditional transition and an affected-row check.

---

## 13. Clock ownership summary

| Component | Clock |
|---|---|
| `cadre-auth`, signed URLs, flash, scheduler | Injected `Clock`. UTC wall time for stored deadlines, monotonic time for local intervals. Expired at `now >= expires_at`. |
| `topcoat-session` native expiry | `SystemTime::now()` (`TS/session.rs:125-127`). Cadre ignores it for its own deadlines. |
| `jiff::Timestamp::now()` | System clock (`jiff-0.2.46/src/timestamp.rs:390`). Never used in Cadre expiry logic. |
| `topcoat-mail` | Defaults to system time. `.date(SystemTime)` is at `topcoat-mail-0.12.1/src/mail.rs:300`. |

---

## Not verified here

- Garde, Moka, Governor and the PostgreSQL, DynamoDB and Turso Toasty drivers are not unpacked locally.
- The OpenAPI generator behaviour cited in [2 §2.9](2-dsl.md#output-3--route-description) was read from the **reference checkout** (`ref/topcoat/crates/topcoat-openapi/src/generate.rs:32`), not from a registry artifact; it has not been checked against a published `topcoat-openapi` release.
- The WebSocket handshake ordering in §9 is inferred from `RuntimeLayer` being pathless plus the socket handshake context at `topcoat-runtime-0.12.1/src/layer/socket.rs:116`; no request was dispatched.
- The ledger cites `topcoat-runtime-grammar`'s procedure expansion at `procedure.rs:152` and the shard expansion at `shard.rs:115`. This page cites the narrower lines checked directly.
- No Cadre code exists, so every **Cadre rule** above is an M0–M2 gate obligation, not an observation.
