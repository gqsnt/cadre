# 7. Boundaries: Laravel → Cadre Ownership Matrix

*Cadre design · chapter 7 · [index](../README.md) · prev: [6. Contracts](6-contracts.md) · next: [8. Reference App](8-reference-app.md)*

This chapter assigns every Laravel-class capability to **exactly one primary owner** in the Cadre + Topcoat `0.12.1` + Toasty `0.11.0` + Rust stack. The upstream facts that set those boundaries come first. Topcoat `0.12.1` and Toasty `0.11.0` facts were read from the pinned local registry crates (`~/.cargo/registry/src/index.crates.io-*/`). The Moka and Governor clock rows in [7.3](#73-clock-ownership) come from those crates' separate upstream documentation, not from a local registry checkout; the local Governor adapter is pinned and verified in **M2** (where Backroom's rate-limit gate first requires it), and Moka is pinned and verified in **M3** when `cadre-cache` is implemented. Cadre rows are **normative design**.

---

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

**Managed registration order** (first to last):

1. Registered by `App::router_builder()`: generated scoped layers (with equal-prefix declarations reversed) and the generated `ManagedAdmissionLayer` at the reserved `/(cadre_managed)` group prefix (outside all user scope layers and layouts, K01).
2. Registered by `cadre::App::builder(App::router_builder()?, services).build()?`: `LimitLayer`, `AuthLayer`, `FlashLayer` and native `CookieLayer`, with path `Some("/")`.
3. Registered by `cadre::App::builder(...).build()?`: `TraceLayer`, `ErrorLayer` and `RuntimeLayer`, with path `None`.

Topcoat supplies `CookieLayer` and `RuntimeLayer`. The Cadre layers are design obligations.

**Ordinary matched request, outside to inside:**

```text
request identity initialization and endpoint/method matching
→ effective OriginPolicy::verify
→ RuntimeLayer → ErrorLayer → TraceLayer
→ CookieLayer → FlashLayer → AuthLayer → LimitLayer
→ ManagedAdmissionLayer (at /(cadre_managed))
→ managed scope layers → leaf layers → handler/page with effective layouts
```

- **Origin comes first.** A matched route's `OriginPolicy` can shadow the router policy. Rejection produces upstream `ForbiddenError` before `Next::run`. The default policy can allow an unsafe request that has no origin evidence, so **unsafe cookie-authenticated operations require an explicit CSRF check**. Early identity failures, origin failures and the router panic fallback bypass Cadre's `ErrorLayer`.
- **Layer order has two rules.** Pathless layers wrap path-bound layers. Among matching prefixes, the least specific runs first; only ties run last-registered first. On 404/405, only pathless layers run (after origin verification passes), and the native `CookieLayer` provides no cookie jar on those paths.
- **Runtime is outermost.** A rewrite redispatches with fresh request state, including origin and admission. Topcoat does the final response conversion, applies pending headers, then optionally compresses. Matched errors use the leaf's effective format. Unmatched 404/405 negotiate from `Accept`, with HTML as the fallback. A committed stream cannot gain a new status, redirect or cookie.
- **Shards have two entry paths.** The inline render runs in the enclosing page's `Cx`, and the POST wrapper never runs. The re-render POST is dispatched independently. Baked URLs live under `/_topcoat/runtime/shards/` and `/_topcoat/runtime/procedures/`. `ScopedRoute` prefixes **only virtual groups**.
- **Session rotation.** Native `async fn rotate(cx: &Cx)` writes the new token, and the application must revoke the old row. Cadre's managed protocol commits the replacement and the revocation together, then stages the cookie while the jar is writable.

## 7.2 Toasty facts

| Subject | Fact | Cadre boundary |
|---|---|---|
| Cursor pages | `paginate(self, per_page: usize)` → `toasty::stmt::Paginate<M>`; `Paginate::exec` is `async fn exec(mut self, executor: &mut dyn Executor)` → `Result<toasty::stmt::Page<M::Output>>` with `items`, `next_cursor`, `prev_cursor`, `has_next`, `has_prev`, `next`, `prev` | Cadre adds only opaque cursor transport bound to tenant, filter, ordering, direction and size. **There is no second `Page<T>`.** |
| Raw SQL | `toasty::sql::statement(sql)` and `toasty::sql::query(sql)` construct builders; awaiting `statement(sql).bind(v).exec(executor)` yields `Result<u64>`, and awaiting `query(sql).bind(v).exec(executor)` yields `Result<Vec<toasty::stmt::Value>>` | Use the same `Db`/`Connection`/`Transaction`. Placeholders: SQLite `?1`, PostgreSQL `$1`, MySQL `?`. DynamoDB has none. |
| Transactions | `async fn transaction(&mut self)` on `Db` → `toasty::Result<Transaction<'_>>`; commit/rollback consume it; uncommitted rolls back; nested = savepoints | `enqueue_in(&mut tx, job, options)` uses the supplied transaction. Never reacquire a pooled connection mid-operation. |
| Locking | No public `FOR UPDATE SKIP LOCKED` | Day‑1 SQLite claims use a short immediate writer transaction plus conditional transition. |
| Not found | Toasty's record-not-found discriminator | The only database error that becomes 404. |

## 7.3 Clock ownership

| Component | Rule |
|---|---|
| `cadre-auth`, signed URLs, flash, scheduler | Read `cadre::core::Clock` (`now_utc` for stored deadlines, `monotonic` for elapsed time). Expiry at `now >= expires_at`. |
| `topcoat-session`, Jiff `Timestamp::now()` | Read system time natively. Cadre compares *its own* persisted deadlines through `Clock`. |
| `topcoat-mail` | Message date defaults to system time; pass `.date(SystemTime)` for determinism. |
| Moka | Private native clock; `TestApp` uses a Cadre fake for deterministic cache expiry. |
| Governor | A local limiter may adapt `Clock::monotonic`; constructors must actually select the adapter. |
| Redis (`fred`), tiered caches | Redis owns server TTL and limiter time. `TestClock` controls only the fake. |
| Outbox, storage, providers | Shared deployments use database time for leases; external clocks need their own tests. |

---

## 7.4 The matrix

### A. Architecture

| # | Laravel | Owner | Cadre handling |
|---|---|---|---|
| 1 | Request lifecycle | `Topcoat` + `Full Cadre` | The order in [7.1](#71-request-lifecycle-facts); Cadre owns only its managed layers |
| 2 | Service container | `Topcoat` | `Cx` typed lookup; `AppServices::with(service)` registers values |
| 3 | Service providers | `Full Cadre` (`cadre-app`) | `cadre::App::builder(routes, AppServices::new(store, clock))` → `build()` |
| 4 | Facades | `Rejected` | Plain functions taking `cx: &Cx` (`cadre::auth::user::<U>(cx)`) |
| 5 | Contracts | `Full Cadre` (`cadre-core`, `cadre-auth`) | Small traits: `Clock`, `Principal`, `Resource`, `Action<R>`, `Policy<R>`, `AuthStore<U>` (`CacheKey` belongs to `cadre-cache`, row 26; `Job` to `cadre-jobs`, row 38) |

### B. The basics

| # | Laravel | Owner | Cadre handling |
|---|---|---|---|
| 6 | Routing & groups | `Full Cadre` (`cadre-router`) | One `router!` tree → `App::router_builder()`; scopes, parameterized scopes. **No `subrouter!`/`mount` on Day 1** (Phase 2+) |
| 7 | Route model binding | `Rejected` | Typed path captures + explicit `load` + `authorize` |
| 8 | Middleware | `Topcoat` | Topcoat `Layer` + Tower interop (Tower interop requires the `topcoat/tower` feature, forwarded by Cadre's proposed `tower` feature); `layer Expr;` orders them top-to-bottom (K05) |
| 9 | CSRF | `Topcoat` + `Full Cadre` | Topcoat `OriginPolicy::verify` runs first; its default can admit missing evidence, so Cadre adds an explicit CSRF check on unsafe cookie-authenticated leaves |
| 10 | Controllers | `Rust` | Plain `async fn(cx: &Cx, …)` in modules |
| 11 | Requests / input | `Topcoat` + `Full Cadre` | Topcoat decoders; `router!` binds path/query/header/cookie/body |
| 12 | Responses | `Topcoat` | `AsyncIntoResponse`, `see_other`, SSE (requires `topcoat/sse`, forwarded by Cadre's proposed `events` feature), compression |
| 13 | Views / Blade | `Topcoat` | `view!`, `#[component]`, layouts |
| 14 | Livewire-style reactivity | `Topcoat` | `#[shard]`, `#[procedure]`, signals; Cadre only wraps admission (K06) |
| 15 | URL generation | `Full Cadre` | Path-only handles: `href()`, `resolve(cx)`, query setters |
| 16 | Active links | `Full Cadre` | `is_current(cx)` O(1) `RouteId` (K08) with `runtime::link` |
| 17 | Session transport | `Topcoat` | `topcoat::session` tokens, `TokenHash`, `async fn rotate(cx: &Cx)` |
| 18 | Cookies | `Topcoat` | Native `CookieLayer` (registered by `cadre::App`), signed/private stores |
| 19 | Flash / old input | `Full Cadre` (`cadre-forms`) | `FlashLayer`; allowlisted, sensitive-stripped, recipient-bound (K18, K19) |
| 20 | Validation | `Cadre wrapper` (`garde`) | `body form`/`json` → `Validated<T>`; DB rules are explicit service checks. **No `AsyncValidate`** (T4) |
| 21 | Error handling | `Full Cadre` | `ErrorLayer`: HTML or RFC 9457; redacted 500 (K20); upstream boundary for origin/panic |
| 22 | Logging & tracing | `Cadre wrapper` (`tracing`) | `TraceLayer`, `RequestId`, route name from `RouteDescriptor` |
| 23 | Health checks | `Full Cadre` | Declared leaves only (K09) |

### C. Digging deeper

| # | Laravel | Owner | Cadre handling |
|---|---|---|---|
| 24 | Artisan | `Cadre wrapper` (`clap`) | `app routes` over `App::describe(&router)`; other subcommands gated in M3/M4 |
| 25 | Broadcasting | `Topcoat` + `Cadre wrapper` (`cadre-events`) | Topcoat live transport; running sensitive subscriptions reauthorize |
| 26 | Cache | `Cadre wrapper` (`cadre-cache`: `moka`, `fred`) | `CacheKey` (owned by `cadre-cache`) with namespace/version/tenant (K21, K22) |
| 27 | Collections / Str | `Rust` | Iterators, `str`, `itertools` |
| 28 | Concurrency | `Rust` | `tokio::join!`, `JoinSet`, `spawn_blocking` |
| 29 | Context | `Topcoat` | `Cx` |
| 30 | Events & listeners | `Cadre wrapper` (`cadre-events`) | Ephemeral only; durable side effects use the outbox |
| 31 | File storage | `Cadre wrapper` (`opendal`) | Named disks, private staging, verified publication (K23). `body multipart` uploads require the `topcoat/multipart` feature, forwarded by Cadre's proposed `storage` feature |
| 32 | HTTP client | `External` | `concord` or `reqwest` directly |
| 33 | Localization | `Topcoat` | Topcoat l10n |
| 34 | Mail | `Topcoat` | `topcoat-mail`; queued sends via a `Job` |
| 35 | Notifications | `Full Cadre` (opt-in, later) | Built on mail + jobs, not Day 1 |
| 36 | Packages | `Rust` | Crates export models, policies, handlers and views, all wired into the one root tree |
| 37 | Processes | `Rust` | `tokio::process::Command` |
| 38 | Queues | `Full Cadre` (`cadre-jobs`) | `Job` trait and the transactional Toasty outbox, `enqueue_in(&mut tx, …)`, at-least-once (K24, T5); M2 ships the minimal SQLite enqueue/rollback path, M3 workers |
| 39 | Rate limiting | `Cadre wrapper` (`governor`, `fred`) | `limit RateLimit::per_min(n).by(LimitKey::…)`; 429 + `Retry-After` |
| 40 | Scheduling | `Full Cadre` | Unique `(schedule_id, scheduled_for_utc)` tick in one transaction (K25) |
| 41 | Assets / CSS | `Topcoat` | `asset!`, Tailwind |
| 42 | Configuration | `Cadre wrapper` (`figment`) | Typed config with `Secret<T>` redaction |
| 43 | Date & time | `External` (`jiff` 0.2) + `Full Cadre` (`Clock`) | `jiff::Timestamp`; read now via `Clock` where Cadre owns the deadline ([7.3](#73-clock-ownership)) |
| 44 | Durable workflows | `External` | A dedicated engine; the outbox is not a workflow engine |

### D. Security

| # | Laravel | Owner | Cadre handling |
|---|---|---|---|
| 45 | Authentication | `Full Cadre` (`cadre-auth`) | `Guard::{None, Session, Bearer}`, `AuthStore<U>` (session/bearer/grants), `Auth<U>` |
| 46 | Authorization | `Full Cadre` | `AccessRule` per leaf; ZST `Action<R>` + synchronous `Policy<R>::decide` → `Decision::{Allow, Deny, Hide}`; `authorize` mints `Authorized<'r, R, A>` only after `Allow` (K15) |
| 47 | Multi-tenancy | `Full Cadre` | `tenant org_id;` on a parameterized scope; membership is independent of `access` |
| 48 | API tokens | `Full Cadre` | Bearer = permissions only: the effective set is target grants ∩ token scopes ∩ the token's tenant restriction (K13) |
| 49 | Social login | `Cadre wrapper` (`openidconnect`) | Opt-in, PKCE, state via Topcoat cookies |
| 50 | OAuth server | `External` | Dedicated IdP |
| 51 | Password hashing | `Cadre wrapper` (`argon2`) | Argon2id via `spawn_blocking`, bounded (K11, K12) |
| 52 | Signed URLs | `Full Cadre` | `access AccessRule::SignedUrl;` + `handle.signed(cx, ttl)`; safe reads only (K27) |
| 53 | Trusted proxies | `Topcoat` | Topcoat router configuration |

### E. Database

| # | Laravel | Owner | Cadre handling |
|---|---|---|---|
| 54 | Connections | `Toasty` | `toasty::Db::builder().models(toasty::models!(…)).connect(url)`; registered via `AppServices::with` |
| 55 | Models & relations | `Toasty` | `#[derive(toasty::Model)]`, `#[key]`, `#[auto]`, `#[index]`, `#[belongs_to]` |
| 56 | Query builder | `Toasty` | Generated `get_by_id`, filters |
| 57 | Pagination | `Toasty` + `Full Cadre` (`cadre-data`) | `paginate(per_page)` → `toasty::stmt::Page`; Cadre adds only cursor transport |
| 58 | Transactions | `Toasty` | `Db::transaction`; the outbox enqueues through it |
| 59 | Raw SQL | `Toasty` | `toasty::sql::statement` / `toasty::sql::query` on the same executor |
| 60 | Migrations | `Toasty` | Toasty `migration` feature, own gate (M4); `TestApp` uses `push_schema` |
| 61 | Seeders / factories | `Full Cadre` (`cadre-data`, `cadre-testkit`) | Fixtures and data conventions |
| 62 | API resources | `Rust` (`serde`) | DTO structs + `From<Model>` |
| 63 | Casts / accessors | `Rust` | Typed fields and methods |
| 64 | Soft deletes, timestamps | `Full Cadre` (convention) | Explicit fields; **no** hidden global scopes |
| 65 | Model observers | `Rejected` | Explicit service functions |
| 66 | Full-text search | `External` | Search engine called from services, indexed via jobs |

---

## 7.5 Summary

66 rows, roughly the ~55 Laravel capability classes once sub-items are split. Primary owners:

| Owner | Rows |
|---|---|
| `Topcoat` | 1\*, 2, 8, 9\*, 12, 13, 14, 17, 18, 25\*, 29, 33, 34, 41, 53 |
| `Toasty` | 54, 55, 56, 57\*, 58, 59, 60 |
| `Rust` / `External` | 10, 27, 28, 32, 36, 37, 43\*, 44, 50, 62, 63, 66 |
| `Cadre wrapper` | 20, 22, 24, 26, 30, 31, 39, 42, 49, 51 |
| `Full Cadre` | 3, 5, 6, 11\*, 15, 16, 19, 21, 23, 35, 38, 40, 45, 46, 47, 48, 52, 61, 64 |
| `Rejected` | 4, 7, 65 |

\* shared ownership: the row is listed under its primary owner, and the handling column names the split.

Full Cadre clusters into five pieces: **`router!`** (tree, handles, describe, `SignedUrl`), **`cadre-auth`** (guards, grants, policies, proofs), **`cadre-forms` + `cadre-data`** (validation, flash, errors, cursor transport), **`cadre-jobs`** (`Job`, transactional outbox), and **`cadre-testkit`** (`TestApp`, `TestClock`).
