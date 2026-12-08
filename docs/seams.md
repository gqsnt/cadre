# Verified Topcoat `0.12.1` & Toasty `0.11.0` Seams

*Cadre design · upstream ground truth · DSL: [2. The `router!` DSL](2-dsl.md) · checks: [2b. Diagnostics](2b-diagnostics.md)*

This page records how Cadre attaches to its two pinned dependencies: `topcoat = "=0.12.1"` and `toasty = "=0.11.0"`, on stable Rust 1.99, Edition 2024.

- **Observed** facts were read from the unpacked registry sources and carry a `file:line` anchor.
- **Cadre rules** are normative design. Nothing on the Cadre side has been implemented or executed.

The observed seams use public upstream entry points. The pinned manifests declare Rust 1.99 for Topcoat and 1.95 for Toasty (`topcoat-0.12.1/Cargo.toml:13-16`, `toasty-0.11.0/Cargo.toml:13-16`). Topcoat's lock resolves `http 1.4.0`, `matchit 0.9.2`, `tokio 1.51.1` and `jiff 0.2.38` (`topcoat-0.12.1/Cargo.lock:715-716,1158-1159,1280-1281,1974-1975`). Toasty's lock resolves `http 1.5.0`, `tokio 1.53.1` and `jiff 0.2.37` (`toasty-0.11.0/Cargo.lock:1777-1778,2172-2173,4346-4347`). The Cadre consumer graph belongs to the Rust 1.99 M0 dry-run.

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
8. `HeadersLayer`, path `None` (Cadre). Writes response-boundary baseline headers (including mandatory non-downgradable `no-referrer` and `private, no-store` on signed leaves) on successes and `ErrorLayer` responses; hosting completes baseline coverage for pre-layer origin/identity rejections and router panics (plus production HSTS at the TLS edge).
9. `RuntimeLayer`, path `None` (Topcoat).
10. `RuntimeUpgradeOriginLayer`, path `None` (Cadre). Runs outermost—before `RuntimeLayer`'s `socket::requested(cx)` check—and requires exact canonical `Origin == public_origin` on every `topcoat-runtime` WebSocket upgrade so route-level bearer `cors` (`OriginPolicy::trust_origins`) can never open a runtime WebSocket. Rejections return a direct `403` `application/problem+json` response (`runtime_upgrade_origin_denied`, with `X-Content-Type-Options: nosniff` and `Cache-Control: private, no-store`), distinguishing Cadre's upgrade gate from Topcoat's plain-text pre-layer `OriginPolicy` rejection.

**Execution order for an ordinary matched request, outside to inside:**

```text
request identity initialization and endpoint/method matching
→ effective OriginPolicy::verify
→ RuntimeUpgradeOriginLayer → RuntimeLayer → HeadersLayer → ErrorLayer → TraceLayer
→ CookieLayer → FlashLayer → AuthLayer → LimitLayer
→ ManagedAdmissionLayer at /(cadre_managed)
→ managed scope layers → leaf layers → handler/page with effective layouts
```

Two upstream rules turn the registration order into this execution order (§2, §3):

- Pathless layers run outside all path-bound layers, and among themselves the last registered runs first. Registering Trace, Error, Headers, Runtime, RuntimeUpgradeOrigin gives RuntimeUpgradeOrigin → Runtime → Headers → Error → Trace.
- Path-bound layers nest from least to most specific prefix, and only ties run last-registered first. The four `/` layers registered Limit, Auth, Flash, Cookie therefore run Cookie → Flash → Auth → Limit. Scope-group prefixes are longer than `/`, so scope layers run inside them.

On **404/405** only pathless layers run (`RuntimeUpgradeOrigin`, `Runtime`, `Headers`, `Error`, `Trace`), and only after the router-level `OriginPolicy::verify` succeeds; an origin rejection returns upstream's built-in response before any pathless layer (§2). There is no cookie jar, flash, auth frame or limiter.

