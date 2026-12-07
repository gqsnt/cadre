# 4. Forms, Validation, Data & Testing

*Cadre design · chapter 4 · [index](../README.md) · prev: [3. Auth & Permissions](3-auth.md) · next: [5. System Services](5-system.md)*

This chapter covers how input enters an application and becomes a `Validated<T>` proof, how invalid submissions round-trip through PRG flash without leaking secrets, where Cadre's error layer stops (Topcoat's origin check and committed streams are outside it), how Cadre sits on Toasty 0.11.0 without hiding it, and how `TestApp` drives the real router with no Docker.

**Status.** This is normative design. Commit `8dfd9da` contains no implementation. Every Cadre behavior below is a contract for gates M0–M2 ([§6](6-contracts.md)). Statements about Topcoat 0.12.1 and Toasty 0.11.0 are facts checked against their published source.

---

## 4.1 `Validated<T>`: a proof, not a wrapper

```rust
// cadre::forms
pub struct Validated<T>(/* private */);

impl<T> Deref for Validated<T> {
    type Target = T;
    fn deref(&self) -> &T;
}
impl<T> Validated<T> {
    pub fn into_inner(self) -> T;
}
```

`Validated<T>` can only be built privately, after a check succeeds. There is **no** public unchecked constructor, no `Deserialize`, no `From<T>` and no `DerefMut`. Holding one means **validation succeeded when the wrapper was constructed**, and the wrapper itself never exposes a `&mut T`. Read it through `Deref`, or take ownership with `into_inner()`. Ownership ends the proof.

*Interior-mutability caveat.* A generic wrapper cannot prove that `T` is unchanged: a `&T` can still mutate through `Cell`, `RefCell`, `Mutex` or atomics inside `T`. Application form DTOs that the handler relies on through shared access must therefore be plain data with no interior mutability. Cadre's own derive (below) does not add any.

### Body modes

