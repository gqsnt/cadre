# 7. Boundaries: Laravel → Cadre Ownership Matrix

*Cadre design · chapter 7 · [index](../README.md) · prev: [6. Contracts](6-contracts.md) · next: [8. Reference App](8-reference-app.md)*

Each Laravel capability has a primary owner in the Cadre + Topcoat `0.12.1` + Toasty `0.11.0` + Rust stack. Topcoat and Toasty behavior comes from the pinned registry sources cited in [seams.md](seams.md). Cadre rows specify acceptance conditions. The supported Rust target is stable **1.100**, Edition **2024**. Governor and Moka clock adapters remain qualification gates.

---

## Workspace crate ownership

| Crate | Boundary |
|---|---|
| `cadre-core` | Shared clock, profile, origin, secrets and request/transaction primitives |
| `cadre-auth` | Guards, route admission, session lifecycle, CSRF, action proofs, passwords and signed URLs |
| `cadre-route` | Typed scopes, capture extraction, route bindings and URL handles |
| `cadre-forms` | Validated input, flash interfaces and error rendering |
| `cadre-http` | Response headers, runtime upgrade origin checks and rate limiting |
| `cadre-data` | `CadreApp` assembly, Toasty transactions, cursor transport, SQLite flash and outbox persistence |
| `cadre-jobs` | Job authority and workers, cron and serving supervision |

