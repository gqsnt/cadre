# 4. Forms, Validation, Data & Testing

*Cadre design · chapter 4 · [index](../README.md) · prev: [3. Auth & Permissions](3-auth.md) · next: [5. System Services](5-system.md)*

This chapter covers how input enters an application and becomes a `Validated<T>` proof, how invalid submissions round-trip through PRG flash without leaking secrets, where Cadre's error layer stops (Topcoat's origin check and committed streams are outside it), how Cadre sits on Toasty 0.11.0 without hiding it, and how `TestApp` drives the real router with no Docker.

**Status.** This is normative design. The repository contains no implementation. Every Cadre behavior below is a contract for gates M0–M2 ([§6](6-contracts.md)). Statements about Topcoat 0.12.1 and Toasty 0.11.0 are facts checked against their published source.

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

A body is allowed only on POST, PUT, PATCH and DELETE. It is required and unique when declared, and forbidden on PAGE, GET, HEAD, OPTIONS and native leaves (C4). `multipart(...)` and `raw(...)` additionally require an explicit `body_limit` (C4, [§5.3](5-system.md#53-storage-cadre-storage)).

### The uniform DTO rule: validated unless spelled `_raw`

**Every whole DTO that `router!` decodes reaches the handler as `Validated<T>`, unless the directive is spelled `_raw`.** That covers the query string exactly like a body:

| Directive | Handler receives | Bounds on `T` | On invalid input |
|---|---|---|---|
| `query(q)` | `Validated<T>` | `DeserializeOwned + garde::Validate<Context = ()> + Send` | **400** with the collected errors |
| `query_raw(q)` | `T` | deserialization only | Decode failure is a 400. No validation runs. |

```text
PAGE index(q: Paged<OrderFilter>) "/" => handlers::index { query(q); }
```

```rust
async fn index(cx: &Cx, org_id: OrgId, q: Validated<Paged<OrderFilter>>) -> Result<impl View> { /* … */ }
```

An invalid query is a **400**, not a 422 and not a PRG redirect: a GET has no form to send the user back to, and the URL itself is wrong. There is one rule to remember instead of "bodies are validated, queries are not", and a `per_page=1000000` or a 10 MB search term is rejected before the handler runs. Path captures are single scalars decoded by their own types and are not DTOs.

**K17.** Only successfully decoded and validated form/JSON input reaches a validated handler. For a decoded DTO that fails validation, Cadre returns the validator's **collected** errors, every field, not just the first. Malformed, oversized or wrong-media input may fail earlier, at the extractor. That is a 4xx with no field errors, because no DTO exists. Persistent models keep their own invariants, so `Validated<T>` does not replace model-level constraints.

### The `Form` derive (`cadre::forms::Form`)

`#[derive(cadre::forms::Form)]` is the macro that **owns** the `#[cadre(...)]` field attributes. Without it, `rustc` rejects `#[cadre(...)]` as an unknown attribute.

| Attribute | Meaning |
|---|---|
| `#[cadre(flash)]` | The field is on the **explicit K18 allowlist**: its old value may be flashed back after an invalid submission. Fields without it are never flashed. |
| `#[cadre(sensitive)]` | Defense-in-depth **denylist** plus redaction. The field is never flashed (even with `#[cadre(flash)]`, which is a compile error on the same field) and is redacted from Cadre's diagnostics. |

The derive also applies the name heuristic: password-like, token-like and secret-like field names are treated as sensitive even without the attribute.

**Derive set.** A form DTO that tests pass to `handle.with_body(...)` derives `serde::Serialize, serde::Deserialize, garde::Validate, cadre::forms::Form`. `Serialize` is needed because the test client encodes the typed request. A response DTO whose JSON tests decode derives `serde::Serialize, serde::Deserialize`. **Redacting `Debug` is automatic.** When any field is `#[cadre(sensitive)]` (by attribute or by the name heuristic), `#[derive(Form)]` **emits a redacting `Debug` impl itself**: sensitive fields print as `[redacted]`, the others print normally. Writing `#[derive(Debug)]` on the same type is then **rejected**. The derive names the sensitive field in its error, and the conflicting impls would not compile in any case. There is nothing to hand-write and nothing to forget, so a stray `{:?}` or `tracing` field cannot print a password. A form with no sensitive field may derive `Debug` as usual.

```rust
#[derive(serde::Serialize, serde::Deserialize, garde::Validate, cadre::forms::Form)]   // no Debug: the derive provides it
pub struct LoginForm {
    #[garde(email)]
    #[cadre(flash)]
    pub email: String,
    #[garde(length(min = 1))]
    #[cadre(sensitive)]
    pub password: String,          // Debug prints `password: [redacted]`
}
```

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
- It accepts **either** a page-handle expression, as above, **or** a one-argument closure over the bound navigation handle that returns a `PageHandle`: `on_invalid |orders| orders.show(order_id);`. The closure form is what a `subrouter!` fragment uses ([§2.9](2-dsl.md#29-modular-composition-subrouter-and-mount)), because a fragment cannot name the root `App` without a crate cycle.
- Any leaf with `on_invalid` needs the flash key. `App::build` fails at startup without it.
- With no `on_invalid`, Cadre does **not** redirect. It renders an inline **422** HTML response with the collected field errors (in the leaf's effective format; JSON leaves get the RFC 9457 `422` with the `errors` map). Nothing is flashed in that case. It never derives an unvalidated Referer redirect. Every redirect target passes K14 ([§3.10](3-auth.md#310-sessions-secrets-and-clock-honesty)).

### What may be flashed (K18)

- **Allowlist only.** Old input is flashed only for fields marked `#[cadre(flash)]` by the `Form` derive.
- **Sensitive stripping.** Fields marked `#[cadre(sensitive)]`, and fields whose names are sensitive (password-like, token-like, secret-like), are **excluded even if allowlisted**.
- **Server-side, consume-once storage.** The flash payload (errors plus allowlisted old input) is stored **server-side**, keyed by *(recipient, destination, nonce)*. The recipient is the session or guest-cookie identity, and the destination is the `on_invalid` page. The cookie (`__Host-cadre_flash` in `Production` and `Test`, carrying `__Host-` attributes `Secure`, `HttpOnly`, `SameSite=Lax`, `Path=/`, and **no `Domain`**; the plain-HTTP `Development` mode uses the disjoint `cadre_dev_*` names, [§3.10](3-auth.md#310-sessions-secrets-and-clock-honesty)) holds only an **authenticated, opaque flash nonce** sealed with the flash key. It never carries the payload.
- **Atomic read-and-delete.** The GET that renders the destination consumes the entry with one atomic read-and-delete (a conditional `DELETE … RETURNING` or an equivalent single-row transition that requires exactly one affected row). Two concurrent or replayed presentations of the same cookie therefore disclose the payload **at most once**: one wins, and the other sees nothing. Encrypting a self-contained cookie and then clearing it would not give this guarantee, because a copied cookie could be replayed. M2 tests that two matching reads produce at most one disclosure.
- **Binding.** A nonce presented by another recipient, or on a different destination, matches no entry and discloses nothing. A mismatched entry is not deleted by that attempt.
- **Guest recipients.** A guest who renders `GET /login` under `guard session` receives the signed pre-auth guest CSRF cookie ([§3.3](3-auth.md#the-csrf-contract-frozen)); if an unsafe guest form submission arrives with no guest recipient yet (for example on a `guard none` public form), Cadre issues a **fresh signed guest-recipient cookie** in the same 303 PRG response that carries the flash nonce, and binds the stored entry to that identity. A successful login later replaces the guest identity (`session::start`, [§3.10](3-auth.md#310-sessions-secrets-and-clock-honesty)).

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
→ RuntimeUpgradeOriginLayer → RuntimeLayer → HeadersLayer → ErrorLayer → TraceLayer
→ CookieLayer → FlashLayer → AuthLayer → LimitLayer
→ ManagedAdmissionLayer at /(cadre_managed)
→ managed scope layers → leaf layers → handler/page with effective layouts
→ Topcoat response conversion & pending headers → host response boundary
```

`RuntimeUpgradeOriginLayer` runs outermost (before `RuntimeLayer`'s `socket::requested(cx)` check) and enforces exact canonical `Origin == public_origin` on `topcoat-runtime` WebSocket upgrades regardless of any bearer `cors` allowlist, returning a direct `403` `application/problem+json` (`runtime_upgrade_origin_denied`) on mismatch ([§3.8](3-auth.md#38-security-response-headers-and-cors)). `HeadersLayer` sits **outside** `ErrorLayer` and writes on the way out, so baseline security headers cover error responses as well as successes; on `SignedUrl` leaves it calls `HeaderMap::insert` (replacing all prior values) to force `Referrer-Policy: no-referrer` and `Cache-Control: private, no-store` and attaches a private `SignedLeafHeaders` marker to `response.extensions_mut()`. Immediately after `Router::handle` returns (after Topcoat applies `ResponseHeaders` at `router.rs:202` and optional compression), `cadre::http::finalize_response` (called by Cadre's hosting adapter and `TestApp`) strips the marker and re-applies `HeaderMap::insert` for both mandatory signed headers—defeating even direct `response_headers(cx)` / `try_response_headers(cx)` appends—and supplies baseline `nosniff`, `Referrer-Policy`, and production HSTS headers on responses emitted outside the managed stack (pre-layer `OriginPolicy` rejections, early matching failures, router panics). Cadre's `clippy.toml` also bans both `response_headers` and `try_response_headers` in app code.

### What `ErrorLayer` covers (K20)

- **Redaction applies to production 500s only.** A Cadre-controlled production 500 discloses **only a safe message and a correlation ID**. HTML pages use the effective format, and JSON uses **RFC 9457** `application/problem+json`.
- **The error profile follows `Profile`** ([§3.10](3-auth.md#310-sessions-secrets-and-clock-honesty)), never a separate debug flag. `Production` and `Test` render the redacted 500. `Development(LoopbackOrigin)` renders the detailed error page (error chain and source location), which is safe only because that profile is loopback-only. `Profile` has no `Default` and `Profile::from_env()` falls back to `Production`, so a detailed page cannot appear because a variable was missing. Tests therefore assert the production body.
- **Declared 4xx responses pass through.** A 422 keeps its collected field `errors` map (K17). A 401, 403, 404 or 429 keeps its documented body and headers. A concrete `cadre::core::Problem` keeps its status, code, title and detail in both HTML and RFC 9457 JSON.
- Protocol headers are preserved: `Allow`, `Location`, authentication challenges, `Retry-After`, and pending cookies.
- Logs are redacted, and request IDs are generated or validated at a trusted boundary.
- Matched errors render in the leaf's **effective format**. Unmatched 404/405 responses negotiate from `Accept`, with HTML as the fallback for absent or wildcard values. A 405 has **no active leaf**.
- Mapping, in order:
  1. `RewriteError` passthrough (bubbles out to Topcoat's rewrite loop untouched).
  2. `Decision::Deny` → 403; `Decision::Hide` → 404.
  3. Concrete `cadre::core::Problem` → its own 4xx status (`Problem::bad_request(..)` → 400, `Problem::conflict(code, title, detail)` → 409, `Problem::unprocessable(..)` → 422), plus `ValidationError` → 422 with the collected `errors` map.
  4. Topcoat's concrete request/protocol errors (`BadRequestError` → 400, `UnauthorizedError` → 401, `ForbiddenError` → 403, `NotFoundError` → 404, `MethodNotAllowedError` → 405 preserving `Allow`, `ContentTooLargeError` → 413, `TooManyRequestsError` → 429 preserving `Retry-After`, `ServiceUnavailableError` → 503 preserving `Retry-After`, `SeeOther` / `RedirectError` → 303/307/308 preserving `Location`).
  5. The `ErrorMapper` (below): `Some(problem)` → that `Problem`. Because Topcoat protocol errors run in step 4 first, a custom mapper can map application domain errors (such as `InvalidId` → 400 or `BillingError` → 409) without accidentally clobbering `Allow`, `Retry-After` or `Location`. The built-in `Problem::default_mapper()` is installed unless `AppServices::error_mapper(...)` replaces it.
  6. Toasty errors → 404 **only** when Toasty classifies the error as record-not-found (`is_record_not_found`).
  7. Every other Toasty error, and every unmapped error → **500** (redacted in production, K20).

`topcoat::Error` downcasts only concrete types, so `ErrorLayer` recognizes `Problem` and mapper outputs by concrete type. A domain conflict such as an over-refund returns `Err(Problem::conflict("refund_exceeds_total", "Refund exceeds order total", …).into())` and renders 409 in both formats, with no side effects committed.

### `ErrorMapper` (frozen)

```rust
// cadre::core
pub trait ErrorMapper: Send + Sync + 'static {
    fn map(&self, cx: &Cx, error: &topcoat::Error) -> Option<Problem>;
}
```

- `map` is **synchronous and borrows the error**. It downcasts to the application's own error types and returns `Some(Problem)` to claim one, or `None` to let the remaining steps (Toasty not-found, then 500) decide. It performs no I/O.
- Exactly **one** mapper is active. The default is `Problem::default_mapper()`, so an application that defines no domain errors writes nothing. A custom mapper that wants the default behavior for everything else delegates to it.
- A mapper **cannot downgrade a security or protocol decision**: `RewriteError`, `Decision::Deny` / `Hide`, concrete `Problem`s and Topcoat's concrete protocol errors (`405 Allow`, `429`/`503 Retry-After`, `303 Location`) are handled in steps 1–4 before the mapper is asked. It cannot un-redact a production 500 either. Returning `None` for an unknown error is always safe.

```rust
struct BackroomErrors;
impl ErrorMapper for BackroomErrors {
    fn map(&self, cx: &Cx, error: &topcoat::Error) -> Option<Problem> {
        if let Some(BillingError::OverRefund) = error.downcast_ref::<BillingError>() {
            return Some(Problem::conflict("refund_exceeds_total", "Refund exceeds order total", None));
        }
        Problem::default_mapper().map(cx, error)
    }
}
```

*`BillingError` and the exact `Problem::conflict` argument shapes are illustrative.*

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

Cadre registers the database, transports cursors, marks transactions in the request frame and provides fixtures. It does **not** wrap Toasty's query API.

| You want to… | You write |
|---|---|
| Register models once | `cadre::data::with_framework_models(toasty::models!(crate::*))?` |
| Read outside a transaction | `cadre::data::db(cx)?` |
| Write atomically | `let mut db = cadre::data::db(cx)?; cadre::data::begin(cx, &mut db).await?` / `begin_immediate(cx, &mut db).await?` |
| Page a list | `q: Validated<Paged<OrderFilter>>`, `next_cursor`, `open_cursor` |
| Drop to SQL, tenant-scoped | `cadre::data::sql(&tenant_proof, "… {tenant} … {1}")` |

### Typed models: IDs and enums are real types

The model **is** the resource. There is no parallel `OrderRecord` struct and no mapping layer between "database row" and "domain order".

```rust
#[derive(Clone, Copy, PartialEq, Eq, Hash, toasty::Embed)]
pub struct OrderId(pub u64);                       // likewise OrgId, UserId, RefundId

#[derive(Clone, Copy, PartialEq, Eq, toasty::Embed)]
pub enum OrderStatus { Paid, Refunded, Archived }   // likewise Role { Admin, Staff }

#[derive(toasty::Model)]
pub struct Order {
    #[key] #[auto]
    pub id: OrderId,
    #[index]
    pub org_id: OrgId,
    pub status: OrderStatus,
    pub total_cents: i64,
    pub version: i64,
    pub created_at: cadre::core::jiff::Timestamp,
}

impl cadre::auth::Resource for Order {
    type Id = OrderId;
    type TenantId = OrgId;
    fn id(&self) -> &OrderId { &self.id }
    fn tenant_id(&self) -> Option<&OrgId> { Some(&self.org_id) }
}
```

- **`#[derive(toasty::Embed)]` on a tuple newtype** forwards indexability and supports `#[key] #[auto]` when the inner type does (verified at `toasty-macros-0.11.0/src/lib.rs:1037-1058`). `OrgId` and `OrderId` are therefore different types from the URL capture to the column, and swapping two IDs in a call is a compile error.
- **Unit enums** derive `Embed` the same way. `order.status == OrderStatus::Paid` replaces string comparison, and an unknown stored value is a decode error, not a silent default.
- **The SQLite signed-`i64` range contract.** SQLite stores integers as signed 64-bit, and the Toasty SQLite driver binds a `u64` through a cast to `i64`. Cadre's contract: every `u64` ID and counter stays within `0..=i64::MAX`. Auto-generated IDs satisfy that. Any value that enters from outside (a parsed path capture, an imported ID) and any arithmetic result is converted with **`i64::try_from`** (or `u64::try_from` on the way back) and a failure is a 400 or a domain error. A wrapping `as i64` / `as u64` cast is never used: it turns an out-of-range ID into a *different valid* ID. Money is `i64` cents throughout.
- **One `jiff`.** Models use `cadre::core::jiff::Timestamp`, the re-export of the 0.2 line that Toasty's `jiff` feature depends on, so models and `Clock::now_utc` share one type and an application never adds its own `jiff` dependency.
- `Vec<u8>` has a byte-field/key implementation and `Vec<String>` has scalar-list support. Type-level acceptance does **not** qualify every driver's physical keys or indexes.
- Models that hold secrets (token hashes, password hashes) keep them in `Secret<…>` fields, so a derived `Debug` on the model cannot print them.

### One model set: `with_framework_models`

Cadre's own tables (sessions, flash entries, the job outbox, cron ticks and cursors) are Toasty models too, and `Db::builder().models(...)` takes the set **once**.

```rust
let models = cadre::data::with_framework_models(toasty::models!(crate::*))?;
let db = toasty::Db::builder().models(models).connect(&database_url).await?;
```

`toasty::models!` expands to a `toasty::ModelSet`. `ModelSet` has no merge method, and its `add` silently **replaces** an entry with the same `ModelId`. `with_framework_models` therefore merges by hand: it walks the framework set through `ModelSet`'s owning `IntoIterator`, checks `contains` for each ID, returns an **error on a duplicate ID** (an application model that collides with a framework one), and otherwise calls `add`. `App::build` then verifies at startup that the `Db` it was given contains every framework model (`B-SVC-*`, [§5.6](5-system.md#56-app-shell-config-secrets-observability-health-shutdown-cli-cadre-app)). Forgetting the call is a startup error naming the missing model, not a "no such table" on the first login.

Test schema creation uses the `sqlite` feature and `push_schema`. Migration history has its own `migration` feature and gate (M4).

### Transactions: `begin`, `begin_immediate` and the active-transaction guard

`Db::transaction(&mut self).await -> toasty::Result<Transaction<'_>>` borrows the handle. Toasty's rules still hold:

- `commit` and `rollback` consume the transaction, and an uncommitted transaction rolls back on drop.
- Nested transactions use **savepoints**. Releasing an inner savepoint leaves visibility dependent on the **outer** commit.
- Atomic sub-operations take `&mut Transaction<'_>` and **never reacquire a pooled connection**.

The last rule is the one that gets broken by accident: a helper three calls deep does `cadre::data::db(cx)?` out of habit, reads or writes on a second connection, and silently escapes the transaction. On SQLite it can also deadlock against the writer it is nested inside. `cadre::data::begin` makes that mistake loud.

```rust
// cadre::data
pub fn db(cx: &Cx) -> Result<toasty::Db>;                                       // owned Arc handle; fails 500 if a tx is active
pub async fn begin<'a>(cx: &'a Cx, db: &'a mut toasty::Db) -> Result<Tx<'a>>;   // deferred; borrows `db`, zero self-reference
pub async fn begin_immediate<'a>(cx: &'a Cx, db: &'a mut toasty::Db) -> Result<Tx<'a>>; // takes write lock up front (SQLite)

impl<'a> Tx<'a> {
    pub async fn commit(self) -> Result<()>;     // commits inner transaction and clears the active-tx frame mark
    pub async fn rollback(self) -> Result<()>;   // rolls back inner transaction and clears the active-tx frame mark
}
```

*`db(cx)` returns an owned `toasty::Db` (cheap `Arc` clone, `toasty-0.11.0/src/db.rs:48`) because Toasty implements `Executor` for `Db`, `Connection` and `Transaction<'_>`, not for `&Db`. `Tx<'a>` wraps `(toasty::Transaction<'a>, ActiveTxGuard<'a>)` with zero self-reference and implements `Deref`/`DerefMut<Target = toasty::Transaction<'a>>`, so `&mut tx` coerces wherever `&mut Transaction<'_>` is expected (including `proof.recheck(&mut tx)` and `enqueue_in(cx, &mut tx, …)`), while Toasty APIs taking `&mut dyn toasty::Executor` (such as `toasty::sql::query(...).exec(...)` or `Model::create().exec(...)`) take `&mut *tx`. Dropping an uncommitted `Tx<'a>` rolls back the inner transaction and clears the frame mark.*

- **Active-transaction frame guard.** `begin*` marks the request frame as "in a transaction" until `Tx<'a>` commits, rolls back or drops. While the mark is set, `cadre::data::db(cx)` and a second `begin*(cx, …)` **fail fast with a 500** that names both call sites. Nothing escapes atomicity quietly via `cx`, and nothing waits on a lock it already holds. (A `toasty::Db` cloned *before* `begin*` is outside this frame guard—see [S8](rules.md#silent-rules-s); pass `&mut tx` instead.) Savepoints are taken on the guard, not by calling `begin` again.
- **`begin_immediate`** wraps `toasty_core::driver::operation::TransactionMode::Immediate` on SQLite. The write lock is taken at `BEGIN`, so the transaction cannot fail halfway with a busy error after it has read, and an authorization `recheck` inside it reads state no other writer can change before commit. Use it for every read-then-write: `recheck`, conditional update, outbox insert. `begin` is for read-only snapshots and for writes that do not depend on a prior read. On drivers without an immediate mode the isolation strategy is qualified separately (M4).
- The job outbox follows the same rule: `cadre::jobs::enqueue_in(cx, &mut tx, job, options)`. Passing `cx` supplies the app's injected `Clock` and registered `Job` table without magical ambient state. A rollback leaves no deliverable job ([§5.4](5-system.md#54-background-jobs-transactional-outbox--scheduler)).

```rust
let mut db = cadre::data::db(cx)?;
let mut tx = cadre::data::begin_immediate(cx, &mut db).await?;
proof.recheck(&mut tx).await?;                                         // §3.5: authoritative grants, same tx
let refund_id = record_refund(&mut tx, &proof, &input).await?;          // conditional update, exactly 1 row
cadre::jobs::enqueue_in(cx, &mut tx, NotifyRefund { refund_id }, EnqueueOptions::default()).await?;
tx.commit().await?;
```

### Cursor pagination: `Paged<F>`, `PerPage` and Toasty's own `stmt::Page`

Toasty 0.11.0's generated `paginate(self, per_page: usize)` returns `toasty::stmt::Paginate<M>`. `exec(&mut dyn Executor)` then returns `Result<toasty::stmt::Page<M::Output>>`, which exposes `items`, `next_cursor`, `prev_cursor`, `has_next`, `has_prev`, `next` and `prev`. Cadre does **not** add a second generic `Page<T>`. It adds the HTTP transport around Toasty's page.

```rust
// cadre::data
pub struct Paged<F> { pub filter: F, pub cursor: Option<String> }
pub struct PerPage<const MAX: u32, const DEFAULT: u32>(/* private */);

pub fn next_cursor<B: Serialize, T>(cx: &Cx, binding: &B, page: &toasty::stmt::Page<T>) -> Result<Option<String>>;
pub fn open_cursor<B: Serialize>(cx: &Cx, binding: &B, token: &str) -> Result<toasty::stmt::Value>;
```

*`Paged`, `PerPage`, `next_cursor` and `open_cursor` are frozen names with the argument order shown.*

- **`Paged<F>`** is the query DTO for any list: the application's filter plus the opaque cursor. Its `Deserialize` is **hand-written**: it removes `cursor` from the decoded pairs and then decodes `F` from the rest. The cursor cannot leak into the filter (and so into its own binding), and the URL-encoding traps of `#[serde(flatten)]` are avoided. With `query(q)` the handler receives `Validated<Paged<OrderFilter>>` (§4.1).
- **`PerPage<MAX, DEFAULT>`** is a bounded page-size scalar for a filter field, for example `pub per_page: PerPage<100, 25>`. A missing value is `DEFAULT`, and zero or anything above `MAX` fails decoding with a 400. An unbounded `per_page` cannot be expressed.
- **The cursor is sealed and bound.** `next_cursor` seals Toasty's `next_cursor` value with `Site::cursor_key`. The `binding` covers **tenant, visibility scope, filter, sort, direction and page size**. `open_cursor` returns a **400** problem for a token that is malformed, tampered with, expired, or sealed under a different binding. A cursor from another tenant, another filter or another role's visibility is rejected, never reinterpreted, and never treated as "first page".
- **A real wire codec.** `toasty::stmt::Value` has **no Serde implementation**, so "serialize the cursor" is not available. Cadre defines a **versioned, bounded wire codec** over the `stmt::Value` shapes a cursor can contain (integers, strings, bytes, timestamps, and tuples of those for composite orderings). The version byte lets a deploy change the encoding, decoding validates arity and types against the binding's ordering, and length limits bound the token. An unsupported shape is an error at `next_cursor`, at development time, not a corrupt token later.

```rust
async fn index(cx: &Cx, org_id: OrgId, q: Validated<Paged<OrderFilter>>) -> Result<impl View> {
    let tenant = cadre::auth::authorize_tenant(cx, &org_id, ListOrders).await?;
    let q = q.into_inner();
    let binding = (*tenant.tenant(), "active-orders-v1", &q.filter, "id", "desc", u32::from(q.filter.per_page));
    let page = orders::list(&tenant, &q, &binding).await?;          // opens cursor with `binding`; visibility applied before pagination
    let next = cadre::data::next_cursor(cx, &binding, &page)?;
    Ok(views::order_list(tenant, page, next))
}
```

- **Public JSON** returns an application DTO. Cadre does not serialize Toasty internals.
- **Usage rules.** Use a **stable total ordering** on an unlimited base query, with a unique tiebreaker. Apply tenant and visibility predicates in the query, before pagination and counts.
- **Edge cases.** A short page may still have a cursor, and a full SQL page can lead to an empty next page. UIs must handle both. Backward traversal depends on the backend's capability.
- **Numbered admin pages** use limit/offset plus a separately scoped count, with its consistency documented. Running both inside one transaction is **not enough** by itself: the count and the page are one snapshot only under an isolation level that gives a consistent snapshot for the whole transaction on that driver. Each use documents its strategy, or labels the count as approximate.

### Raw SQL: `cadre::data::sql`, with `toasty::sql` as the door down

`cadre::data::sql` is a thin **placeholder renderer and tenant-ID binder** over `toasty::sql`: it rewrites `{1}`, `{2}`, … to the driver's placeholder syntax and binds `{tenant}` from an authorized proof.

```rust
// Write path: hold a write proof, recheck in the immediate tx, check affected rows, bump version, and commit.
let mut db = cadre::data::db(cx)?;
let mut tx = cadre::data::begin_immediate(cx, &mut db).await?;
proof.recheck(&mut tx).await?;
let version = i64::try_from(proof.resource().version)?;
let next_version = version.checked_add(1).ok_or_else(write_conflict)?;
let n: u64 = cadre::data::sql(
    &proof,
    "UPDATE orders SET status = {1}, version = {2} WHERE org_id = {tenant} AND id = {3} AND version = {4}",
)
.bind(OrderStatus::Archived.label())
.bind(next_version)
.bind(i64::try_from(proof.resource_id().0)?)
.bind(version)
.exec(&mut *tx).await?;
if n != 1 {
    return Err(write_conflict());
}
tx.commit().await?;
```

- **`{tenant}`** is bound from an authorized proof (`Authorized` or `TenantProof`, [§3.5](3-auth.md#35-action-proofs-and-tenantproof)), never from an unverified parameter. Statement text without `{tenant}` is rejected before execution, so the tenant parameter cannot be silently dropped—**however, the SQL semantics of the `WHERE` predicate (including joins and write predicates) remain the caller's responsibility** (Cadre does not parse SQL).
- **`{1}`, `{2}`, …** are positional and rewritten to the driver's syntax by reading `toasty::Capability::sql_placeholder` (`?1` on SQLite, `$1` on PostgreSQL). The same source text runs on both. A driver with no SQL placeholder capability returns an error.
- It is a thin, optional helper. It builds a `toasty::sql` statement and runs on the **same executor** (`Db`, `Connection` or `Transaction`) as the surrounding operation. For mutations, always pair it with a write proof (`WRITES = true`) and `proof.recheck(&mut tx).await?`.

`toasty::sql::*` stays available as the **raw door down** for global (non-tenant) statements and anything the helper does not cover. There the caller owns the tenant predicate and the placeholder dialect:

```rust
let rows: Vec<toasty::stmt::Value> = toasty::sql::query("SELECT id FROM orders WHERE org_id = ?1")   // SQLite syntax
    .bind(org_id).exec(&mut *tx).await?;
```

---

## 4.5 Zero-Docker testing (`cadre-testkit`)

### Frozen surface

```rust
// cadre::testkit
impl<T: cadre::router::Tree> TestApp<T> {
    pub async fn new(
        models: toasty::ModelSet,
        factory: impl FnOnce(toasty::Db, Arc<TestClock>) -> Result<AppServices<T::Principal>>,
    ) -> Result<Self>;
    pub fn guest(&self) -> TestClient<T::Principal>;
    pub async fn acting_as(&self, user: &T::Principal) -> Result<TestClient<T::Principal>>;
    pub fn acting_as_token(&self, token: &Secret<String>) -> TestClient<T::Principal>;
    pub fn clock(&self) -> &TestClock;
    pub async fn enqueue_in<J: cadre::jobs::Job>(
        &self,
        tx: &mut toasty::Transaction<'_>,
        job: J,
        options: cadre::jobs::EnqueueOptions,
    ) -> Result<cadre::jobs::JobId>;
}

impl<U: Principal> TestClient<U> {
    pub async fn call<O>(&self, request: TypedRequest<O>) -> Result<TestResponse<O>>;
    pub async fn send(&self, request: topcoat::router::request::Request) -> topcoat::router::response::Response;
}
```

```rust
let app = TestApp::<App>::new(toasty::models!(crate::*), |db, clock| {
    crate::services(db, clock, Profile::Test, fixtures::origin(), fixtures::site())
}).await?;
```

`TestApp` is generic over the **tree** (`App`), not the principal. The routes come from `T::router_builder()`, so a test cannot pass a different router than production serves, and there is no `routes` argument to get wrong. The factory is the **same `crate::services(...)` function `main.rs` calls** ([§5.6](5-system.md#56-app-shell-config-secrets-observability-health-shutdown-cli-cadre-app)), with `Profile::Test` and fixture keys.

### What `TestApp::new` does

1. Creates **one isolated SQLite database** per `TestApp` (in-memory by default, see below).
2. Merges the supplied models with the framework models through `with_framework_models` (§4.4), then calls `push_schema`.
3. Creates its `TestClock`, then calls the `factory` **once** with that exact `Db` and `TestClock`. The factory builds the `AppServices`, including the `AuthBackend` over that same database. Building `AppServices` before `TestApp::new` cannot work, because the backend would not see the test database or the test clock.
4. Takes **the same managed build path** as production: `cadre::app::build_from(T::router_builder()?, services)`, which is what the generated `App::build(services)` calls. Every `B-SVC-*` startup check runs. No test-only router exists.

The auth backend and the fixtures therefore share one database and one clock, so fixtures go through real persistence.

### Clients

- `acting_as(&user)` **writes a real session** through the registered `AuthBackend` into the test database, and requests carry the real cookie. Under `Profile::Test` that is the production `__Host-` cookie over `https://…test`.
- `acting_as_token(&secret)` presents a bearer token that the test issued through the same backend. Hashing and narrowing go through the same path as production.
- `call(request)` serializes the `TypedRequest<O>` (from `handle.with_body(input)` or `handle.request()`, so the body DTO must implement `Serialize`) and dispatches it through the router's real `handle`. For `acting_as` clients it **automatically attaches valid session CSRF evidence** on unsafe managed `guard session` requests (the `_csrf` field or the `X-CSRF-Token` header, per [§3.3](3-auth.md#the-csrf-contract-frozen)); for `guest()` clients calling an unsafe `guard session` leaf (such as `POST /login`), it acquires and submits the pre-auth guest CSRF cookie and field. `client.without_csrf()` returns a client that omits CSRF evidence. `TestResponse<O>` decodes declared successful JSON **fallibly**, after checking status and content-type.
- `send(raw)` attaches the client's auth cookie or bearer header (if any) **without** auto-injecting CSRF evidence, so malformed requests, missing/forged CSRF tokens, the bodyless `POST /logout` `_csrf` field, origin failures, CORS preflights, native Topcoat shard/procedure JSON POSTs and multipart uploads (built with the testkit's multipart builder, [§5.3](5-system.md#53-storage-cadre-storage)) are exercised directly against `Router::handle`. It returns `topcoat::router::response::Response` directly (not `Result`).
- **`RemoteAddr`** sets the peer address a client's requests appear to come from. Without it every test request shares one address, and an IP rate limit either never trips or trips for every test at once. Combined with a `trusted_proxies` fixture it also tests the forwarded-header path ([§5.2](5-system.md#52-rate-limiting-cadre-limit)). *The builder method that takes a `RemoteAddr` is provisional.*

```rust
#[tokio::test]
async fn refund_requires_permission() -> Result<()> {
    let app = TestApp::<App>::new(toasty::models!(crate::*), |db, clock| crate::services(db, clock, Profile::Test, fixtures::origin(), fixtures::site())).await?;
    let staff = app.acting_as(&fixtures::staff()).await?;          // real session row; CSRF auto-attached by `call`
    let req = App::org(org_id).orders().refund(order_id).with_body(RefundForm { amount_cents: 500, reason: "duplicate".into() });
    let res = staff.call(req).await?;
    assert_eq!(res.status(), 403);
    Ok(())
}
```

### `:memory:` and file-backed two-connection fixtures

| Fixture | Connections | Use it for |
|---|---|---|
| `:memory:` (default) | The Toasty SQLite driver caps the pool at **one** | Almost everything: fast and isolated. It **cannot** show contention, because a second connection does not exist. |
| File-backed (a temporary file per `TestApp`) | **Two** independent connections | Concurrency contracts: a grant revoked on connection B while connection A sits between `authorize` and `recheck`; two writers racing a `version` conditional update (exactly one changes a row); `begin_immediate` making the second writer wait instead of failing mid-transaction; two flash reads disclosing at most once. |

A revocation test on `:memory:` passes trivially, because the "concurrent" write runs before or after the transaction and never during it. The contracts in [§3.5](3-auth.md#35-action-proofs-and-tenantproof) that say "inside the transaction" are therefore proven on the file-backed fixture (M2). *The constructor that selects the file-backed fixture is provisional.*

### Clock honesty (K26)

`TestClock` advances fixture **wall and monotonic** time. It controls only the owners in the clock table:

| Controlled by `TestClock` | **Not** controlled |
|---|---|
| Cadre auth deadlines, signed-URL expiry, flash expiry, cursor expiry, scheduler instants | Native `topcoat-session` expiry and `jiff::Timestamp::now()` (system time) |
| The Cadre fake cache used for deterministic expiry | Moka native expiry (crate-private clock) |
| The built-in local Governor limiter (it is constructed over the injected clock) | Redis server TTL and distributed limiter time |
| Single-process SQLite outbox lease time | Provider signatures, object expiry, mail transport time, socket timeouts |

For deterministic `topcoat-mail` dates, supply `.date(SystemTime)`.

**The shipped `clippy.toml`.** A single direct clock read makes a test pass on the fixture clock and behave differently in production, or the reverse, and bypassing `HeadersLayer` via Topcoat's post-layer append-only `ResponseHeaders` slot could duplicate signed-response headers if an integrator serves a raw `Router` without `cadre::http::finalize_response`. Cadre ships a `clippy.toml` whose `disallowed-methods` lists `jiff::Timestamp::now`, `std::time::Instant::now`, `std::time::SystemTime::now` ("read time through `cadre::core::Clock`"), and both `topcoat::router::response::response_headers` and `topcoat::router::response::try_response_headers` ("return headers via `Response` / `IntoResponseParts` so `HeadersLayer` enforces mandatory header replacement"). Application code uses `Clock::now_utc` / `Clock::monotonic` and typed response parts. The few places that legitimately need system time carry an explicit `#[allow(clippy::disallowed_methods)]` with a comment, which makes them greppable. It is a lint, so it only helps where `cargo clippy` runs in CI.

### What these tests do not establish

They do not establish production migration correctness, distributed behavior (multi-process leases, Redis), cross-driver semantics or transport timing. Those belong to M3/M4 integration gates.

---

## 4.6 Contracts this chapter owns

| ID | Summary | Gate |
|---|---|---|
| K17 | Only validated input reaches validated handlers: bodies **and** queries, unless spelled `_raw`. Errors are collected. Invalid query → 400. | M2 |
| K18 | `#[cadre(flash)]`-allowlisted, sensitive-stripped, server-side, bounded, recipient/destination-bound flash consumed by atomic read-and-delete (at most one disclosure) | M2 |
| K19 | Staged cookie writes preserved on terminal matched responses after `CookieLayer`. Nothing after commit or on a discarded rewrite. | M0/M2 |
| K20 | Safe bodies for production 500s only, selected by `Profile`. Declared 4xx (422 field errors, `Problem`) preserved. Protocol headers preserved. One frozen `ErrorMapper`. Upstream boundaries kept. | M0/M2 |
| K26 | Clock determinism only for listed owners | M3 |

None of these has passed a gate yet.