`ManagedAdmissionLayer` (Cadre rule, K01) is path-bound at `/(cadre_managed)`. Every managed leaf's registered path starts with that group, and it is shorter than every scope, leaf and layout group, so it runs outside all user scope layers, leaf layers and layouts. It requires the private request frame installed by `AuthLayer`; under a raw `RouterBuilder::build()` of `App::router_builder()` the frame is absent and the layer fails closed before any user code runs. Raw routes registered outside `/(cadre_managed)` are unaffected (K09).

---

## 1. Manual registration, no discovery

- `RouterBuilder::layer` is at `TR/builder.rs:168`, `RouterBuilder::build(self) -> Router` at `TR/builder.rs:338`, and the hosting entry `Router::handle(&self, request)` at `TR/router.rs:74`.
- `Page`, `Route`, `Layout` and `Layer` are public traits. `RouteFuture<'cx> = Pin<Box<dyn Future<Output = Result<Response>> + Send + 'cx>>` is defined at `TR/route.rs:31`.
- **Cadre rule:**
  - `App::router_builder() -> Result<RouterBuilder>` registers generated `Page`/`Route`/`Layout`/`Layer` values explicitly. It never calls `.discover()` (K09).
  - The root explicitly traverses its `subrouter!` / `mount` plan. Cross-mount C1/C2/C6/C7 use the root const and `__check`. `App::router_builder()?` checks cross-fragment C5 before registration. Ordinary fragments have occurrence-local route IDs, and a duplicate native marker fails preflight.
  - `App::build(services)?` appends the managed layers of §0 and calls upstream `build()`. `cadre::app::build_from(routes, services)` uses the same path after raw additions.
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
  - The default policy can allow an unsafe request with missing origin evidence. **Cadre rule:** unsafe cookie-authenticated operations require explicit CSRF admission. Bodyless unsafe session leaves may consume a bounded URL-encoded `_csrf` field or use `X-CSRF-Token`.
- **CORS.** `OriginPolicy::trust_origins<I>(origins)` takes `IntoIterator` over `Into<String>` items and accepts entire serialized origins (`topcoat-router-0.12.1/src/origin.rs:60-79`). It admits an explicitly trusted origin before consulting fetch metadata. Non-upgrade GET/HEAD/OPTIONS bypass the check (`topcoat-router-0.12.1/src/origin.rs:133-191`). **Cadre rule:** lower `cors` into the matched route's context, leaving session/native origin rules narrow. Generate `OPTIONS` on API paths with `guard none`, public access and no tenant admission. Check requested method and headers and emit `Vary: Origin` plus the allowed origin on allowed CORS responses. Preserve those headers on managed errors and handle pre-layer errors at hosting when applicable.
- **Peer identity.** `RouterBuilder::trusted_proxies` installs `TrustedProxies` (`topcoat-router-0.12.1/src/builder.rs:202-220`). The default trusts zero proxies. It uses `RemoteAddr` as the starting point and walks the configured forwarding chain from the peer toward the first untrusted hop (`topcoat-router-0.12.1/src/proxy.rs:16-34,152-178,216-233`). Application quotas use `request::client_ip` (`topcoat-router-0.12.1/src/request.rs:480-484`). Cadre passes through the native configuration via `AppServices::trusted_proxies`.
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
  - C6 rejects dead layers and layouts at expansion or, across mounts, in the root const, so the upstream panic is unreachable for managed layers.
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
  - `CookieLayer` runs **inside** every pathless layer, so outside layers cannot read the inner jar directly.
  - Cookie changes made on early error paths need the jar to be writable (K19).
- **Cadre rule:** Limit, Auth and Flash are also `Some("/")` and are registered before Cookie, so Cookie runs outermost of the `/` tier and they can use the jar. Session refresh, flash consumption and cookie writes are staged on matched requests while the jar is writable.

---

## 5. Layouts, virtual groups and override lowering

