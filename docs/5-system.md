# 5. System Services: Cache, Rate Limits, Storage, Jobs, Events & CLI

*Cadre design · chapter 5 · [index](../README.md) · prev: [4. Forms, Data & Testing](4-forms-data.md) · next: [6. Contracts & Tradeoffs](6-contracts.md)*

This chapter covers the batteries a production application needs around Topcoat and Toasty, and what each one promises per backend, failure mode and clock. All of these batteries are optional and opt in independently (T6). The proposed default facade features are `router`, `auth`, `forms`, `data` and `app`.

**Status.** This is normative design. The repository contains no implementation, manifest or lockfile. The frozen signatures in this chapter are `Clock`, `CacheKey`, `LimitKey`, `RateLimit`, `Job`, `enqueue_in`, `Delivery::ensure_before_deadline`, `Profile`, `Site` and `AppServices`. Everything else marked *sketch* is an unfrozen illustration. The backing crates `moka`, `fred`, `governor`, `opendal`, `infer`, `figment` and `clap` were **not** inspected in the local Cargo registry for this design; the local `governor` adapter is pinned and verified in **M2** (where Backroom's rate-limit gate first requires it), and the remaining adapters (`moka`, `fred`, `opendal`, `infer`, `figment`, `clap`) are pinned and verified in **M3/M4**.

---

## 5.0 Shared foundation: `Clock` and `Secret<T>`

```rust
// cadre::core
pub trait Clock: Send + Sync + 'static {
    fn now_utc(&self) -> jiff::Timestamp;
    fn monotonic(&self) -> Duration;
}
```

The clock is injected once through `AppServices::new(db, auth, clock, profile, origin)` (§5.6). Wall time (`now_utc`) is used for **stored** deadlines and scheduled instants. Monotonic time is used for **process-local** intervals. Expiry always means `now >= expires_at`. `jiff` here is `cadre::core::jiff`, a re-export of the 0.2 line and the same `Timestamp` type that Toasty's `jiff` feature uses, so an application never pins a second, incompatible `jiff`. Application code reads time only through `Clock`; the shipped `clippy.toml` disallows `Timestamp::now`, `Instant::now` and `SystemTime::now` ([§4.5](4-forms-data.md#45-zero-docker-testing-cadre-testkit)).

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
    access rule::authenticated();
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
- `limit` is a **single value** ([§2.3](2-dsl.md#23-inheritance-table)): implicitly disabled at the root, set once, inherited after that. A bare nested `limit` over an explicit inherited one is an error. Use `override limit …` or `override limit none;`. `both(a, b)` is an explicit value and has no implicit parent operand.
- **A limiter is built in.** `AppServices` defaults to `GovernorLimiter::local` over the injected `clock`, so a tree with `limit` directives starts without extra wiring. `.limiter(...)` replaces it (for example with a distributed limiter at M4).
- **The client IP is the trusted one.** `LimitKey::Ip` and `UserOrIp` read `topcoat::router::request::client_ip(cx)`. Behind a reverse proxy that address is the proxy unless the proxy's networks are declared: `AppServices::trusted_proxies(TrustedProxies::new().networks(...))` forwards to Topcoat's `RouterBuilder::trusted_proxies(...)`. Without it, forwarding headers are **ignored** (a client cannot pick its own bucket by sending `X-Forwarded-For`), and every request through the proxy shares one IP bucket. Declare the proxy networks in production, and never trust `0.0.0.0/0`.
- **Fail closed.** If a required key is unavailable (for example `ApiToken` with no token) or the limiter is unavailable, dispatch does not happen.
- Rejection returns **429** with `Retry-After` in **ceiling seconds**. `ErrorLayer` preserves that header.
- **Composed quotas** run in declaration order. If a later quota rejects, an earlier debit **may stand**, and there is no rollback.

**Position in the stack.** `LimitLayer` runs **inside** `AuthLayer`, so `UserOrIp` can see the resolved user. A consequence is that a login-attempt limit that protects **credential resolution itself** needs a **separate pre-auth admission**, because route `limit` runs after the guard has already resolved. A quota derived from the body runs after bounded extraction.

**Backends and clocks.**

| Backend | Time source | Determinism |
|---|---|---|
| Local Governor | Cadre monotonic via adapter | The built-in `GovernorLimiter::local` is constructed over the injected `clock`, so it is deterministic under `TestClock`. A hand-built Governor limiter is deterministic **only if** its constructor selects the same adapter. |
| Redis (distributed) | Redis server time | Not controlled by `TestClock`. Needs its own integration gate. |

---

## 5.3 Storage (`cadre-storage`)

*Sketch. The OpenDAL adapter, `infer` sniffing and image re-encoding are unverified integrations.* Named disks (`"uploads"`, `"public"`) map to backends such as local FS or S3-compatible stores through an OpenDAL operator.

### Getting a file into the handler

| Trap | Rule |
|---|---|
| **Feature gate** | `body multipart(...)` and `topcoat::router::content::multipart::Multipart` need Topcoat's `multipart` feature, which the plain `topcoat = "=0.12.1"` pin does not enable. Cadre's `multipart` Cargo feature forwards it, and **`storage` implies `multipart`**, so enabling storage is enough. |
| **Body size** | `body multipart(...)` and `body raw(...)` **must** have an explicit `body_limit <bytes>;`, declared or inherited ([§2.3](2-dsl.md#23-inheritance-table)). Omitting it is expansion error C4. Topcoat's default limit is 2 MiB and would otherwise reject real uploads with a bare 413, or, once raised globally, accept unbounded ones. |
| **CSRF** | Streaming bodies take the token **only** from the `X-CSRF-Token` header ([§3.3](3-auth.md#the-csrf-contract-frozen)). A plain HTML `<form enctype="multipart/form-data">` cannot set a header, so a session-guarded upload goes through the browser helper below. |

```text
POST upload_avatar(input: Multipart) "/avatar" => handlers::upload_avatar {
    body multipart(input);
    body_limit 8 * 1024 * 1024;
}
```

**Browser upload helper.** Cadre ships a small script helper that builds a `FormData` from the form, reads the CSRF token that `csrf_field(cx)?` rendered, and submits with `fetch` plus the `X-CSRF-Token` header. The `_csrf` field stays in the form for the header value only: the server never reads it from a multipart body. *The helper's attribute and function names are a sketch.*

**Tests.** A typed `handle.with_body(dto)` request cannot carry a file. Upload tests build the request with the testkit's multipart builder and dispatch it with `TestClient::send`, attaching `X-CSRF-Token` explicitly ([§4.5](4-forms-data.md#45-zero-docker-testing-cadre-testkit)). That also makes the missing-header 403 and the over-limit 413 directly testable.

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
    const MAX_AGE: Option<cadre::core::jiff::SignedDuration> = None;
    fn run(self, cx: &cadre::jobs::JobCx, delivery: Delivery) -> impl Future<Output = cadre::Result<()>> + Send;
}

pub async fn enqueue_in<J: Job>(
    cx: &topcoat::context::Cx,
    tx: &mut toasty::Transaction<'_>,
    job: J,
    options: EnqueueOptions,
) -> Result<JobId>;

impl JobCx {
    pub fn auth(&self) -> &JobAuth;                                  // opaque sealed authority
    pub async fn enqueue_in<J: Job>(&self, tx: &mut toasty::Transaction<'_>, job: J, options: EnqueueOptions) -> Result<JobId>;
}

impl Delivery {
    pub fn ensure_before_deadline(&self, cx: &JobCx) -> Result<()>;
}
```

`Delivery` carries the stable job ID, the attempt number and the persisted `deadline_utc`. Every caller supplies an explicit enqueue context (`cx: &Cx` in HTTP handlers/services, `cx.enqueue_in(&mut tx, ...)` in workers, or `app.enqueue_in(&mut tx, ...)` in standalone `TestApp` fixtures) so `enqueue_in` always reads the application's registered job table and injected `Clock` without ambient globals. Retry, queue and uniqueness settings belong to `EnqueueOptions` or registry configuration, not to the job type. `NAME` and `VERSION` identify the payload schema across deploys.

**`MAX_AGE` is the job's idempotency window, declared once on the type.** `AppServices::job::<J>()` registers the job and reads `J::MAX_AGE`. `enqueue_in` persists `deadline_utc = enqueue time + MAX_AGE` on the row, so no call site can forget it. `EnqueueOptions` may shorten the window and never lengthen it. `None` means no deadline. Enqueuing a job type that was never registered is an `Err` inside the business transaction, not a row no worker will run.

```rust
impl Job for NotifyRefund {
    const NAME: &'static str = "notify_refund";
    const VERSION: u32 = 1;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));   // provider keeps keys 24 h

    async fn run(self, cx: &JobCx, delivery: Delivery) -> cadre::Result<()> {
        mail::send_refund_receipt(cx, &delivery, self.refund_id).await
    }
}
```

### `JobCx` and `JobAuth`: workers have no request

A worker is **not** an HTTP dispatch. There is no session, no bearer token, no admission frame and no request tenant, so the request-bound functions of [§3.5](3-auth.md#35-action-proofs-and-tenantproof) (`authorize`, `authorize_owned`, `authorize_tenant`) have nothing to read. **A job never calls them**, and `run` receives a `JobCx`, not a `topcoat::context::Cx`, so it cannot. (Earlier drafts told workers to call a request-bound `authorize_in`. That path could not work and is removed.)

`JobCx` gives the job its services (`Db`, `Clock`, registered `.with::<T>()` values) and one **opaque, sealed, registry-issued `JobAuth`** (private inner representation, read only through `cx.auth().kind() -> JobAuthKind` so application code can never construct or forge a `JobAuth`):

| `JobAuthKind` | Meaning | How the job acts |
|---|---|---|
| `JobAuthKind::Service` | The system is fulfilling an obligation that was already authorized when the job was enqueued in the business transaction. `NotifyRefund` is the model case: the refund committed, the receipt is owed. | Loads rows by the IDs in its payload, scoped by tenant, and acts. It must not widen what the enqueuing transaction decided. |
| `JobAuthKind::Delegated(ActorId)` | The job acts **on behalf of an actor** at a later time (a scheduled export, a delayed bulk archive). | Calls `cx.authorize_delegated(action, &record)`, which **reloads that actor's current grants** from the `AuthBackend` and runs the same target rule and `Action::decide`. An actor who lost the permission, or was removed from the tenant, since enqueue gets an `Err` and the job dead-letters. |

- `JobAuth` has a private constructor and no `Deserialize` impl. Only the worker dispatcher mints it from the claimed row, whose authority kind was fixed at enqueue (`EnqueueOptions`, provisional spelling) and committed with the business transaction. A payload cannot promote itself.
- A delegated proof is checked against the record's own tenant, exactly like the request rule. An ID in the payload is never trusted on its own.
- `authorize_delegated`'s parameter list is provisional. Its behavior (fresh grants, same decision path, no request frame) is the contract.

### The pre-send deadline guard

`Delivery::ensure_before_deadline(&self, cx: &JobCx) -> Result<()>` returns `JobError::dead_letter("idempotency_window_expired")` when `now >= deadline_utc`, and `Ok(())` when there is no deadline or it has not passed. Call it inside the **provider adapter at the actual dispatch boundary**—after every database load, render, connection checkout, semaphore wait, or OAuth token refresh, with no `await` remaining before writing the irreversible outbound request.

```rust
// Inside the mail provider adapter (called by mail::send_refund_receipt after loads & rendering):
pub async fn send_idempotent(cx: &JobCx, delivery: &Delivery, key: &str, msg: RenderedMail) -> Result<()> {
    let conn = pool.acquire().await?;                     // internal adapter waits happen BEFORE the final guard
    let bearer = oauth.valid_token().await?;
    delivery.ensure_before_deadline(cx)?;                 // final check immediately before writing the request
    conn.dispatch(bearer, key, msg).await
}
```

`now` here is the **dispatcher's lease clock**, the same time source the claim used: authoritative database time sampled at claim and at each renew, advanced by process monotonic time in between (a single-process SQLite fixture injects `TestClock`). The guard therefore cannot disagree with the lease about which side of `deadline_utc` it is on by more than one renew interval of drift. That residual, plus the provider call's own latency, is what the safety margin in `MAX_AGE` must cover: choose `MAX_AGE <= retention − (max clock skew + renew interval + provider timeout)`.

### Transactional outbox (K24, T5)

`enqueue_in` inserts the job row **through the supplied business transaction**. The default queue is a Toasty outbox with a qualified **SQLite** adapter.

```rust
let mut db = cadre::data::db(cx)?;
let mut tx = cadre::data::begin_immediate(cx, &mut db).await?; // §4.4
proof.recheck(&mut tx).await?;                                  // §3.5
let refund_id = record_refund(&mut tx, &proof, &input).await?;
cadre::jobs::enqueue_in(cx, &mut tx, NotifyRefund { refund_id }, EnqueueOptions::default()).await?;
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
| retry | `id = j AND generation = g AND state = running AND lease_until > now AND attempt < max_attempts AND (deadline_utc IS NULL OR (now < deadline_utc AND next_run_at < deadline_utc))` | `state = ready`, backoff, attempt + 1 |
| dead-letter (retry exhausted, deadline passed, or next retry past deadline) | `id = j AND generation = g AND state = running AND lease_until > now AND (attempt >= max_attempts OR (deadline_utc IS NOT NULL AND (now >= deadline_utc OR next_run_at >= deadline_utc)))` | `state = dead` |
| dead-letter (fenced deadline guard / explicit terminal, no retry scheduled) | `id = j AND generation = g AND state = running AND lease_until > now` (invoked when the pre-send deadline guard observes `deadline_utc IS NOT NULL AND now >= deadline_utc` or a job returns an explicit terminal `JobError::dead_letter`; requires no `next_run_at` and no attempt exhaustion) | `state = dead` |

`claim` compares the **observed** `(state, generation)` it read and increments `generation` on success, so two racing claimers cannot both win. A worker whose lease expired fails its own `lease_until > now` check even **before** anyone reclaims the row, and after a reclaim it also holds a stale generation. Either way its renew, ack, retry or dead-letter matches zero rows and is rejected. This is the fence. Any row with `deadline_utc IS NOT NULL AND now >= deadline_utc` goes directly to `dead` at claim without dispatching to a worker, and jobs enforce a final pre-send deadline check (`now < deadline_utc`) immediately at the provider-call boundary (after all DB loads and rendering, with no awaits before the provider request) so a slow dispatch crossing `deadline_utc` returns `JobError::dead_letter` and persists `state = dead` via the fenced terminal transition without scheduling a retry or emitting an external call.

**The retry row checks both sides of the deadline.** `retry` requires `now < deadline_utc` **and** `next_run_at < deadline_utc`. Checking only `next_run_at` would let a failure observed *after* the deadline schedule one more run whenever the backoff arithmetic landed early, and checking only `now` would schedule a run that is already known to be too late. The dead-letter row is the exact complement, so every failed attempt under a valid lease matches exactly one of the two.

**When `attempt` increments.** Exactly two transitions add one: `retry`, and a reclaim of an **expired lease**. A first claim, a renew and an ack do not. `max_attempts` therefore bounds runs that ended in failure or abandonment.

**Clock skew and latency margin.** `deadline_utc` is compared against lease time (database time in a shared deployment). A provider's retention window runs on the provider's clock, and a request spends time in flight. `deadline_utc` must therefore sit strictly inside the retention window by a margin that covers clock skew, one renew interval and the provider timeout (see `MAX_AGE` above). The margin is configuration with a documented value per job, never an implicit zero.

**Test obligation (M3).** For each of renew, ack, retry and dead-letter (both retry-exhausted and fenced terminal), a test lets the lease expire **without** a reclaim and shows the transition matches zero rows. A second test shows an exhausted expired job goes straight to `dead` on the next claim. A third test exercises all three `deadline_utc` boundary paths with attempts remaining: (a) a ready/reclaimable row at `now >= deadline_utc` goes straight to `dead` at claim with zero external calls; (b) a running worker with a valid lease that crosses `now >= deadline_utc` at the provider-call boundary persists `state = dead` via the fenced terminal transition (with no `next_run_at`) and emits zero external calls; and (c) a send initiated at `now < deadline_utc` and confirmed by the provider still transitions to `state = done` via `ack` if the clock crosses `deadline_utc` before `ack` commits while `lease_until > now`.

**Day-1 SQLite claim algorithm.** A short **immediate writer transaction** performs the conditional transition and the affected-row check and commits the new claim generation. The inspected typed Toasty surface exposes **no public `FOR UPDATE SKIP LOCKED`**. PostgreSQL, Redis and other claim protocols each require separate qualification (T5, M4).

**Lease time.** A shared deployment uses **authoritative database time** for `now`. A single-process SQLite fixture may inject `TestClock`.

### At-least-once and idempotency

Delivery is **at least once**. Any external effect, such as sending mail or calling a payment provider, uses a **stable idempotency key** derived from `Delivery`'s job ID (stable across attempts) or a **transactional inbox** on the receiving side. When a provider's idempotency-key retention window is finite (for example Resend's 24-hour `Idempotency-Key` retention; providers without idempotency keys cannot guarantee deduplication under crash-before-ack), the job must persist a `deadline_utc` strictly shorter than that retention window with explicit safety margin (for example 23 hours for a 24-hour window), enforced at claim, renew, retry, and immediately at the provider-call boundary; any attempt reaching `now >= deadline_utc` before the external call transitions directly to `dead` (via claim or the fenced terminal dead-letter transition, requiring no `next_run_at`) for explicit reconciliation rather than re-sending blindly, while a send already started before `deadline_utc` and confirmed by the provider may still `ack` to `done` while its lease remains valid. Workers receive **explicit, sealed authority** through `JobCx` (see `JobAuth` above). They have no ambient request principal and never call the request-bound `authorize` / `authorize_tenant`. Delayed work on behalf of an actor uses `JobAuthKind::Delegated` and `cx.authorize_delegated(...)`, which reloads current grants before acting, never an ID taken on trust from the payload.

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

**Persisted scheduling cursor.** Each schedule has one row holding `last_scheduled_for_utc`. A tick commit is **one transaction**: insert the unique tick row, enqueue the job, advance the cursor. The scheduler computes "what is due" from the cursor, never from process memory, so a restart resumes exactly where the last commit left off.

| Question | Rule |
|---|---|
| **Missed ticks** (process down, or paused past one or more instants) | Decided per schedule by an explicit policy, never by accident. `Skip`: advance the cursor to now and enqueue nothing. `RunLatest` (**default**): enqueue one tick for the most recent missed instant and advance past the rest. `CatchUp { max }`: enqueue missed instants oldest first. *Policy names are a sketch. The three behaviors are the contract.* |
| **Catch-up limit** | `CatchUp` requires an explicit `max`. At most `max` ticks are enqueued per recovery pass; older missed instants are skipped, and the skipped count is logged. There is no unbounded backfill after a long outage. |
| **Timezone** | A schedule is either a fixed UTC interval or a wall-clock expression with an **explicit IANA zone**. There is no implicit server-local time. Instants are computed with `cadre::core::jiff` and stored in UTC. |
| **DST gap** (spring forward: the local time does not exist) | The tick fires **once**, at the first valid instant after the gap. |
| **DST fold** (fall back: the local time occurs twice) | The tick fires **once**, at the first occurrence. The second occurrence maps to a different `scheduled_for_utc` only if the expression itself names it, and uniqueness is on the UTC instant, so no tick is doubled. |
| **Time-zone database update** | Affects only instants computed after the update. Committed ticks and the cursor are UTC and are never rewritten. |
| **Shutdown during a tick commit** | The transaction commits atomically (tick, job and cursor together) or rolls back whole. On drain the scheduler stops starting new ticks (§5.5) and awaits any in-flight commit until the drain cutoff. Because Toasty queues `COMMIT` onto a connection task and awaits the reply (`toasty-0.11.0/src/db/tx.rs:182`, `connection.rs:68`), dropping that wait at cutoff does **not** guarantee rollback — the atomic 3-part transaction may already have committed. Recovery therefore reads the **durable persisted cursor and unique tick row**: if the commit landed, the cursor already advanced and the unique `(schedule_id, scheduled_for_utc)` row prevents any duplicate; if it rolled back, the next scheduler treats the instant as a missed tick under the schedule's policy. A half tick (job without cursor, or cursor without job) cannot exist. |

M3 tests each row: a restart across several instants under each policy, a `CatchUp` outage longer than `max`, a gap day and a fold day in a named zone, and cancellation injected **both** before `COMMIT` dispatch and after `COMMIT` dispatch before its reply.

---

## 5.5 Live regions, events and coordinated shutdown

*Sketch API (`cadre::events`, `Supervisor` method names) unless marked frozen. The ordering rules are the contract.* `cadre::events` provides **ephemeral** notifications: an in-process typed bus, with an optional distributed fan-out adapter.

- **Not durable.** A subscriber that is offline misses events. Anything that must happen goes through the job outbox (§5.4), and the outbox can publish an event *after* commit.
- **Publish after commit.** Publishing inside a transaction that later rolls back would announce something that never happened. The bridge therefore publishes from committed state, either from the job or after `commit()` returns.

### Prerequisite: the runtime script

A `live!` region only updates after the first paint if Topcoat's browser runtime is on the page. `layouts::root` includes `topcoat::runtime::script()` inside `view!`, and `App::build` loads the `AssetBundle` when the runtime is enabled. Without the script every region silently degrades to its first emission, and without the bundle the script tag is a 404. `App::build` fails at startup when the tree contains native or live leaves and the bundle is missing.

### Bridge to `live!`

Topcoat's `live!` macro marks a page region whose async body calls `emit!` repeatedly. Each emission replaces the region, over the HTTP response or over a WebSocket when the page or shard requests one. The page waits for the **first** emission and renders it with the document.

```rust
view! {
    (live! {
        // 1. Subscribe BEFORE the snapshot, bound to this region's own record.
        let mut sub = events::subscribe::<OrderChanged>(cx, org_id, order_id);
        let shutdown = cadre::app::shutdown(cx);                    // the Supervisor's CancellationToken
        let mut revalidate = cadre::events::revalidate_every(cx, REVALIDATE);

        // 2. Snapshot, authorize, first emission.
        let order = orders::load(cx, org_id, order_id).await?;
        let order = cadre::auth::authorize_owned(cx, ViewOrder, order).await?;
        let mut token = emit! { (order_status(&order)) }?;

        // 3. Race the next event against revocation/expiry and shutdown.
        loop {
            tokio::select! {
                ev = sub.next() => {
                    if ev.is_none() { break; }                      // already-ended stream (plain HTTP) or bus closed
                }
                _ = revalidate.tick() => {}                         // no event: still re-decide on a bounded interval
                _ = shutdown.cancelled() => break,
            }
            let reloaded = orders::load(cx, org_id, order_id).await?;       // own record ID, never an ID from the event
            let Ok(order) = cadre::auth::authorize_owned(cx, ViewOrder, reloaded).fresh().await else {
                break;                                              // revoked or expired: stop disclosing
            };
            token = emit! { (order_status(&order)) }?;
        }
        if topcoat::runtime::connected(cx) {
            token = emit! { <p>"Updates ended."</p> }?;
        }
        Ok(token)
    })
}
```

*`events::subscribe`, `revalidate_every`, `cadre::app::shutdown`, `orders::load` and `order_status` are sketch names. `topcoat::runtime::connected(cx)` is Topcoat `0.12.1`'s real connection check (`connection.rs:36`). `live!` requires `Result<EmitToken>`, which is why the body ends in `Ok(token)`.*

| Rule | Why |
|---|---|
| **`subscribe` returns an already-ended stream when `!topcoat::runtime::connected(cx)`.** | A plain HTTP GET has no transport for later emissions. The first `sub.next()` yields `None`, the loop exits, and the response completes. No `if !connected(cx) { return }` guard exists to forget, and a forgotten one can no longer hang the response. |
| **Subscribe before the initial snapshot** (or resync after it). | An event published between "load" and "subscribe" would otherwise be lost, and the region would show stale state forever. Subscribing first means such an event is queued and triggers a reload. Where a bus cannot subscribe first, the region must reload once immediately after subscribing. |
| **Bind to the region's own record ID.** | The subscription key is `(tenant, record ID)`. The loop reloads `order_id` from the route, not an ID carried by the event, so an event can never steer the region to another record or another tenant. Events carry IDs, not payloads to render. |
| **Authorize before the first emission, `.fresh()` before each later one.** | Plain `authorize*` reuses the frame memoized when the stream opened (K16). `.fresh()` re-reads the credential, the grants and the clock ([§3.9](3-auth.md#39-live-render-revocation)). |
| **`select!` on event, expiry/revocation and shutdown.** | A region waiting only on events outlives a revoked session until the next event, and outlives the process's drain. The `revalidate` arm bounds how long a revoked credential keeps an already-rendered region open; the `shutdown` arm lets the socket close during drain. |
| **Tenant-scoped topics.** | An event for org A never reaches a region in org B. |

- **Handshake timing.** `RuntimeLayer` sits outside `AuthLayer` and `LimitLayer`, and Topcoat upgrades the runtime WebSocket **before** those layers run on the handshake request. The handshake is not itself an admitted request. Each render request carried over the socket is dispatched through the managed stack with a fresh private frame and the handshake's credentials and origin, and the region's own proofs protect each disclosure. Run frames cannot supply a new credential or an `X-CSRF-Token`.
- After the first emission the response is committed. Failures become in-stream emissions or termination, never a new status ([§4.3](4-forms-data.md#43-error-boundaries-errorlayer-vs-pre-layer-originpolicy)).

### Liveness and readiness

Two endpoints with two different questions. Both are **declared in `router!`** like any other leaf (K09), with `guard none`, `access rule::public()` and typically a `limit`. There is no hidden auto-mounted route.

| Endpoint | Question | Checks | Fails when |
|---|---|---|---|
| `/livez` | Should this process be restarted? | **Nothing external.** It answers from the process alone. | Only when the process cannot answer. A database outage must **not** fail liveness, or the orchestrator restarts healthy processes into the same outage. |
| `/readyz` | Should this process receive traffic? | A **bounded SQL probe** through the same executor the application uses (a timeout shorter than the probe interval), plus the **drain flag**. | The probe fails or times out, or the `Supervisor` has begun draining. Returns 503. |

A single `/health` that mixes the two either restarts processes during a database blip or keeps routing traffic to a draining one.

### Coordinated graceful shutdown: `cadre::app::Supervisor`

HTTP, sockets, job workers and the scheduler share **one** `CancellationToken`, owned by `cadre::app::Supervisor`. Shutting them down independently is how a deploy drops a request, or kills a job between its external call and its ack.

```rust
// main.rs, sketch
let services = crate::services(db, clock, Profile::from_env(), origin, site)?;
let router = App::build(services)?;
cadre::app::Supervisor::new(router)
    .drain(Duration::from_secs(25))          // must be shorter than the platform's kill timeout
    .run_until(cadre::app::shutdown_signal())
    .await
```

On the shutdown signal, in this order:

1. **Fail readiness.** The drain flag flips and `/readyz` returns 503, so the load balancer stops sending new traffic. The process keeps serving while the balancer notices.
2. **Stop accepting and stop claiming.** `Supervisor`'s managed HTTP serving adapter (wrapping `Router::handle` + `cadre::http::finalize_response` over the bound listener, injecting `RemoteAddr`, and applying post-`ResponseHeaders::apply` signed-header replacement and pre-layer baseline headers) stops accepting new connections. Workers stop **claiming** jobs and the scheduler stops starting cron ticks. Nothing new begins.
3. **Drain.** In-flight HTTP requests run to completion within the drain window. Tracked sockets are closed and joined. In-flight jobs keep running and **keep renewing their leases** through the window, so a job that needs ten more seconds is not reclaimed and re-run by a peer while its first run is still sending mail. An in-flight tick commit is awaited (§5.4).
4. **Cancel at the cutoff.** When the window ends, the token cancels what is left. A cancelled job never acks. Its lease expires and the **persisted fence** recovers it: the next claim on any process reclaims it with `generation + 1` (§5.4 crash table), and the idempotency key covers the repeated external call. Shutdown therefore never loses a committed job and never needs the dying process to write anything.

**Managed `Supervisor` serving vs. raw `topcoat::serve_until`.** `Supervisor` is Cadre's managed production serving path because `topcoat::serve_until` (`topcoat-0.12.1/src/serve.rs:44`) accepts `impl Into<RouterService>` whose `Service::call` (`topcoat-router-0.12.1/src/service.rs:87-98`) returns `Router::handle` directly with **no** post-handle finalization hook (skipping `cadre::http::finalize_response` for pre-layer baseline headers and post-`ResponseHeaders::apply` signed-header enforcement) and **no** upgraded-WebSocket task tracking (`topcoat-router-0.12.1/src/content/websocket/upgrade.rs:177`). Raw `topcoat::serve` / `serve_until` remains an escape hatch only (relying on `HeadersLayer`, `clippy.toml` and the proxy edge). For upgraded WebSockets under `Supervisor`, tracking only individual render runs still leaves **idle** upgraded connections outside the drain; a deployment closes that gap in one of two ways:

- **Cadre owns the upgraded connection handle.** A Cadre upgrade adapter (or upstream hook) registers each upgraded WebSocket connection's close/join handle with the `Supervisor`, so shutdown actively closes and joins both active and idle sockets before the cutoff (alongside the `shutdown.cancelled()` arm in live regions).
- **Proxy cutoff.** The reverse proxy enforces a hard connection deadline after readiness fails, and the browser runtime reconnects to another instance.

Regions written without the `shutdown` arm are still cancelled at the cutoff, just not gracefully. M3 tests a drain with an open socket, a job that finishes inside the window (acked once), and a job that outlives it (reclaimed, external effect deduplicated).

---

## 5.6 App shell: config, secrets, observability, health, shutdown, CLI (`cadre-app`)

### Construction (frozen)

```rust
// cadre::core
pub enum Profile { Production, Development(LoopbackOrigin), Test }   // no Default; Profile::from_env() -> Production when unset/unknown

// cadre::app
pub struct Site {
    pub signing: SigningKeys,
    pub audience: &'static str,
    pub flash_key: Secret<[u8; 32]>,
    pub cursor_key: Secret<[u8; 32]>,
}

impl<U: Principal> AppServices<U> {
    pub fn new(db: toasty::Db, auth: impl AuthBackend<U>, clock: Arc<dyn Clock>, profile: Profile, origin: Origin) -> Self;
    pub fn site(self, site: Site) -> Self;                  // or individual `.signing(..)`, `.flash_key(..)`, `.cursor_key(..)`
    pub fn job<J: Job>(self) -> Self;                       // registers J with `J::MAX_AGE`
    pub fn limiter(self, l: impl Limiter) -> Self;          // default: local GovernorLimiter over `clock`
    pub fn error_mapper(self, m: impl ErrorMapper) -> Self; // default: Problem::default_mapper()
    pub fn trusted_proxies(self, p: topcoat::router::TrustedProxies) -> Self;
    pub fn with<T: Send + Sync + 'static>(self, service: T) -> Self; // duplicate type → startup Err
}
```

The five things every application needs are the five constructor arguments, so none can be forgotten. Everything else has a working default or is checked at startup.

```rust
// one function, shared by main.rs and tests (§4.5)
pub fn services(db: toasty::Db, clock: Arc<dyn Clock>, profile: Profile, origin: Origin, site: Site) -> cadre::Result<AppServices<Actor>> {
    let auth = BackroomAuth::new(db.clone());              // one AuthBackend, same persistence as `db`
    Ok(AppServices::new(db, auth, clock, profile, origin)
        .site(site)
        .job::<NotifyRefund>()
        .trusted_proxies(TrustedProxies::new().networks(crate::config::proxy_networks()?)))
}

let router = App::build(services)?;                        // generated; runs every B-SVC-* check
// door down: cadre::app::build_from(App::router_builder()?, services)
```

| Piece | Default | Replace with |
|---|---|---|
| Limiter | `GovernorLimiter::local` over the injected `clock` (§5.2) | `.limiter(...)` |
| Error mapper | `Problem::default_mapper()` ([§4.3](4-forms-data.md#43-error-boundaries-errorlayer-vs-pre-layer-originpolicy)) | `.error_mapper(...)` |
| Trusted proxies | None: forwarding headers ignored (§5.2) | `.trusted_proxies(...)` |
| Jobs | None registered | `.job::<J>()` per job type, which reads `J::MAX_AGE` (§5.4) |
| Application services | — | `.with(value)`, installed in Topcoat's router context and read back by concrete type via `topcoat::context::context::<T>(cx)` or `try_context::<T>(cx)` |

There is no `.with(policy)`: actions carry their own decision ([§3.5](3-auth.md#35-action-proofs-and-tenantproof)). `Profile` and the cookie policy that follows from it are defined in [§3.10](3-auth.md#310-sessions-secrets-and-clock-honesty).

**Startup checks (`B-SVC-*`).** `App::build` fails, before any socket is bound, unless: a limiter exists if any leaf declares `limit`; signing keys exist if any leaf uses `SignedUrl`; a flash key exists if any leaf declares `on_invalid`; the framework models are registered in the `Db` ([§4.4](4-forms-data.md#44-toasty-data-integration-cadre-data)); `origin` is `https://` in `Production` and loopback in `Development`; and no type was passed to `.with::<T>()` twice. A missing piece is a startup error with the leaf that needs it, never a first-request 500 and never a silent default.

### Layered config (`figment`, sketch)

Typed config is merged in this order: defaults → file (`cadre.toml`) → environment-specific file → environment variables. Secret fields are typed `Secret<String>` and are redacted in every dump. Startup validates the whole config and fails before binding the socket. The profile comes from `Profile::from_env()`, where anything unset or unrecognized is `Production`.

### Observability (`tracing`)

`TraceLayer` sits inside `ErrorLayer` and outside the cookie, auth and limit layers. Request IDs are generated, or validated if one arrives at a trusted boundary, and shown in K20 error bodies as the correlation ID. URLs are logged with secrets redacted, including signed-URL `sig` and tokens. The logged client address is `request::client_ip(cx)`, which is the proxy's address unless trusted proxies are declared (§5.2).

### Health, readiness and shutdown

`/livez`, `/readyz` and the `Supervisor` shutdown order are specified in §5.5. HEAD aliasing and runtime transport are documented separately.

### CLI (`clap`, sketch)

A single binary with subcommands such as `serve`, `worker`, `migrate` and `routes` (prints `RouteDescriptor`s from `App::describe(&router)`). In `Development`, `serve` refuses a non-loopback bind. Per the release gates, **no CLI flag is accepted solely from a documentation example**. The subcommand set becomes contractual only once an executable gate passes.

---

## 5.7 Contracts this chapter owns

| ID | Summary | Gate |
|---|---|---|
| K21 | Framed keys. Corrupt data is a warned miss. Conditional eviction. Unavailability distinguishable. `None` is a hit. | M3 |
| K22 | Per-process singleflight. Release on failure or cancel. Invalidation fences. Bounded tiered staleness. | M3 |
| K23 | Streamed, limited, sniffed, bounded-decode staging. Publish verified objects only. Explicit `body_limit` on streaming bodies. | M3 |
| K24 | Transactional enqueue. Committed-only claims comparing `(state, generation)`. Worker transitions require `(id, generation, running, lease_until > now)`. `retry` requires `now < deadline_utc AND next_run_at < deadline_utc`. Fenced terminal dead-letter. `ack` ignores the deadline. Exhausted expired leases go to `dead`. At least once. Idempotent effects. Sealed `JobAuth`, no request-bound authorization in workers. | M3 |
| K25 | Unique committed tick per `(schedule_id, scheduled_for_utc)` with a persisted cursor, explicit missed-tick policy and bounded catch-up | M3 |
| K26 | Clock determinism only for listed owners | M3 |

Production backends (Redis, PostgreSQL claims, object stores, live transport) need separate qualification at M4. None of these contracts has passed a gate yet.
