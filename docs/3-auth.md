# 3. Authentication, Roles, Permissions & Policies

*Cadre design · chapter 3 · [index](../README.md) · prev: [2. The `router!` DSL](2-dsl.md) · next: [4. Forms, Data & Testing](4-forms-data.md)*

This chapter covers how Cadre will resolve identity, apply typed RBAC across tenants, decide record-level policy, and mint the proofs that domain mutations must consume. Everything here is **normative design**. The Cadre repository at commit `8dfd9da` contains Markdown only, with no implementation or Cargo manifest. "Must", "will" and "is rejected" describe contracts that a future implementation has to pass at the release gates (M0–M2, [§6](6-contracts.md)). They do not describe behavior that has been observed.

Target toolchain: stable Rust 1.99, Edition 2024, `topcoat = "=0.12.1"`, `toasty = "=0.11.0"`. In this chapter `Cx` is `topcoat::context::Cx`, `Result<T>` is `cadre::Result<T> = topcoat::Result<T>`, `Duration` is `std::time::Duration`, and `BoxFuture<'a, T>` is `Pin<Box<dyn Future<Output = T> + Send + 'a>>`.

---

## 3.1 Principles

1. **Fail closed everywhere.** Every page, HTTP route, shard and procedure must have an explicit or inherited `access` expression, or macro expansion fails (C1/K01). If the private admission frame is missing for the matched leaf, the request fails closed before any managed user code runs, layouts included. Guard resolution failures, policy failures and service failures **never** produce an allow.
2. **Guards are explicit.** A route's `guard` directive chooses the credential transport. Format never chooses a guard, and Cadre never falls back from one transport to another.
3. **Resolve identity once.** The active credential and principal are resolved at most once per dispatch (K16). Every later accessor reads the request frame synchronously.
4. **Route access and record policy are separate layers.** An `AccessRule` gates the leaf. `Policy::decide` judges one loaded record and returns a plain `Decision`. Only `cadre::auth::authorize` (or `authorize_in`) mints the unforgeable `Authorized<'r, R, A>` proof, and only after `decide` returned `Allow`. A mutation consumes that proof and re-checks inside its transaction.
5. **Previews are honest.** `.can(cx)` is a conservative preview of the target's access expression, tenant membership and target-guard identity. It may need an async grant lookup, it treats `SignedUrl` as unknown, it leaves CSRF, quota and body extraction to dispatch, and it propagates store failures (K07, §3.7).
6. **No raw secrets at rest** (K10). Session, bearer, reset and magic-link tokens are persisted only as SHA-256 hashes. Password hashing is bounded and kept off the async runtime (K11).

---

## 3.2 Crate surface (`cadre::auth`)

These public declarations are frozen. Private fields and bodies are omitted.

```rust
// cadre::auth
pub trait Principal: Send + Sync + 'static {
    type Id: Clone + Eq + Hash + Send + Sync + 'static;
    type TenantId: Clone + Eq + Hash + Send + Sync + 'static;
    type Role: Copy + Eq + Hash + Send + Sync + 'static;
    type Perm: Copy + Eq + Hash + Send + Sync + 'static;

    fn id(&self) -> &Self::Id;
}

pub enum Guard { None, Session, Bearer }
pub enum Target<T> { Global, Tenant(T) }

pub enum AccessRule<U: Principal> {
    Public,
    GuestOnly,
    Authenticated,
    Role(U::Role),
    Perm(U::Perm),
    RecentAuth(Duration),
    SignedUrl,
    AllOf(Vec<Self>),
    AnyOf(Vec<Self>),
}

pub struct Auth<U: Principal>(/* private */);

pub fn auth<U: Principal>(cx: &Cx) -> Result<&Auth<U>>;
pub fn user<U: Principal>(cx: &Cx) -> Result<&U>;
pub fn try_user<U: Principal>(cx: &Cx) -> Option<&U>;

impl<U: Principal> Auth<U> {
    pub fn user(&self) -> &U;
    pub fn guard(&self) -> Guard;
}
```

### The `AuthStore<U>` dispatch seam

`cadre::auth::AuthStore<U: Principal>: Send + Sync + 'static` has **exactly three** read operations used during dispatch. Each one borrows `self` and its arguments for `'a` and returns `BoxFuture<'a, Result<…>>`:

| Operation | Arguments | Yields |
|---|---|---|
| `session` | `&'a self, hash: &'a topcoat::session::TokenHash` | `Option<SessionRecord<U>>` |
| `bearer` | `&'a self, hash: &'a BearerHash` | `Option<BearerRecord<U>>` |
| `grants` | `&'a self, actor: &'a U::Id, target: &'a Target<U::TenantId>` | `Option<Grants<U>>` |