- `layouts_for_path` (`TR/page.rs:279-290`) keeps layouts where `path.starts_with(layout.path())`, then stable-sorts by path length. Among equal paths, the **earlier** registration is outside (`:272-275`). Topcoat has no layout opt-out.
- Layout selection and wrapping: `layouts_for_path(&layouts, page.path())` selects the matched layouts, their context is installed, and the page is wrapped as `PageWithLayouts` (`TR/builder.rs:368-381`).
- `Path::to_matchit_path` strips group segments for the public URL (`TR/path.rs:170-182`). An all-group path normalizes to `/`. `Path::starts_with` compares segment-wise, with groups kept (`TR/path.rs:204`).
- `Path::join` (`TR/path.rs:211-234`): joining the root path onto either side leaves the other path unchanged (`"/settings"` + `"/"` → `/settings`), and a trailing slash on the left side is dropped when segments follow it (`"/settings/"` + `"/export"` → `/settings/export`). Cadre's scope/leaf path joining uses exactly these semantics ([Handler binding](2-dsl.md)).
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
- **Cadre rule (C5/K04):** expansion checks stripped literal endpoints and matcher-spelling conflicts across all methods. `App::router_builder()?` preflights cross-fragment conflicts and opaque native identities before upstream registration. `App::build(services)` installs `TrailingSlash::Strict`; `App::router_builder()` alone leaves Topcoat's `Redirect` default.

---

## 7. `RouteId`, `is_current` and links

- `Route::is_current` is `route(cx).id() == self.id()` (`TR/route.rs:86-88`). `route(cx)` (`TR/router.rs:378`) **panics** when no route matched (404/405). `try_route(cx) -> Option<&dyn Route>` is at `TR/router.rs:389`.
- **Cadre rule (K08):** generated handles share the leaf's `RouteId` with the registered page or route, and implement `is_current` through `try_route(cx)`. A missing match returns `false`.
- `link_attrs(cx, href: impl AttributeValueViewParts, prefetch)` is at `topcoat-runtime-0.12.1/src/link.rs:72`. The `link` component separately requires `H: AttributeValueViewParts + Send` (`link.rs:102`). **Cadre rule:** `RouteUrl` from `href()` and `SignedHref` from `signed()` implement `AttributeValueViewParts + Send`, so both plug into either.
- Path parameters are read with `path_param_segment(cx, name)` (`TR/path_param.rs:47`) and catch-alls with `path_param_segments(cx, name) -> CatchAllSegments` (`TR/path_param.rs:61`).
- Body types are `content::multipart::Multipart` (`TR/content/multipart.rs:61`) and `content::Form<T>` (`TR/content/form.rs:57`). `AsyncIntoResponse` is declared at `TR/response.rs:87`. `see_other` is at `TR/error/redirect.rs:161`.

---

- **Feature gates.** The plain `topcoat = "=0.12.1"` pin does not enable `multipart`, `tower` or `sse` by default (`topcoat-0.12.1/Cargo.toml:191`, `:227`, `:232`). `body multipart(..)` requires `topcoat/multipart`; Tower service/layer adapters require `topcoat/tower`; server-sent-event responses require `topcoat/sse`. **Cadre rule:** the proposed Cadre features `multipart`, `tower` and `sse` forward exactly these upstream features, and `storage` implies `multipart`. Matched context provides the extractor's `BodyLimit` (`topcoat-router-0.12.1/src/body_limit.rs:3-18,99-101`), with a 2 MiB upstream default and 413 on polled bytes over the limit (`topcoat-router-0.12.1/src/content/multipart.rs:65-74,148-210`). Raw `Body` bypasses the extractor (`topcoat-router-0.12.1/src/request.rs:94-106`). C4 requires an explicit effective `body_limit` on both modes. The browser sends `FormData` with `X-CSRF-Token`. Stream `Field::chunk()` to private staging, bound fields and file bytes, and check a strict whole-request transport limit independently of the parser's closing boundary (`multer-3.1.0/src/multipart.rs:249-254,320-335`).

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

Path (b) then receives the scope's group-prefix layers and managed admission, and startup verifies POST-only, ID and URL (C7-04). Path (a) only ever sees the page's admission. **Sensitive shared reads and writes therefore authorize inside the service on both paths.** A native POST that would succeed without minting a proof fails with 500 in `ManagedAdmissionLayer`, unless the handler explicitly calls `global_only(cx)`. Mint the proof in the handler or service before returning a lazy view.

---

## 9. `RuntimeLayer` and the rewrite loop

