# 4. Forms, Validation, Data & Testing

*Cadre design · chapter 4 · [index](../README.md) · prev: [3. Auth & Permissions](3-auth.md) · next: [5. System Services](5-system.md)*

How data enters an app (forms, JSON, validation, flash), how errors render cleanly across HTML and JSON, how Cadre rounds out Toasty without hiding it, and how every feature is tested in milliseconds with no Docker.

---

## 4.1 Validation pipeline (sync + async)

Building on the two-boundary rule from [1. Why §1.3](1-why.md#13-validation-newtypes-and-the-database-boundary):

1. **Structural + value validation (`garde::Validate`):**
   - `body form(input)` and `body json(input)` in `router!` deserialize into raw fields first (preserving invalid input for form re-display), then run `garde::Validate`.
   - All field errors are collected in a single pass into `FieldErrors` (`BTreeMap<String, Vec<FieldMessage>>`), supporting nested paths (`items[0].qty`) and cross-field rules (`#[garde(matches(password))]`).
   - Explicit opt-out when a route genuinely takes raw/unvalidated input: `body form_raw(input);`, `body json_raw(input);`, or `body raw(body);`.
2. **Async / database validation (`AsyncValidate` & handler errors):**
   - `garde` is intentionally synchronous. Rules that touch the database or external state (unique email, foreign-key existence inside a tenant, coupon validity) use either:
     - an optional `impl AsyncValidate` hook (`async fn validate_async(&self, cx: &Cx, errors: &mut FieldErrors) -> Result<()>`), or
     - `FieldErrors` built directly inside the handler (`return Err(FieldErrors::one("email", "already_taken").into())`).
   - Both feed the **exact same `ValidationError` response pipeline** as `garde`.
3. **Localized validation messages:**
   - Each error carries a stable machine key (e.g. `validation.email`, `validation.length.min`) plus parameters (`{ min: 12 }`) and a default human message.
   - When Topcoat's `l10n-fluent` is active, messages resolve through the request's `Locale` automatically.

---

## 4.2 PRG flash, old input & cookie traps

In SSR apps, `POST` → invalid input → `303 See Other` → re-render form with field errors and previous values is the daily bread of web UX. Cadre handles four classic traps by construction:

1. **Sensitive fields are never flashed:**
   - Fields annotated `#[cadre(sensitive)]` **plus** a built-in safety denylist (any field name containing `password`, `passwd`, `secret`, `token`, `cvv`, `card_number`) are stripped before flashing old input.
2. **Respecting Topcoat's cookie-seal rule ([seams.md](seams.md)):**
   - Topcoat panics if cookies are mutated after a streaming response begins.
   - `FlashLayer` reads and clears the flash cookie **before** calling `next.run(cx, body)`, placing the read-only `FlashBag` (errors, old input, toasts) into `Cx`.
   - `view!` templates only *read* from `Cx` (`flash::error(cx, "email")`, `flash::old(cx, "email")`, `flash::toasts(cx)`), never touching the cookie jar during rendering.
3. **4 KB cookie size cap:**
   - Normal flash payloads (< 2.5 KB) live directly inside a signed + encrypted Topcoat `cookie_store` cookie (zero server storage required).
   - If a submission exceeds the safe cookie budget (e.g. a long Markdown article failing title validation):
     - If `cadre-cache` is configured, Cadre spills the payload to `Cache` with a 60-second TTL and puts only a 32-byte random `flash_id` in the cookie.
     - Without `cadre-cache`, Cadre keeps all error messages and trims oversized old-input values cleanly—never silently overflowing browser cookie limits.
4. **Safe invalid-form redirect target:**
   - Priority order on `ValidationError` for `format Html` form `POST`s:
     1. Explicit `on_invalid App::public().login;` declared in `router!`.
     2. Same-origin `Referer` header (verified against the request host/origin so it can never become an open redirect).
     3. Fallback `422 Unprocessable Entity` HTML response when neither is available.

### Form view ergonomics

```rust
let errors = cadre::forms::errors(cx);
let old = cadre::forms::old(cx);

view! {
    <form method=(sign_in.method()) action=(sign_in.href())>
        field(
            name: "email",
            label: "Email",
            value: old.get("email"),
            error: errors.first("email"),
        )
        field(
            name: "password",
            kind: "password",
            label: "Password",
            // never pre-filled from `old`
            error: errors.first("password"),
        )
        <button type="submit">"Sign in"</button>
    </form>
}
```

---

## 4.3 Unified error negotiation (`ErrorLayer`)

Topcoat `0.12.1`'s built-in `error_into_response` only recognizes Topcoat's own error types and turns every other `Error` into a bare `500 Internal Server Error` ([seams.md](seams.md)).

Cadre installs a pathless `ErrorLayer` that intercepts `Err(err)` from `next.run(cx, body)` and renders according to the matched route's `format` (and `Accept` header on unmatched 404/405):

- **`format Json` → RFC 9457 Problem Details (`application/problem+json`):**
  ```json
  {
    "type": "https://cadre.dev/problems/validation",
    "title": "Validation failed",
    "status": 422,
    "instance": "req_01J...",
    "errors": {
      "email": [{ "code": "email", "message": "Must be a valid email address" }]
    }
  }
  ```
- **`format Html` → Branded error views** (customizable 403/404/422/429/500 Topcoat components).
- **Production safety:** Unexpected `500` errors log the full error chain + `request_id` through `tracing`, and return **only** a generic message + `request_id` to the client—never SQL statements, stack traces, or secrets. Development mode (`AppConfig::dev_errors(true)`) renders rich diagnostic details.
- **`#[shard]` & `#[procedure]` errors:** Never redirected to HTML pages; return clean HTTP error status codes so Topcoat's client runtime handles them predictably.

---

## 4.4 Toasty data ergonomics (`cadre-data`)

Cadre never hides `toasty::Db` or `#[derive(toasty::Model)]`. It adds only the thin conventions real apps repeat on every model:

### 1. Pagination (`CursorPage<T>` and `Page<T>`)
- **Cursor pagination (preferred for feeds/large tables):** keyset seek using `limit + 1` to compute `has_next` with **zero `COUNT(*)` query**; opaque URL-safe cursor token.
- **Offset pagination (for admin tables needing page numbers):** typed `Page<T> { items, page, per_page, total, total_pages }` with clamped `per_page` max (prevents `?per_page=1000000` DoS!).
- Pairs with a small `topcoat ui` pagination component taking any closure producing a Cadre route handle (`|p| App::admin().orders().index().page(p)`).

### 2. Transactions & transactional outbox
```rust
cadre::data::transaction(cx, async |tx| {
    let order = toasty::create!(Order { ... }).exec(tx).await?;
    // Enqueued in the SAME DB transaction -> never fires if the tx rolls back!
    cadre::jobs::enqueue_in(tx, SendOrderReceipt { order_id: order.id }).await?;
    Ok(order)
}).await?;
```
*(See [5. System Services §5.4](5-system.md#54-background-jobs-transactional-outbox--scheduler) for the outbox design.)*

### 3. Small daily helpers
- **Safe `LIKE` escaping** (`contains_pattern`, `starts_with_pattern`) for literal search queries.
- **Timestamp & soft-delete conventions:** `jiff::Timestamp` helpers (`now_utc(cx)` reading the injectable `Clock` so tests are deterministic!) and opt-in `deleted_at: Option<Timestamp>` filters.
- **Seeders & Factories:** `trait Seeder` (`cargo run -- seed`) and composable `Factory` builders for dev data and tests.

---

## 4.5 Zero-Docker full-stack testing (`cadre-testkit`)

Testing should feel as fast and honest as Concord's `concord::fake`—exercising the **real** `router!`, real layers, real auth, real Toasty schema, and real HTML/JSON responses with zero sockets and zero Docker:

```rust
let app = TestApp::new(App::router())
    .with_sqlite_memory(toasty::models!(crate::*))
    .await;
```

### What `TestApp` provides out of the box
| Service | Test implementation | Assertions |
|---|---|---|
| **HTTP** | Direct `topcoat::router::Router::handle(req)` | Status, headers, cookies, redirects, HTML selector/text, typed JSON decode |
| **Database** | Isolated `sqlite::memory:` + `db.push_schema()` | Fresh DB per test, safe for parallel `cargo test` |
| **Auth** | `app.acting_as(&user)` / `app.acting_as_token(&tok)` / `app.guest()` | Creates real session/token row and attaches real cookie/header |
| **Mail** | Topcoat's `MemoryTransport` | `app.mailbox().assert_sent_to(...)`, inspect rendered HTML + subject |
| **Storage** | OpenDAL `Memory` operator | `app.storage().assert_exists(key)`, read bytes |
| **Cache & Limits** | Fresh in-memory `moka` / `governor` | Test cache invalidation and `429 Too Many Requests` cleanly |
| **Jobs** | In-memory / SQLite outbox queue | `app.jobs().assert_enqueued::<T>()`, `app.jobs().run_pending().await` |
| **Time** | Injectable `TestClock` | `app.clock().advance(Duration::from_hours(2))` — test expiry & rate limits with zero `sleep` |

And because `router!` generates typed `TypedRequest` handles:
```rust
let dto: OrderDto = app
    .acting_as_token(&token)
    .call(App::api().create_order().with_body(CreateOrder { ... }))
    .await
    .assert_status(201)
    .json();
```
Renaming a path or changing a payload struct breaks tests at **compile time**, not at runtime.