Issuance and revocation are store-specific. They must use the same authoritative persistence as these reads, so a revoked credential cannot remain readable through a separate cache. Store records keep typed IDs (`U::Id`, `U::TenantId`) through an explicit codec. Cadre never round-trips them through untyped strings. The store is supplied once, at `cadre::app::AppServices::new(store: Arc<dyn AuthStore<U>>, clock: Arc<dyn Clock>)`.

### Record shapes (provisional)

The three record types are named by the frozen seam. Their contents below are **provisional**: M2 may rename fields, but it may not drop a fact that a rule in this chapter depends on.

```rust
// cadre::auth — provisional shapes
pub struct SessionRecord<U: Principal> {
    pub principal: U,                        // the resolved actor
    pub expires_at: jiff::Timestamp,         // expired when Clock::now_utc() >= expires_at
    pub reauth_at: Option<jiff::Timestamp>,  // last recorded reauthentication (RecentAuth)
    pub csrf_secret: Secret<[u8; 32]>,       // session-bound CSRF key (§3.3)
}

pub struct BearerRecord<U: Principal> {
    pub principal: U,
    pub scopes: HashSet<U::Perm>,                       // K13 token scopes
    pub tenant_restriction: Option<HashSet<U::TenantId>>, // None = unrestricted
    pub expires_at: Option<jiff::Timestamp>,
}

pub struct Grants<U: Principal> {
    pub member: bool,                        // membership in the requested target
    pub roles: HashSet<U::Role>,
    pub perms: HashSet<U::Perm>,
    pub loaded_at: jiff::Timestamp,          // K13 staleness: deny when now >= loaded_at + max_grant_age
}
```

`max_grant_age` is a configured freshness bound for any `Grants` the store serves from a cache or replica. A store that reads the authoritative rows on every call reports `loaded_at = now`. Grants older than the bound count as **missing**, which means deny (K13).

### Session lifecycle (provisional names)

Issuance, rotation and revocation go through managed helpers that use the store's write side and the protocol in §3.10. The names are **provisional**. The behavior is the contract.

| Helper | Effect |
|---|---|
| `cadre::auth::session::start_for(cx, &user) -> Result<()>` | Issues a fresh session (fallible randomness, hashed at rest), revokes any pre-login session or guest identity in the same transaction, and stages the cookie (K19). Used after a successful login. |
| `cadre::auth::session::rotate_for(cx) -> Result<()>` | Rotates the current session on privilege change: commits the replacement and the old-hash revocation together, then stages the new cookie. |
| `cadre::auth::session::stop_for(cx) -> Result<()>` | Revokes the current session row and stages cookie removal (logout). |
| `cadre::auth::session::mark_reauthenticated(cx) -> Result<()>` | Records `reauth_at = Clock::now_utc()` after a password re-prompt and rotates, so `RecentAuth(d)` can pass. |