- `impl Layer for RuntimeLayer` has `path() -> None` (`topcoat-runtime-0.12.1/src/layer.rs:96-99`). Its doc says "Add it after your application's pathless layers so they receive the rewritten `GET`" (`:41-42`).
- A rewrite bubbling out of the chain discards that dispatch and redispatches with a fresh context (`TR/router.rs:156-199`, comment at `:186`). The redispatch repeats the origin check and admission.
- **Cadre rule:** `App::build` registers `RuntimeLayer` right before `RuntimeUpgradeOriginLayer` (§0), so `RuntimeUpgradeOriginLayer` runs outermost before `RuntimeLayer`'s `socket::requested(cx)` check, and `RuntimeLayer` still sits outside all other pathless layers (`Headers`, `Error`, `Trace`) so rewritten `GET` dispatches traverse them cleanly. Rewrite control errors are passed through untouched.
- **WebSocket handshake ordering.** `RuntimeLayer` is pathless and runs outside the `/` tier, so its WebSocket upgrade handshake (socket handshake context, `topcoat-runtime-0.12.1/src/layer/socket.rs:116`) is handled **before** `AuthLayer` and `LimitLayer` run for that request. Per-render runs inside the socket are dispatched through the router and do pass the managed layers (and the socket run allowlist at `socket.rs:108` excludes `X-CSRF-Token`, just as `browser/src/surrogate/procedure.ts:13` and `browser/src/render/shard.ts:58` send `Content-Type: application/json` without `_csrf` or `X-CSRF-Token`). **Cadre rule:** the handshake itself is not an admission point; a sensitive `live!` region authorizes **before** the first emission with `authorize` and reauthorizes **before each later emission** with `authorize(...).fresh()` or `authorize_owned(...).fresh()`. Subscribe before snapshot, filter events to the same target, and terminate on expiry/revocation or shutdown. When `runtime::connected(cx)` is false, Cadre's `subscribe` returns an ended stream (`topcoat-runtime-0.12.1/src/connection.rs:13-42` is the native connection marker, and `topcoat-view-0.12.1/src/internal/live_view.rs:59-113` is live-view stream handling).
- **Browser runtime and assets.** `topcoat::runtime::script()` is a `view!` component. It requires `RuntimeSetup` and emits a module script referencing `runtime::SCRIPT` (`topcoat-0.12.1/src/runtime.rs:12-26`). `AssetBundle::load()` loads the asset directory and catalog, and `RouterBuilderAssetExt::assets(bundle)` registers bundled files and attaches config (`topcoat-asset-0.12.1/src/bundle.rs:13-44`, `topcoat-asset-0.12.1/src/router.rs:61-86`). Cadre loads that bundle when enabling the runtime.
- **Serving & shutdown ownership.** `topcoat::serve_until(listener, service, signal)` (`topcoat-0.12.1/src/serve.rs:44-52`) accepts `impl Into<RouterService>` whose `Service::call` (`topcoat-router-0.12.1/src/service.rs:87-98`) returns `Router::handle` directly with no post-handle finalization hook, and whose HTTP drain (`service.rs:113-198`) does not track upgraded WebSocket tasks (`topcoat-router-0.12.1/src/content/websocket/upgrade.rs:177-207`, `topcoat-runtime-0.12.1/src/layer/socket.rs:36-45`; the native receive loop aborts its runs on exit at `socket.rs:276-290`). **Cadre rule:** `cadre::app::Supervisor` is Cadre's managed production serving adapter—it drives the HTTP accept/drain loop over `Router::handle` + `cadre::http::finalize_response`, owns readiness, worker/cron admission, lease renewal during drain and cancellation at cutoff, and pairs with owned upgraded-socket tracking/close/join or a qualified proxy cutoff. Raw `topcoat::serve` / `serve_until` is an escape hatch that skips `finalize_response`.

---

## 10. Final response conversion; no upstream `ErrorLayer`

