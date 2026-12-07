# 7. Complete Capability & Boundary Matrix (Laravel → Cadre)

*Cadre design · chapter 7 · [index](../README.md) · prev: [6. Contracts & Tradeoffs](6-contracts.md)*

Every concept and integration from Laravel (Architecture, The Basics, Digging Deeper, Security, Database & ORM—plus Laravel Rust's additions), mapped to its **exact owner** in the Cadre + Topcoat + Toasty + Tokio stack.

---

## Ownership buckets

| Tag | Meaning | Rule |
|---|---|---|
| **`Topcoat`** | Owned by Topcoat `0.12.1`. | Use directly. Never re-implement or hide. |
| **`Toasty`** | Owned by Toasty `0.11.0`. | Use directly. Never wrap `Model` or `Db` away. |
| **`Tokio / Rust`** | Owned by Tokio runtime, Rust stdlib, or Cargo. | Do not invent PHP-style framework wrappers for language features. |
| **`Cadre wrapper`** | Thin Cadre trait + `Cx`/config/`TestApp` seam over a known Rust crate. | Engine stays external and reachable via a door down. |
| **`Full Cadre`** | Original Cadre crate or proc-macro. | Only where no Rust crate solves the Topcoat + Toasty integration cleanly. |
| **`External (direct)`** | Use a best-in-class Rust crate directly in app code. | **Zero Cadre wrapper.** Wrapping it would only add indirection and lock-in. |

---

## 1. Architecture Concepts

| Laravel concept | Owner | How it is handled | Why this boundary |
|---|---|---|---|
| **Request Lifecycle** | **`Topcoat`** + **`Full Cadre`** | Topcoat's `Router` → `RuntimeLayer` → pathless Cadre layers (`TraceLayer`, `ErrorLayer`, `CookieLayer`, `SecurityHeadersLayer`, `FlashLayer`, `AuthLayer`, `LimitLayer`) → scoped layers → handler/layout. | Topcoat owns HTTP dispatch; Cadre owns the deterministic layer stack order ([seams.md](seams.md#5-three-critical-topcoat-0121-gotchas-caught-upfront)). |
| **Service Container / DI** | **`Topcoat`** (`Cx`) + **`Tokio / Rust`** | Typed request-scoped/shared values live in Topcoat's `Cx` (`RouterBuilder::with` / `context::<T>(cx)` / `#[memoize]`). Static dependencies are plain Rust constructors. | Rust does not need a reflection-based runtime container. `Cx` + traits give compile-time DI with zero magic. |
| **Service Providers / Bootstrapping** | **`Full Cadre`** (`cadre-app`) | Explicit `AppBuilder` chaining `.db(...)`, `.auth(...)`, `.storage(...)`, `.cache(...)`, `.jobs(...)`, `.router(...)`. | Explicit, traceable startup order; zero hidden boot side effects. |
| **Facades** | **Rejected (`Tokio / Rust`)** | Plain functions taking `cx: &Cx` (`cadre::auth::user(cx)`, `cadre::db(cx)`, `cadre::cache::get(cx, &key)`). | Global static state hurts testability and hides dependencies. Passing `cx: &Cx` is already universal in Topcoat. |
| **Contracts (Interfaces)** | **`Full Cadre`** (`cadre-core`) | Small, clean traits (`AuthStore`, `AccessRule`, `Policy`, `CacheStore`, `RateLimiter`, `JobQueue`, `Clock`). | Every Cadre service is swappable with a plain Rust impl and fakeable in `TestApp`. |

---

## 2. The Basics

| Laravel concept | Owner | How it is handled | Why this boundary |
|---|---|---|---|
| **Routing & Route Groups** | **`Full Cadre`** (`cadre-router`) over **`Topcoat`** | Single-tree `cadre::router!` compiling to Topcoat's manual `Router::builder()` (`CadrePage`, `CadreRoute`, `ScopedRoute`). Never `.discover()`. (`subrouter!`/`mount` deferred to Phase 2+.) | Topcoat's manual router is the engine; Cadre adds tree locality, compile-time checks, and 3-way codegen ([2-dsl.md](2-dsl.md)). |
| **Middleware** | **`Topcoat`** + **`Cadre wrapper`** | Topcoat's `Layer` trait + `tower` (`TowerLayer`) for ecosystem middleware (`tower-http` CORS/timeout), ordered top-to-bottom by `router!`. | Topcoat already has `Layer` + Tower interop. No new middleware trait needed. |
| **CSRF Protection** | **`Topcoat`** | Topcoat's built-in `OriginPolicy` blocks cross-origin state-changing requests and WebSockets before layers run. | Modern Fetch Metadata / `Origin` verification is already built into Topcoat—no legacy synchronizer token needed. |
| **Controllers / Handlers** | **`Tokio / Rust`** | Plain `async fn(cx: &Cx, ...)` functions organized in normal Rust modules. | Zero controller base classes or scattered derive attributes. |
| **Requests & Content Parsing** | **`Topcoat`** + **`Full Cadre`** | Topcoat reads `Body`, `Form`, `Json`, `Multipart`, `headers`, `client_ip`, `BodyLimit`. `router!` wires typed `path`/`query`/`body`/`header`/`cookie` extraction into handler args. | Reuses Topcoat's HTTP extractors; `router!` eliminates manual glue. |
| **Responses & Compression** | **`Topcoat`** | Topcoat's `IntoResponse`, `AsyncIntoResponse`, `SeeOther`, `Sse`, `WebSocketUpgrade`, and built-in `compression` feature (gzip/br/zstd). | Already first-class in Topcoat `0.12.1`. |
| **Views, Components & Reactivity** | **`Topcoat`** | `view!`, `#[component]`, `#[layout]`, `$(...)` signals, `#[shard]`, `#[procedure]`, `live!`, `suspense`, `error_boundary`, `topcoat ui`, Tailwind, `asset!`, fonts, icons. | Topcoat's core superpower. Never wrap or obscure it. |
| **URL Generation & Active Links** | **`Full Cadre`** (`cadre-router`) | Generated typed handles (`App::admin().orders().index().page(2)`) implementing Topcoat `AttributeValueViewParts` + O(1) `RouteId` `.is_current(cx)` + `.can(cx)`. | Extends Topcoat's `runtime::link` with typed queries, form methods, and unified permission checks. |
| **Session Transport & Cookies** | **`Topcoat`** | `topcoat::cookie` (`CookieLayer`, signed/private `cookie_store`) and `topcoat::session` (32-byte random token, `__Host-` cookie, SHA-256 `TokenHash`, `start`/`stop`/`refresh`/`rotate`). | Topcoat owns the crypto & cookie mechanics; `cadre-auth` adds storage & lifecycle policy. |
| **Flash Messages & Old Input** | **`Full Cadre`** (`cadre-forms`) | `FlashLayer` over Topcoat `cookie_store` (pre-stream read/clear, sensitive-field stripping, 4 KB cache spill). | Solves PRG form UX safely around Topcoat's cookie-seal rule ([4-forms-data.md](4-forms-data.md)). |
| **Validation** | **`Cadre wrapper`** (`garde`) + **`Full Cadre`** | `garde::Validate` for sync multi-field rules + `AsyncValidate` / `FieldErrors` for DB rules, automatically invoked by `router!` `body form`/`json`. | Never reinvent validation DSLs; `garde` is idiomatic Rust and pairs cleanly with raw input structs. |
| **Error Handling** | **`Full Cadre`** (`cadre-forms`) over **`Topcoat`** | Pathless `ErrorLayer` intercepting all errors before Topcoat's terminal 500 fallback; negotiates branded HTML vs RFC 9457 JSON and redacts prod 500s. | Bridges Topcoat's fixed built-in error downcast list to full app/domain error handling. |
| **Logging & Tracing** | **`Cadre wrapper`** (`tracing`, `tracing-subscriber`) | `cadre-app` configures JSON/pretty output, `TraceLayer` request spans, `RequestId` (ULID), and route-name tagging from `App::describe()`. | Standard Rust observability stack; Cadre just removes 80 lines of repetitive setup. |

---

## 3. Digging Deeper

| Laravel concept | Owner | How it is handled | Why this boundary |
|---|---|---|---|
| **Artisan CLI** | **`Cadre wrapper`** (`clap`) | `cadre-app` provides `serve`, `worker`, `migrate`, `seed`, `routes`, `check` plus user-extensible subcommands. | Single-binary Rust ops UX without inventing a custom arg parser. |
| **Broadcasting / Real-Time** | **`Topcoat`** + **`Cadre wrapper`** (`cadre-events`) | Topcoat `live!`/`emit!` + WebSockets (`runtime::connected`) + SSE, fed by `cadre-events` (`tokio::sync::broadcast` single-node, `fred` Pub/Sub or PG `LISTEN/NOTIFY` multi-node). | Topcoat already pushes live HTML over WS; Cadre only supplies the typed pub/sub bus. |
| **Cache** | **`Cadre wrapper`** (`moka`, `fred`, `postcard`) | Typed versioned `CacheKey`, singleflight coalescing, O(1) tag counters, resilient decode, `MemoryCache` / `RedisCache` / `TieredCache` ([5-system.md](5-system.md#51-cache-cadre-cache)). | `moka` and `fred` are best-in-class engines; Cadre adds type safety, versioning, and `TestApp` parity. |
| **Collections & String/Path Helpers** | **`Tokio / Rust`** (+ **`External (direct)`**) | Rust `Iterator`, `str`, `std::path::Path`, `itertools` when needed. | PHP needed `Collection`/`Str`; Rust's stdlib is already superior. |
| **Concurrency / Async** | **`Tokio / Rust`** | `tokio::join!`, `tokio::try_join!`, `tokio::select!`, `tokio::task::spawn_blocking`, `JoinSet`. | Never wrap Tokio's own primitives. |
| **Context (Request/Log Metadata)** | **`Topcoat`** (`Cx`) + **`Cadre wrapper`** (`tracing`) | Topcoat `Cx` carries typed values; `TraceLayer` attaches `RequestId`, route name, and `user_id` to tracing spans. | Already native to Topcoat + `tracing`. |
| **Events & Listeners** | **`Cadre wrapper`** (`cadre-events`) | Typed `EventBus` for decoupled in-process/distributed notifications; async side effects that must not be lost use `cadre-jobs` transactional outbox. | Distinguishes ephemeral pub/sub (events) from guaranteed delivery (outbox jobs). |
| **File Storage & Media** | **`Cadre wrapper`** (`opendal`, `infer`, `image`) | Named `opendal` disks (`local`, `s3`/R2, `gcs`, `memory`) in `Cx` + streaming upload cap, magic-byte MIME verification, opaque ULID keys, presigned URLs, EXIF-stripped thumbnails. | Apache OpenDAL already solved multi-cloud storage; Cadre adds upload security and `Cx`/`TestApp` wiring. |
| **HTTP Client** | **`External (direct)`** (**`concord`** / `reqwest`) | Use **`concord`** (typed declarative API clients) or `reqwest` directly in app code. | **Do not wrap inside Cadre!** Concord already owns this problem cleanly. |
| **Localization (i18n)** | **`Topcoat`** | Topcoat's `l10n` + `l10n-fluent` (`messages!`, `t!`, `negotiate`, `l10n-number`, `l10n-datetime`). `cadre-forms` resolves validation keys through it automatically. | Already first-class in Topcoat `0.12.1`. |
| **Mail** | **`Topcoat`** + **`Full Cadre`** (`cadre-jobs`) | Topcoat's `topcoat::mail` renders HTML emails with `view!` + `SmtpTransport`/`FileTransport`/`MemoryTransport`. Queued sending runs via `cadre-jobs`; optional HTTP API transports (Resend/SES) plug into Topcoat's `Transport` trait. | Reuses Topcoat's mailer directly; Cadre adds queued outbox delivery and optional API transports. |
| **Notifications (Multi-channel)** | **`Full Cadre`** *(opt-in Phase 3)* | Optional `cadre-notify` trait dispatching across `topcoat::mail`, webhooks/Slack, and Toasty in-app `Notification` table via `cadre-jobs`. | Clean opt-in layer once `mail` + `jobs` + `data` are solid; not needed in M0–M2. |
| **Package / Plugin Development** | **`Tokio / Rust`** | Normal Cargo crates exporting `Toasty` models, `Policy` impls, plain handler modules, and `topcoat::view` components wired into the app's root `router!`. (`subrouter!`/`mount` deferred to Phase 2+.) | Cargo gives clean Rust modularity with zero runtime plugin loader complexity. |
| **Processes** | **`Tokio / Rust`** | `tokio::process::Command`. | Zero reason to wrap Tokio's process API. |
| **Queues & Background Jobs** | **`Full Cadre`** (Toasty Outbox) + **`Cadre wrapper`** (`apalis` / `fred`) | Default Toasty Transactional Outbox (atomic with DB tx, retries/backoff, `unique_key`, DLQ, embedded or split worker) + optional `apalis`/Redis backend. | Solves dual-write bugs out of the box with zero extra infra while keeping a high-scale door open. |
| **Durable Workflows** *(Laravel Rust)* | **`External (direct)`** (e.g. `restate-sdk` / Temporal) | Use `cadre-jobs` for normal multi-step/retried background work; use a dedicated durable execution engine (`restate-sdk` or Temporal) if you need multi-week checkpointed state machines. | Honest boundary: building a reliable durable workflow engine is its own product, not a glue crate. |
| **Rate Limiting** | **`Cadre wrapper`** (`governor`, `fred`) | `LimitLayer` wired into `router!` `limit` directive (`Ip`, `UserOrIp`, `ApiToken`, `Custom` keys + RFC `RateLimit-*` / `Retry-After` headers). | `governor` is rock-solid; Cadre integrates it into `router!`, `Clock`, and `ErrorLayer`. |
| **Task Scheduling (Cron)** | **`Cadre wrapper`** (`cron` / `jiff`) + **`Full Cadre`** | Code-declared `Schedule` with distributed lease locking (DB row or Redis lease) so multi-instance deploys never duplicate runs. | Lightweight and shares the exact same worker/outbox runtime. |
| **Asset Bundling / CSS** | **`Topcoat`** | Topcoat `asset!`, `tailwind` (zero Node), `fontsource`, `iconify`, `topcoat ui`. | Completely solved by Topcoat. |
| **Configuration** | **`Cadre wrapper`** (`figment`) | Layered `cadre.toml` + `cadre.{env}.toml` + `CADRE__*` env + `.env` (dev) into typed structs with `Secret<T>` redaction and fail-fast startup validation. | `figment` is proven; Cadre adds `Secret<T>` hygiene and standardized conventions. |
| **Date & Time** | **`External (direct)`** (`jiff`) + **`Full Cadre`** (`Clock`) | Use `jiff` directly (already aligned with Topcoat `l10n-datetime` and Toasty); read current time from Cadre's injectable `Clock` when test determinism matters. | Avoids `chrono`/`time` split by standardizing on `jiff` like Topcoat. |

---

## 4. Security

| Laravel concept | Owner | How it is handled | Why this boundary |
|---|---|---|---|
| **Authentication (Sessions)** | **`Full Cadre`** (`cadre-auth`) over **`Topcoat`** + **`Toasty`** | Multi-guard `AuthLayer`, Toasty `Session` model, fixation-safe `sign_in`, `rotate`, throttled sliding expiry, `RecentAuth` sudo mode, safe `?next=` redirect. | Topcoat provides cookie tokens; Cadre provides the full auth system. |
| **Authorization (Roles, Perms, Policies)** | **`Full Cadre`** (`cadre-auth`) | Typed `Principal` (`Role`/`Perm` enums), `AccessRule` algebra in `router!`, front `.can(cx)` parity, `TenantLayer`, `Policy<R>` (`Allow`/`Deny`/`Hide`), unforgeable `Auth<U>` & `Authorized<R, A>` proofs. | Core Cadre differentiator—stronger than Laravel's string gates. |
| **API Tokens (Sanctum)** | **`Full Cadre`** (`cadre-auth`) over **`Toasty`** | Prefixed bearer tokens (`cdr_live_...`), SHA-256 hash storage, `user.perms ∩ token.scopes` narrowing, expiry, debounced `last_used_at`. | Reuses the exact same `Principal` & `Access` model as sessions. |
| **OAuth2 / OIDC Social Login (Socialite)** | **`Cadre wrapper`** (`oauth2`, `openidconnect`) | Opt-in `cadre-auth` `oidc` feature handling PKCE (`S256`) + encrypted `state`/`nonce` cookie via Topcoat `cookie_store`. | Never hand-roll OAuth/OIDC protocol math. |
| **OAuth2 Server (Passport)** | **`External (direct)`** (e.g. `oxide-auth` / external IdP like Keycloak/Auth0) | Out of scope for Cadre core. | Full OAuth2 authorization server RFC compliance is a specialized product. |
| **Password Hashing** | **`Cadre wrapper`** (`argon2`) | Argon2id (OWASP params) inside `tokio::task::spawn_blocking`, constant-time dummy verify on unknown user, automatic `needs_rehash` detection. | Standard Rust crypto crate wrapped with async/timing safety. |
| **Email Verification & Password Reset** | **`Full Cadre`** (`cadre-auth`) | Single-use SHA-256-hashed short-TTL token flows + signed URLs + Topcoat `mail` templates + `RecentAuth` / session revocation on reset. | Tightly integrated with `Session`, `Principal`, `Mailer`, and `router!`. |
| **Signed URLs** | **`Full Cadre`** (`cadre-router` + `cadre-auth`, using `hmac`/`sha2`) | Route handle `.signed(cx, ttl)` appends HMAC-SHA256 signature + expiry; verified via `access SignedUrl;` in `router!` with constant-time compare (`subtle`). | Huge ergonomic win for email verification, unsubscribe, and private downloads—zero DB token table needed for stateless links! |
| **Encryption at Rest (`Crypt`)** | **`Cadre wrapper`** (`chacha20poly1305` / `zeroize`) | Opt-in `cadre::crypto::Cipher` (XChaCha20-Poly1305, key rotation support via key ID prefix) for encrypting sensitive DB fields (e.g. third-party OAuth refresh tokens). | Note: cookies are already encrypted by Topcoat `cookie::Key`; this covers DB/application payloads. |
| **CORS & Security Headers** | **`Cadre wrapper`** (`tower-http::cors`) + **`Full Cadre`** (`SecurityHeadersLayer`) | `tower-http` `CorsLayer` via Topcoat's `tower` feature; `SecurityHeadersLayer` sets safe defaults (`X-Content-Type-Options: nosniff`, `Referrer-Policy`, `X-Frame-Options`, optional `HSTS` & nonce-based `CSP`). | Eliminates boilerplate security misconfigurations. |
| **Trusted Proxies** | **`Topcoat`** | `RouterBuilder::trusted_proxies(TrustedProxies::new()...)` configured from `cadre-app` config. | Already built into Topcoat `0.12.1`. |

---

## 5. Database & ORM

| Laravel concept | Owner | How it is handled | Why this boundary |
|---|---|---|---|
| **Connections & Pooling** | **`Toasty`** | `toasty::Db::builder().models(...).connect(url)` configured by `cadre-app` and stored in `Cx`. | Toasty owns drivers and pooling across SQLite, Postgres, MySQL, DynamoDB. |
| **Models & Relationships** | **`Toasty`** | `#[derive(toasty::Model)]`, `#[key]`, `#[auto]`, `#[unique]`, `#[index]`, `#[has_many]`, `#[belongs_to]`, `#[has_one]`, `.include(...)` eager loading. | Core Toasty domain—never wrap away. |
| **Query Builder** | **`Toasty`** | Generated typed Toasty query builders (`Order::filter_by_...`, `.order_by(...)`, `.limit(...)`). | Native to Toasty. |
| **Migrations** | **`Toasty`** + **`Cadre wrapper`** (`cadre-app` CLI) | `toasty::embed_migrations!()` + `toasty-cli` exposed through `app migrate [status|apply|generate]`. | Zero custom migration engine; just unified CLI/config wiring. |
| **Transactions** | **`Toasty`** + **`Full Cadre`** (`cadre-data`) | `toasty::Db::transaction()` plus `cadre::data::transaction(cx, async |tx| ...)` helper that integrates cleanly with `cadre::jobs::enqueue_in(tx, ...)`. | Keeps Toasty's `Transaction` visible while enabling atomic outbox writes. |
| **Pagination** | **`Full Cadre`** (`cadre-data`) | `CursorPage<T>` (keyset `limit + 1`, zero `COUNT(*)`) and `Page<T>` (offset, clamped max `per_page`) + `topcoat ui` paginator wired to `router!` handles. | Not provided by Toasty; directly bridges DB to Topcoat UI and JSON APIs. |
| **Seeding & Factories** | **`Full Cadre`** (`cadre-data` + `cadre-testkit`) | `trait Seeder` (run by `app seed`, prod-guarded) and composable `Factory` traits for dev & `TestApp`. | Not provided by Toasty; essential for fast testing and dev onboarding. |
| **API Resources / DTO Serialization** | **`External (direct)`** (`serde` + `From<Model>`) | Plain Rust DTO structs with `#[derive(Serialize)]` + explicit `From<Order> for OrderDto`. | Rust structs + `From` are cleaner, faster, and safer than Eloquent JSON Resource wrappers (prevents accidental secret field leaks like `password_hash`!). |
| **Casts / Accessors / Mutators** | **`Toasty`** + **`Tokio / Rust`** | Typed Rust fields/enums on Toasty models + normal `impl Model` methods. | Rust already has methods and strong types—no magic `__get`/`__set` hooks. |
| **Soft Deletes & Timestamps** | **`Full Cadre`** *(convention, not magic)* | Explicit `created_at`/`updated_at`/`deleted_at: Option<Timestamp>` fields + small helper traits (no hidden global query mutation that surprises developers!). | Global implicit query scopes cause subtle admin/audit bugs; explicit helpers (`Order::active()`) stay readable. |
| **Model Observers / Lifecycle Hooks** | **Rejected (`Tokio / Rust`)** | Explicit domain service functions (`orders::create(cx, ...)`) calling `transaction` + `jobs::enqueue_in` + `events::publish`. | Implicit ORM save callbacks create invisible spooky-action-at-a-distance; explicit Rust service functions + transactional outbox are vastly easier to debug and test. |
| **Raw SQL Escape Hatch** | **`External (direct)`** (`sqlx` pool alongside Toasty, when needed) | For complex analytical/CTE queries Toasty doesn't model, open a read-only/shared `sqlx` pool in `Cx` directly. | Honest door down—never force analytical SQL through an ORM. |
| **Full-Text Search (Scout)** | **`External (direct)`** (`meilisearch-sdk`, `tantivy`, or Postgres FTS) | Call directly from domain services, indexed asynchronously via `cadre-jobs` outbox. | Search engines differ wildly; wrapping them creates lowest-common-denominator limits. |
| **Redis (Direct Commands / Streams)** | **`External (direct)`** (`fred`) | `cadre-cache`/`cadre-limit` expose their underlying `fred` client via `Cx` when configured. | Door down: users can run arbitrary Redis commands/Lua scripts directly. |

---

## 6. Summary Count — Keeping Cadre Lean

Out of **~55 Laravel-class capabilities**:
- **~14** are already solved directly by **`Topcoat`** (views, signals, shards, procedures, cookies, session tokens, CSRF, compression, mail, Fluent l10n, assets, Tailwind, `topcoat ui`, OpenAPI/sitemap primitives, trusted proxies).
- **~6** are already solved directly by **`Toasty`** (models, relations, queries, drivers, pooling, transactions, migrations).
- **~8** are already solved better by **`Tokio / Rust`** or **`External (direct)`** (iterators, concurrency, processes, HTTP client via **`concord`**, DTOs via `serde`, dates via `jiff`, search, durable workflows, raw SQL).
- **~13** are thin **`Cadre wrapper`** seams over best-in-class Rust crates (`garde`, `argon2`, `oauth2`/`openidconnect`, `moka`/`fred`, `governor`, `opendal`/`infer`/`image`, `chacha20poly1305`, `tower-http`, `figment`, `tracing`, `clap`, `apalis`).
- Only **~14** are true **`Full Cadre`** original design—and they cluster tightly into **4 high-leverage pieces**:
  1. **`router!` + `SignedUrl`** (single tree + 3 outputs + compile-time checks + HMAC signed URLs; `subrouter!`/`mount` deferred to Phase 2+)
  2. **`cadre-auth`** (multi-guard `AuthLayer`, Toasty sessions/tokens, RBAC + token narrowing, `Policy<R>` + unforgeable proofs)
  3. **`cadre-forms` + `cadre-data`** (`FlashLayer`, `ErrorLayer`, `Page`/`CursorPage`, Toasty transactional outbox + lease cron)
  4. **`cadre-testkit`** (`TestApp` + `TestClock` + `Factory`)

Everything else stays out of Cadre's core—zero bloat, zero wheel-reinvention, maximum quality.
