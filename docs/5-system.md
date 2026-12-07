# 5. System Services: Cache, Rate Limits, Storage, Jobs, Events & CLI

*Cadre design · chapter 5 · [index](../README.md) · prev: [4. Forms, Data & Testing](4-forms-data.md) · next: [6. Contracts & Tradeoffs](6-contracts.md)*

Everything a production application needs around Topcoat + Toasty—wired cleanly into `Cx`, config, graceful shutdown, and `TestApp` without reinventing the underlying Rust engines.

---

## 5.1 Cache (`cadre-cache`)

First, keep the boundary crisp:
- **Per-request deduplication** belongs to Topcoat's built-in `#[memoize]`.
- **`cadre-cache`** is for **cross-request** caching.

### Typed, versioned cache keys (zero key collisions, safe rolling deploys)

Raw string keys (`"user:42"`) collide silently and crash during rolling deploys when a cached struct changes shape. Cadre uses typed keys with an explicit schema version:

```rust
pub trait CacheKey: Send + Sync {
    const NAMESPACE: &'static str;
    const VERSION: u32 = 1;
    type Value: Serialize + DeserializeOwned + Clone + Send + Sync + 'static;

    fn suffix(&self) -> Cow<'_, str>;
    fn ttl(&self) -> Duration;
    fn tags(&self) -> SmallVec<[Cow<'_, str>; 4]> { SmallVec::new() }
}
```

- Physical wire key: `{env}:{NAMESPACE}:v{VERSION}:{suffix}`.
- **Deserialization resilience:** If a cached blob fails to deserialize (corrupt or mismatched format), `cadre-cache` logs a `tracing::warn!`, evicts the entry, and treats it as a **cache miss**—never a `500`.

### Stampede protection & negative caching
- **`cache.get_or_try_insert(&key, || async { ... }).await`** provides **singleflight coalescing**: if 500 concurrent requests miss on the same expired key, only **one** executes the DB loader while the remaining 499 await its result (backed natively by `moka::future::Cache::try_get_with` locally, plus optional stale-while-revalidate `soft_ttl` / `hard_ttl` on Redis).
- **Negative caching:** `type Value = Option<Product>` explicitly caches `None` with a configurable short `negative_ttl` to prevent cache-penetration attacks on missing IDs.

### Backends & invalidation
| Backend | Crate | When to use |
|---|---|---|
| **`MemoryCache`** | `moka` | Single-node apps & `TestApp`. Always bounded by max capacity + TinyLFU eviction (never unbounded `HashMap` OOM). |
| **`RedisCache`** | `fred` | Multi-node apps. Compact binary serialization (`postcard`) or JSON, connection pooling, env prefixing. |
| **`TieredCache`** | `moka` (L1) + `fred` (L2) | Ultra-low latency reads with short L1 TTL + Redis Pub/Sub invalidation broadcast across nodes. |

- **Tag invalidation without `SCAN`/`KEYS *`:** Tags use lightweight monotonic **generation counters** (e.g. `tag:org:42 -> gen 7`) folded into lookup keys or an indexed invalidation set, so `cache.invalidate_tag("org:42").await` is O(1) and safe on huge Redis instances.

---

## 5.2 Rate limiting (`cadre-limit`)

Wired directly into the `limit` directive of `cadre::router!`:

```rust
POST sign_in(input: LoginForm) "/login" => auth::sign_in {
    body form(input);
    limit RateLimit::per_min(10).burst(3).by(LimitKey::Ip);
}
```

- **Engines:** **`governor`** (GCRA algorithm, zero external dependency, single-node & `TestApp`) or **Redis atomic GCRA Lua script** (`fred`) for multi-node deployments behind the same `RateLimiter` trait.
- **Keying (`LimitKey`):**
  - `LimitKey::Ip` — reads Topcoat's `client_ip(cx)` (safely ignores spoofed `X-Forwarded-For` unless `TrustedProxies` is configured!).
  - `LimitKey::UserOrIp` — keys by authenticated `Principal::id()` when signed in, falling back to `Ip` for anonymous requests (prevents shared office NATs from locking out signed-in users).
  - `LimitKey::ApiToken` — per bearer token.
  - `LimitKey::Custom(fn(&Cx) -> Option<String>)` — e.g. per tenant ID or normalized login email.
- **HTTP compliance:** Attaches standard `RateLimit-Limit`, `RateLimit-Remaining`, `RateLimit-Reset`, and `Retry-After` headers. Exceeded limits return `RateLimitError` → `ErrorLayer` renders `429 Too Many Requests` in `Html` or RFC 9457 `Json`.
- **Testable without `sleep`:** Uses Cadre's injectable `Clock`.

---

## 5.3 File storage & media (`cadre-storage`)

Topcoat's `asset!` handles compile-time static assets. `cadre-storage` handles **runtime user uploads** via **Apache `opendal`**:

- **Named disks:** Configure `local` (`Fs`), `s3` (AWS S3 / Cloudflare R2 / MinIO), `gcs`, or `memory` (`TestApp`) from config, injected into `Cx`.
- **Upload safety built in:**
  1. **Streaming upload:** Reads Topcoat's `Multipart` field stream directly into storage/temp buffer with a hard byte cap—never loads unbounded uploads into RAM.
  2. **Magic-byte verification (`infer`):** Never trusts the client's `Content-Type` header or filename extension; inspects actual leading bytes against an explicit policy (`UploadPolicy::images().max_bytes(5 * MB)`).
  3. **Safe opaque keys:** Generates collision-free ULID/UUIDv7 object keys with verified extensions—zero path traversal or overwrite vulnerabilities.
  4. **Presigned URLs:** `storage.presign_read(key, Duration::from_mins(15))` and `presign_write(...)` for direct-to-S3 uploads when desired.
  5. **Image processing (opt-in `image` / `fast_image_resize`):** Always runs on `spawn_blocking` or inside a background job (never blocks HTTP workers), strips EXIF metadata by default (privacy!), and emits WebP/AVIF variants.