- `respond` (`TR/error.rs:40`) and the private `error_into_response` (`TR/error.rs:55`) perform final conversion after the layer chain. Unrecognized error types become 500.
- Topcoat performs final response conversion, applies pending headers, then optionally compresses.
- **Cadre rule (K20):** Cadre's own pathless `ErrorLayer` inspects `Next::run`'s `Result`. A matched error uses the effective format. An unmatched 404/405 negotiates from `Accept`, with HTML as the fallback for an absent or wildcard header.
- Cadre preserves `Allow`, `Location`, challenges, `Retry-After` and pending cookies.
- **Cadre response policy.** `HeadersLayer` applies baseline `nosniff`, referrer policy, HTML frame denial, and `private, no-store` on authenticated leaves. On `signed` leaves, `HeadersLayer` uses `HeaderMap::insert` (replacing all prior values, never appending) to force `Referrer-Policy: no-referrer` and `Cache-Control: private, no-store` over any conflicting headers returned by handlers, `IntoResponseParts`, or inner layers, and attaches a private `SignedLeafHeaders` extension to `response.extensions_mut()`. Because Topcoat's `ResponseHeaders` slot (`TR/response/headers.rs:54,115`, applied at `TR/router.rs:202`) is append-only after layers return, `cadre::http::finalize_response` (invoked immediately after `Router::handle` by Cadre's hosting adapter and `TestApp`; `http::Response` extensions survive `router.rs:202` and `compression.rs:141-155`) strips `SignedLeafHeaders` and re-applies `HeaderMap::insert` for both mandatory headers—closing both `response_headers(cx)` and `try_response_headers(cx)` paths—while also applying baseline `nosniff`, `Referrer-Policy`, and production HSTS on pre-layer/panic responses. Cadre's `clippy.toml` additionally disallows both `topcoat::router::response::response_headers` and `topcoat::router::response::try_response_headers` for callers that pass a raw `Router` straight to `topcoat::serve` without `finalize_response`. A committed stream cannot acquire a new status, redirect header or cookie.
- **CSP.** The HTML swap path emits inline script without a nonce at `topcoat-router-0.12.1/src/content/view.rs:103-129`. Runtime expressions compile with `new Function` at `topcoat-runtime-0.12.1/browser/src/expression/compile.ts:6-13`. Baseline `frame-ancestors 'none'` protects framing. A nonce-only `script-src` cannot support the full 0.12.1 runtime as shipped.

---

## 11. Session rotation and clock

- `async fn rotate(cx: &Cx) -> Result<Option<Rotation>>` (`TS/session.rs:93-110`), observed order:
  1. read the old token (`:94`);
  2. `Token::random()` (`:97`);
  3. build `Rotation { revoked: old.hash(), session }` (`:98-104`);
  4. `token_store(cx).write(cx, token.clone(), lifetime(cx))` (`:105-107`);
  5. `state(cx).set(Some(token))` (`:108`).

  The doc says the caller must revoke the old record (`:86-89`).