| `body` mode | Handler receives | Bounds on wire DTO `T` | Contract |
|---|---|---|---|
| `form(input)` | `Validated<T>` | `DeserializeOwned + garde::Validate<Context = ()> + Send` | K17, full |
| `json(input)` | `Validated<T>` | same | K17, full |
| `form_raw(input)` | `T` | deserialization only | Declared weaker contract |
| `json_raw(input)` | `T` | deserialization only | Declared weaker contract |
| `multipart(input)` | `topcoat::router::content::multipart::Multipart` | n/a | Streaming; see [§5.3](5-system.md#53-storage-cadre-storage) |
| `raw(input)` | `topcoat::router::Body` | n/a | Caller owns everything |

A body is allowed only on POST, PUT, PATCH and DELETE. It is required and unique when declared, and forbidden on PAGE, GET, HEAD, OPTIONS and native leaves (C4).

**K17.** Only successfully decoded and validated form/JSON input reaches a validated handler. For a decoded DTO that fails validation, Cadre returns the validator's **collected** errors, every field, not just the first. Malformed, oversized or wrong-media input may fail earlier, at the extractor. That is a 4xx with no field errors, because no DTO exists. Persistent models keep their own invariants, so `Validated<T>` does not replace model-level constraints.

### The `Form` derive (`cadre::forms::Form`)

`#[derive(cadre::forms::Form)]` is the macro that **owns** the `#[cadre(...)]` field attributes. Without it, `rustc` rejects `#[cadre(...)]` as an unknown attribute.

| Attribute | Meaning |
|---|---|
| `#[cadre(flash)]` | The field is on the **explicit K18 allowlist**: its old value may be flashed back after an invalid submission. Fields without it are never flashed. |
| `#[cadre(sensitive)]` | Defense-in-depth **denylist** plus redaction. The field is never flashed (even with `#[cadre(flash)]`, which is a compile error on the same field) and is redacted from Cadre's diagnostics. |

The derive also applies the name heuristic: password-like, token-like and secret-like field names are treated as sensitive even without the attribute.

**Derive set.** A form DTO that tests pass to `handle.with_body(...)` derives `serde::Serialize, serde::Deserialize, garde::Validate, cadre::forms::Form`. `Serialize` is needed because the test client encodes the typed request. A response DTO whose JSON tests decode derives `serde::Serialize, serde::Deserialize`. A form with a `#[cadre(sensitive)]` field must **not** derive raw `Debug`. It implements a hand-written redacted `Debug` that omits the sensitive fields, so a stray `{:?}` cannot print a password.

```rust
#[derive(serde::Serialize, serde::Deserialize, garde::Validate, cadre::forms::Form)]
pub struct RefundForm {
    #[garde(range(min = 1))]
    #[cadre(flash)]
    pub amount_cents: i64,
    #[garde(length(min = 3, max = 500))]
    #[cadre(flash)]
    pub reason: String,
}

async fn refund(cx: &Cx, org_id: OrgId, order_id: OrderId, input: Validated<RefundForm>) -> Result<impl AsyncIntoResponse + Send> {
    let amount = input.amount_cents;          // Deref
    // ...
}
```

### Async and database checks: explicit, not automatic (T4)

Validated modes require **synchronous** Garde validation with `Context = ()`. Day 1 has **no `AsyncValidate` trait** and no automatic async validation hook. Specialization, overlapping blanket impls and automatic optional async validation are all excluded. Checks that need I/O ("email already taken", "coupon exists") are **explicit service calls** that run after the proof:

```rust
async fn register(cx: &Cx, input: Validated<SignupForm>) -> Result<impl AsyncIntoResponse + Send> {
    match accounts(cx)?.ensure_email_free(&input.email).await? {
        Ok(()) => { /* proceed */ }
        Err(field_errors) => return cadre::forms::invalid(cx, &input, field_errors), // illustrative
    }
    // ...
}
```

*`accounts(cx)` and `cadre::forms::invalid` are illustrative names, not frozen symbols.* The service is responsible for race safety. A unique index plus handling of the constraint violation is authoritative, and the pre-check is only a UX nicety.

---

## 4.2 PRG flash, old input and the cookie

### Invalid HTML submission flow

```text
POST /orgs/7/orders/42/refund (body form)
  → decode OK, garde fails
  → stage flash {errors, allowlisted old input}  (jar still writable — K19)
  → 303 See Other → on_invalid target (GET page)
  → GET renders errors + old input, consumes flash once
```

### `on_invalid` is parameterized and leaf-local

```text
POST refund(order_id: OrderId, input: RefundForm) "/orders/{order_id}/refund" => billing::refund {
    body form(input);
    on_invalid App::org(org_id).orders().show(order_id);
}
```

- `on_invalid` is **leaf-local**, appears at most once, applies to a validated HTML form, and cannot be overridden.
- The expression builds a **local GET page handle** from path captures that were **already decoded** (here `org_id` from the scope and `order_id` from the leaf). It **cannot** depend on fields of the invalid form, because a form that failed validation has no trustworthy values.
- With no `on_invalid`, Cadre does **not** redirect. It renders an inline **422** HTML response with the collected field errors (in the leaf's effective format; JSON leaves get the RFC 9457 `422` with the `errors` map). Nothing is flashed in that case. It never derives an unvalidated Referer redirect. Every redirect target passes K14 ([§3.10](3-auth.md#310-sessions-secrets-and-clock-honesty)).

### What may be flashed (K18)

- **Allowlist only.** Old input is flashed only for fields marked `#[cadre(flash)]` by the `Form` derive.
- **Sensitive stripping.** Fields marked `#[cadre(sensitive)]`, and fields whose names are sensitive (password-like, token-like, secret-like), are **excluded even if allowlisted**.
- **Server-side, consume-once storage.** The flash payload (errors plus allowlisted old input) is stored **server-side**, keyed by *(recipient, destination, nonce)*. The recipient is the session or guest-cookie identity, and the destination is the `on_invalid` page. The cookie (`__Host-cadre_flash`, carrying `__Host-` attributes `Secure`, `HttpOnly`, `SameSite=Lax`, `Path=/`, and **no `Domain`**) holds only an **authenticated, opaque flash nonce** sealed with the flash key. It never carries the payload.
- **Atomic read-and-delete.** The GET that renders the destination consumes the entry with one atomic read-and-delete (a conditional `DELETE … RETURNING` or an equivalent single-row transition that requires exactly one affected row). Two concurrent or replayed presentations of the same cookie therefore disclose the payload **at most once**: one wins, and the other sees nothing. Encrypting a self-contained cookie and then clearing it would not give this guarantee, because a copied cookie could be replayed. M2 tests that two matching reads produce at most one disclosure.
- **Binding.** A nonce presented by another recipient, or on a different destination, matches no entry and discloses nothing. A mismatched entry is not deleted by that attempt.
- **Guest recipients.** A guest who renders `GET /login` under `guard session` receives the signed pre-auth guest CSRF cookie ([§3.3](3-auth.md#the-csrf-contract-frozen)); if an unsafe guest form submission arrives with no guest recipient yet (for example on a `guard none` public form), Cadre issues a **fresh signed guest-recipient cookie** in the same 303 PRG response that carries the flash nonce, and binds the stored entry to that identity. A successful login later replaces the guest identity (`session::start_for`, [§3.2](3-auth.md#session-lifecycle-provisional-names)).

### Size bound and expiry

RFC 6265 §6.1 sets **4,096 bytes per cookie** (name, value and attributes together) as a *recommended minimum* that browsers should support, not a guaranteed maximum. Cadre therefore keeps an explicit encoded budget for its own cookies. The flash cookie holds only the sealed nonce, which is small and fixed in size, so the payload size does not depend on the cookie limit. The server-side payload is bounded by a configured size limit. Entries expire on `Clock::now_utc` (`now >= expires_at`), and expired entries disclose nothing. Cadre never silently truncates. If the flash store cannot hold the payload, the request fails visibly.

### When writes happen (K19)

Flash consumption, flash writes and session refresh are staged **on matched requests while the jar is writable**. Staged cookie changes are preserved on the **terminal matched response after `CookieLayer` runs**, including early errors, so an invalid-form 303 still carries its flash nonce. Cookies staged on a dispatch that is then **rewritten** are discarded with that dispatch. On 404/405 there is **no** native cookie jar: only pathless layers run, and only after a successful origin verification. Flash is neither read nor written there. Background tasks and later stream frames **cannot** change a committed response.

### Form views

Form helpers read flashed errors and old input from the request frame and render them next to fields. A typical form looks like this:

```rust
view! {
    <form method="post" action=(App::org(org_id).orders().refund(order_id).href()?)>
        (cadre::forms::csrf_field(cx)?)                    // hidden _csrf field (§3.3)
        (field_errors(cx, "amount_cents"))
        <input name="amount_cents" value=(old(cx, "amount_cents"))/>
        <button>"Refund"</button>
    </form>
}
```

`cadre::forms::csrf_field(cx)?` is the frozen CSRF helper ([§3.3](3-auth.md#the-csrf-contract-frozen)). *`field_errors` and `old` are illustrative helper names.* `href()` returns an encoded, attribute-compatible `RouteUrl`. Native HTML forms can submit GET or POST only. Other methods need an HTTP client.

---

## 4.3 Error boundaries: `ErrorLayer` vs pre-layer `OriginPolicy`

### Where the error layer sits

For an ordinary matched request, from outside in:

```text
request identity initialization and endpoint/method matching
→ effective OriginPolicy::verify            ← before ANY layer
→ RuntimeLayer → ErrorLayer → TraceLayer
→ CookieLayer → FlashLayer → AuthLayer → LimitLayer
→ managed scope layers → leaf layers → handler/page with effective layouts
```

### What `ErrorLayer` covers (K20)

- **Redaction applies to production 500s only.** A Cadre-controlled production 500 discloses **only a safe message and a correlation ID**. HTML pages use the effective format, and JSON uses **RFC 9457** `application/problem+json`.
- **Declared 4xx responses pass through.** A 422 keeps its collected field `errors` map (K17). A 401, 403, 404 or 429 keeps its documented body and headers. A concrete `cadre::core::Problem` keeps its status, code, title and detail in both HTML and RFC 9457 JSON.
- Protocol headers are preserved: `Allow`, `Location`, authentication challenges, `Retry-After`, and pending cookies.
- Logs are redacted, and request IDs are generated or validated at a trusted boundary.
- Matched errors render in the leaf's **effective format**. Unmatched 404/405 responses negotiate from `Accept`, with HTML as the fallback for absent or wildcard values. A 405 has **no active leaf**.
- Mapping, in order:
  1. `Decision::Deny` → 403; `Decision::Hide` → 404.
  2. Concrete `cadre::core::Problem` → its own 4xx status (`Problem::bad_request(..)` → 400, `Problem::conflict(code, title, detail)` → 409, `Problem::unprocessable(..)` → 422), plus `ValidationError` → 422 with the collected `errors` map.
  3. Registered application `ErrorMapper` (`AppServices::with_error_mapper(...)`) → mapped concrete 4xx `Problem` (door down).
  4. Topcoat's concrete request/protocol errors (`BadRequestError` → 400, `UnauthorizedError` → 401, `ForbiddenError` → 403, `NotFoundError` → 404, `MethodNotAllowedError` → 405 preserving `Allow`, `ContentTooLargeError` → 413, `TooManyRequestsError` → 429 preserving `Retry-After`, `ServiceUnavailableError` → 503 preserving `Retry-After`, `SeeOther` / `RedirectError` → 303/307/308 preserving `Location`).
  5. Toasty errors → 404 **only** when Toasty classifies the error as record-not-found (`is_record_not_found`).
  6. Every other Toasty error, and every unmapped error → **500** (redacted in production, K20).

`topcoat::Error` downcasts only concrete types, so `ErrorLayer` recognizes `Problem` and mapper outputs by concrete type. A domain conflict such as an over-refund returns `Err(Problem::conflict("refund_exceeds_total", "Refund exceeds order total", …).into())` and renders 409 in both formats, with no side effects committed.

### What `ErrorLayer` does *not* cover

| Failure | Who renders it | Why |
|---|---|---|
| Origin rejection | Upstream `ForbiddenError` | `OriginPolicy::verify` runs before `Next::run`. A matched route's origin policy may shadow the router policy. |
| Early identity/matching failure | Topcoat | Before the layer stack |
| Router panic fallback | Topcoat | Outside the stack |
| Rewrite control errors | Passed through | A rewrite redispatches with fresh request state, including origin and admission. |
| **Post-commit stream failure** | Neither | See below |

Cadre does not claim to own every error body. Tests (M0) must show both the covered and the uncovered boundaries.

### After the stream commits

The page waits for each `live!` region's first emission and renders it with the document. Once the first content goes out, the response is **committed**. A failure after that point **cannot** acquire a new HTTP status, a redirect header or a cookie. The available behaviors are an in-stream replacement (for example an `error_boundary` fallback emission) or termination. Handlers that need a status or redirect based on a slow check must do that work **before** the first emission.

---

## 4.4 Toasty data integration (`cadre-data`)

Cadre registers the database, transports cursors and provides fixtures. It does **not** wrap Toasty's query API.

### Cursor pagination: Toasty's own `stmt::Page`

Toasty 0.11.0's generated `paginate(self, per_page: usize)` returns `toasty::stmt::Paginate<M>`. `exec(&mut dyn Executor)` then returns `Result<toasty::stmt::Page<M::Output>>`, which exposes `items`, `next_cursor`, `prev_cursor`, `has_next`, `has_prev`, `next` and `prev`.

Cadre does **not** add a second generic `Page<T>`. It adds HTTP transport around Toasty's page:

- **Opaque cursor binding.** The cursor that goes over HTTP is sealed and bound to tenant, filter, ordering, direction and page size. A cursor from another tenant or another filter is rejected, never reinterpreted.
- **`cadre::data::CursorCodec` (provisional).** The codec seals Toasty's cursor into an opaque, URL-safe string and opens it again:

  ```rust
  // cadre::data — provisional (registered as a service on AppServices)
  impl CursorCodec {
      pub fn from_cx(cx: &Cx) -> Result<&Self>;
      pub fn encode<B: Serialize>(&self, binding: &B, cursor: &toasty::stmt::Value) -> Result<String>;
      pub fn decode<B: Serialize>(&self, binding: &B, token: &str) -> Result<toasty::stmt::Value>;
  }
  ```

  `binding` is the tuple of tenant, filter, ordering, direction and page size. `decode` returns a **400** problem for a cursor that is malformed, tampered with, expired, or bound to a different binding. It never falls back to the first page. Applications call the codec instead of writing their own cursor encoding.
- **Public JSON** returns an application DTO. Cadre does not serialize Toasty internals.
- **Usage rules.** Use a positive, bounded `per_page` and a **stable total ordering** on an unlimited base query, with a unique tiebreaker.
- **Edge cases.** A short page may still have a cursor, and a full SQL page can lead to an empty next page. UIs must handle both. Backward traversal depends on the backend's capability.
- **Numbered admin pages** use limit/offset plus a separately scoped count, with its consistency documented. Running both inside one transaction is **not enough** by itself: the count and the page are one snapshot only under an isolation level that gives a consistent snapshot for the whole transaction on that driver (for example a repeatable-read or serializable Toasty transaction where the driver supports it). Each use documents its strategy, or labels the count as approximate.

### Raw SQL

```rust
let n: u64 = toasty::sql::statement("UPDATE orders SET archived = 1 WHERE org_id = ?1")
    .bind(org_id).exec(&mut tx).await?;
let rows: Vec<toasty::stmt::Value> = toasty::sql::query("SELECT id FROM orders WHERE org_id = ?1")
    .bind(org_id).exec(&mut tx).await?;
```

Use the **same** executor (`Db`, `Connection` or `Transaction`) as the surrounding operation. Bind syntax depends on the driver: SQLite `?1`, PostgreSQL `$1`, MySQL `?`. DynamoDB has no SQL placeholder capability, so raw SQL is not portable.

### Transactions: borrow, never reacquire

`Db::transaction(&mut self).await -> toasty::Result<Transaction<'_>>`. The transaction **borrows** the handle:

- `commit` and `rollback` consume the transaction, and an uncommitted transaction rolls back on drop.
- Nested transactions use **savepoints**. Releasing an inner savepoint leaves visibility dependent on the **outer** commit.
- Atomic sub-operations take `&mut Transaction<'_>` and **never reacquire a pooled connection**, because doing so would silently escape atomicity.
- The job outbox follows the same rule: `cadre::jobs::enqueue_in(tx: &mut toasty::Transaction<'_>, job, options)`. A rollback leaves no deliverable job ([§5.4](5-system.md#54-background-jobs-transactional-outbox--scheduler)).

```rust
let mut tx = db.transaction().await?;
let refund_id = record_refund(&mut tx, &proof, &input).await?;          // conditional update, exactly 1 row
cadre::jobs::enqueue_in(&mut tx, NotifyRefund { refund_id }, EnqueueOptions::default()).await?;
tx.commit().await?;
```

### Model seams

- `Vec<u8>` has a byte-field/key implementation and `Vec<String>` has scalar-list support. Type-level acceptance does **not** qualify every driver's physical keys or indexes.
- The `jiff` model feature depends on the **0.2** line. Models and `Clock::now_utc` share a single compatible `jiff::Timestamp` type.
- Test schema creation uses the `sqlite` feature. Migration history has its own `migration` feature and gate (M4).

---

## 4.5 Zero-Docker testing (`cadre-testkit`)

### Frozen surface

```rust
// cadre::testkit
impl<U: Principal> TestApp<U> {
    pub async fn new(
        routes: topcoat::router::RouterBuilder,
        models: toasty::ModelSet,
        services: impl FnOnce(toasty::Db, Arc<TestClock>) -> Result<AppServices<U>>,
    ) -> Result<Self>;
    pub fn guest(&self) -> TestClient<U>;
    pub async fn acting_as(&self, user: &U) -> Result<TestClient<U>>;
    pub fn acting_as_token(&self, token: &Secret<String>) -> TestClient<U>;
    pub fn clock(&self) -> &TestClock;
}

impl<U: Principal> TestClient<U> {
    pub async fn call<O>(&self, request: TypedRequest<O>) -> Result<TestResponse<O>>;
    pub async fn send(&self, request: topcoat::router::request::Request) -> topcoat::router::response::Response;
}
```

### What `TestApp::new` does

1. Creates **one isolated SQLite database** per `TestApp`. For an in-memory database (`:memory:`) the Toasty SQLite driver caps the pool at **one connection**, so tests should not expect pool-level concurrency. A file-backed SQLite database is not subject to that one-connection cap.
2. Registers the supplied models and the framework models (for example sessions, flash and the job outbox), then calls `push_schema`.
3. Creates its `TestClock`, then calls the `services` factory **once** with that exact `Db` and `TestClock`. The factory builds the `AppServices<U>`, including the `AuthStore<U>` and its `CredentialIssuer<U>` over that same database (for example Cadre's Toasty test store). Building `AppServices` before `TestApp::new` cannot work, because the store would not see the test database or the test clock.
4. Takes **the same managed build path** as production: `cadre::App::builder(routes, services).build()`. Production uses `cadre::App::builder(App::router_builder()?, services).build()?`. No test-only router exists.

The auth store, the credential issuer and the fixtures therefore share one database and one clock, so fixtures go through real persistence.

### Clients

- `acting_as(&user)` **writes a real session** through the registered `CredentialIssuer<U>` into the test database, and requests carry the real cookie.
- `acting_as_token(&secret)` presents a bearer token that the test issued through the same `CredentialIssuer<U>`. Hashing and narrowing go through the same path as production.
- `call(request)` serializes the `TypedRequest<O>` (from `handle.with_body(input)` or `handle.request()`, so the body DTO must implement `Serialize`) and dispatches it through the router's real `handle`. For `acting_as` clients it **automatically attaches valid session CSRF evidence** on unsafe managed `guard session` requests (the `_csrf` field or the `X-CSRF-Token` header, per [§3.3](3-auth.md#the-csrf-contract-frozen)); for `guest()` clients calling an unsafe `guard session` leaf (such as `POST /login`), it acquires and submits the pre-auth guest CSRF cookie and field. `client.without_csrf()` returns a client that omits CSRF evidence. `TestResponse<O>` decodes declared successful JSON **fallibly**, after checking status and content-type.
- `send(raw)` attaches the client's auth cookie or bearer header (if any) **without** auto-injecting CSRF evidence, so malformed requests, missing/forged CSRF tokens, origin failures, and native Topcoat shard/procedure JSON POSTs are exercised directly against `Router::handle`. It returns `topcoat::router::response::Response` directly (not `Result`).

```rust
#[tokio::test]
async fn refund_requires_permission() -> Result<()> {
    let app = TestApp::new(App::router_builder()?, models(), |db, clock| fixtures::services(db, clock)).await?;
    let clerk = app.acting_as(&fixtures::clerk()).await?;          // real session row; CSRF auto-attached by `call`
    let req = App::org(org_id).orders().refund(order_id).with_body(RefundForm { amount_cents: 500, reason: "duplicate".into() });
    let res = clerk.call(req).await?;
    assert_eq!(res.status(), 403);
    Ok(())
}
```

### Clock honesty (K26)

`TestClock` advances fixture **wall and monotonic** time. It controls only the owners in the clock table:

| Controlled by `TestClock` | **Not** controlled |
|---|---|
| Cadre auth deadlines, signed-URL expiry, flash expiry, scheduler instants | Native `topcoat-session` expiry and `jiff::Timestamp::now()` (system time) |
| The Cadre fake cache used for deterministic expiry | Moka native expiry (crate-private clock) |
| Governor, **only if** the fixture selects Cadre's clock adapter | Redis server TTL and distributed limiter time |
| Single-process SQLite outbox lease time | Provider signatures, object expiry, mail transport time, socket timeouts |

For deterministic `topcoat-mail` dates, supply `.date(SystemTime)`.

### What these tests do not establish

They do not establish production migration correctness, distributed behavior (multi-process leases, Redis), cross-driver semantics or transport timing. Those belong to M3/M4 integration gates.

---

## 4.6 Contracts this chapter owns

| ID | Summary | Gate |
|---|---|---|
| K17 | Only validated input reaches validated handlers. Errors are collected. | M2 |
| K18 | `#[cadre(flash)]`-allowlisted, sensitive-stripped, server-side, bounded, recipient/destination-bound flash consumed by atomic read-and-delete (at most one disclosure) | M2 |
| K19 | Staged cookie writes preserved on terminal matched responses after `CookieLayer`. Nothing after commit or on a discarded rewrite. | M0/M2 |
| K20 | Safe bodies for production 500s only. Declared 4xx (422 field errors, `Problem`) preserved. Protocol headers preserved. Upstream boundaries kept. | M0/M2 |
| K26 | Clock determinism only for listed owners | M3 |

None of these has passed a gate yet.