The `cadre` facade is planned for R1, `cadre-testkit` for M6, and `cadre-macros` is deferred to M7. See the [workspace crate map](6-contracts.md#63-workspace-crate-map-and-document-map).

## Ownership tags

| Tag | Meaning | Rule |
|---|---|---|
| **`Topcoat`** | Owned by Topcoat 0.12.1 | Use directly. Never re-implement or hide. |
| **`Toasty`** | Owned by Toasty 0.11.0 | Use directly. Never wrap `Db` or `Model` away. |
| **`Rust`** | Rust language, std, Tokio, Cargo | No framework wrapper for language features. |
| **`Cadre wrapper`** | Thin Cadre seam over a named engine crate | The engine stays reachable. |
| **`Full Cadre`** | Original Cadre design | Only where no crate solves the Topcoat + Toasty integration. |
| **`External`** | A crate used directly in app code | No Cadre wrapper. |
| **`Rejected`** | Deliberately absent | Replaced by plain Rust. |

---

## 7.1 Request lifecycle facts

**Planned DSL build (M7).** One rooted `router!` tree owns registration. Fragments enter through `subrouter!` / `mount`, including across crates. The root const runs C1/C2/C6/C7 checks before a router exists. `App::router_builder()?` runs C5 across mount occurrences and materialized native markers. `App::build(services)?` installs the managed stack. Integrators can add raw routes to that builder and use `cadre::app::build_from(routes, services)`.

**Managed registration order, first to last.**

1. Generated `ManagedAdmissionLayer` at `/(cadre_managed)` and generated scoped layers (equal-prefix declarations reversed).
2. `LimitLayer`, `AuthLayer`, `FlashLayer`, native `CookieLayer`, all at `/`.
3. `TraceLayer`, `ErrorLayer`, `HeadersLayer`, native `RuntimeLayer`, `RuntimeUpgradeOriginLayer`, all pathless. `RuntimeUpgradeOriginLayer` runs outermost and gates `topcoat-runtime` WebSocket upgrades to canonical `public_origin` regardless of bearer `cors`. `HeadersLayer` runs outside `ErrorLayer` (mandatory non-downgradable `no-referrer`/`no-store` on signed leaves), and the host/TLS edge completes baseline coverage for responses produced outside the managed stack.

```text
request identity initialization and endpoint/method matching
→ effective OriginPolicy::verify
→ RuntimeUpgradeOriginLayer → RuntimeLayer → HeadersLayer → ErrorLayer → TraceLayer
→ CookieLayer → FlashLayer → AuthLayer → LimitLayer
→ ManagedAdmissionLayer → scope and leaf layers → handler/page with layouts
→ Topcoat response conversion and pending headers → host response boundary
```

- **Origin and CORS.** Topcoat checks the matched route's `OriginPolicy` before any layer. The inherited `cors` value lowers the allowlist via `OriginPolicy::trust_origins(...)` in route context. `RuntimeUpgradeOriginLayer` keeps bearer `cors` trust from opening `topcoat-runtime` WebSocket upgrades. Cadre registers one public `OPTIONS` handler per final stripped path (`guard none`, no tenant admission) that selects the `cors` policy for `(path, Access-Control-Request-Method)`, validates origin and headers (`Authorization`, `Content-Type`), and sets `Vary: Origin`. The bearer POST still needs a valid token. An origin check alone cannot substitute for CSRF on session paths.
- **Headers and errors.** `HeadersLayer` applies `nosniff`, the referrer policy, HTML frame denial and `private, no-store` on authenticated leaves. On signed leaves it replaces (`HeaderMap::insert`) `Referrer-Policy: no-referrer` and `Cache-Control: private, no-store` and attaches a private `SignedLeafHeaders` marker so `cadre::http::finalize_response` (at the host boundary and `TestApp`, right after `Router::handle` applies pending `ResponseHeaders` at `router.rs:202`) re-enforces both singleton headers even against `response_headers(cx)` / `try_response_headers(cx)`, while `clippy.toml` also disallows both accessors in app code. The TLS edge sets production HSTS. Early identity and origin errors and router panic fallback bypass `ErrorLayer`; `finalize_response` / the host boundary supplies baseline headers there. Full runtime scripting involves inline swaps and dynamic expressions, so the baseline CSP policy is `frame-ancestors 'none'`.
- **Matching and response conversion.** Pathless layers wrap path-bound layers. Prefix specificity orders path-bound layers, and equal prefixes run last-registered first. On 404/405, only pathless layers run after origin verification, without a cookie jar. A rewrite redispatches with fresh origin and admission state. Matched errors use the leaf format; unmatched errors negotiate from `Accept` with HTML fallback. The committed response cannot gain a new status or cookie.
- **Credentials and proof.** Topcoat carries cookies and parses the native POST. Cadre selects the guard, resolves a credential, checks CSRF and quota, then applies effective admission. Inline shards share the enclosing page's `Cx`; the native POST is independently dispatched under its baked URL with virtual group prefixes. Sensitive code authorizes on both paths. Successful native POSTs need a minted proof or explicit `global_only(cx)`; missing proof yields 500.
- **Sessions and IPs (Choice B).** `AuthLayer` inspects raw `Cookie` headers before Topcoat's jar drops parse errors. On safe GET/HEAD `Access::Public` pages, expired or terminally revoked session cookies degrade to `Guest` with zero `Set-Cookie` removal. Malformed or tampered session cookies fail closed with 401 and zero `Set-Cookie` headers. Protected routes and unsafe session-authenticated requests give the same response for stale cookies. This preserves a replacement cookie when an earlier request finishes after rotation. The explicit recovery contract for `POST /session/reset` requires the canonical origin. It refuses to clear an active session or a rotated session with an active `replaced_by` successor, returning 409 with zero `Set-Cookie` headers. For a malformed, unknown, expired or terminally revoked cookie eligible for reset, it stages an explicit expired cookie (`Max-Age=0`). Cadre commits the new session, old-hash revocation and `reauth_at` before staging a rotation cookie. Bodyless logout can consume a bounded URL-encoded `_csrf` field. `Profile::Production` requires HTTPS and secure `__Host-` cookies. `Profile::Test` uses production names over HTTPS. `Development(LoopbackOrigin)` accepts local HTTPS or disjoint HTTP dev cookies via a custom `TokenStore`. Topcoat `TrustedProxies` derives client IP for quotas from the TCP peer and the explicitly trusted forwarding chain.
- **Serving & drain.** `Supervisor` is Cadre's managed production serving adapter: it runs the HTTP accept/drain loop over `Router::handle` + `cadre::http::finalize_response` (applying pre-layer baseline headers and post-`ResponseHeaders::apply` signed-header replacement, unlike raw `topcoat::serve_until` / `RouterService`), marks readiness false, stops acceptance, job claims and cron ticks, tracks and closes upgraded sockets or delegates socket cutoff to the proxy, and keeps in-flight lease renewals alive until the cutoff. The cancellation token ends remaining work at the cutoff and persisted fences permit recovery. See [seams.md](seams.md#9-runtimelayer-and-the-rewrite-loop).

## 7.2 Toasty facts

| Subject | Fact | Cadre boundary |
|---|---|---|
| Cursor pages | `paginate(self, per_page: usize)` → `toasty::stmt::Paginate<M>`; `Paginate::exec` is `async fn exec(mut self, executor: &mut dyn Executor)` → `Result<toasty::stmt::Page<M::Output>>` with `items`, `next_cursor`, `prev_cursor`, `has_next`, `has_prev`, `next`, `prev` | Cadre adds only opaque cursor transport bound to tenant, visibility scope, filter, ordering, direction and size. **There is no second `Page<T>`.** |
| Raw SQL | `toasty::sql::statement(sql)` and `toasty::sql::query(sql)` construct builders; awaiting `statement(sql).bind(v).exec(executor)` yields `Result<u64>`, and awaiting `query(sql).bind(v).exec(executor)` yields `Result<Vec<toasty::stmt::Value>>` | Reuse the caller's executor. `Capability::sql_placeholder` describes driver syntax. The optional `cadre::data::sql` helper binds a tenant proof and renders placeholders. |
| Transactions | `async fn transaction(&mut self)` on `Db` → `toasty::Result<Transaction<'_>>`; commit/rollback consume it; uncommitted rolls back; nested = savepoints | `begin(cx, &mut db)` / `begin_immediate(cx, &mut db)` mark the active request transaction. Stray `db(cx)` or nested starts fail fast with 500. `proof.recheck(&mut tx)` and `enqueue_in(cx, &mut tx, …)` use the business executor. |
| Locking | No public `FOR UPDATE SKIP LOCKED` | SQLite uses `TransactionMode::Immediate` for serialized authority/write checks and claims. Conditional writes still check row counts. |
| Not found | Toasty's record-not-found discriminator | The only database error that becomes 404. |

## 7.3 Clock ownership

| Component | Rule |
|---|---|
| `cadre-auth`, signed URLs, flash, scheduler | Read `cadre_core::Clock` (`now_utc` for stored deadlines, `monotonic` for elapsed time). Expiry at `now >= expires_at`. |
| `topcoat-session`, Jiff `Timestamp::now()` | Read system time natively. Cadre compares *its own* persisted deadlines through `Clock`. |
| `topcoat-mail` | Message date defaults to system time; pass `.date(SystemTime)` for determinism. |
| Moka | Private native clock; `TestApp` uses a Cadre fake for deterministic cache expiry. |
| Governor | A local limiter may adapt `Clock::monotonic`; constructors must actually select the adapter. |
| Redis (`fred`), tiered caches | Redis owns server TTL and limiter time. `TestClock` controls only the fake. |
| `JobCx` and delivery | UTC deadlines come from the job clock. Claim, renewal, retry and the provider-call check enforce the persisted bound. Shared deployments use the qualified database-time lease adapter. |
| Cron and drain | Scheduler resolves declared timezone/DST and catch-up against its injected UTC clock and durable cursor. Supervisor drain uses elapsed time; Topcoat's socket and HTTP timers need transport tests. |
| Storage and providers | Object-store TTL and provider key retention follow provider clocks and have independent qualification gates. |

---

## 7.4 The matrix

### A. Architecture

| # | Laravel | Owner | Cadre handling |
|---|---|---|---|
| 1 | Request lifecycle | `Topcoat` | Dispatch and response conversion. Cadre supplies the managed layers and host boundary in [7.1](#71-request-lifecycle-facts) |
| 2 | Service container | `Topcoat` | `Cx` typed lookup; `AppServices::with(service)` registers values |
| 3 | Service providers | `Full Cadre` | One `AppServices::new(db, auth, clock, profile, origin)` assembly path through `App::build(services)`, with `B-SVC-*` checks |
| 4 | Facades | `Rejected` | Plain Rust and `Cx` access through `App::user(cx)` / `App::try_user(cx)` |
| 5 | Contracts | `Full Cadre` | `Clock`, `Principal`, `Resource`, `Action<R>`, `TenantAction`, `AuthBackend<U>`, and registry-issued worker authority |

### B. The basics

| # | Laravel | Owner | Cadre handling |
|---|---|---|---|
| 6 | Routing & groups | `Full Cadre` | One root `router!` composes explicit `subrouter!` / `mount`. Const checks span fragments. `App::router_builder()?` preflights C5 |
| 7 | Route model binding | `Rejected` | Typed captures, an explicit scoped load, then `authorize` or `authorize_owned` |
| 8 | Middleware | `Topcoat` | Topcoat `Layer` + Tower interop (Tower interop requires the `topcoat/tower` feature, forwarded by Cadre's proposed `tower` feature); `layer Expr;` orders them top-to-bottom (K05) |
| 9 | CSRF | `Topcoat` + `Full Cadre` | Topcoat `OriginPolicy::verify` runs first; its default can admit missing evidence, so Cadre adds an explicit CSRF check on unsafe cookie-authenticated leaves |
| 10 | Controllers | `Rust` | Plain `async fn(cx: &Cx, …)` in modules |
| 11 | Requests / input | `Topcoat` + `Full Cadre` | Topcoat decoders; `router!` binds path/query/header/cookie/body |
| 12 | Responses | `Topcoat` | `AsyncIntoResponse`, `see_other`, SSE (requires `topcoat/sse`, forwarded by Cadre's proposed `events` feature — Cadre exposes `events`, never a separate `sse` feature), compression |
| 13 | Views / Blade | `Topcoat` | `view!`, `#[component]`, layouts |
| 14 | Livewire-style reactivity | `Topcoat` | `#[shard]`, `#[procedure]`, signals and browser runtime. Cadre adds managed admission and the native proof tripwire |
| 15 | URL generation | `Full Cadre` | Path-only handles with `href()`, `resolve(cx)`, `see_other(cx)` and query setters |
| 16 | Active links | `Full Cadre` | `is_current(cx)` O(1) `RouteId` (K08) with `runtime::link` |
| 17 | Session transport | `Topcoat` | Session tokens and `TokenStore`. Cadre owns commit-before-stage `start`, `rotate`, `stop` and `reauthenticated` |
| 18 | Cookies | `Topcoat` | Native `CookieLayer`, signed/private stores. Cadre selects production/test or loopback development policy by `Profile` |
| 19 | Flash / old input | `Full Cadre` | `FlashLayer` in `cadre-forms`. Allowlisted, sensitive-stripped, recipient-bound and consumed once (K18/K19) |
| 20 | Validation | `Cadre wrapper` | Garde-backed `query`, `body form` and `body json` yield `Validated<T>`. Services enforce async domain invariants |
| 21 | Error handling | `Full Cadre` | `ErrorLayer`: HTML or RFC 9457; redacted 500 (K20); upstream boundary for origin/panic |
| 22 | Logging & tracing | `Cadre wrapper` (`tracing`) | `TraceLayer`, `RequestId`, route name from `RouteDescriptor` |
| 23 | Health checks | `Full Cadre` | Explicit `/livez` is dependency-free. `/readyz` uses a bounded SQL probe and the drain flag |

### C. Digging deeper

| # | Laravel | Owner | Cadre handling |
|---|---|---|---|
| 24 | Artisan | `Cadre wrapper` (`clap`) | `app routes` over `App::describe(&router)`; other subcommands gated in M3/M4 |
| 25 | Broadcasting | `Topcoat` | Topcoat live transport. Cadre subscriptions recheck authority and select on events, expiry/revocation and shutdown |
| 26 | Cache | `Cadre wrapper` (`cadre-cache`: `moka`, `fred`) | `CacheKey` (owned by `cadre-cache`) with namespace/version/tenant (K21, K22) |
| 27 | Collections / Str | `Rust` | Iterators, `str`, `itertools` |
| 28 | Concurrency | `Rust` | `tokio::join!`, `JoinSet`, `spawn_blocking` |
| 29 | Context | `Topcoat` | `Cx` |
| 30 | Events & listeners | `Cadre wrapper` | Ephemeral notifications. Durable side effects use the outbox |
| 31 | File storage | `Cadre wrapper` | OpenDAL, private staging and verified publication (K23). `storage` implies `multipart`. Streaming routes declare `body_limit` |
| 32 | HTTP client | `External` | `concord` or `reqwest` directly |
| 33 | Localization | `Topcoat` | Topcoat l10n |
| 34 | Mail | `Topcoat` | `topcoat-mail`; queued sends via a `Job` |
| 35 | Notifications | `Full Cadre` (opt-in, later) | Built on mail + jobs, not Day 1 |
| 36 | Packages | `Rust` | Crates export fragments, models, actions and views. The root mounts fragments explicitly |
| 37 | Processes | `Rust` | `tokio::process::Command` |
| 38 | Queues | `Full Cadre` | M2 SQLite enqueue and rollback with `enqueue_in(cx, &mut tx, …)` (or `JobCx::enqueue_in` / `TestApp::enqueue_in`). M3 workers have sealed `JobAuth` in `JobCx` and fenced at-least-once delivery |
| 39 | Rate limiting | `Cadre wrapper` (`governor`, `fred`) | `limit RateLimit::per_min(n).by(LimitKey::…)`; 429 + `Retry-After` |
| 40 | Scheduling | `Full Cadre` | Unique `(schedule_id, scheduled_for_utc)` tick and enqueue in one transaction. Durable cursor, bounded catch-up, explicit DST and drain behavior |
| 41 | Assets / CSS | `Topcoat` | `asset!`, `AssetBundle`, Tailwind. A layout includes `topcoat::runtime::script()` when using the runtime |
| 42 | Configuration | `Cadre wrapper` (`figment`) | Typed config with `Secret<T>` redaction |
| 43 | Date & time | `External` | `cadre::core::jiff` supplies types. `Clock` supplies time where Cadre owns the deadline ([7.3](#73-clock-ownership)) |
| 44 | Durable workflows | `External` | A dedicated engine |
| 69 | Graceful shutdown | `Full Cadre` | `Supervisor` coordinates Topcoat HTTP, upgraded sockets, workers, scheduler and readiness |

### D. Security

| # | Laravel | Owner | Cadre handling |
|---|---|---|---|
| 45 | Authentication | `Full Cadre` | `Guard::{None, Session, Bearer}`, `AuthBackend<U>`, `Auth<U>`, explicit production/test/dev profile |
| 46 | Authorization | `Full Cadre` | `rule::*`, `Action::decide`, `Authorized` for borrowed records, `Granted` for owned reads, and `TenantProof` for a collection scope |
| 47 | Multi-tenancy | `Full Cadre` | `tenant org_id;` on a parameterized scope. Membership is independent of `access`. `authorize_tenant` covers explicit tenant arguments and collections |
| 48 | API tokens | `Full Cadre` | Bearer = permissions only: the effective set is target grants ∩ token scopes ∩ the token's tenant restriction (K13) |
| 49 | Social login | `Cadre wrapper` (`openidconnect`) | Opt-in, PKCE, state via Topcoat cookies |
| 50 | OAuth server | `External` | Dedicated IdP |
| 51 | Password hashing | `Cadre wrapper` (`argon2`) | Argon2id via `spawn_blocking`, bounded (K11, K12) |
| 52 | Signed URLs | `Full Cadre` | `access rule::signed_url();` and `.signed(cx, ttl)`. GET and HEAD are the only allowed methods (K27) |
| 53 | Trusted proxies | `Topcoat` | `AppServices::trusted_proxies` passes `topcoat::router::TrustedProxies` through to the router |
| 67 | Security response headers | `Full Cadre` | `HeadersLayer` baseline, signed-leaf cache and referrer policy, HSTS at the production TLS edge |
| 68 | CORS | `Full Cadre` | `cors` lowers into Topcoat's route `OriginPolicy` and generates public, validated `OPTIONS` preflights |

### E. Database

| # | Laravel | Owner | Cadre handling |
|---|---|---|---|
| 54 | Connections | `Toasty` | Register the merged `ModelSet` once with `Db::builder().models(...).connect(url)`. Pass the pool into `AppServices::new` |
| 55 | Models & relations | `Toasty` | `#[derive(toasty::Model)]`, `#[derive(toasty::Embed)]`, `#[key]`, `#[auto]`, `#[version]` and relations |
| 56 | Query builder | `Toasty` | Generated `get_by_id`, filters |
| 57 | Pagination | `Toasty` | `paginate(per_page)` yields `toasty::stmt::Page`. Cadre adds `Paged<F>`, `PerPage` and bound cursor transport |
| 58 | Transactions | `Toasty` | Cadre's `begin` / `begin_immediate` establish the request boundary. Toasty owns the executor used by writes, authority rechecks and enqueue |
| 59 | Raw SQL | `Toasty` | `toasty::sql::statement` / `toasty::sql::query` on the same executor. Cadre's optional `sql` helper reads driver placeholder capability |
| 60 | Migrations | `Toasty` | Toasty `migration` feature, own gate (M4); `TestApp` uses `push_schema` |
| 61 | Seeders / factories | `Full Cadre` (`cadre-data`, `cadre-testkit`) | Fixtures and data conventions |
| 62 | API resources | `Rust` (`serde`) | DTO structs + `From<Model>` |
| 63 | Casts / accessors | `Rust` | Typed fields and methods |
| 64 | Soft deletes, timestamps | `Full Cadre` (convention) | Explicit fields; **no** hidden global scopes |
| 65 | Model observers | `Rejected` | Explicit service functions |
| 66 | Full-text search | `External` | Search engine called from services, indexed via jobs |

---

## 7.5 Summary

Primary owners

| Owner | Rows |
|---|---|
| `Topcoat` | 1, 2, 8, 9, 12, 13, 14, 17, 18, 25, 29, 33, 34, 41, 53 |
| `Toasty` | 54, 55, 56, 57, 58, 59, 60 |
| `Rust` / `External` | 10, 27, 28, 32, 36, 37, 43, 44, 50, 62, 63, 66 |
| `Cadre wrapper` | 20, 22, 24, 26, 30, 31, 39, 42, 49, 51 |
| `Full Cadre` | 3, 5, 6, 11, 15, 16, 19, 21, 23, 35, 38, 40, 45, 46, 47, 48, 52, 61, 64, 67, 68, 69 |
| `Rejected` | 4, 7, 65 |