---

## 5.4 Background jobs, transactional outbox & scheduler (`cadre-jobs`)

### Solving the dual-write bug: Transactional Outbox by default
Pushing a job to Redis *outside* your DB transaction causes two classic production bugs: either the DB rolls back and a ghost email fires, or Redis fails after commit and the job is lost forever.

Cadre provides a **Toasty-backed Transactional Outbox** as its default zero-extra-infra queue (with optional **`apalis` / Redis** backend when throughput demands it):

```rust
#[derive(Debug, Serialize, Deserialize)]
pub struct SendOrderReceipt {
    pub order_id: u64,
}

impl cadre::jobs::Job for SendOrderReceipt {
    const NAME: &'static str = "orders.send_receipt";
    const MAX_RETRIES: u32 = 5;

    fn unique_key(&self) -> Option<String> {
        Some(format!("receipt:{}", self.order_id)) // idempotent dedup!
    }

    async fn run(self, cx: &Cx) -> cadre::Result<()> {
        // Exact same `Cx` services as HTTP handlers: Db, Mailer, Storage, Cache!
        let order = Order::get_by_id(&mut db(cx), &self.order_id).await?;
        mail::send_receipt(cx, &order).await
    }
}
```

- **Atomic enqueue:** `cadre::jobs::enqueue_in(tx, SendOrderReceipt { order_id }).await?` writes into the `cadre_jobs` Toasty table inside the **same DB transaction**.
- **Reliability:** Exponential backoff + jitter, per-job timeout, idempotency via `unique_key`, stale-lock heartbeat recovery (if a worker crashes mid-job), and a **Dead-Letter Queue (DLQ)** table preserving failed payloads + error traces for inspection/replay.
- **Deployment modes:**
  - **Embedded (default for small/medium apps):** `app serve` runs HTTP + background worker pool in one single binary.
  - **Split:** `app serve --no-workers` + dedicated `app worker --queues default,mail --concurrency 16`.

### Cron scheduler with distributed lease locking
```rust
cadre::jobs::Schedule::new()
    .job("0 * * * *", PruneExpiredSessions)
    .job("0 8 * * *", SendDailyDigest)
```
Every scheduled tick acquires a short lease row (DB) or lease key (Redis) keyed by `(job_name, scheduled_window)` so running 3 instances of your binary **never runs the same cron job 3 times**.

---

## 5.5 Typed domain events & Topcoat `live!` bridge (`cadre-events`)

A thin typed `EventBus` in `Cx`:
- **Single-node:** `tokio::sync::broadcast` (zero external infra).
- **Multi-node (opt-in):** Redis Pub/Sub (`fred`) or PostgreSQL `LISTEN/NOTIFY`.

**Direct Topcoat synergy:** Because Topcoat already has `live!` / `emit!` and WebSocket `runtime::connected(cx)`, a connected shard or page can subscribe to typed domain events (`events::subscribe::<OrderUpdated>(cx)`) and stream fresh server-rendered HTML directly to browsers—no separate Reverb/Socket.IO server required.

---

## 5.6 App shell, config, observability & CLI (`cadre-app`)

One cohesive entrypoint that wires Topcoat, Toasty, and every chosen Cadre crate without hiding them:

### 1. Layered typed config (`figment`)
- Precedence: defaults → `cadre.toml` → `cadre.{env}.toml` → `CADRE__*` environment variables (plus `.env` in dev).
- Sensitive values wrapped in `Secret<String>` (redacted in `Debug`/`Display`/logs, matching Concord's invariant).
- **Fail fast at startup:** Missing required secrets, invalid URLs, or bad cookie keys exit immediately with a single human-readable error listing every misconfigured key.

### 2. Observability (`tracing`)
- Structured JSON logs in production, compact colored logs in dev.
- `TraceLayer` assigns a `RequestId` (ULID, honoring trusted incoming `x-request-id`), attaches a tracing span with `route = descriptor.name`, `method`, `status`, `latency_ms`, and `user_id` (never PII, tokens, or raw bodies).

### 3. Health probes & graceful shutdown
- Built-in `/healthz` (process alive) and `/readyz` (verifies `Db` + optional `Cache` connectivity; returns `503` while shutting down).
- On `SIGTERM`/`SIGINT`: marks `/readyz` unhealthy → stops accepting new connections → drains in-flight HTTP requests & WebSockets (up to shutdown timeout) → finishes active jobs cleanly → flushes `tracing` & closes pools.

### 4. Unified single-binary CLI (`clap`)
Every Cadre application binary ships with one consistent CLI out of the box:

| Command | What it does |
|---|---|
| `app serve` | Starts Topcoat HTTP server (+ embedded workers/scheduler unless `--no-workers`). |
| `app worker` | Runs background job workers and/or cron scheduler only. |
| `app migrate [status\|apply\|generate]` | Delegates to Toasty migrations using the app's real config. |
| `app seed [name]` | Runs registered `Seeder`s (refuses to run in `production` without `--force`). |
| `app routes [--json]` | Prints `App::describe()`: `METHOD \| PATH \| KIND \| ACCESS \| LIMIT \| FORMAT`. |
| `app check` | Pre-deploy gate: validates config, DB connection, pending migrations, and storage disk reachability. |
