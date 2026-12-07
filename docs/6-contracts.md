# 6. Contracts, Tradeoffs, Crate Map & Milestones

*Cadre design · chapter 6 · [index](../README.md) · prev: [5. System Services](5-system.md)*

Every hard guarantee Cadre must uphold, every intentional tradeoff (with its door down), the workspace crate layout, and the build order before writing production code.

---

## 6.1 Core contracts (non-negotiable invariants)

Every contract below gets a dedicated automated test (or compile-fail UI test via `trybuild`):

### Routing & DSL (`cadre-router`)
- **K01 (Fail-closed access):** A `router!` tree with any `PAGE`, HTTP route, `shard`, or `procedure` lacking an explicit or inherited `access` **fails to compile**.
- **K02 (No silent weakening):** Replacing an inherited `access`, `limit`, `layout`, or `format` without `override` **fails to compile** (nested `access` composes via `AND`).
- **K03 (Exact param binding):** Every `{param}` in a path must be in the signature; every signature parameter must bind to exactly one wire source (`path`, `query`, `body`, `header`, or `cookie`).
- **K04 (No duplicate endpoints):** Duplicate `(Method, public_path)` across any two scopes **fails to compile**.
- **K05 (Top-to-bottom layer order):** `layer A; layer B;` inside one scope executes `A` outside `B` (compensating for Topcoat's LIFO registration).
- **K06 (Shard/procedure URL preservation):** Mounting `shard` or `procedure` inside a `scope` preserves its exact Topcoat served URL while wrapping it with all enclosing scope `layer`s, `Access`, and `RateLimit`.
- **K07 (Front ↔ Back parity):** For any route `r` and request context `cx`, `r.can(cx).await?` evaluates the **exact same `AccessRule` chain** that `AuthLayer` enforces when dispatching to `r`.
- **K08 (O(1) active route):** `r.is_current(cx)` compares `RouteId` equality with zero path parsing.
- **K09 (No `.discover()`):** `App::router()` never calls Topcoat's `.discover()`; only items written in `router!` are reachable over HTTP.

### Auth & Security (`cadre-auth`)
- **K10 (Zero raw secret storage):** Session tokens, bearer tokens, reset tokens, and magic links are persisted only as SHA-256 hashes; `Secret<T>` never prints in `Debug`/`Display` or logs.
- **K11 (Non-blocking crypto):** Argon2id hashing and verification never run on an async Tokio worker thread (`spawn_blocking`).
- **K12 (Timing-safe login):** Unknown-email login executes a dummy Argon2 verify to prevent timing enumeration.
- **K13 (Token narrowing):** A bearer token's effective permissions are always `user.perms ∩ token.scopes`.
- **K14 (Open-redirect immunity):** Login `?next=` and form `Referer` redirects reject protocol-relative (`//`), absolute external URLs, and control characters.
- **K15 (Unforgeable proofs):** `Auth<U>` and `Authorized<R, A>` cannot be constructed outside `cadre-auth`.
- **K16 (Zero-query UI gating):** Calling `.can(cx)` N times in one request executes at most 1 session/user load (memoized in `Cx`).

### Forms, Errors & Data (`cadre-forms`, `cadre-data`)
- **K17 (Honest types):** Toasty models never use `new_unchecked` validated newtypes; HTTP inputs validate via `garde` before entering handlers and collect all field errors at once.
- **K18 (Sensitive flash stripping):** `#[cadre(sensitive)]` fields and password/secret/token field names never appear in flashed old input.
- **K19 (Cookie-seal safety):** Flash reading/clearing and sliding session refresh always execute before response streaming begins.
- **K20 (No 500 leaks):** Production `500` responses (HTML or RFC 9457 JSON) never expose SQL, internal paths, or error chains—only the correlation `request_id`.

### System Services (`cadre-cache`, `cadre-limit`, `cadre-storage`, `cadre-jobs`)
- **K21 (Versioned resilient cache):** Deserialization failure on a cached entry logs a warning, evicts the entry, and returns a cache miss—never a `500`.
- **K22 (Singleflight coalescing):** Concurrent misses on the same cache key invoke the loader once.
- **K23 (Magic-byte upload checks):** Upload MIME verification inspects leading bytes (`infer`), never trusting `Content-Type` headers or file extensions.
- **K24 (Transactional outbox):** `jobs::enqueue_in(tx, ...)` never becomes visible to workers if `tx` rolls back.
- **K25 (No duplicate cron ticks):** Scheduled jobs acquire a distributed lease per `(job_name, window)` before executing.
- **K26 (Deterministic clock):** Session expiry, cache TTL, rate limits, and scheduled jobs read Cadre's injectable `Clock`, enabling zero-`sleep` tests.
- **K27 (Signed URLs):** `access SignedUrl;` verifies HMAC-SHA256 signature in constant time (`subtle`) and checks expiry against Cadre's `Clock`.

---

## 6.2 Key tradeoffs (and their doors down)

Every deliberate design choice that has another side—made explicit before coding:

| # | Choice | Why | Tradeoff | Door down |
|---|---|---|---|---|
| **T1** | Positional handler args matching `router!` signature (`cx, id, status, page`) | Maximum clarity & zero extractor boilerplate for typical 1–4 param routes. | Routes with 8+ query params get long signatures. | Support `query(filter);` binding a whole struct `filter: OrderFilter` alongside individual `query { a; b; }`. |
| **T2** | Single root `router!` tree on Day 1 (no `subrouter!`/`mount` in M1) | Total locality: one invocation sees 100% of routes, catching every duplicate path, dead scope, and access gap at compile time with zero cross-file complexity. | Very large apps (200+ routes) live in one `src/routes.rs` until Phase 2. | Handlers and components stay split across normal Rust modules; `subrouter!`/`mount` is a clean Phase 2 addition. |
| **T3** | `override layout none` via virtual layout groups | Topcoat's `layouts_for_path` matches all prefix layouts; putting the default root layout under `/(layout_0)` lets `override layout none` omit `(layout_0)` from the page's virtual path with zero Topcoat hacks. | Slightly longer internal `scoped_path` (completely invisible in public URLs). | `App::router_builder()` gives direct access to Topcoat's `.layout(...)`. |
| **T4** | `body form(x)` / `body json(x)` require `garde::Validate` by default | Safe by default without unstable Rust specialization; forces conscious opt-out. | Trivial structs need `#[derive(Validate)]` or `_raw`. | `body form_raw(x);`, `body json_raw(x);`, or `body raw(body);`. |
| **T5** | Transactional Outbox in Toasty as default job queue | Zero extra infra (works on SQLite & Postgres) and eliminates dual-write ghost/lost jobs. | Lower raw throughput than pure Redis at 10k+ jobs/sec. | Implement `JobQueue` / enable `cadre-jobs` `apalis-redis` backend for high-throughput workloads. |
| **T6** | Modular workspace crates over one monolith | Isolates Topcoat `0.12` / Toasty `0.11` upstream churn and lets users opt out of unused batteries (e.g. `storage`, `jobs`). | Slightly more `Cargo.toml` wiring for contributors. | Single `cadre` facade crate with clean Cargo features (`default = ["router", "auth", "forms", "data", "app"]`). |

---

## 6.3 Workspace crate map

```text
cadre/
├── Cargo.toml
├── docs/
│   ├── 1-why.md
│   ├── 2-dsl.md
│   ├── 3-auth.md
│   ├── 4-forms-data.md
│   ├── 5-system.md
│   ├── 6-contracts.md
│   └── seams.md
└── crates/
    ├── cadre/                 # Facade crate (feature-gated re-exports + prelude)
    ├── cadre-core/            # Clock, Secret<T>, RequestId, Format, AccessRule traits, CadreError
    ├── cadre-router/          # Runtime types: CadrePage, CadreRoute, ScopedRoute, RouteHandle, RouteDescriptor
    ├── cadre-router-macros/   # Proc-macro: `router!` parser, validator (C1–C8), codegen (3 outputs)
    ├── cadre-auth/            # AuthLayer, Guard, Toasty Session/ApiToken, Argon2id, Principal, Policy<R>, Auth<U>, Authorized<R,A>, OIDC
    ├── cadre-forms/           # ValidatedForm/Json, FieldErrors, FlashLayer, ErrorLayer (HTML + RFC 9457)
    ├── cadre-data/            # Toasty Page/CursorPage, transaction helper, Seeder/Factory, LIKE helpers
    ├── cadre-cache/           # CacheKey (versioned), MemoryCache (moka), RedisCache (fred), TieredCache
    ├── cadre-limit/           # RateLimit, LimitLayer (governor + Redis GCRA), LimitKey
    ├── cadre-storage/         # Storage disks (OpenDAL), streaming upload guard (infer), presign, image variants
    ├── cadre-jobs/            # Job trait, Toasty Transactional Outbox, workers, DLQ, distributed-lease Schedule
    ├── cadre-events/          # Typed EventBus (broadcast / Redis / PG LISTEN) + Topcoat `live!` bridge
    ├── cadre-app/             # AppBuilder, figment config, tracing, /healthz & /readyz, graceful shutdown, clap CLI
    └── cadre-testkit/         # TestApp (sqlite::memory:, Router::handle, MemoryTransport, TestClock, acting_as)
```

---

## 6.4 Build milestones (prove before expanding)

Following Concord's discipline—every milestone has a runnable gate before moving to the next:

- **M0 — Seam Proof Spike (no proc-macro yet):** Hand-written `CadrePage`, `CadreRoute`, `ScopedRoute` wrapping a real Topcoat `0.12.1` `#[shard]` and `#[procedure]`, `AuthLayer`, `ErrorLayer`, `FlashLayer`, `TestApp` on `sqlite::memory:` Toasty `0.11.0`. Proves K05–K09 and K19 in real compiled Rust before writing any proc-macro code.
- **M1 — `cadre-router` + `cadre-router-macros` (`router!`):** Full single-tree parser, compile-time rules C1–C8 (`trybuild` UI tests for every diagnostic), `SignedUrl` support, and all 3 generated outputs (`router()`, typed frontend handles with `.can(cx)` & `.is_current(cx)`, and `describe()`).
- **M2 — `cadre-auth` + `cadre-forms` + `cadre-data` + `cadre-testkit`:** Real vertical-slice tour app (Users + Roles/Perms + Orders + Refund Policy + Search Shard + Bulk Procedure + JSON API) passing contracts K01–K20 with zero Docker.
- **M3 — System Batteries (`cadre-cache`, `cadre-limit`, `cadre-storage`, `cadre-jobs`, `cadre-events`, `cadre-app`):** Contracts K21–K26 + unified CLI (`serve`, `worker`, `migrate`, `seed`, `routes`, `check`) + OpenAPI 3.1 bridge.
- **M4 — Hardening & Tour Verification:** Mutation/edge-case pass, real PostgreSQL + Redis integration suite, `topcoat ui` starter kits (login, pagination, toast/field components), and docs/examples audit.

---

## 6.5 Locked decisions (before M0)

1. **Multi-file routing (`T2`):** **No `subrouter!` / `mount` on Day 1** — keep M1 single-tree `router!` for total locality and 100% compile-time checks; defer modular mounting to Phase 2+.
2. **Handler auth access:** Read `auth::user::<User>(cx)` from `Cx` inside handlers (keeping handler signatures decoupled from scope `access` changes).
3. **Upstream pin:** Target **`topcoat 0.12.1`** and **`toasty 0.11.0`** (verified local versions).