- The default cookie `TokenStore` stages the new token at `topcoat-session-0.12.1/src/token/store.rs:149-160`; `CookieLayer` preserves staged writes on errors (`topcoat-cookie-0.12.1/src/layer.rs:42-57`). Native rotation stages before its caller can revoke the old row. The default fixes `override_secure(true)`, `override_path("/")` and `override_prefix_host()` (`topcoat-session-0.12.1/src/token/store.rs:96-102`), including when the base name is changed. `SessionTokenStore::new` takes a custom `TokenStore` (`topcoat-session-0.12.1/src/token/store.rs:13-30,48-55`). **Cadre rule:** use production cookie policy for `Production` (HTTPS) and `Test` (HTTPS fixture); loopback HTTP development needs disjoint `cadre_dev_*` names and a custom store. Qualify that store in M0.
- Native expiry is `SystemTime::now() + lifetime(cx)` (`TS/session.rs:125-127`). It is hard-coded, with no injection.
- Token API: `Token::new(bytes: [u8; 32])` (`TS/token.rs:19`), `Token::random()` (`:30`) and `Token::hash(&self) -> TokenHash` (`:67`).
- **Cadre rule (cookie header presence & generation-safe recovery).** `CookieJar::from_request` (`topcoat-cookie-0.12.1/src/jar.rs:34-42`) silently drops malformed `Cookie` entries via `.flatten()`, and `CookieTokenStore` (`topcoat-session-0.12.1/src/token/store.rs:139`) collapses token decode failures to `None`. `AuthLayer` therefore inspects raw `Cookie` request headers for the profile's session cookie name before consulting the parsed jar: a malformed or unparseable session cookie, or a valid cookie whose token fails decode/lookup/expiry/revocation, fails closed with `401` (never degrading to guest) and **emits no `Set-Cookie` removal** on that `401` so a late concurrent request with a pre-rotation cookie can never delete a freshly rotated replacement cookie. Rotation atomically links `old.replaced_by = Some(new_id)`. Explicit user-initiated recovery (`cadre::auth::session::clear_stale`, e.g. `POST /session/reset`) enforces canonical `Origin == public_origin`, refuses (`409`, no `Set-Cookie`) to clear any valid active session **or** any rotated session with an active `replaced_by` successor, and—only for malformed/unknown/expired/terminally-revoked cookies—adds an explicit expired `Set-Cookie` (`Max-Age=0`) via `CookieJar::add` (not `CookieJar::remove`, which is a no-op for dropped malformed entries).
- **Cadre rule:** the managed protocol uses fallible randomness with `Token::new` and `Token::hash`, and commits the replacement, old-row revocation and `reauth_at` together in one Toasty transaction. It then stages the cookie while the jar is writable. Persisted deadlines come from Cadre's `Clock`, and native `Session.expires_at` is not trusted for expiry. A failed delivery can require a fresh login, because a database commit and browser receipt cannot be atomic. Only SHA‑256 token hashes are persisted (K10).

---

## 12. Toasty `0.11.0`

### Cursor pagination: `toasty::stmt::Page`

