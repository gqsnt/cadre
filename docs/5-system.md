# 5. System Services: Cache, Rate Limits, Storage, Jobs, Events & CLI

*Cadre design · chapter 5 · [index](../README.md) · prev: [4. Forms, Data & Testing](4-forms-data.md) · next: [6. Contracts & Tradeoffs](6-contracts.md)*

This chapter covers the batteries a production application needs around Topcoat and Toasty, and what each one promises per backend, failure mode and clock. All of these batteries are optional and opt in independently (T6). The proposed default facade features are `router`, `auth`, `forms`, `data` and `app`.

**Status.** This is normative design. Commit `8dfd9da` contains no implementation, manifest or lockfile. The frozen signatures in this chapter are `Clock`, `CacheKey`, `LimitKey`, `RateLimit`, `Job` and `enqueue_in`. Everything else marked *sketch* is an unfrozen illustration. The backing crates `moka`, `fred`, `governor`, `opendal`, `infer`, `figment` and `clap` were **not** inspected in the local Cargo registry for this design; the local `governor` adapter is pinned and verified in **M2** (where Backroom's rate-limit gate first requires it), and the remaining adapters (`moka`, `fred`, `opendal`, `infer`, `figment`, `clap`) are pinned and verified in **M3/M4**.

---

## 5.0 Shared foundation: `Clock` and `Secret<T>`

```rust
// cadre::core
pub trait Clock: Send + Sync + 'static {
    fn now_utc(&self) -> jiff::Timestamp;
    fn monotonic(&self) -> Duration;
}
```

The clock is injected once through `AppServices::new(store, clock)`. Wall time (`now_utc`) is used for **stored** deadlines and scheduled instants. Monotonic time is used for **process-local** intervals. Expiry always means `now >= expires_at`. `jiff` is on the 0.2 line, the same `Timestamp` type that Toasty's `jiff` feature uses.

| Component | Who owns time |
|---|---|
| Cadre auth, signed URLs, flash, scheduler | Injected `Clock` |
| Moka (in-process cache) | Moka's crate-private clock. `TestApp` swaps in a Cadre fake cache for deterministic expiry. |
| Governor (local limiter) | Cadre monotonic time via a Governor `Clock` adapter, **only where the constructor selects it** |
| Redis via `fred` | Redis server TTL and server time |
| Outbox leases (shared deployment) | **Authoritative database time**. A single-process SQLite fixture may inject time. |
| Storage staging | Cadre owns local staging deadlines. Provider signatures and object expiry are external. |

`cadre::core::Secret<T>` wraps credentials and keys. Its `Debug`/`Display` are redacted (K10). A secret is **never** written to logs, traces, logged URLs, flash, error bodies or job diagnostics. **Intentional delivery is allowed**: a password-reset or magic-link mail, or a newly issued API token shown once, exposes the secret through an explicit accessor to the one intended recipient. The URL inside that mail is a credential, so it must never be logged or traced, and `TraceLayer` redacts it when the link is later followed.

---

## 5.1 Cache (`cadre-cache`)

### Versioned keys

```rust
// cadre::cache
pub trait CacheKey: Send + Sync {
    const NAMESPACE: &'static str;
    const VERSION: u32;
    type Value: Serialize + DeserializeOwned + Clone + Send + Sync + 'static;
    fn encode_key(&self, out: &mut Vec<u8>);
    fn ttl(&self) -> Duration;
}
```

```rust
pub struct OrderSummaryKey { pub org: OrgId, pub order: OrderId }

impl CacheKey for OrderSummaryKey {
    const NAMESPACE: &'static str = "order-summary";
    const VERSION: u32 = 3;                       // bump when Value's shape changes
    type Value = Option<OrderSummary>;            // cached None is a hit
    fn encode_key(&self, out: &mut Vec<u8>) { /* length-framed org, order */ }
    fn ttl(&self) -> Duration { Duration::from_secs(300) }
}
```

**Framing (K21).** The stored key is a length-framed tuple of *(environment, `NAMESPACE`, `VERSION`, tenant where applicable, `encode_key` bytes)*. During a rolling deploy, old and new binaries with different `VERSION`s read disjoint keys, so neither decodes the other's shape.

**Decode corruption is a warned miss.** Bytes that fail to decode are logged with a warning and treated as a miss. Eviction is **conditional on the observed entry** (compare-and-delete), so a newer, valid fill is never removed. A failed eviction **cannot** turn corruption into a 500. **Backend unavailability stays distinguishable** from a miss: callers see an error (or a configured bypass), not a silent recompute storm.

**`None` is a value.** With `Value = Option<T>`, a cached `None` is a **hit** (negative caching), and `ttl()` bounds it.

### Singleflight (K22)

Within **one process and one shared cache instance**, overlapping misses for the same key *and generation* share **one active loader**:

- If the loader fails or its future is dropped, waiters are released and the next caller **may retry**. A failure is not cached unless the loader returned it as a value.
- **Invalidation fences stale fills.** A loader started before an invalidation is not allowed to publish after it (see generations below).
- **Distributed singleflight is not promised.** N processes may run N loaders. A cross-process lock protocol would need separate qualification.

### O(1) tag invalidation via generations

*Sketch, unfrozen API.* Each tag (for example `org:7:orders`) has a monotonically increasing **generation counter**:

- `invalidate_tag(tag)` increments one counter, an **O(1)** write that does not depend on how many entries carry the tag.
- Each entry records the generations of its tags at fill time. A read compares them with the current counters, and a mismatch is a miss. Read cost is O(tags on that entry), not O(entries under the tag).
- A fill whose captured generation is older than the current one is discarded. This is the fence that K22 refers to.
- Stale entries are not deleted eagerly. They age out by TTL or eviction.

### Per-backend guarantees

| Backend | Expiry clock | Singleflight | Invalidation visibility | Unavailability |
|---|---|---|---|---|
| In-process (Moka) | Moka native. Not `TestClock`. | Per shared cache instance, within one process (K22) | Immediate in-process | n/a |
| Redis via `fred` | Redis server TTL | Per shared cache instance, within one process | Immediate for subsequent reads. Generations stored in Redis. | Distinguishable error |
| Tiered L1 (Moka) + L2 (Redis) | L1 local, L2 server | Per shared cache instance, within one process | **Bounded stale window** on L1. Peers see the bump once their L1 entry expires or their generation check refreshes. | L2 error surfaces. L1 hits continue. |
| Test fake | `TestClock` | Per shared cache instance, within one process | Immediate | Injectable |

The tiered stale window is a configured bound and must be documented next to each use. Tiering never promises immediate cross-node invalidation.

---

## 5.2 Rate limiting (`cadre-limit`)

```rust
// cadre::limit
pub enum LimitKey { Ip, UserOrIp, ApiToken }
pub struct RateLimit(/* private */);

impl RateLimit {
    pub fn per_min(count: NonZeroU32) -> Self;
    pub fn burst(self, count: NonZeroU32) -> Self;
    pub fn by(self, key: LimitKey) -> Self;
    pub fn both(first: Self, second: Self) -> Self;
}
```

```text
scope api {
    guard bearer;
    access AccessRule::Authenticated;
    limit RateLimit::per_min(nz!(600)).by(LimitKey::ApiToken);
    POST import(input: ImportDto) "/import" => api::import {
        body json(input);
        override limit RateLimit::both(
            RateLimit::per_min(nz!(10)).by(LimitKey::ApiToken),
            RateLimit::per_min(nz!(100)).by(LimitKey::Ip),
        );
    }
}
```

*`nz!` stands for any `NonZeroU32` construction. The `access` line is required here: every leaf needs an explicit or inherited access expression (C1/K01).*

**Semantics.**

- `per_min(n)` defaults to an **IP** bucket with a **burst of one**. Use `.burst(...)` and `.by(...)` to adjust.
- Bucket identity includes the **quota identity**, the **target tenant** where applicable, and the **typed subject**. Two routes with identical numbers do not share a bucket by accident.
- `limit` is implicitly disabled at the root and inherited after that. A bare nested `limit` over an explicit inherited one is an error. Use `override limit …` or `override limit none`. `both(a, b)` is an explicit value and has no implicit parent operand.
- **Fail closed.** If a required key is unavailable (for example `ApiToken` with no token) or the limiter is unavailable, dispatch does not happen.
- Rejection returns **429** with `Retry-After` in **ceiling seconds**. `ErrorLayer` preserves that header.
- **Composed quotas** run in declaration order. If a later quota rejects, an earlier debit **may stand**, and there is no rollback.

**Position in the stack.** `LimitLayer` runs **inside** `AuthLayer`, so `UserOrIp` can see the resolved user. A consequence is that a login-attempt limit that protects **credential resolution itself** needs a **separate pre-auth admission**, because route `limit` runs after the guard has already resolved. A quota derived from the body runs after bounded extraction.

**Backends and clocks.**

| Backend | Time source | Determinism |
|---|---|---|
| Local Governor | Cadre monotonic via adapter | Deterministic under `TestClock` **only if** both the production and fixture constructors actually select the adapter |
| Redis (distributed) | Redis server time | Not controlled by `TestClock`. Needs its own integration gate. |

---

## 5.3 Storage (`cadre-storage`)

*Sketch. The OpenDAL adapter, `infer` sniffing and image re-encoding are unverified integrations.* **Feature gate:** `body multipart(...)` and `topcoat::router::content::multipart::Multipart` need Topcoat's `multipart` feature (`topcoat/multipart`), which the plain `topcoat = "=0.12.1"` pin does not enable by default. The proposed `cadre/storage` feature must forward it. Named disks (`"uploads"`, `"public"`) map to backends such as local FS or S3-compatible stores through an OpenDAL operator.

### Ingest pipeline (K23)

```text
multipart field (topcoat Multipart, streaming)
  → enforce total + per-object byte limits while streaming
  → write to PRIVATE staging key (never the public path)
  → sniff leading bytes (infer) — declared Content-Type and extension are hints only
  → validate against the allowed format set
  → bounded decode (pixel/dimension/frame limits) for images
  → derive variants
  → publish the verified object/version; delete staging
```

- **Streaming, never buffering the whole body.** Limits are enforced while bytes arrive, so an oversized upload is cut off at the limit. It is never fully read before being rejected.
- **Cleanup.** Incomplete or rejected writes are removed from staging. Staging deadlines use Cadre's `Clock` so that a sweeper can collect orphans.
- **Publish only verified objects.** Only the object that passed validation, at the version that was validated, becomes addressable.
- **Direct provider uploads** (presigned PUT) require the **same finalization step**: the object lands in staging, and the server-side verify-and-publish runs before anything references it.

### EXIF-stripped image variants

Variants (thumbnails, resized renditions) are **re-encoded from decoded pixels**, not copied byte for byte. Metadata such as EXIF GPS location and device serials is therefore not carried into published variants. Orientation is applied to the pixels before re-encoding. Whether the **original** is published at all is a per-disk policy. Publishing it requires an explicit opt-in, and by default the original is also re-encoded or kept private.

**Clock boundary.** Provider signature validity, object expiry and provider-side lifecycle rules are external clocks, and they need independent tests (K26).

---

## 5.4 Background jobs, transactional outbox & scheduler

### Frozen surface

```rust
// cadre::jobs
pub trait Job: Serialize + DeserializeOwned + Send + 'static {
    const NAME: &'static str;
    const VERSION: u32;
    fn run(self, cx: &Cx, delivery: Delivery)
        -> impl Future<Output = Result<()>> + Send;
}

pub async fn enqueue_in<J: Job>(
    tx: &mut toasty::Transaction<'_>,
    job: J,
    options: EnqueueOptions,
) -> Result<JobId>;
```

`Delivery` carries the stable job ID and the attempt number. Retry, queue and uniqueness settings belong to `EnqueueOptions` or registry configuration, not to the job type. `NAME` and `VERSION` identify the payload schema across deploys.

### Transactional outbox (K24, T5)

`enqueue_in` inserts the job row **through the supplied business transaction**. The default queue is a Toasty outbox with a qualified **SQLite** adapter.

```rust
let mut tx = db.transaction().await?;
let refund_id = record_refund(&mut tx, &proof, &input).await?;
cadre::jobs::enqueue_in(&mut tx, NotifyRefund { refund_id }, EnqueueOptions::default()).await?;
tx.commit().await?;      // job becomes claimable only now
```

- If the outer transaction rolls back, **no deliverable job** is left. Inside a savepoint, visibility still depends on the outer commit.
- Workers claim **only committed rows**.

### Fenced claims

Each job row carries `(id, generation, state, lease_until, attempt, max_attempts, deadline_utc)`, where `deadline_utc: Option<Timestamp>` is persisted at enqueue from `EnqueueOptions` or job registry configuration (for finite provider idempotency retention windows, strictly shorter than retention with safety margin for clock skew and in-flight execution). Every transition is a **conditional update** that requires **exactly one affected row**. Lease expiry alone does **not** change the generation, so every worker-owned transition must check lease validity itself. Claim, renew, retry, and pre-send dead-letter transitions enforce `deadline_utc`; `ack` checks only `(id, generation, state = running, lease_until > now)` so a confirmed external send initiated before `deadline_utc` can still be acknowledged to `done` if the clock crosses `deadline_utc` before `ack` commits while the lease remains valid:

| Transition | Condition | Effect |
|---|---|---|
| claim (ready, before deadline) | `id = j AND state = ready AND generation = g_observed AND due AND (deadline_utc IS NULL OR now < deadline_utc)` | `state = running`, `generation = g_observed + 1`, `lease_until = now + L` |
| claim (ready, deadline expired) | `id = j AND state = ready AND generation = g_observed AND deadline_utc IS NOT NULL AND now >= deadline_utc` | `state = dead`, `generation = g_observed + 1` (sent directly to reconciliation; never handed to a worker) |
| claim (expired lease, retries left, before deadline) | `id = j AND state = running AND generation = g_observed AND lease_until <= now AND attempt < max_attempts AND (deadline_utc IS NULL OR now < deadline_utc)` | `state = running`, `generation = g_observed + 1`, `attempt + 1`, `lease_until = now + L` |
| claim (expired lease, exhausted or deadline expired) | `id = j AND state = running AND generation = g_observed AND lease_until <= now AND (attempt >= max_attempts OR (deadline_utc IS NOT NULL AND now >= deadline_utc))` | `state = dead`, `generation = g_observed + 1` (never handed to a worker, so the job cannot loop forever or fire past provider retention) |
| renew | `id = j AND generation = g AND state = running AND lease_until > now AND (deadline_utc IS NULL OR now < deadline_utc)` | extend lease |
| ack | `id = j AND generation = g AND state = running AND lease_until > now` | `state = done` (succeeds even if `now >= deadline_utc` for a send confirmed before the cutoff while the lease stays valid) |
| retry | `id = j AND generation = g AND state = running AND lease_until > now AND attempt < max_attempts AND (deadline_utc IS NULL OR next_run_at < deadline_utc)` | `state = ready`, backoff, attempt + 1 |
| dead-letter (retry exhausted or next retry past deadline) | `id = j AND generation = g AND state = running AND lease_until > now AND (attempt >= max_attempts OR (deadline_utc IS NOT NULL AND next_run_at >= deadline_utc))` | `state = dead` |
| dead-letter (fenced deadline guard / explicit terminal, no retry scheduled) | `id = j AND generation = g AND state = running AND lease_until > now` (invoked when the pre-send deadline guard observes `deadline_utc IS NOT NULL AND now >= deadline_utc` or a job returns an explicit terminal `JobError::dead_letter`; requires no `next_run_at` and no attempt exhaustion) | `state = dead` |

`claim` compares the **observed** `(state, generation)` it read and increments `generation` on success, so two racing claimers cannot both win. A worker whose lease expired fails its own `lease_until > now` check even **before** anyone reclaims the row, and after a reclaim it also holds a stale generation. Either way its renew, ack, retry or dead-letter matches zero rows and is rejected. This is the fence. Any row with `deadline_utc IS NOT NULL AND now >= deadline_utc` goes directly to `dead` at claim without dispatching to a worker, and jobs enforce a final pre-send deadline check (`now < deadline_utc`) immediately at the provider-call boundary (after all DB loads and rendering, with no awaits before the provider request) so a slow dispatch crossing `deadline_utc` returns `JobError::dead_letter` and persists `state = dead` via the fenced terminal transition without scheduling a retry or emitting an external call.

**Test obligation (M3).** For each of renew, ack, retry and dead-letter (both retry-exhausted and fenced terminal), a test lets the lease expire **without** a reclaim and shows the transition matches zero rows. A second test shows an exhausted expired job goes straight to `dead` on the next claim. A third test exercises all three `deadline_utc` boundary paths with attempts remaining: (a) a ready/reclaimable row at `now >= deadline_utc` goes straight to `dead` at claim with zero external calls; (b) a running worker with a valid lease that crosses `now >= deadline_utc` at the provider-call boundary persists `state = dead` via the fenced terminal transition (with no `next_run_at`) and emits zero external calls; and (c) a send initiated at `now < deadline_utc` and confirmed by the provider still transitions to `state = done` via `ack` if the clock crosses `deadline_utc` before `ack` commits while `lease_until > now`.

**Day-1 SQLite claim algorithm.** A short **immediate writer transaction** performs the conditional transition and the affected-row check and commits the new claim generation. The inspected typed Toasty surface exposes **no public `FOR UPDATE SKIP LOCKED`**. PostgreSQL, Redis and other claim protocols each require separate qualification (T5, M4).

**Lease time.** A shared deployment uses **authoritative database time** for `now`. A single-process SQLite fixture may inject `TestClock`.

### At-least-once and idempotency

Delivery is **at least once**. Any external effect, such as sending mail or calling a payment provider, uses a **stable idempotency key** derived from `Delivery`'s job ID (stable across attempts) or a **transactional inbox** on the receiving side. When a provider's idempotency-key retention window is finite (for example Resend's 24-hour `Idempotency-Key` retention; providers without idempotency keys cannot guarantee deduplication under crash-before-ack), the job must persist a `deadline_utc` strictly shorter than that retention window with explicit safety margin (for example 23 hours for a 24-hour window), enforced at claim, renew, retry, and immediately at the provider-call boundary; any attempt reaching `now >= deadline_utc` before the external call transitions directly to `dead` (via claim or the fenced terminal dead-letter transition, requiring no `next_run_at`) for explicit reconciliation rather than re-sending blindly, while a send already started before `deadline_utc` and confirmed by the provider may still `ack` to `done` while its lease remains valid. Workers receive **explicit service authority**. They have no ambient request principal, and delayed sensitive work **reauthorizes** against current grants before acting. A job runs under `Target::Global`, so a tenant record is checked with `cadre::auth::authorize_in(cx, &tenant, action, &record)` ([§3.6](3-auth.md#explicit-tenant-authorize_in)), never with an ID taken on trust from the payload.

### Crash and replay traces

| Crash point | Committed state | Outcome |
|---|---|---|
| Before business `tx.commit()` | Nothing | No job and no side effect |
| After commit, before any claim | `ready` | A worker claims it later |
| After claim commit, before the external call | `running`, lease L | The lease expires and the job is reclaimed (gen+1). The first attempt never acted. |
| After the external call, before ack | `running`, stale lease | Reclaimed and **re-run**. The idempotency key de-duplicates at the provider or inbox. |
| Ack after lease expiry, before reclaim | `running`, gen g, `lease_until <= now` | The ack fails `lease_until > now` and matches 0 rows. The next claim reclaims (gen+1) or dead-letters. |
| Ack races a reclaim | Old worker holds gen g, new worker holds g+1 | The old ack matches 0 rows and is rejected. The new attempt runs idempotently. |
| Confirmed send crosses `deadline_utc` before `ack` | `running`, valid lease (`lease_until > now`) | `ack` checks only `(id, generation, running, lease_until > now)` and transitions to `done` (does not discard a confirmed send). |
| Attempts exhausted (by retry, expired lease at claim, or `now >= deadline_utc` before send) | `dead` | Persisted via claim or fenced terminal dead-letter (no `next_run_at` required) for explicit reconciliation (no blind re-send past `deadline_utc`). Diagnostics are redacted (K10). |

M3 must reproduce each row, including failure, cancellation, retry and recovery cases across a persisted `deadline_utc` boundary: `now < deadline_utc` replays idempotently without duplicating the external effect; `now >= deadline_utc` before send (at claim or at the provider-call boundary under a valid lease with attempts remaining) persists `dead` with zero external calls; and a confirmed send started at `now < deadline_utc` still commits `ack -> done` if `deadline_utc` passes before `ack` while `lease_until > now`.

### Durable cron leases (K25)

A schedule tick is persisted as a **unique `(schedule_id, scheduled_for_utc)` row**, and the job is enqueued **in the same transaction**:

- Several schedulers may race. The unique constraint lets exactly one tick commit. A lease decides who tries, and the constraint decides who succeeds.
- **Lease expiry or a process restart cannot create a second committed tick** for the same instant.
- One tick may still have multiple *delivery attempts* under K24.
- `scheduled_for_utc` comes from the schedule and the injected `Clock::now_utc`. In a shared deployment, lease time is database time.

---

## 5.5 Events and the Topcoat `live!` bridge (`cadre-events`)

*Sketch, unfrozen API.* `cadre-events` provides **ephemeral** notifications: an in-process typed bus, with an optional distributed fan-out adapter.

- **Not durable.** A subscriber that is offline misses events. Anything that must happen goes through the job outbox (§5.4), and the outbox can publish an event *after* commit.
- **Publish after commit.** Publishing inside a transaction that later rolls back would announce something that never happened. The bridge therefore publishes from committed state, either from the job or after `commit()` returns.

### Bridge to `live!`

Topcoat's `live!` macro marks a page region whose async body calls `emit!` repeatedly. Each emission replaces the region, over the HTTP response or over a WebSocket when the page or shard requests one. The page waits for the **first** emission and renders it with the document. Cadre's bridge subscribes the region to a topic:

```rust
view! {
    (live! {
        cadre::auth::authorize(cx, ViewOrder, &order).await?;             // authorize BEFORE the first emission
        let first = emit! { (order_status(&order)) }?;                     // first emission: returns EmitToken
        if !topcoat::runtime::connected(cx) { return Ok(first); }          // plain HTTP GET: return EmitToken, no subscription
        let mut sub = events(cx)?.subscribe::<OrderChanged>(org_id);       // sketch
        while let Some(ev) = sub.next().await {
            let order = reload(cx, org_id, ev.order_id).await?;
            if cadre::auth::reauthorize(cx, ViewOrder, &order).await.is_err() {   // un-memoized: fresh credential, grants, clock
                break;                                                     // revoked or expired: terminate the subscription
            }
            emit! { (order_status(&order)) }?;
        }
        emit! { <p>"Updates ended."</p> }
    })
}
```

*`events`, `reload` and `order_status` are sketch names. `topcoat::runtime::connected(cx)` is Topcoat `0.12.1`'s real connection check (`connection.rs:36`); `live!` requires `Result<EmitToken>`, so the plain-HTTP branch returns `Ok(first)`.*

- **Authorize before the first emission, and reauthorize before each later one** ([§3.9](3-auth.md#39-live-render-revocation)). The first emission uses ordinary `authorize`. Later emissions use the **un-memoized** `cadre::auth::reauthorize` (or `reauthorize_in` when the region runs under `Target::Global`), because plain `authorize` would reuse the credential and grants memoized when the stream opened (K16). On revocation or expiry the loop terminates and emits a replacement, never the record. Events carry IDs, not payloads to render. The region reloads and re-checks before every emission.
- **Without a live transport, do not subscribe.** The `if !connected(cx)` guard stops an ordinary HTTP GET from blocking on `sub.next()` after the document has rendered.
- **Handshake timing.** `RuntimeLayer` sits outside `AuthLayer` and `LimitLayer`, and Topcoat upgrades the runtime WebSocket **before** those layers run on the handshake request. The handshake is not itself an admitted request. Each render request carried over the socket is dispatched through the managed stack with a fresh private frame, and the region's own `authorize`/`reauthorize` calls protect each disclosure.
- **Tenant-scoped topics.** Subscription keys include the tenant, so an event for org A never reaches a region in org B.
- After the first emission the response is committed. Failures become in-stream emissions or termination, never a new status ([§4.3](4-forms-data.md#43-error-boundaries-errorlayer-vs-pre-layer-originpolicy)).

---

## 5.6 App shell: config, secrets, observability, health, shutdown, CLI (`cadre-app`)

### Construction (frozen)

```rust
let services = cadre::app::AppServices::new(store, clock)   // Arc<dyn AuthStore<U>>, Arc<dyn Clock>
    .with(OrderPolicy)
    .with(cache)
    .with(limiter);
let router = cadre::App::builder(App::router_builder()?, services).build()?;
// direct hosting: router.handle(request)
```

Services are looked up by concrete type at runtime. A missing required service is a startup or request error, never a silent default.

### Layered config (`figment`, sketch)

Typed config is merged in this order: defaults → file (`cadre.toml`) → environment-specific file → environment variables. Secret fields are typed `Secret<String>` and are redacted in every dump. Startup validates the whole config and fails before binding the socket.

### Observability (`tracing`)

`TraceLayer` sits inside `ErrorLayer` and outside the cookie, auth and limit layers. Request IDs are generated, or validated if one arrives at a trusted boundary, and shown in K20 error bodies as the correlation ID. URLs are logged with secrets redacted, including signed-URL `sig` and tokens.

### Health and readiness

Health and readiness endpoints are **declared in `router!`** like any other leaf (K09), with explicit `access` and typically `limit` settings. There is no hidden auto-mounted route. Readiness checks database connectivity and required backends. HEAD aliasing and runtime transport are documented separately.

### Graceful shutdown

On SIGTERM: stop accepting connections, mark readiness as failing, let in-flight requests drain to a configured deadline, and stop job workers from claiming. Running jobs either finish and ack, or simply stop renewing. An expired lease is then reclaimed (§5.4 crash table), so shutdown never loses a committed job. Open `live!` streams terminate.

### CLI (`clap`, sketch)

A single binary with subcommands such as `serve`, `worker`, `migrate` and `routes` (prints `RouteDescriptor`s from `App::describe(&router)`). Per the release gates, **no CLI flag is accepted solely from a documentation example**. The subcommand set becomes contractual only once an executable gate passes.

---

## 5.7 Contracts this chapter owns

| ID | Summary | Gate |
|---|---|---|
| K21 | Framed keys. Corrupt data is a warned miss. Conditional eviction. Unavailability distinguishable. `None` is a hit. | M3 |
| K22 | Per-process singleflight. Release on failure or cancel. Invalidation fences. Bounded tiered staleness. | M3 |
| K23 | Streamed, limited, sniffed, bounded-decode staging. Publish verified objects only. | M3 |
| K24 | Transactional enqueue. Committed-only claims comparing `(state, generation)`. Worker transitions require `(id, generation, running, lease_until > now)`. Exhausted expired leases go to `dead`. At least once. Idempotent effects. | M3 |
| K25 | Unique committed tick per `(schedule_id, scheduled_for_utc)` | M3 |
| K26 | Clock determinism only for listed owners | M3 |

Production backends (Redis, PostgreSQL claims, object stores, live transport) need separate qualification at M4. None of these contracts has passed a gate yet.