The write side is a store-specific `CredentialIssuer<U>` registered next to the `AuthStore<U>`. It must write to the same authoritative persistence that `session`/`bearer`/`grants` read. `TestApp` uses the same issuer to create fixture credentials ([§4.5](4-forms-data.md#45-zero-docker-testing-cadre-testkit)).

### Signing and flash keys (provisional wiring)

Keys are services on `AppServices`, typed `Secret<…>` and never logged:

```rust
// provisional builder names
let services = cadre::app::AppServices::new(store, clock)
    .with_signing(SigningKeys::new([(kid, Secret::new(key_bytes))]), origin, audience)  // K27; first kid signs, all verify
    .with_flash_key(Secret::new(flash_aead_key))                                       // K18 cookie sealing
    .with(OrderPolicy);
```

A missing signing or flash key is a **startup error** when any leaf uses `SignedUrl`, `RouteHandle::signed`, or an HTML `body form(...)` with flash. It is never a silent unsigned or unsealed mode. The CSRF token is derived from the session's `csrf_secret` and needs no separate key.

---

## 3.3 Guards: explicit transport, no implicit switching

| `guard` | Credential source | Supplies | CSRF stance |
|---|---|---|---|
| `none` | Nothing. This is the implicit root default. | Guest only | n/a |
| `session` | Topcoat session cookie, looked up via `AuthStore::session` | Roles **and** permissions for the target | Unsafe cookie-authenticated operations need an **explicit CSRF check** (see below) |
| `bearer` | `Authorization: Bearer …`, looked up via `AuthStore::bearer` | **Permissions only**, narrowed per K13 | Not a cookie credential; no ambient-authority CSRF |

The rules (C2 inheritance table, [§2](2-dsl.md)):

- `guard` defaults to an implicit `none` at the root and is otherwise inherited. The first explicit declaration sets it. `override guard …` replaces an explicit inherited guard and keeps the inherited access expression.
- **Format never selects a guard.** A `format Json` leaf under `guard session` still authenticates by session. An API that should accept tokens declares `guard bearer`. There is no "JSON means bearer" heuristic and no "try the cookie, then the header" fallback.
- If a credential is presented to the selected guard and is invalid, expired or revoked, **authentication fails**. Cadre does not retry with another transport. A credential for a different transport is ignored. For example, a cookie sent to a `guard bearer` leaf counts as "absent".
- Startup rejects identity-dependent rules (`Authenticated`, `Role`, `Perm`, `RecentAuth`, and `GuestOnly`, which needs a guard able to establish guest status) under an effective `Guard::None`.
- Startup **also** rejects every **tenant-bound** leaf whose effective guard is `Guard::None`, **independently of its access expression**. Tenant membership needs an identity (§3.5), so `override access AccessRule::Public; override guard none;` beneath an explicitly guarded `tenant` scope is a startup error, not a public tenant page. M1 includes exactly that case.

**CSRF honesty.** Topcoat's origin check runs first, before any layer ([§4.3](4-forms-data.md#43-error-boundaries-errorlayer-vs-pre-layer-originpolicy)). The default `OriginPolicy` can still allow an unsafe request that lacks origin evidence. Cadre therefore does not claim that "OriginPolicy protects sessions". Every unsafe method on a `guard session` leaf needs an explicit CSRF check as part of managed admission. That check is a **dispatch check**, not a `.can(cx)` conjunct (§3.7).

### The CSRF contract (frozen)

| Aspect | Contract |
|---|---|
| Managed HTTP unsafe leaves | Every unsafe method (POST, PUT, PATCH, DELETE) on a managed HTTP leaf whose effective guard is `session` requires a session-bound (or pre-auth guest) CSRF token. Safe methods and `guard bearer` leaves are not checked. |
| Authenticated session token | Derived from the authenticated session's server-side secret (`SessionRecord::csrf_secret`). Not a double-submit cookie, so it is invalid under any other session. Rotation (`start_for`, `rotate_for`) changes it. |
| Pre-authentication guest token (`GuestOnly` / guest forms) | When `csrf_field(cx)?` runs on a `guard session` page with no authenticated session (for example `GET /login`), Cadre stages a signed pre-auth guest CSRF cookie named `__Host-cadre_guest_csrf` with explicit `__Host-` attributes (`Secure`, `HttpOnly`, `SameSite=Lax`, `Path=/`, and **no `Domain`**; requires HTTPS in browsers and `https://…` origin in fixtures) bound to a fresh random secret. It **preserves guest status** (never elevates `GuestOnly` to `Authenticated`), satisfies `AuthLayer`'s CSRF check on `POST /login`, and is revoked/replaced when `session::start_for` promotes the browser to a real session. |
| Topcoat native endpoints (`#[shard]` / `#[procedure]`) | Topcoat `0.12.1`'s browser runtime (`procedure.ts`, `shard.ts`, `socket.rs`) posts JSON with `Content-Type: application/json` (plus `X-Topcoat-Identity` on shards) and does **not** send `_csrf` or `X-CSRF-Token` (and WebSocket run frames exclude `X-CSRF-Token`). Therefore native leaves under `guard session` **do not** require `_csrf`/`X-CSRF-Token`; instead `AuthLayer` enforces **two independent checks** after Topcoat's pre-layer `OriginPolicy`: (1) **exact canonical `Origin` verification** requiring a non-empty `Origin` header matching the configured canonical `public_origin` (exact scheme + host + port — `Sec-Fetch-Site: same-origin` alone carries no scheme, host or port and is **never** accepted as a fallback when `Origin` is absent), rejecting absent, wrong-scheme, wrong-port or foreign `Origin` even when Topcoat's default `OriginPolicy` lets the request through; and (2) **strict `Content-Type: application/json`** (CORS-preflighted, rejecting `text/plain`, `application/x-www-form-urlencoded`, or missing media type) alongside `SameSite=Lax` session cookies. Sensitive mutations that require an explicit session-bound CSRF token belong on a managed HTTP leaf. |
| Verifier | `AuthLayer`, after credential resolution and **before** `LimitLayer`, scope layers and the handler. A missing or invalid CSRF token (or missing/non-canonical `Origin` or non-JSON media type on a native POST) is a **403** in the leaf's effective format. It never becomes an allow or a guest. |
| `body form(...)` / `form_raw(...)` (URL-encoded) | Token accepted from the `_csrf` field **or** the `X-CSRF-Token` header. Cadre removes the reserved `_csrf` field before DTO decoding. |
| `body json(...)` / `json_raw(...)` (managed HTTP leaves) | `X-CSRF-Token` header. |
| `body multipart(...)` / `raw(...)` | `X-CSRF-Token` header is **required**. A `_csrf` field inside the body is not consulted, so the streaming body is never buffered or pre-read for admission. |
| View helper | `cadre::forms::csrf_field(cx)?` (frozen) renders `<input type="hidden" name="_csrf" value="…">` using the authenticated session's secret when signed in, or staging/reusing the pre-auth guest CSRF cookie on a `guard session` guest page (before response streaming begins, K19). Calling it outside `guard session` or after streaming commits returns `Err`. |
| Tests | `TestClient::call` automatically attaches valid CSRF evidence for `acting_as` clients and acquires/submits pre-auth guest CSRF for `guest()` clients calling unsafe `guard session` leaves (such as `POST /login`). `.without_csrf()` returns a client that omits CSRF evidence. Raw `TestClient::send` attaches the client's auth cookie/header *without* auto-CSRF so missing/forged tokens and native JSON browser requests are tested directly ([§4.5](4-forms-data.md#45-zero-docker-testing-cadre-testkit)). |

---

## 3.4 Fail-closed accessors

`Auth<U>` lives in a private request frame and is only ever handed out by reference. `auth` and `user` are synchronous because the guard has already resolved before user code runs.

| Situation | `auth::<U>(cx)` / `auth::user::<U>(cx)` | `auth::try_user::<U>(cx)` |
|---|---|---|
| Guard resolved a principal | `Ok(&Auth<U>)` / `Ok(&U)` | `Some(&U)` |
| No credential on an identity-required route | `Err` (**unauthenticated**: renders 401 or the HTML login redirect) | `None` |
| Request frame missing or holding a different `U` | `Err` (**configuration error**, renders **500**, never a guest) | `None` |
| Resolver/store failure | Propagated `Err` (renders **500** with a K20 safe body) | `None` |

`try_user` is the **lossy display accessor**, for something like a "Sign in" vs avatar header in a layout. It must never gate data access. Code that makes an access decision uses `user(cx)?` or a policy proof.

```rust
async fn dashboard(cx: &Cx) -> Result<impl View> {
    let me = cadre::auth::user::<User>(cx)?;   // fails closed: 401/login redirect if unauthenticated, 500 on store/config error
    Ok(view! { <h1>"Hello " (me.display_name())</h1> })
}
```

---

## 3.5 Typed RBAC, tenants and bearer narrowing

### The closed rule set

Rules are values of `AccessRule<U>`. Write `AccessRule::Perm(Perm::BillingRefund)` and `AccessRule::Role(Role::Admin)`. Importing the variants can shorten the outer constructor. Day 1 has a **closed** rule set. Decisions specific to an application's records belong to `Policy<R>` (§3.6) and are not added as custom rule variants.

| Rule | Meaning |
|---|---|
| `Public` | Explicitly admits a guest. A credential, if present, is still resolved by the selected guard. |
| `GuestOnly` | Admits only a request established as guest. It needs a guard that can establish guest status. |
| `Authenticated` | The guard resolved a principal. |
| `Role(r)` | Session principal holds `r` for the effective target. Bearer credentials never carry roles. |
| `Perm(p)` | Effective permission `p` for the target (session grants, or the bearer intersection below). |
| `RecentAuth(d)` | A **session** with recorded reauthentication not older than `d`. Measured with `Clock::now_utc`, and expired when `now >= reauth_at + d`. |
| `SignedUrl` | The request carries a valid K27 signature. This is request-only evidence. |
| `AllOf(v)` / `AnyOf(v)` | Conjunction / disjunction. **Empty lists are rejected** when the tree is materialized at startup. |

`access` inherits by conjunction. A child's ordinary `access` is ANDed with the parent's expression, and `override access …` replaces the inherited expression.

### Multi-tenancy

```text
scope org(org_id: OrgId) {
    path "/orgs/{org_id}";
    tenant org_id;
    ...
}
```

`tenant` may appear only on a scope that has a required local capture of type `U::TenantId`, and it cannot be rebound. Leaves under it evaluate grants against `Target::Tenant(org_id)`. Everything else uses `Target::Global`.

**The tenant boundary is independent of `access`.** Binding a tenant requires authenticated membership in the target no matter what the replaceable access expression says. `override access Public` inside `org(...)` **cannot** remove that membership requirement. Missing membership is reported as **hidden (404)**, so a caller cannot probe which tenants exist.

### Bearer narrowing (K13)

A bearer's effective permission set is the **intersection** of three sets:

```text
effective = grants(actor, target).perms  ∩  token.scopes  ∩  (token.tenant_restriction admits target ? ALL : ∅)
```

Missing grants, grants stale beyond the declared freshness boundary, or a failed authority check all produce **deny**. A token can narrow its actor's authority but never widen it. Revoking a grant takes effect at the next fresh resolution. Security-sensitive writes re-check authoritative state transactionally (§3.6), so they do not rely on a frame resolved earlier.

### Failure rendering

The *effective format of the matched leaf* decides how a failure renders. The guard does not.

| Outcome | Status | Notes |
|---|---|---|
| Unauthenticated | 401 | Challenge headers are preserved. HTML session leaves may redirect to login with a K14-validated local return target. |
| Authenticated but rule denies | 403 | |
| Missing or invalid CSRF token on an unsafe `guard session` request | 403 | Checked by `AuthLayer` (§3.3) |
| Tenant membership missing / cross-tenant record | 404 | Hidden |
| `Policy` returns `Decision::Hide` | 404 | |
| Quota rejected | 429 | `Retry-After` in ceiling seconds ([§5.2](5-system.md#52-rate-limiting-cadre-limit)) |
| Store/resolver failure | 500 | K20 safe body. **Never** an allow. |

---

## 3.6 Resource policies and capability proofs

### Frozen declarations

```rust
// cadre::auth
pub enum Decision { Allow, Deny, Hide }

pub trait Resource: Send + Sync + 'static {
    type Id: Clone + Eq + Send + Sync + 'static;
    type TenantId: Clone + Eq + Send + Sync + 'static;

    fn id(&self) -> &Self::Id;
    fn tenant_id(&self) -> Option<&Self::TenantId>;
}

pub trait Action<R: Resource>: Copy + Send + Sync + 'static {
    type Actor: Principal<TenantId = R::TenantId>;
    type Policy: Policy<R, Actor = Self::Actor, Action = Self>;
    const PERMISSION: <Self::Actor as Principal>::Perm;
}

pub trait Policy<R: Resource>: Send + Sync + 'static {
    type Actor: Principal<TenantId = R::TenantId>;
    type Action: Action<R, Actor = Self::Actor>;

    fn decide(
        &self,
        actor: &Self::Actor,
        action: Self::Action,
        resource: &R,
    ) -> Decision;
}

pub struct Authorized<'r, R: Resource, A: Action<R>>(/* private */);

pub async fn authorize<'r, R: Resource, A: Action<R>>(
    cx: &'r Cx, action: A, resource: &'r R,
) -> Result<Authorized<'r, R, A>>;

pub async fn authorize_in<'r, R: Resource, A: Action<R>>(
    cx: &'r Cx, tenant: &R::TenantId, action: A, resource: &'r R,
) -> Result<Authorized<'r, R, A>>;

pub async fn reauthorize<'r, R: Resource, A: Action<R>>(
    cx: &'r Cx, action: A, resource: &'r R,
) -> Result<Authorized<'r, R, A>>;

pub async fn reauthorize_in<'r, R: Resource, A: Action<R>>(
    cx: &'r Cx, tenant: &R::TenantId, action: A, resource: &'r R,
) -> Result<Authorized<'r, R, A>>;

pub async fn can<R: Resource, A: Action<R>>(
    cx: &Cx, action: A, resource: &R,
) -> Result<bool>;

impl<'r, R: Resource, A: Action<R>> Authorized<'r, R, A> {
    pub fn resource(&self) -> &'r R;
    pub fn actor_id(&self) -> &<A::Actor as Principal>::Id;
    pub fn resource_id(&self) -> &R::Id;
    pub fn tenant_id(&self) -> Option<&R::TenantId>;
}
```

### ZST action markers

Each action is its own zero-sized marker type. The type fixes the actor, the required permission and the **trusted** policy, so a call site cannot pick a policy.

```rust
#[derive(Clone, Copy)]
pub struct Refund;

impl Action<Order> for Refund {
    type Actor = User;
    type Policy = OrderPolicy;
    const PERMISSION: Perm = Perm::BillingRefund;
}

pub struct OrderPolicy;

impl Policy<Order> for OrderPolicy {
    type Actor = User;
    type Action = Refund;

    fn decide(&self, actor: &User, _: Refund, order: &Order) -> Decision {
        if order.is_refundable() { Decision::Allow } else { Decision::Deny }
    }
}
```

*Illustrative application code. Registration as a service (for example `AppServices::with(OrderPolicy)`) is how `authorize` will retrieve the configured policy. Context lookup is by concrete type at runtime, so a missing policy is a startup or request error and never an allow.*

### What `authorize` does

1. Retrieve `A::Policy` from the configured services.
2. Resolve the actor from the request frame (K16, at most once).
3. Check **target membership** and **record tenancy**: `resource.tenant_id()` must match the request target. A cross-tenant record is **hidden**.
4. Check the effective permission `A::PERMISSION` (bearer-narrowed per K13).
5. Call `decide`, which returns a `Decision`, and map it. On `Allow`, `authorize` mints the proof. `Deny` maps to **403** and `Hide` to **404**.

### Explicit tenant: `authorize_in`

Native shards and procedures sit under `Target::Global` (C7), and so do job runs. There `authorize` would compare a tenant-owned record against a global target and hide it. `authorize_in(cx, &tenant, action, &resource)` is the explicit path for that case:

1. It evaluates the actor's membership and grants against `Target::Tenant(tenant)`, memoized per actor/target in the request frame exactly like a cross-tenant preview (K16). Missing membership is **hidden (404)**.
2. It requires `resource.tenant_id() == Some(tenant)`. A mismatch is **hidden**.
3. It then runs steps 4–5 above against that target.

The `tenant` argument is caller-supplied, so it grants nothing by itself: the actor still needs real membership and permission there. On a tenant-bound leaf, use plain `authorize`. The request target already is the tenant.

### Fresh decisions: `reauthorize` / `reauthorize_in`

`authorize` deliberately reuses the request frame (K16). A long-lived `live!` stream runs inside **one** dispatch, so the frame resolved when the stream opened would keep serving stale credentials and grants. `reauthorize` and `reauthorize_in` are the **un-memoized** variants. On every call they:

- re-read the credential through `AuthStore::session` or `AuthStore::bearer` (using the hash captured at stream open) and re-check expiry against a fresh `Clock::now_utc()`;
- re-read `AuthStore::grants` for the target;
- then run the same membership, tenancy, permission and `decide` steps over the record the caller just reloaded.

They neither read nor update the request frame's memoized state. A revoked or expired credential is an `Err` (unauthenticated), and the stream terminates on it (§3.9). Use them only for later emissions of a long-lived stream. Ordinary handlers keep `authorize`.

Policies are **synchronous over facts that are already loaded**. Any fallible loading (the order, its line items, the actor's grants) happens before `decide`, so `decide` itself performs no I/O and cannot fail open.

`auth::can` uses the **same decision path**. It maps either denial to `Ok(false)` and **propagates** infrastructure errors.

### The proof (K15)

Only `cadre-auth` mints `Auth<U>` or `Authorized<'r, R, A>`. The proof:

- holds the `&'r R` borrow and captures the actor, tenant and record IDs at authorization time;
- is **not publicly constructible and not `Clone`**;
- is specific to its action: an `Authorized<'_, Order, Cancel>` cannot be passed where `Authorized<'_, Order, Refund>` is required. That wrong-action call is a compile error, and M2 checks it.

### Mutations consume the proof and re-check in the transaction

```rust
async fn issue_refund(proof: Authorized<'_, Order, Refund>, input: Validated<RefundForm>) -> Result<RefundId>;
```

This is the frozen mutation signature. It takes the request authority and the target **from the proof**, using an internal request-bound service handle or a service receiver. It accepts **no second record, no target ID and no caller-selected policy**, which rules out record substitution. Inside the write:

1. Reload authoritative data using the IDs captured in the proof.
2. Re-check mutable grants and refund eligibility under the transaction's consistency strategy.
3. Conditionally update on the expected state/version. **Exactly one changed row** is required. Zero rows means the world changed since authorization, and the write fails.

This closes the time-of-check/time-of-use interval between a UI check (or an earlier `authorize`) and the write. Only Toasty's record-not-found case becomes 404. Every other database error is a 500.

```rust
// handler, illustrative
async fn refund(cx: &Cx, org_id: OrgId, order_id: OrderId, input: Validated<RefundForm>) -> Result<impl AsyncIntoResponse + Send> {
    let order = orders::load(cx, org_id, order_id).await?;             // scoped by (org_id, order_id); Toasty not-found -> 404
    let proof = cadre::auth::authorize(cx, Refund, &order).await?;     // 403 / 404 / proof
    billing(cx)?.issue_refund(proof, input).await?;                    // transactional re-check
    Ok(topcoat::router::error::see_other(App::org(org_id).orders().show(order_id).resolve(cx)?))
}
```

The load filters by **both** the tenant and the record ID, so a record from another tenant is never read into memory before the tenant check. `authorize` still re-checks tenancy (step 3). `orders::load` and `billing` are application helpers.

---

## 3.7 Target-aware `.can(cx)`: zero-query vs async honesty

`cadre::router::RouteHandle` declares `fn can(&self, cx: &Cx) -> impl Future<Output = Result<bool>> + Send`. It evaluates exactly three things for the **target leaf** (K07):

1. the target leaf's registered **access expression**;
2. **target membership** for the target's tenant, when the target is tenant-bound;
3. **identity evidence valid for the target leaf's selected guard**.

 The current page's rule is not used. Because the handle owns its target (`App::org(org_id).orders().refund(order_id)`), a control in org A's layout that links into org B is evaluated against org B's grants.

**Why it is async.** The current request frame already holds the principal and the grants for the *current* target. If the handle's target and guard match, the preview finishes without a query. A **different** target may need one more `AuthStore::grants` lookup per distinct actor/target (K16). Repeated same-target previews in one request reuse the frame. Cadre does not promise "zero DB queries" in general. It promises *at most one extra lookup per distinct target*, and failures propagate instead of turning into `false` or `true`.

**Cross-guard identity is unknown.** If the current request resolved its principal through a different guard than the target's (for example a `guard bearer` page previewing a `guard session` form), that principal is **not** evidence for the target guard. Identity-dependent rules at the target evaluate as unknown, and Cadre never reuses the other guard's credential as proof.

**Three-valued evaluation.** `SignedUrl` is the one rule that depends on request-only evidence, and it is **unknown** in a preview. The preview evaluates the rule tree three-valued, and only a *definitely allowed* result yields `true`:

| Rule at target | Preview |
|---|---|
| `Perm(p)` held | `true` |
| `SignedUrl` | `false` (unknown) |
| `AnyOf([SignedUrl, Perm(p)])`, `p` held | `true` |
| `AllOf([Perm(p), SignedUrl])` | `false` (unknown) |
| Store failure | `Err(..)` |

**Dispatch checks are not preview conjuncts.** CSRF (§3.3), `RateLimit` quota and body extraction/validation are **independent dispatch checks**. They are not part of the access expression, so they do not make a preview unknown. A refund button for an eligible session admin previews `true`, and the real submission still has to carry CSRF evidence, pass the quota and decode a valid body. M2 tests both halves: the eligible admin sees the control, and a submission without CSRF evidence is rejected.

**Dispatch decides independently.** A `true` preview is not admission. On the real request, dispatch independently verifies the actual evidence, CSRF, quota, input and resource policy.

**Record-dependent controls need both checks.** A "Refund" button whose visibility depends on the record's eligibility checks the route and the policy:

```rust
let h = App::org(org_id).orders().refund(order.id);
let show = h.can(cx).await? && cadre::auth::can(cx, Refund, &order).await?;
```

Opaque native markers (shards, procedures) keep their own calling convention. A route handle can preview their access without building a native POST body.

---

## 3.8 Shards and procedures: dual-path authorization (K06)

A Topcoat shard has **two entry paths**:

1. **Inline render.** The component calls the handler in the *enclosing page's* `Cx`. The shard's POST wrapper, and with it any admission attached to the wrapper, **never runs**.
2. **Re-render POST.** This is an independent dispatch to a baked-in URL under `/_topcoat/runtime/shards/` (procedures: `/_topcoat/runtime/procedures/`). The default suffix is a 16-hex-digit hash of source file, line, column and identifier. Use a declared static path when the URL must stay stable across releases.

Cadre's obligations:

- The POST path keeps its baked URL, method, ID and native context while enforcing the effective managed admission and scoped layers. `ScopedRoute` prefixes only virtual groups. Static public scope prefixes are **not** prepended to the baked URL.
- Native leaves may not sit under parameterized or tenant-bound scopes, and they reject wire/path overrides and layouts (C7). Startup verifies that the marker is POST-only and keeps its ID.
- **Sensitive shared reads and writes authorize inside the service, on both paths.** Route admission only covers path 2, so a service like `orders.refund_panel(cx, …)` calls the check itself, and the inline render goes through the same check.
- **Pick the target explicitly.** On path 1 the enclosing page may be tenant-bound, so plain `authorize` works there. On path 2 the request target is `Target::Global`, so a tenant record must go through `authorize_in(cx, &org_id, action, &record)` (§3.6). A service shared by both paths calls `authorize_in` with the tenant it was given, so both paths make the same decision. Native admission itself stays `access AccessRule::Authenticated;`, and the tenant permission plus the per-record policy run inside `authorize_in`.

---

## 3.9 Live-render revocation

Topcoat's `live!` regions stream updates over the HTTP response or a WebSocket ([§5.5](5-system.md#55-events-and-the-topcoat-live-bridge-cadre-events)). Admission was decided when the stream opened, but a region can keep running long after that. The contract:

- A running sensitive subscription must **reauthorize before each disclosure**, or **terminate** when its session expires or its credential or grant is revoked.
- Authorize with `authorize` (or `authorize_in`) **before the first emission**. Before **each later emission**, reload the record and call the un-memoized `reauthorize` (or `reauthorize_in`), which re-reads the credential, grants and `Clock::now_utc()` (§3.6). Plain `authorize` inside the same stream would reuse the frame from when the stream opened, so it is not enough there. An `Err` from `reauthorize` ends the subscription.
- Rewrites and later socket dispatches get a fresh private frame (K16, §3.11).
- **WebSocket handshake timing.** Topcoat's `RuntimeLayer` sits outside `AuthLayer` and `LimitLayer` ([§4.3](4-forms-data.md#43-error-boundaries-errorlayer-vs-pre-layer-originpolicy)) and upgrades the runtime WebSocket before those layers run on the handshake request. The handshake itself is therefore **not** an admitted request. Each render request carried over the socket is dispatched through the managed stack, including `AuthLayer` and `LimitLayer`, and the region's own `authorize`/`reauthorize` calls are what protect each disclosure.
- A committed stream cannot gain a new HTTP status, redirect header or cookie. Revocation therefore shows up as termination or a replacement emission (for example "session ended"), never as a late 401.

---

## 3.10 Sessions, secrets and clock honesty

### Token hygiene (K10–K12)

- Persist only **SHA-256 hashes** of high-entropy session, bearer, reset and magic-link tokens. Passwords use a password hash (Argon2id).
- Redact secrets from `Debug`/`Display`, from URLs in logs and traces, and from flash and job diagnostics. Single-use tokens are redeemed **transactionally**.
- Argon2id hashing, verification and rehashing go through **bounded admission** plus `tokio::task::spawn_blocking`. When admission saturates it fails predictably and does not queue without limit.
- A login for an unknown account runs a **dummy verification** with comparable configured cost and returns the same public failure as a wrong password. This guarantees comparable *work and response shape*. End-to-end timing equality has **not** been proved.
- Login and form redirects use a parsed, validated, same-application local target (K14). Cadre rejects external authorities, scheme-relative paths, backslashes, control characters and ambiguous encodings. A Referer is validated before any local path is derived from it. Invalid targets fall back to a typed route.

### Session rotation: two persistence boundaries

Native `topcoat::session::rotate(cx)` reads the old token, generates a new one, writes it to the token store, updates request state and returns the revoked hash plus the replacement session. **The application must revoke the old row.** The native path leaves it in place.

Cadre's managed protocol (on login, privilege change and `RecentAuth` reauthentication):

1. Generate with fallible randomness and build `Token::new` / `Token::hash`.
2. **Commit the replacement and the revocation of the old hash together** in one transaction.
3. Stage the new cookie while the jar is still writable (K19).

Database commit and browser receipt **cannot be atomic**. If cookie delivery fails after the commit (the connection drops, or a stream was already committed), the old token is already revoked and the user may have to log in again. Cadre chooses this behavior on purpose: a forced re-login fails closed, while keeping both tokens valid would not.

### Clock ownership

| Owner | Rule |
|---|---|
| `cadre-auth`, signed URLs, flash | Inject UTC wall time (`Clock::now_utc`) for stored deadlines. Use `Clock::monotonic` for process-local intervals. Expiry is `now >= expires_at`. |
| Native `topcoat-session` expiry, `jiff::Timestamp::now()` | Read **system time**. Cadre compares its *own* persisted deadlines through `Clock`, and `TestClock` does **not** control native expiry. |

### Signed URLs (K27)

`SignedUrl` verifies a full HMAC-SHA256 tag in constant time. The tag covers a versioned, length-framed encoding of: audience, stable leaf name, actual method, canonical concrete path and application query, key ID, and expiry. Verification requires unique decoded query names, deterministic order and encoding, exactly one each of `kid`/`exp`/`sig`, a valid key ID, a bounded positive TTL, checked arithmetic, and `now < exp` in Unix seconds. Reserved fields are removed before DTO decoding, and noncanonical paths or encodings are rejected. A GET signature does not cover HEAD. **Replay is possible until expiry.** One-use operations need transactional redemption. Day-1 signing is limited to **safe read links**. Sensitive state changes require a separately authorized submission. `RouteHandle::signed(cx, ttl)` fails on an unsupported leaf.

---

## 3.11 Request memoization (K16)

- At most **one** credential and principal resolution per dispatch, stored in the private request frame.
- Same-target previews and accessors reuse that frame.
- Cross-tenant previews may cost one more `grants` lookup per distinct actor/target, memoized for the request.
- Rewrites and later socket dispatches are **fresh** decisions. Cadre's **private admission and memoization frame** is created fresh for each dispatch, and no resolved principal, grant set or admission result carries over.
- Topcoat itself does carry some transport and request inputs across, and Cadre does not hide that. A rewrite keeps the caller-supplied and rewrite values, the original request parts and the client IP. A run over a runtime socket inherits the inputs the handshake permits (the handshake's request parts, including its cookies). The fresh frame re-resolves the credential from those inputs, so a credential revoked since the handshake fails resolution.

---

## 3.12 Contracts this chapter owns

| ID | Summary | Gate |
|---|---|---|
| K01 | Explicit or inherited access on every leaf. A missing admission frame fails closed before user code. | M1/M2 |
| K06 | Native POST keeps baked identity. Shard operations authorize on both paths. | M0/M2 |
| K07 | Target-aware, three-valued `.can(cx)` over access expression, target membership and target-guard identity. Cross-guard identity is unknown. CSRF, quota and body are dispatch checks. Failures propagate. | M2 |
| K10–K14 | Token hashing, Argon2id admission, dummy verification, bearer intersection, local redirects | M2 |
| K15 | Only `cadre-auth` mints proofs. Mutations consume an action-specific proof. | M2 (incl. wrong-action compile failure, record/tenant substitution) |
| K16 | One resolution per dispatch | M2 |
| K27 | Signed-URL canonical HMAC | M1 (canonical signing vectors) |

None of these has passed a gate yet. They are acceptance conditions, not observations.