- The generated model method `fn paginate(self, per_page: usize) -> toasty::stmt::Paginate<M>` is emitted at `toasty-macros-0.11.0/src/model/expand/query.rs:140`.
- `Paginate<M>` is declared at `TY/stmt/paginate.rs:46`. `async fn exec(mut self, executor: &mut dyn Executor) -> Result<Page<M::Output>>` is at `:213`.
- `Page<M>` is declared at `TY/stmt/page.rs:28`, with `pub items: Vec<M>` at `:30` and `pub next_cursor: Option<stmt::Value>` at `:36`. Methods include `has_next()` (`:58`) and `next(&self, executor)` (`:85`). The page also exposes `prev_cursor`, `has_prev` and `prev`.
- `toasty::stmt::Value` has no Serde impl in 0.11.0 (`toasty-core-0.11.0/src/stmt/value.rs:35-97` and the crate's serialize/deserialize impl inventory). It converts to `Expr` (`toasty-core-0.11.0/src/stmt/expr.rs:774-778`) for typed `.after(...)` and `.before(...)` (`toasty-0.11.0/src/stmt/paginate.rs:127,170`). Cadre encodes supported cursor shapes in a versioned, bounded wire format and validates arity and types on decode.
- A short page may still have a cursor, and a full SQL page can lead to an empty next page. Backward traversal depends on the backend's `backward_pagination` capability.
- **Cadre rule:** use a positive bounded size and a stable total ordering on an unlimited base query. The HTTP cursor is opaque and bound to tenant, visibility scope, normalized filter, ordering, direction and page size. `Paged<F>` removes the cursor before decoding the filter. Numbered admin pages use limit/offset with a separately scoped count. **There is no second generic Cadre `Page<T>`.**

### Raw SQL: `toasty::sql`

- `toasty::sql::statement(sql)` (`TY/sql.rs:102`) and `toasty::sql::query(sql)` (`TY/sql.rs:121`) construct **builders**; neither returns a result itself. Values are added with `.bind(v)`, and the awaited `.exec(executor).await` yields the result: `Result<u64>` affected rows for a statement builder, `Result<Vec<toasty::stmt::Value>>` for a query builder.
- `toasty::Capability::sql_placeholder` describes syntax (`toasty-0.11.0/src/db.rs:14,127-129`, `toasty-core-0.11.0/src/driver/capability.rs:42,517-531,663,765,836,931`): SQLite `?1`, PostgreSQL `$1`, MySQL `?`, DynamoDB `None`. Toasty forwards the supplied SQL. The optional Cadre `sql(&tenant_proof, "... {tenant} ... {1}")` helper renders placeholders and binds the tenant.
- **Cadre rule:** use the same `Db`, `Connection` or `Transaction` executor as the surrounding operation.

### Transactions

- `async fn transaction(&mut self) -> Result<Transaction<'_>>` on `Db` is at `TY/db.rs:140`.
- `commit(mut self)` (`TY/db/tx.rs:183`) and `rollback(mut self)` (`:199`) consume the transaction. `impl Drop` rolls back an uncommitted transaction (`:219`). Nested transactions use savepoints.
- `Db::transaction_builder().mode(TransactionMode::Immediate).begin().await` uses `toasty_core::driver::operation::TransactionMode::Immediate`, defined at `toasty-core-0.11.0/src/driver/operation/transaction.rs:55-70` and re-exported at `toasty-core-0.11.0/src/driver/operation.rs:38-39`. The builder is at `toasty-0.11.0/src/db.rs:150-152` and `toasty-0.11.0/src/db/tx.rs:59-77`. The SQLite driver uses the transaction serializer and executes its result (`toasty-driver-sqlite-0.11.0/src/lib.rs:282-295`, `toasty-sql-0.11.0/src/serializer.rs:258-265`). Unsupported drivers reject the mode.
- **Cadre rule:** `db(cx)` returns an owned `toasty::Db` (`Arc`-backed `Clone`), and `begin(cx, &mut db)` / `begin_immediate(cx, &mut db)` borrow `db` cleanly while marking the request frame. A stray `db(cx)` or nested begin fails with 500 while the guard lives. `AuthBackend` reads grants and credential restrictions through the supplied transaction during `proof.recheck(&mut tx)`. Qualify revocation and record version contention with two distinct file-backed SQLite connections.
- **Cadre rule:** `cadre::jobs::enqueue_in(cx, &mut tx, …)` (and `JobCx::enqueue_in(&mut tx, …)` in workers / `TestApp::enqueue_in(&mut tx, …)` in standalone test fixtures) writes through the business transaction (K24), reading the registered job table and injected `Clock` from the explicit context. Never reacquire a pooled connection for an atomic sub-operation.

### Test database and models

- `models!` expands to `toasty::ModelSet` (`toasty-0.11.0/src/schema/register.rs:44-52,107-143`). `ModelSet` exposes owning `IntoIterator`, `contains(ModelId)` and `add(Model)`. `add` replaces an existing ID (`toasty-core-0.11.0/src/schema/app/model.rs:55-105`). `Db::builder().models(set)` replaces the builder's set (`toasty-0.11.0/src/db/builder.rs:78-81`). Cadre merges by iterating the framework set, checking `contains(model.id())` and erroring on collision before `add(model)`. Pass the result **once** to `.models(...)`, with the same registration for serving, migrations and `TestApp`. The wildcard uses Toasty's own registration inventory and `CARGO_PKG_NAME`; explicit model paths also work and avoid relying on wildcard crate-name lookup with renamed dependencies. Check physical table conflicts separately from model ID collisions.
- `Db::push_schema(&self)` creates fixture tables and indexes (`toasty-0.11.0/src/db.rs:102-105`). `connect` assembles and connects the pool. With `migration`, `embed_migrations!()` returns a `MigrationSet` and `.apply(&db)` skips recorded IDs (`toasty-0.11.0/Cargo.toml:51-65`, `toasty-0.11.0/src/migration/embed.rs:52-82`, `toasty-macros-0.11.0/src/embed_migrations.rs:12-63`). SQLite applies each migration and its history insert together (`toasty-driver-sqlite-0.11.0/src/lib.rs:338-420,435-445`). Use a single migrator or a deployment lock. The ID scan is not a concurrency lock or checksum. Qualify fresh installs and upgrades.
- The in-memory SQLite pool caps at one connection: `max_connections` → `matches!(self, Self::InMemory).then_some(1)` (`toasty-driver-sqlite-0.11.0/src/lib.rs:124-126`).
- Toasty's `record_not_found` discriminator is `is_record_not_found(&self)` (`toasty-core-0.11.0/src/error/record_not_found.rs:51`). It is the only Toasty error Cadre maps to 404.

### Field types

The `Vec<u8>` byte field is implemented at `TY/schema/field.rs:172-207`, and scalar lists such as `Vec<String>` through `impl_scalar!` at `TY/schema/field.rs:368-384`. `jiff::Timestamp` is behind the `jiff` feature (`TY/schema/jiff.rs:60`) and depends on the **jiff 0.2** line (`jiff = "0.2.23"`, optional, `toasty-0.11.0/Cargo.toml:165-166`). Cadre's `Clock::now_utc() -> jiff::Timestamp` must use that same type.

- **Typed IDs and enums.** `#[derive(toasty::Embed)]` supports one-field tuple-newtype IDs on `#[key] #[auto]` via indexability and `Auto` forwarding (`toasty-macros-0.11.0/src/lib.rs:1037-1058`, `toasty-macros-0.11.0/src/model/expand.rs:436-509`). Unit enums use a scalar discriminant, with default snake-case string labels (`toasty-macros-0.11.0/src/model/expand.rs:241-312`, `toasty-macros-0.11.0/src/model/schema/model.rs:479-508`). Model-level composite `#[unique(...)]` is supported at `toasty-macros-0.11.0/src/model/schema/model.rs:244-248`.
- **SQLite range and versions.** SQLite's binder casts `u64` to `i64` (`toasty-driver-sqlite-0.11.0/src/value.rs:86-93`). Keep typed IDs and versions in the signed storage range and use `i64::try_from` at raw SQL binds. Instance `#[version]` updates add the version condition and increment (`toasty-macros-0.11.0/src/model/expand/update.rs:79-112`, `toasty-0.11.0/src/codegen_support/version.rs:16-52`). The typed path exposes `is_condition_failed()` for mapping an OCC miss to a 409 (`toasty-core-0.11.0/src/error/condition_failed.rs:52`). A raw CAS checks status, tenant, ID and version explicitly and verifies the affected-row count.

### Locking

The typed statement surface has no public `FOR UPDATE SKIP LOCKED`. Row locking appears only inside the optimistic-update planner (`TY/engine/plan/statement.rs:1338`). Day‑1 SQLite claims use a short immediate writer transaction, a conditional transition and an affected-row check.

---

## 13. Clock ownership summary

| Component | Clock |
|---|---|
| `cadre-auth`, signed URLs, flash, scheduler | Injected `Clock`. UTC wall time for stored deadlines, monotonic time for local intervals. Expired at `now >= expires_at`. |
| `JobCx` | `Clock` for the persisted UTC delivery deadline. A qualified database lease adapter owns shared claim timing. |
| `topcoat-session` native expiry | `SystemTime::now()` (`TS/session.rs:125-127`). Cadre ignores it for its own deadlines. |
| `jiff::Timestamp::now()` | System clock (`jiff-0.2.46/src/timestamp.rs:390`). Never used in Cadre expiry logic. |
| `topcoat-mail` | Defaults to system time. `.date(SystemTime)` is at `topcoat-mail-0.12.1/src/mail.rs:300`. |

---

## Not verified here

- Garde, Moka, Governor and the PostgreSQL, DynamoDB and Turso Toasty drivers are not unpacked locally.
- OpenAPI generator behavior at `ref/topcoat/crates/topcoat-openapi/src/generate.rs:32` comes from the reference checkout. Published `topcoat-openapi` compatibility is unverified.
- The WebSocket handshake ordering in §9 is inferred from `RuntimeLayer` being pathless plus the socket handshake context at `topcoat-runtime-0.12.1/src/layer/socket.rs:116`; no request was dispatched.
- The ledger cites `topcoat-runtime-grammar`'s procedure expansion at `procedure.rs:152` and the shard expansion at `shard.rs:115`. This page cites the narrower lines checked directly.
- No Cadre code exists, so every **Cadre rule** above is an M0–M2 gate obligation, not an observation.
