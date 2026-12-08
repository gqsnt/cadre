# 3. Authentication, Roles, Permissions & Action Proofs

*Cadre design · chapter 3 · [index](../README.md) · prev: [2. The `router!` DSL](2-dsl.md) · next: [4. Forms, Data & Testing](4-forms-data.md)*

This chapter covers how Cadre will resolve identity, apply typed RBAC across tenants, decide record-level actions, and mint the three proofs that reads, creates and mutations must consume. Everything here is **normative design**. The Cadre repository contains Markdown only, with no implementation or Cargo manifest. "Must", "will" and "is rejected" describe contracts that a future implementation has to pass at the release gates (M0–M2, [§6](6-contracts.md)). They do not describe behavior that has been observed.

Target toolchain: stable Rust 1.99, Edition 2024, `topcoat = "=0.12.1"`, `toasty = "=0.11.0"`. In this chapter `Cx` is `topcoat::context::Cx`, `Result<T>` is `cadre::Result<T> = topcoat::Result<T>`, `Duration` is `std::time::Duration`, `jiff` is the `cadre::core::jiff` re-export (0.2 line), and `BoxFuture<'a, T>` is `Pin<Box<dyn Future<Output = T> + Send + 'a>>`.

**The whole chapter in one screen.**

| You want to… | You write | You get |
|---|---|---|
| Gate a leaf | `access rule::perm(Perm::OrdersRead) & rule::recent_auth(FIVE_MIN);` | Admission before any user code |
| Read the signed-in actor | `App::user(cx)?` | `&Actor`, or 401 / login redirect |
| Mutate one record | `authorize(cx, RefundOrder, &order).await?` | `Authorized<'_, Order, RefundOrder>` |
| Render one record | `authorize_owned(cx, ViewOrder, order).await?` | `Granted<Order, ViewOrder>` (owns the record) |
| List, search or create in a tenant | `authorize_tenant(cx, &org_id, ListOrders).await?` | `TenantProof<'_, ListOrders>` |
| Re-check inside the write | `proof.recheck(&mut tx).await?` | Authoritative grants read in the same transaction |
| Re-check on a long-lived stream | `authorize(...).fresh().await?` | Un-memoized credential, grants and clock |

---

## 3.1 Principles

1. **Fail closed everywhere.** Every page, HTTP route, shard and procedure must have an explicit or inherited `access` expression, or macro expansion fails (C1/K01). If the private admission frame is missing for the matched leaf, the request fails closed before any managed user code runs, layouts included. Guard resolution failures, action-decision failures and service failures **never** produce an allow.
2. **Guards are explicit.** A route's `guard` directive chooses the credential transport. Format never chooses a guard, and Cadre never falls back from one transport to another.
3. **Resolve identity once.** The active credential and principal are resolved at most once per dispatch (K16). Every later accessor reads the request frame synchronously.
4. **Route access and record decisions are separate layers.** An access rule gates the leaf. `Action::decide` judges one loaded record and returns a plain `Decision`. There is **no `Policy` trait** and nothing to register: the action type carries its permission and its decision. Only `cadre-auth` mints the three proofs (`Authorized`, `Granted`, `TenantProof`, K15), and only after every check passed. A mutation consumes its proof and calls `recheck` inside its transaction.
5. **Every data path has a proof shape.** One record to mutate, one record to render, and a tenant to list, search or create in. An application never fabricates a placeholder record to obtain a proof.
6. **Previews are honest.** `.can(cx)` is a conservative preview of the target's access expression, tenant membership and target-guard identity. It may need an async grant lookup, it treats `SignedUrl` as unknown, it leaves CSRF, quota and body extraction to dispatch, and it propagates backend failures (K07, §3.7).
7. **No raw secrets at rest** (K10). Session, bearer, reset and magic-link tokens are persisted only as SHA-256 hashes. Password hashing is bounded and kept off the async runtime (K11).
8. **The deployment profile is explicit.** `Profile` has no `Default`. Cookie names, HTTPS requirements and error detail follow from it (§3.10).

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

pub enum AccessRule<U: Principal> {       // public for matching and inspection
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

### Readable rules: `cadre::auth::rule::*`

Application code writes rules with the lowercase combinators in `cadre::auth::rule` and joins them with `&` (`BitAnd`) and `|` (`BitOr`). Each combinator returns an `AccessRule<U>`, so the enum stays available for matching and for `RouteDescriptor` inspection.

| Combinator | Builds | Combinator | Builds |
|---|---|---|---|
| `rule::public()` | `AccessRule::Public` | `rule::role(r)` | `AccessRule::Role(r)` |
| `rule::authenticated()` | `AccessRule::Authenticated` | `rule::perm(p)` | `AccessRule::Perm(p)` |
| `rule::guest_only()` | `AccessRule::GuestOnly` | `rule::recent_auth(dur)` | `AccessRule::RecentAuth(dur)` |
| `rule::signed_url()` | `AccessRule::SignedUrl` | `a & b` / `a \| b` | `AllOf([a, b])` / `AnyOf([a, b])` |

```text
use cadre::auth::rule;

access rule::perm(Perm::BillingRefund) & rule::recent_auth(FIVE_MIN);
access rule::signed_url() | rule::perm(Perm::OrdersRead);
```

`&` and `|` follow Rust's own precedence (`&` binds tighter), so parenthesize mixed expressions the way you would for integers. Chained operators flatten into a single `AllOf` / `AnyOf`.

### Generated zero-turbofish accessors

`pub router App { principal Actor; … }` generates inherent accessors on the application's own root type ([§2.10](2-dsl.md#210-the-three-generated-outputs)). They are the day-to-day spelling. The generic functions above stay as the door down for code that is generic over the principal.

```rust
impl App {
    pub fn user(cx: &topcoat::context::Cx) -> cadre::Result<&Actor>;
    pub fn try_user(cx: &topcoat::context::Cx) -> Option<&Actor>;
    pub fn auth(cx: &topcoat::context::Cx) -> cadre::Result<&cadre::auth::Auth<Actor>>;
}
```

`App::user(cx)?` and `cadre::auth::user::<Actor>(cx)?` are the same lookup. A wrong turbofish type on the generic form is a 500 (§3.4), which is exactly the mistake the generated form removes.

### `AuthBackend<U>`: one backend, one persistence

The application supplies **one** value implementing `AuthBackend<U>`. It merges the dispatch read side and the credential write side, and it must share its persistence with the application's `toasty::Db`, so that a revoked credential cannot stay readable through a separate cache and so that rechecks can run inside a business transaction.

```rust
// cadre::auth
pub trait AuthBackend<U: Principal>: AuthStore<U> + CredentialIssuer<U> {
    // Transaction-aware rechecks, used by Authorized::recheck / TenantProof::recheck.
    // Both read through the caller's `tx`, never through a second pooled connection.
    fn grants_in_tx<'a>(
        &'a self,
        tx: &'a mut toasty::Transaction<'_>,
        actor: &'a U::Id,
        target: &'a Target<U::TenantId>,
    ) -> BoxFuture<'a, Result<Option<Grants<U>>>>;

    fn recheck_credential_in_tx<'a>(
        &'a self,
        tx: &'a mut toasty::Transaction<'_>,
        credential: &'a CredentialRef,       // session or bearer hash captured at admission
    ) -> BoxFuture<'a, Result<CredentialStatus<U>>>;
}
```

*The method names and the leading `tx` parameter are frozen. The remaining parameter and return shapes (`CredentialRef`, `CredentialStatus`) are provisional until M2.*

`AuthStore<U>: Send + Sync + 'static` is the read half and keeps **exactly three** dispatch operations. Each one borrows `self` and its arguments for `'a` and returns `BoxFuture<'a, Result<…>>`:

| Operation | Arguments | Yields |
|---|---|---|
| `session` | `&'a self, hash: &'a topcoat::session::TokenHash` | `Option<SessionRecord<U>>` |
| `bearer` | `&'a self, hash: &'a BearerHash` | `Option<BearerRecord<U>>` |
| `grants` | `&'a self, actor: &'a U::Id, target: &'a Target<U::TenantId>` | `Option<Grants<U>>` |

`CredentialIssuer<U>` is the write/lifecycle half: issuance, replacement (linking `replaced_by`), revocation, and stale-session lineage checks (`clear_stale` verifying whether a presented token hash belongs to an active session or a rotated session with an active `replaced_by` successor). The `cadre::auth::session::*` helpers (§3.10) and `TestApp` fixtures ([§4.5](4-forms-data.md#45-zero-docker-testing-cadre-testkit)) are its only callers. Applications do not hold two objects, do not wrap them in `Arc`, and do not wire them separately: the backend is passed once, to `AppServices::new(db, auth, clock, profile, origin)` ([§5.6](5-system.md#56-app-shell-config-secrets-observability-health-shutdown-cli-cadre-app)). Backend records keep typed IDs (`U::Id`, `U::TenantId`) through an explicit codec. Cadre never round-trips them through untyped strings.

**What "transaction-aware" buys.** `grants` alone can only read through its own connection, which says nothing about the state the business transaction will commit against. `grants_in_tx` and `recheck_credential_in_tx` read the authoritative rows through the caller's `toasty::Transaction`. On SQLite the linearization point is the immediate writer transaction ([§4.4](4-forms-data.md#44-toasty-data-integration-cadre-data), `cadre::data::begin_immediate`), and M2 proves it with two file-backed connections. Other drivers must state their revocation linearization point (locks, authority epochs, or isolation plus retry) before they qualify (M4).

### Record shapes (provisional)

The three record types are named by the frozen seam. Their contents below are **provisional**: M2 may rename fields, but it may not drop a fact that a rule in this chapter depends on.

```rust
// cadre::auth — provisional shapes
pub struct SessionRecord<U: Principal> {
    pub principal: U,                        // the resolved actor
    pub expires_at: jiff::Timestamp,         // expired when Clock::now_utc() >= expires_at
    pub reauth_at: Option<jiff::Timestamp>,  // set by session::start, refreshed by session::reauthenticated
    pub csrf_secret: Secret<[u8; 32]>,       // session-bound CSRF key (§3.3)
}

pub struct BearerRecord<U: Principal> {
    pub principal: U,
    pub scopes: HashSet<U::Perm>,                         // K13 token scopes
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

`max_grant_age` is a configured freshness bound for any `Grants` the backend serves from a cache or replica. A backend that reads the authoritative rows on every call reports `loaded_at = now`. Grants older than the bound count as **missing**, which means deny (K13). The `*_in_tx` methods always read authoritative rows.

### Keys

Signing, flash and cursor keys travel together in `cadre::app::Site`, typed `Secret<…>` and never logged ([§5.6](5-system.md#56-app-shell-config-secrets-observability-health-shutdown-cli-cadre-app)):

```rust
let services = cadre::app::AppServices::new(db, auth, clock, profile, origin)
    .site(Site { signing, audience: "backroom", flash_key, cursor_key });
```

The public `origin` is a required constructor argument, not a side effect of configuring signing. A missing signing key (when any leaf uses `rule::signed_url()` or `RouteHandle::signed`) or a missing flash key (when any leaf declares `on_invalid`) is a **startup error** from `App::build` (`B-SVC-*`). It is never a silent unsigned or unsealed mode, and never a first-request 500. The CSRF token is derived from the session's `csrf_secret` and needs no separate key.

---

## 3.3 Guards: explicit transport, no implicit switching

| `guard` | Credential source | Supplies | CSRF stance |
|---|---|---|---|
| `none` | Nothing. This is the implicit root default. | Guest only | n/a |
| `session` | Topcoat session cookie, looked up via `AuthStore::session` | Roles **and** permissions for the target | Unsafe cookie-authenticated operations need an **explicit CSRF check** (see below) |
| `bearer` | `Authorization: Bearer …`, looked up via `AuthStore::bearer` | **Permissions only**, narrowed per K13 | Not a cookie credential; no ambient-authority CSRF |

The rules ([§2.3](2-dsl.md#23-inheritance-table)):

- `guard` is a **single value**: implicit `none` at the root, set once, inherited after that. A lower re-declaration must be spelled `override guard …`. It replaces the guard and keeps the inherited access expression.
- **Format never selects a guard.** A `format Json` leaf under `guard session` still authenticates by session. An API that should accept tokens declares `guard bearer`. There is no "JSON means bearer" heuristic and no "try the cookie, then the header" fallback.
- If a credential is presented to the selected guard and is invalid, expired or revoked, **authentication fails**. Cadre does not retry with another transport. A credential for a different transport is ignored. For example, a cookie sent to a `guard bearer` leaf counts as "absent".
- **Distinguishing invalid from absent session cookies (without clobbering concurrent rotations or locking out `/login`).** Topcoat's `CookieJar::from_request` (`topcoat-cookie-0.12.1/src/jar.rs:34-42`) silently drops malformed `Cookie` entries via `.flatten()`, and its default `CookieTokenStore` (`topcoat-session-0.12.1/src/token/store.rs:139`) maps malformed token decode errors to `None`—either path would collapse a malformed or tampered cookie into "guest". Cadre's `AuthLayer` therefore inspects the **raw `Cookie` request header(s)** for the profile's session cookie name *before* consulting the parsed jar or decoding: an absent cookie is a guest (`None`), whereas a **present** cookie that fails cookie parsing, token decoding, hash lookup, expiry or revocation is an **invalid credential**. Authentication fails closed with **401** (never degrading to guest or `guest_only`) and **emits no `Set-Cookie` deletion on the `401`**, so a late concurrent request carrying a pre-rotation cookie can never overwrite or delete a rotation winner's freshly issued replacement cookie. To recover a browser stuck with a genuinely stale or malformed cookie without locking out `guest_only` `GET /login`, Cadre provides explicit user-initiated `cadre::auth::session::clear_stale(cx)` (§3.10).
- Startup rejects identity-dependent rules (`authenticated`, `role`, `perm`, `recent_auth`, and `guest_only`, which needs a guard able to establish guest status) under an effective `Guard::None`.
- Startup **also** rejects every **tenant-bound** leaf whose effective guard is `Guard::None`, **independently of its access expression**. Tenant membership needs an identity (§3.6), so `override access rule::public(); override guard none;` beneath an explicitly guarded `tenant` scope is a startup error, not a public tenant page. M1 includes exactly that case.
- **`guard bearer` does not make an API cross-origin.** A browser on another origin still needs the leaf's `cors` policy (§3.8). Without one, Topcoat's origin check rejects the request before any layer.

**CSRF honesty.** Topcoat's origin check runs first, before any layer ([§4.3](4-forms-data.md#43-error-boundaries-errorlayer-vs-pre-layer-originpolicy)). The default `OriginPolicy` can still allow an unsafe request that lacks origin evidence. Cadre therefore does not claim that "OriginPolicy protects sessions". Every unsafe method on a `guard session` leaf needs an explicit CSRF check as part of managed admission. That check is a **dispatch check**, not a `.can(cx)` conjunct (§3.7).

### The CSRF contract (frozen)

| Aspect | Contract |
|---|---|
| Managed HTTP unsafe leaves | Every unsafe method (POST, PUT, PATCH, DELETE) on a managed HTTP leaf whose effective guard is `session` requires a session-bound (or pre-auth guest) CSRF token. Safe methods and `guard bearer` leaves are not checked. |
| Authenticated session token | Derived from the authenticated session's server-side secret (`SessionRecord::csrf_secret`). Not a double-submit cookie, so it is invalid under any other session. `session::start` and `session::rotate` change it. |
| Pre-authentication guest token (`guest_only` / guest forms) | When `csrf_field(cx)?` runs on a `guard session` page with no authenticated session (for example `GET /login`), Cadre stages a signed pre-auth guest CSRF cookie bound to a fresh random secret. Its name follows the `Profile` (§3.10): `__Host-cadre_guest_csrf` in `Production` and `Test`, with `Secure`, `HttpOnly`, `SameSite=Lax`, `Path=/` and **no `Domain`**. It **preserves guest status** (never elevates `guest_only` to `authenticated`), satisfies `AuthLayer`'s CSRF check on `POST /login`, and is revoked and replaced when `session::start` promotes the browser to a real session. |
| **Bodyless unsafe leaves** (no `body` directive, for example `POST /logout`) | Token accepted from the `X-CSRF-Token` header **or** from a `_csrf` field in an `application/x-www-form-urlencoded` body. `AuthLayer` performs a **bounded CSRF-only extraction**: it reads at most the small fixed CSRF body budget, parses only the `_csrf` field, and discards everything else. A larger body is a 413, any other media type with no header is a 403, and the handler still receives no body. A plain HTML `<form method="post">` containing only `csrf_field(cx)?` therefore works with no dummy DTO. |
| `body form(...)` / `form_raw(...)` (URL-encoded) | Token accepted from the `_csrf` field **or** the `X-CSRF-Token` header. Cadre removes the reserved `_csrf` field before DTO decoding. |
| `body json(...)` / `json_raw(...)` (managed HTTP leaves) | `X-CSRF-Token` header. |
| `body multipart(...)` / `raw(...)` | `X-CSRF-Token` header is **required**. A `_csrf` field inside the body is not consulted, so the streaming body is never buffered or pre-read for admission. The browser upload helper sends the header ([§5.3](5-system.md#53-storage-cadre-storage)). |
| Topcoat native endpoints (`#[shard]` / `#[procedure]`) | Topcoat `0.12.1`'s browser runtime (`procedure.ts`, `shard.ts`, `socket.rs`) posts JSON with `Content-Type: application/json` (plus `X-Topcoat-Identity` on shards) and does **not** send `_csrf` or `X-CSRF-Token` (and WebSocket run frames exclude `X-CSRF-Token`). Therefore native leaves under `guard session` **do not** require `_csrf`/`X-CSRF-Token`; instead `AuthLayer` enforces **two independent checks** after Topcoat's pre-layer `OriginPolicy`: (1) **exact canonical `Origin` verification** requiring a non-empty `Origin` header matching the configured `origin` (exact scheme + host + port — `Sec-Fetch-Site: same-origin` alone carries no scheme, host or port and is **never** accepted as a fallback when `Origin` is absent), rejecting absent, wrong-scheme, wrong-port or foreign `Origin` even when Topcoat's default `OriginPolicy` lets the request through; and (2) **strict `Content-Type: application/json`** (CORS-preflighted, rejecting `text/plain`, `application/x-www-form-urlencoded`, or missing media type) alongside `SameSite=Lax` session cookies. Sensitive mutations that require an explicit session-bound CSRF token belong on a managed HTTP leaf. |
| Verifier | `AuthLayer`, after credential resolution and **before** `LimitLayer`, scope layers and the handler. A missing or invalid CSRF token (or missing/non-canonical `Origin` or non-JSON media type on a native POST) is a **403** in the leaf's effective format. It never becomes an allow or a guest. |
| View helper | `cadre::forms::csrf_field(cx)?` (frozen) renders `<input type="hidden" name="_csrf" value="…">` using the authenticated session's secret when signed in, or staging/reusing the pre-auth guest CSRF cookie on a `guard session` guest page (before response streaming begins, K19). Calling it outside `guard session` or after streaming commits returns `Err`. |
| Tests | `TestClient::call` automatically attaches valid CSRF evidence for `acting_as` clients and acquires/submits pre-auth guest CSRF for `guest()` clients calling unsafe `guard session` leaves (such as `POST /login`). `.without_csrf()` returns a client that omits CSRF evidence. Raw `TestClient::send` attaches the client's auth cookie/header *without* auto-CSRF so missing/forged tokens, the bodyless `_csrf` path and native JSON browser requests are tested directly ([§4.5](4-forms-data.md#45-zero-docker-testing-cadre-testkit)). |

```rust
// logout: a bodyless unsafe `guard session` leaf — no DTO, no `body` directive
view! {
    <form method="post" action=(App::logout().href()?)>
        (cadre::forms::csrf_field(cx)?)
        <button>"Sign out"</button>
    </form>
}
```

---

## 3.4 Fail-closed accessors

`Auth<U>` lives in a private request frame and is only ever handed out by reference. The accessors are synchronous because the guard has already resolved before user code runs.

| Situation | `App::auth(cx)` / `App::user(cx)` | `App::try_user(cx)` |
|---|---|---|
| Guard resolved a principal | `Ok(&Auth<Actor>)` / `Ok(&Actor)` | `Some(&Actor)` |
| No credential on an identity-required route | `Err` (**unauthenticated**: renders 401 or the HTML login redirect) | `None` |
| Request frame missing or holding a different principal type | `Err` (**configuration error**, renders **500**, never a guest) | `None` |
| Resolver/backend failure | Propagated `Err` (renders **500** with a K20 safe body) | `None` |

The generic `cadre::auth::{auth, user, try_user}::<U>(cx)` behave identically. With the generated `App::*` forms the "different principal type" row cannot be reached by a typo, because the principal type is fixed by the router declaration.

`try_user` is the **lossy display accessor**, for something like a "Sign in" vs avatar header in a layout. It must never gate data access. Code that makes an access decision uses `App::user(cx)?` or a proof (§3.5).

```rust
async fn dashboard(cx: &Cx) -> Result<impl View> {
    let me = App::user(cx)?;   // fails closed: 401/login redirect if unauthenticated, 500 on backend/config error
    Ok(view! { <h1>"Hello " (me.display_name())</h1> })
}
```

---

## 3.5 Action proofs and TenantProof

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
    const PERMISSION: <Self::Actor as Principal>::Perm;
    const WRITES: bool = true; // read actions set `false`; write proofs fail closed (500) on GET/HEAD/OPTIONS!
    fn decide(self, actor: &Self::Actor, resource: &R) -> Decision;
}

pub trait TenantAction: Copy + Send + Sync + 'static {
    type Actor: Principal;
    const PERMISSION: <Self::Actor as Principal>::Perm;
    const WRITES: bool = false;
}

// 1. Borrowed record proof — mutations
pub fn authorize<'r, R, A>(cx: &'r Cx, action: A, resource: &'r R) -> Authorize<'r, R, A>;
//    Authorize: IntoFuture<Output = Result<Authorized<'r, R, A>>>, plus `.fresh()`

// 2. Owned record proof — read views
pub fn authorize_owned<R, A>(cx: &Cx, action: A, resource: R) -> AuthorizeOwned<'_, R, A>;
//    AuthorizeOwned: IntoFuture<Output = Result<Granted<R, A>>>, plus `.fresh()`

// 3. Tenant proof — collection reads, searches, creates
pub fn authorize_tenant<'cx, A: TenantAction>(
    cx: &'cx Cx, tenant: &<A::Actor as Principal>::TenantId, action: A,
) -> AuthorizeTenant<'cx, A>;
//    AuthorizeTenant: IntoFuture<Output = Result<TenantProof<'cx, A>>>, plus `.fresh()`

pub async fn can<R: Resource, A: Action<R>>(cx: &Cx, action: A, resource: &R) -> Result<bool>;

pub struct Authorized<'r, R: Resource, A: Action<R>>(/* private */);
impl<'r, R: Resource, A: Action<R>> Authorized<'r, R, A> {
    pub fn cx(&self) -> &'r Cx;
    pub fn resource(&self) -> &'r R;
    pub fn actor_id(&self) -> &<A::Actor as Principal>::Id;
    pub fn resource_id(&self) -> &R::Id;
    pub fn tenant_id(&self) -> Option<&R::TenantId>;
    pub async fn recheck(&self, tx: &mut toasty::Transaction<'_>) -> Result<()>;
}

pub struct Granted<R: Resource, A: Action<R>>(/* private */);   // owns R; Send + Sync
impl<R: Resource, A: Action<R>> Deref for Granted<R, A> { type Target = R; }

pub struct TenantProof<'cx, A: TenantAction>(/* private */);
impl<'cx, A: TenantAction> TenantProof<'cx, A> {
    pub fn tenant(&self) -> &<A::Actor as Principal>::TenantId;
    pub fn actor_id(&self) -> &<A::Actor as Principal>::Id;
    pub fn cx(&self) -> &'cx Cx;
    pub async fn recheck(&self, tx: &mut toasty::Transaction<'_>) -> Result<()>;
}
```

`authorize_in`, `reauthorize`, `reauthorize_in`, `Policy<R>`, `grants_in` and `recheck_credential` **do not exist**. The single target rule below removes the first three, `Action::decide` removes the fourth, and `recheck` removes the last two.

### Which proof?

| Situation | Call | Proof | Consumed by |
|---|---|---|---|
| Mutate one loaded record | `authorize(cx, RefundOrder, &order)` | `Authorized<'r, Order, RefundOrder>` | A mutation service, which calls `proof.recheck(&mut tx)` |
| Render one loaded record | `authorize_owned(cx, ViewOrder, order)` | `Granted<Order, ViewOrder>` | A view helper that takes the proof by value |
| List, search or count in a tenant | `authorize_tenant(cx, &org_id, ListOrders)` | `TenantProof<'cx, ListOrders>` | A repository query scoped by `proof.tenant()` |
| Create in a tenant | `authorize_tenant(cx, &org_id, CreateOrder)` | `TenantProof<'cx, CreateOrder>` | A create service, which calls `proof.recheck(&mut tx)` |

### ZST action markers

Each action is its own zero-sized marker type. The type fixes the actor, the required permission, the read/write class and the decision, so a call site cannot pick a different policy and there is nothing to register in `AppServices`.

```rust
#[derive(Clone, Copy)] pub struct ViewOrder;
#[derive(Clone, Copy)] pub struct RefundOrder;
#[derive(Clone, Copy)] pub struct ListOrders;
#[derive(Clone, Copy)] pub struct CreateOrder;

impl Action<Order> for ViewOrder {
    type Actor = Actor;
    const PERMISSION: Perm = Perm::OrdersRead;
    const WRITES: bool = false;
    fn decide(self, _: &Actor, _: &Order) -> Decision { Decision::Allow }
}

impl Action<Order> for RefundOrder {
    type Actor = Actor;
    const PERMISSION: Perm = Perm::BillingRefund;       // WRITES defaults to true
    fn decide(self, _: &Actor, order: &Order) -> Decision {
        if order.status == OrderStatus::Paid { Decision::Allow } else { Decision::Deny }
    }
}

impl TenantAction for ListOrders {
    type Actor = Actor;
    const PERMISSION: Perm = Perm::OrdersRead;          // WRITES defaults to false
}

impl TenantAction for CreateOrder {
    type Actor = Actor;
    const PERMISSION: Perm = Perm::OrdersWrite;
    const WRITES: bool = true;
}
```

*Illustrative application code. `Order` is the `toasty::Model` itself and implements `Resource` directly ([§4.4](4-forms-data.md#44-toasty-data-integration-cadre-data)).*

`decide` is **synchronous over facts that are already loaded**. Any fallible loading (the order, its line items, the actor's grants) happens before it, so `decide` performs no I/O and cannot fail open.

### The one target rule

`authorize` and `authorize_owned` evaluate the same steps in the same order:

1. Resolve the actor from the request frame (K16, at most once).
2. **Pick the target from the record.** Grants are always checked in `resource.tenant_id()`: `Target::Tenant(t)` for a tenant-owned record, `Target::Global` for a global one. Missing membership is **hidden (404)**.
3. **On a tenant-bound route**, additionally require `resource.tenant_id() == Some(request_tenant)`. A mismatch is `Hide` → **404**. A record from org B can never be authorized through org A's URL.
4. Check the effective permission `A::PERMISSION` in that target (bearer-narrowed per K13).
5. If `A::WRITES` and the request method is GET, HEAD or OPTIONS, fail closed with **500** (see below).
6. Call `action.decide(actor, resource)`. `Allow` mints the proof, `Deny` maps to **403**, `Hide` to **404**.

Because the target comes from the record, the same call is correct on a tenant-bound leaf, on a `Target::Global` native shard or procedure, and in a service shared by both. There is no caller-supplied tenant argument to get wrong, which is why `authorize_in` is gone. The cross-target grant lookup is memoized per actor/target in the request frame exactly like a cross-tenant preview (K16).

`authorize_tenant(cx, &tenant, action)` applies steps 1, 2 (with the supplied tenant as target), 3 (the supplied tenant must equal the request tenant on a tenant-bound route), 4 and 5. It has no record and therefore no `decide`. The `tenant` argument grants nothing by itself: the actor still needs real membership and `A::PERMISSION` there.

`auth::can` uses the **same decision path**. It maps either denial to `Ok(false)` and **propagates** infrastructure errors.

### `WRITES`: no side effects on safe methods

`Action::WRITES` defaults to `true`, so an action is a write unless its author says otherwise. Minting a write proof during a GET, HEAD or OPTIONS dispatch (a `PAGE` is a GET) is a programming error and returns **500**, before `decide` runs and without disclosing the record. Safe methods carry no CSRF check and can be triggered by a link, a prefetch or an image tag, so a mutation reachable from one is exactly the bug this stops. Read actions opt out with `const WRITES: bool = false`. `TenantAction::WRITES` defaults to `false` because most tenant actions are lists. `CreateOrder` sets it to `true`.

### Proof 1: `Authorized` — mutations consume it and recheck in the transaction

```rust
async fn issue_refund(proof: Authorized<'_, Order, RefundOrder>, input: Validated<RefundForm>) -> Result<RefundId>;
```

This is the frozen mutation signature. It takes the request authority and the target **from the proof**. It accepts **no second record, no target ID and no caller-selected policy**, which rules out record substitution. Inside the write:

```rust
let mut db = cadre::data::db(cx)?;
let mut tx = cadre::data::begin_immediate(cx, &mut db).await?;   // §4.4
proof.recheck(&mut tx).await?;                                    // authoritative grants + credential, inside tx
let refund_id = record_refund(&mut tx, &proof, &input).await?;    // conditional update, exactly 1 row
cadre::jobs::enqueue_in(cx, &mut tx, NotifyRefund { refund_id }, EnqueueOptions::default()).await?;
tx.commit().await?;
```

1. `recheck` re-reads the actor's authoritative grants for the proof's target, and for a bearer credential its scopes and tenant restriction, **through `tx`** via `AuthBackend::grants_in_tx` / `recheck_credential_in_tx`, and compares them against `A::PERMISSION`. A revoked grant, a revoked or expired credential, or a narrowed token is an `Err` and the transaction rolls back.
2. Reload authoritative record data using the IDs captured in the proof, and re-evaluate the domain condition (refund eligibility).
3. Conditionally update on the expected state/version. **Exactly one changed row** is required. Zero rows means the world changed since authorization, and the write fails.

This closes the time-of-check/time-of-use interval between a UI check (or an earlier `authorize`) and the write. Only Toasty's record-not-found case becomes 404. Every other database error is a 500.

```rust
// handler, illustrative
async fn refund(cx: &Cx, org_id: OrgId, order_id: OrderId, input: Validated<RefundForm>) -> Result<impl AsyncIntoResponse + Send> {
    let order = orders::load(cx, org_id, order_id).await?;                // scoped by (org_id, order_id); not-found -> 404
    let proof = cadre::auth::authorize(cx, RefundOrder, &order).await?;   // 403 / 404 / proof
    billing::issue_refund(proof, input).await?;                           // transactional recheck
    Ok(App::org(org_id).orders().show(order_id).see_other(cx)?)
}
```

The load filters by **both** the tenant and the record ID, so a record from another tenant is never read into memory before the tenant check. `authorize` still enforces tenancy (step 3). `orders::load` and `billing` are application helpers.

### Proof 2: `Granted` — read views consume it

`Authorized` borrows the record, which is right for a mutation and awkward for a view: a lazy `view!` helper outlives the handler's local, so returning a view over `&order` is `E0515`, and working around it meant dropping the proof and passing the bare record. `authorize_owned` takes the record **by value** and returns `Granted<R, A>`, which owns it.

```rust
async fn show(cx: &Cx, org_id: OrgId, order_id: OrderId) -> Result<impl View> {
    let order = orders::load(cx, org_id, order_id).await?;
    let order = cadre::auth::authorize_owned(cx, ViewOrder, order).await?;   // Granted<Order, ViewOrder>
    Ok(views::order_page(order))                                            // moves straight into the lazy view
}

// The view helper cannot be called without the proof:
pub fn order_page(order: Granted<Order, ViewOrder>) -> impl View {
    view! { <h1>"Order #" (order.id.0)</h1> <p>(order.status.label())</p> }   // Deref<Target = Order>
}
```

- `Granted<R, A>` has a private constructor, is `Send + Sync`, is not `Clone`, and derefs to `R`. There is no `into_inner`: a view that needs the record takes the proof.
- No `drop(proof)`, no borrowed lifetime in the return type, and a read path that forgot to authorize does not compile against `order_page`.
- A denied `authorize_owned` drops the record. The caller cannot keep using the value it was refused.

### Proof 3: `TenantProof` — lists, searches and creates

A collection read has no record to authorize, and a create has no record yet. Both take a `TenantProof`.

```rust
async fn index(cx: &Cx, org_id: OrgId, q: Validated<Paged<OrderFilter>>) -> Result<impl View> {
    let tenant = cadre::auth::authorize_tenant(cx, &org_id, ListOrders).await?;
    let page = orders::list(&tenant, &q.filter, None).await?;   // scopes by tenant.tenant(); visibility before pagination
    Ok(views::order_list(tenant, page, None))                   // cursor handling omitted here: see §4.4
}

async fn create(cx: &Cx, org_id: OrgId, input: Validated<NewOrderForm>) -> Result<impl AsyncIntoResponse + Send> {
    let tenant = cadre::auth::authorize_tenant(cx, &org_id, CreateOrder).await?;
    let order_id = orders::create(tenant, input).await?;   // begins tx, tenant.recheck(&mut tx), inserts with tenant.tenant()
    Ok(App::org(org_id).orders().show(order_id).see_other(cx)?)
}
```

- A repository function takes `&TenantProof<'_, ListOrders>` and reads the tenant **from the proof** (`proof.tenant()`), so a query without a tenant predicate has no tenant to use. `cadre::data::sql(&tenant_proof, …)` binds the same tenant for raw SQL ([§4.4](4-forms-data.md#44-toasty-data-integration-cadre-data)).
- Visibility constraints are applied **before** pagination and counts, never by filtering a fetched page.
- `TenantProof::recheck(&mut tx)` works like `Authorized::recheck`: authoritative grants and credential, read through `tx`, against `A::PERMISSION` in `proof.tenant()`.
- `proof.cx()` hands the request context to the repository, so a proof is the only argument a scoped query needs.
- There is no `tenant_probe`, no placeholder `Order { id: 0, .. }`, and no "authorize the tenant by authorizing a fake record".

### Shards and procedures: dual-path authorization (K06)

A Topcoat shard has **two entry paths**:

1. **Inline render.** The component calls the handler in the *enclosing page's* `Cx`. The shard's POST wrapper, and with it any admission attached to the wrapper, **never runs**.
2. **Re-render POST.** This is an independent dispatch to a baked-in URL under `/_topcoat/runtime/shards/` (procedures: `/_topcoat/runtime/procedures/`). The default suffix is a 16-hex-digit hash of source file, line, column and identifier. Use a declared static path when the URL must stay stable across releases.

Cadre's obligations:

- The POST path keeps its baked URL, method, ID and native context while enforcing the effective managed admission and scoped layers. `ScopedRoute` prefixes only virtual groups. Static public scope prefixes are **not** prepended to the baked URL.
- Native leaves may not sit under parameterized or tenant-bound scopes, and they reject wire/path overrides and layouts (C7). Startup verifies that the marker is POST-only and keeps its ID.
- **Sensitive shared reads and writes authorize inside the service, on both paths.** Route admission only covers path 2, so a service like `orders::refund_panel(cx, …)` calls `authorize` / `authorize_owned` / `authorize_tenant` itself. The one target rule makes the **same call** correct on both paths: on path 1 the enclosing page may be tenant-bound and step 3 applies, on path 2 the request target is `Target::Global` and the grants are still checked in the record's tenant. Native admission itself stays `access rule::authenticated();`.

**The native-POST proof tripwire.** Native admission can only say "signed in". Forgetting the in-service proof would therefore expose every tenant's data to any signed-in actor. `ManagedAdmissionLayer` closes that hole at runtime: if a native `#[shard]` / `#[procedure]` POST returns `Ok` **without minting at least one proof** (`authorize`, `authorize_owned` or `authorize_tenant`) in that dispatch, the response is replaced by a **500** and the handler's output is discarded. A handler that really touches only global, non-tenant data says so explicitly:

```rust
#[procedure]
async fn dismiss_banner(cx: &Cx, id: BannerId) -> Result<()> {
    cadre::auth::global_only(cx)?;          // explicit: this procedure needs no record or tenant proof
    banners::dismiss(cx, App::user(cx)?, id).await
}
```

The tripwire is a development and test backstop, not the authorization itself: it proves *a* proof was minted, not that it was the right one. Any side effect the handler committed before returning stays committed, so M2 tests the forgotten-proof case and expects the 500 (`global_only`'s exact return type is provisional).

---

## 3.6 Typed RBAC, tenants and bearer narrowing

### The closed rule set

Rules are values of `AccessRule<U>`, written with `rule::*` (§3.2). Day 1 has a **closed** rule set. Decisions specific to an application's records belong to `Action::decide` (§3.5) and are not added as custom rule variants.

| Rule | Meaning |
|---|---|
| `rule::public()` | Explicitly admits a guest. A credential, if present, is still resolved by the selected guard. |
| `rule::guest_only()` | Admits only a request established as guest. It needs a guard that can establish guest status. |
| `rule::authenticated()` | The guard resolved a principal. |
| `rule::role(r)` | Session principal holds `r` for the effective target. Bearer credentials never carry roles. |
| `rule::perm(p)` | Effective permission `p` for the target (session grants, or the bearer intersection below). |
| `rule::recent_auth(d)` | A **session** with recorded reauthentication not older than `d`. Measured with `Clock::now_utc`, and expired when `now >= reauth_at + d`. `session::start` records `reauth_at`, so a fresh login satisfies it. |
| `rule::signed_url()` | The request carries a valid K27 signature. This is request-only evidence, on GET/HEAD leaves only. |
| `a & b` / `a \| b` | Conjunction / disjunction (`AllOf` / `AnyOf`). **Empty lists are rejected** when the tree is materialized at startup. |

`access` is **additive**: a child's `access` is ANDed with the parent's expression. A replacement is spelled `override access …` ([§2.3](2-dsl.md#23-inheritance-table)).

### Multi-tenancy

```text
scope org(org_id: OrgId) {
    path "/orgs/{org_id}";
    tenant org_id;
    ...
}
```

`tenant` may appear only on a scope that has a required local capture of type `U::TenantId`, and it cannot be rebound. Leaves under it evaluate grants against `Target::Tenant(org_id)`. Everything else uses `Target::Global`.

**The tenant boundary is independent of `access`.** Binding a tenant requires authenticated membership in the target no matter what the replaceable access expression says. `override access rule::public()` inside `org(...)` **cannot** remove that membership requirement. Missing membership is reported as **hidden (404)**, so a caller cannot probe which tenants exist.

### Bearer narrowing (K13)

A bearer's effective permission set is the **intersection** of three sets:

```text
effective = grants(actor, target).perms  ∩  token.scopes  ∩  (token.tenant_restriction admits target ? ALL : ∅)
```

Missing grants, grants stale beyond the declared freshness boundary, or a failed authority check all produce **deny**. A token can narrow its actor's authority but never widen it. Revoking a grant takes effect at the next fresh resolution. Security-sensitive writes re-check authoritative state transactionally through `recheck` (§3.5), which re-reads the bearer's scopes and tenant restriction as well as the grants, so they do not rely on a frame resolved earlier.

### Failure rendering

The *effective format of the matched leaf* decides how a failure renders. The guard does not.

| Outcome | Status | Notes |
|---|---|---|
| Unauthenticated | 401 | Challenge headers are preserved. HTML session leaves may redirect to login with a K14-validated local return target. |
| Authenticated but rule denies | 403 | |
| Missing or invalid CSRF token on an unsafe `guard session` request | 403 | Checked by `AuthLayer` (§3.3) |
| Tenant membership missing / cross-tenant record | 404 | Hidden |
| `Action::decide` returns `Decision::Hide` | 404 | |
| Quota rejected | 429 | `Retry-After` in ceiling seconds ([§5.2](5-system.md#52-rate-limiting-cadre-limit)) |
| Write proof on GET/HEAD/OPTIONS, native POST without a proof | 500 | Programming errors. K20 safe body. |
| Backend/resolver failure | 500 | K20 safe body. **Never** an allow. |

---

## 3.7 Target-aware `.can(cx)`: zero-query vs async honesty

`cadre::router::RouteHandle` declares `fn can(&self, cx: &Cx) -> impl Future<Output = Result<bool>> + Send`. It evaluates exactly three things for the **target leaf** (K07):

1. the target leaf's registered **access expression**;
2. **target membership** for the target's tenant, when the target is tenant-bound;
3. **identity evidence valid for the target leaf's selected guard**.

The current page's rule is not used. Because the handle owns its target (`App::org(org_id).orders().refund(order_id)`), a control in org A's layout that links into org B is evaluated against org B's grants.

**Why it is async.** The current request frame already holds the principal and the grants for the *current* target. If the handle's target and guard match, the preview finishes without a query. A **different** target may need one more `AuthStore::grants` lookup per distinct actor/target (K16). Repeated same-target previews in one request reuse the frame. Cadre does not promise "zero DB queries" in general. It promises *at most one extra lookup per distinct target*, and failures propagate instead of turning into `false` or `true`.

**Cross-guard identity is unknown.** If the current request resolved its principal through a different guard than the target's (for example a `guard bearer` page previewing a `guard session` form), that principal is **not** evidence for the target guard. Identity-dependent rules at the target evaluate as unknown, and Cadre never reuses the other guard's credential as proof.

**Three-valued evaluation.** `signed_url()` is the one rule that depends on request-only evidence, and it is **unknown** in a preview. The preview evaluates the rule tree three-valued, and only a *definitely allowed* result yields `true`:

| Rule at target | Preview |
|---|---|
| `rule::perm(p)` held | `true` |
| `rule::signed_url()` | `false` (unknown) |
| `rule::signed_url() \| rule::perm(p)`, `p` held | `true` |
| `rule::perm(p) & rule::signed_url()` | `false` (unknown) |
| Backend failure | `Err(..)` |

**Dispatch checks are not preview conjuncts.** CSRF (§3.3), `RateLimit` quota and body extraction/validation are **independent dispatch checks**. They are not part of the access expression, so they do not make a preview unknown. A refund button for an eligible session admin previews `true`, and the real submission still has to carry CSRF evidence, pass the quota and decode a valid body. M2 tests both halves: the eligible admin sees the control, and a submission without CSRF evidence is rejected.

**Dispatch decides independently.** A `true` preview is not admission. On the real request, dispatch independently verifies the actual evidence, CSRF, quota, input and the action decision.

**Record-dependent controls evaluate one single destination.** A "Refund" button whose visibility depends on the record's eligibility checks both the target route and the record action in **the destination handle's guard and target tenant** through `can_for`:

```rust
// `order` is the `Granted<Order, ViewOrder>` the page already holds; `&*order` is the `&Order` inside it
let h = orders.refund(order.id);
let show = h.can_for(cx, RefundOrder, &*order).await?;
```

`can_for` does **not** simply AND `h.can(cx)` with request-scoped `auth::can(cx, action, &*order)` — doing so would mix the handle's destination tenant/guard with the current request's tenant/guard whenever a page in org A previews a link into org B. Instead, `can_for` evaluates the target leaf's registered access rule, target membership, `A::PERMISSION` and `action.decide(actor, resource)` all against the **destination handle's guard and target tenant**, requiring `resource.tenant_id() == Some(dest_tenant)` whenever the destination leaf is tenant-bound (else `Ok(false)`). M2 tests both directions: previewing an eligible org B record from org A returns `true`, and pairing an org A record with an org B handle returns `false`.

`auth::can` and `can_for` are previews and never trip the `WRITES` check, so a GET page may preview a write action. Opaque native markers (shards, procedures) keep their own calling convention. A route handle can preview their access without building a native POST body.

---

## 3.8 Security response headers and CORS

### `HeadersLayer`: the baseline every response gets

`HeadersLayer` is part of the managed stack ([§4.3](4-forms-data.md#43-error-boundaries-errorlayer-vs-pre-layer-originpolicy)). It writes at the **response boundary**, so error responses rendered by `ErrorLayer` carry the same headers. An application does not opt in.

| Header | Value | Applies to |
|---|---|---|
| `X-Content-Type-Options` | `nosniff` | Every response |
| `Referrer-Policy` | `strict-origin-when-cross-origin` | Every response |
| `Referrer-Policy` | `no-referrer` | Leaves whose access uses `SignedUrl` (the URL is a credential and must not leak through `Referer`) |
| `Content-Security-Policy` | `frame-ancestors 'none'` | HTML responses |
| `X-Frame-Options` | `DENY` | HTML responses (legacy clickjacking defense for the same rule) |
| `Cache-Control` | `private, no-store` | Authenticated leaves (effective `guard != none`) and `SignedUrl` leaves |
| `Strict-Transport-Security` | Enabled | `Profile::Production` only, at the TLS edge. Never in `Development`, where it would pin `localhost`. |

A handler may set or extend non-mandatory headers, and relaxing framing or caching for an ordinary subtree is an explicit `layer` in the tree (visible in `RouteDescriptor`s and review). On `SignedUrl` leaves, `HeadersLayer` **replaces** (`HeaderMap::insert`, never `append`) `Referrer-Policy: no-referrer` and `Cache-Control: private, no-store` over any conflicting values returned by a handler, `IntoResponseParts`, or an inner layer, and marks the response with a private `SignedLeafHeaders` extension. Because Topcoat `0.12.1`'s `ResponseHeaders` slot (`headers.rs:54`, applied at `router.rs:202`) is append-only after layers return, Cadre enforces the two mandatory values a second time **after** `Router::handle` returns inside `cadre::http::finalize_response` (called by Cadre's hosting adapter and `TestApp`, stripping the internal extension and re-applying `HeaderMap::insert`), so even a direct `response_headers(cx)` or `try_response_headers(cx)` call cannot append conflicting values. Cadre's `clippy.toml` also disallows both `topcoat::router::response::response_headers` and `try_response_headers` in app code (protecting callers that pass a `Router` directly to raw `topcoat::serve`). For early responses emitted outside the managed stack (pre-layer `OriginPolicy` rejections, early identity/matching failures and router panic fallbacks), `finalize_response` / the host response boundary applies baseline `nosniff`, `Referrer-Policy` and production HSTS headers ([§4.3](4-forms-data.md#43-error-boundaries-errorlayer-vs-pre-layer-originpolicy), [seams §0](seams.md#0-exact-managed-layer-stack)).

### The honest CSP boundary

Cadre ships `frame-ancestors 'none'` and **does not advertise a full nonce-only `script-src` policy** for Topcoat `0.12.1`'s complete browser runtime. Two upstream facts make such a policy break the runtime today:

- `view.rs:103-129` emits **un-nonced inline swap scripts** for streamed regions, which `script-src 'nonce-…'` blocks.
- `browser/src/expression/compile.ts:6-13` compiles client expressions with **`new Function`**, which needs `'unsafe-eval'`.

An application that does not use streamed regions or client expressions can add a stricter CSP through its own layer and must test it against its pages. Cadre will tighten its default only when upstream nonces those scripts and drops `new Function`, and that change is a new gate, not a documentation edit.

### `cors`: cross-origin APIs without widening anything else

`cors <CorsPolicy>;` is an inherited **single-value** directive ([§2.3](2-dsl.md#23-inheritance-table)): set once, replaced only with `override cors …`, cleared with `override cors none;`. With no `cors`, a leaf is same-origin only.

```text
scope api {
    path "/api";
    guard bearer;
    format Json;
    cors CorsPolicy::origins([DASHBOARD_ORIGIN]);     // constructor name provisional
    access rule::perm(Perm::OrdersRead);
    ...
}
```

Lowering does four things:

1. **Origin trust (scoped strictly away from runtime WebSockets).** The allowed origins are lowered into Topcoat's route context with `OriginPolicy::trust_origins(...)`, so the pre-layer origin check ([§4.3](4-forms-data.md#43-error-boundaries-errorlayer-vs-pre-layer-originpolicy)) admits exactly those origins on exactly those leaves. Because `OriginPolicy::trust_origins` also admits WebSocket upgrades (`origin.rs:143-160`) and `RuntimeLayer` accepts `topcoat-runtime` sockets before `AuthLayer`, Cadre registers a pathless **`RuntimeUpgradeOriginLayer` outermost** (after `RuntimeLayer`, so it runs *before* `RuntimeLayer`'s `socket::requested(cx)` check) that rejects any `topcoat-runtime` WebSocket upgrade whose `Origin` does not match canonical `public_origin` (exact scheme + host + port) with a direct `403` `application/problem+json` response (`runtime_upgrade_origin_denied`). Bearer `cors` trust can therefore **never** open a runtime WebSocket or reach session-backed renders.
2. **Method-aware preflight.** Cadre registers **one** `OPTIONS` handler per final stripped path with `guard none`, `rule::public()` and **no inherited tenant admission**: a preflight carries no credentials by specification, so it cannot be authenticated. The handler inspects `Access-Control-Request-Method` and selects the `cors` policy of the leaf matching `(path, requested_method)` (so distinct methods sharing a path keep independent policies), validates `Origin` and `Access-Control-Request-Headers` against the allowed set (`Authorization` and `Content-Type` by default), and answers with the matching `Access-Control-Allow-*` headers. A preflight that fails validation gets no allow headers.
3. **Actual responses.** Covered responses echo the single matching origin in `Access-Control-Allow-Origin` (never `*` alongside credentials) and always send `Vary: Origin`, so a shared cache cannot serve one origin's response to another.
4. **Keep it narrow.** `cors` belongs on `guard bearer` API scopes. Cookie-authenticated `guard session` leaves and native shard/procedure routes stay same-origin: the native canonical-`Origin` check (§3.3) is not relaxed by `cors`, and declaring `cors` over a native leaf is rejected at startup. M2 tests the bearer `OPTIONS` preflight (including distinct per-method policies), a trusted-origin POST, an untrusted origin rejected before any layer, and a `topcoat-runtime` WebSocket upgrade from a bearer-CORS-trusted origin rejected with 403.

---

## 3.9 Live-render revocation

Topcoat's `live!` regions stream updates over the HTTP response or a WebSocket ([§5.5](5-system.md#55-live-regions-events-and-coordinated-shutdown)). Admission was decided when the stream opened, but a region can keep running long after that. The contract:

- A running sensitive subscription must **re-decide before each disclosure**, or **terminate** when its session expires or its credential or grant is revoked.
- Authorize normally **before the first emission**. Before **each later emission**, reload the record and authorize with **`.fresh()`**:

  ```rust
  let order = cadre::auth::authorize_owned(cx, ViewOrder, reloaded).fresh().await?;
  ```

  `.fresh()` is available on all three builders (`authorize`, `authorize_owned`, `authorize_tenant`). It is the **un-memoized** path. On every call it re-reads the credential through `AuthStore::session` or `AuthStore::bearer` (using the hash captured at stream open), re-checks expiry against a fresh `Clock::now_utc()`, re-reads `AuthStore::grants` for the target, and then runs the same target rule and `decide`. It neither reads nor updates the request frame's memoized state. A revoked or expired credential is an `Err` (unauthenticated), and the stream terminates on it.
- Plain `authorize` inside the same stream would reuse the frame from when the stream opened (K16), so it is not enough for later emissions. Ordinary handlers never need `.fresh()`.
- A stream also ends **without** an event: the region's `select!` races the next event against credential expiry/revocation and application shutdown ([§5.5](5-system.md#55-live-regions-events-and-coordinated-shutdown)), so an idle region does not outlive its session.
- Rewrites and later socket dispatches get a fresh private frame (K16, §3.11).
- **WebSocket handshake timing.** Topcoat's `RuntimeLayer` sits outside `AuthLayer` and `LimitLayer` ([§4.3](4-forms-data.md#43-error-boundaries-errorlayer-vs-pre-layer-originpolicy)) and upgrades the runtime WebSocket before those layers run on the handshake request. The handshake itself is therefore **not** an admitted request. Each render request carried over the socket is dispatched through the managed stack, including `AuthLayer` and `LimitLayer`, and the region's own proofs are what protect each disclosure.
- A committed stream cannot gain a new HTTP status, redirect header or cookie. Revocation therefore shows up as termination or a replacement emission (for example "session ended"), never as a late 401.

---

## 3.10 Sessions, secrets and clock honesty

### `Profile` and the cookie policy

```rust
// cadre::core
pub enum Profile { Production, Development(LoopbackOrigin), Test }
```

`Profile` has **no `Default`** and is a required argument of `AppServices::new`. `Profile::from_env()` maps an unset or unknown value to **`Production`**, so a missing environment variable can only make an application stricter.

| Profile | Origin | Cookies | Notes |
|---|---|---|---|
| `Production` | `App::build()` fails unless `origin` is `https://` | `__Host-` + `Secure`: `__Host-cadre_guest_csrf`, `__Host-cadre_flash`, Topcoat's `__Host-` session cookie | HSTS on. Redacted 500s (K20). |
| `Development(LoopbackOrigin)` | Loopback host only. `serve` refuses a non-loopback bind. | **Either** local HTTPS (`https://localhost`) with the production names, **or** explicit, disjoint dev names (`cadre_dev_*`) over plain HTTP | Detailed error pages. Never selectable by accident: `LoopbackOrigin` cannot hold a public host. |
| `Test` | `https://…test` | Production `__Host-` names | What `TestApp` uses, so tests exercise the production cookie attributes. |

Browsers reject a `__Host-` cookie that is not `Secure` over HTTPS, so plain-HTTP local development cannot use the production names. Topcoat's default `TokenStore` hard-codes `__Host-` and `Secure` (`topcoat-session-0.12.1/src/token/store.rs:100-102`), so the plain-HTTP development mode installs a **custom dev `TokenStore`** that reads and writes the `cadre_dev_*` names. `Production` and `Test` never read `cadre_dev_*` cookies, so a dev cookie that leaks into another environment is inert.

### Session lifecycle: `cadre::auth::session`

```rust
// cadre::auth::session
pub async fn start<U: Principal>(cx: &Cx, user: &U) -> Result<()>;
pub async fn rotate(cx: &Cx) -> Result<()>;
pub async fn stop(cx: &Cx) -> Result<()>;
pub async fn reauthenticated(cx: &Cx) -> Result<()>;
pub async fn clear_stale(cx: &Cx) -> Result<()>;
```

| Helper | Effect |
|---|---|
| `start(cx, &actor)` | After a successful login. Issues a fresh session (fallible randomness, hashed at rest) **with `reauth_at = now` in the same insert**, revokes any pre-login session and guest identity in the same transaction, then stages the cookie (K19). A fresh login therefore satisfies `rule::recent_auth(d)` without a second call. |
| `rotate(cx)` | On privilege change. Runs the rotation protocol below. |
| `stop(cx)` | Logout. Revokes the current session row and stages cookie removal. |
| `reauthenticated(cx)` | After a password re-prompt. Rotates with `reauth_at = Clock::now_utc()` committed **together with** the replacement and the revocation. |
| `clear_stale(cx)` | User-initiated recovery from a `401` (mounted on a `POST` route with `guard none`, e.g. `POST /session/reset`, linked from the `401` page). Enforces exact canonical `Origin == public_origin` (`403` on mismatch), inspects raw `Cookie` headers + `AuthStore`, and is **generation-safe**: it **refuses (`409`, staging no `Set-Cookie`)** if the presented cookie resolves to a valid active session **or** to a rotated session whose `replaced_by` chain still has an active successor (`revoked_at IS NULL && expires_at > now`)—preventing logout-CSRF and guaranteeing that a late `POST /session/reset` response carrying an old pre-rotation cookie can never delete a freshly rotated replacement cookie under RFC 6265 §4.1.2. Only when the presented cookie is malformed/unparseable, unknown, expired, or terminally revoked with no active successor does it add an **explicit expired cookie** (`Max-Age=0`, empty value, matching `Profile` attributes) via `CookieJar::add` (not `CookieJar::remove`, which is a no-op for malformed entries dropped by `CookieJar::from_request`). |

`start`, `rotate`, `stop` and `reauthenticated` write through the registered `AuthBackend<U>`'s `CredentialIssuer` half to the same persistence the read side uses; `clear_stale` queries `CredentialIssuer`'s lineage check (read-only against that same persistence, writing no session rows) and stages an expired cookie only when no active session or active `replaced_by` successor exists.

### Session rotation: commit first, then stage

Native `topcoat_session::rotate(cx)` reads the old token, generates a new one, **stages it in the token store** and updates request state, then returns the revoked hash and leaves revoking the old row to the application. The cookie is staged **before** the revocation exists. If the application's revocation then fails, the browser holds a new token while the old one is still valid.

`cadre::auth::session::rotate` therefore **does not wrap `topcoat_session::rotate`**. It builds the rotation from primitives:

1. Draw fresh random bytes with **fallible** randomness. A failed draw is an `Err`, never a weak token.
2. Build `Token::new` from those bytes and compute `Token::hash`.
3. In **one immediate writer transaction** (`begin_immediate` on SQLite), insert the replacement row (with `reauth_at` updated for `reauthenticated`, `replaced_by = NULL`) and conditionally consume/revoke the old session row (`UPDATE sessions SET revoked_at = ?1, replaced_by = ?4 WHERE id = ?2 AND token_hash = ?3 AND revoked_at IS NULL AND expires_at > ?1`) requiring **exactly one affected row** before committing (rolling back the entire transaction on 0 affected rows). If two concurrent requests resolved the same old session before rotation, **at most one** matches 1 row and commits a successor; the loser matches 0 rows, rolls back, stages no cookie and fails closed with `401`.
4. Only **after** that commit, stage the new cookie while the jar is still writable (K19).

A failure in steps 1–3 leaves the old session untouched (on pre-commit error) or rejects a losing concurrent rotation, staging nothing. Because `AuthLayer` never emits `Set-Cookie: Max-Age=0` on `401` responses **and** `clear_stale` refuses (`409`, no `Set-Cookie`) whenever `old.replaced_by` leads to an active successor, neither a late stale-cookie `401` nor a concurrent `POST /session/reset` carrying the old cookie can ever clear the winner's freshly rotated cookie even when applied out of order after the rotation response. M2 tests a concurrent rotation race (single winner, loser gets `401` with no staged cookie), out-of-order late stale-cookie `401` arrival (no `Set-Cookie`), out-of-order concurrent `POST /session/reset` arrival sequenced via barrier after rotation commits (`409` with no `Set-Cookie`, applied after the rotation response, leaving the new session authenticating with `200`), and a pre-commit failure (old session remains valid, no cookie staged). Database commit and browser receipt **cannot be atomic**: if cookie delivery fails after the commit (the connection drops, or a stream was already committed), the old token is already revoked (`replaced_by = Some(new)`). While that unreceived successor remains active, `clear_stale` deliberately refuses (`409`) so no race can delete a live rotated cookie; the affected browser recovers by clearing site cookies or after the successor expires/is revoked from another session. Cadre chooses this on purpose: failing closed without breaking concurrent rotations is strictly safer than keeping two tokens valid or racing cookie deletion.

### Token hygiene (K10–K12)

- Persist only **SHA-256 hashes** of high-entropy session, bearer, reset and magic-link tokens. Passwords use a password hash (Argon2id).
- Redact secrets from `Debug`/`Display`, from URLs in logs and traces, and from flash and job diagnostics. Single-use tokens are redeemed **transactionally**.
- Argon2id hashing, verification and rehashing go through **bounded admission** plus `tokio::task::spawn_blocking`. When admission saturates it fails predictably and does not queue without limit.
- A login for an unknown account runs a **dummy verification** with comparable configured cost and returns the same public failure as a wrong password. This guarantees comparable *work and response shape*. End-to-end timing equality has **not** been proved.
- Login and form redirects use a parsed, validated, same-application local target (K14). Cadre rejects external authorities, scheme-relative paths, backslashes, control characters and ambiguous encodings. A Referer is validated before any local path is derived from it. Invalid targets fall back to a typed route.

### Clock ownership

| Owner | Rule |
|---|---|
| `cadre-auth`, signed URLs, flash | Inject UTC wall time (`Clock::now_utc`) for stored deadlines. Use `Clock::monotonic` for process-local intervals. Expiry is `now >= expires_at`. |
| Native `topcoat-session` expiry, `jiff::Timestamp::now()` | Read **system time**. Cadre compares its *own* persisted deadlines through `Clock`, and `TestClock` does **not** control native expiry. |

Application code never calls `Timestamp::now()`, `Instant::now()` or `SystemTime::now()`. The shipped `clippy.toml` disallows them ([§4.5](4-forms-data.md#45-zero-docker-testing-cadre-testkit), [§7.3](7-boundaries.md#73-clock-ownership)).

### Signed URLs (K27)

`SignedUrl` verifies a full HMAC-SHA256 tag in constant time ([§2.8](2-dsl.md#28-signed-urls-k27)). The tag covers a versioned, length-framed encoding of: audience, stable leaf name, actual method, canonical concrete path and application query, key ID, and expiry. Verification requires unique decoded query names, deterministic order and encoding, exactly one each of `kid`/`exp`/`sig`, a valid key ID, a bounded positive TTL, checked arithmetic, and `now < exp` in Unix seconds. Reserved fields are removed before DTO decoding, and noncanonical paths or encodings are rejected. The allowlist is **GET/HEAD only** (POST, PUT, PATCH, DELETE and OPTIONS leaves are rejected), and a GET signature does not cover HEAD. **Replay is possible until expiry.** One-use operations need transactional redemption, and sensitive state changes require a separately authorized submission. `RouteHandle::signed(cx, ttl)` fails on an unsupported leaf. `HeadersLayer` sends `Referrer-Policy: no-referrer` and `Cache-Control: private, no-store` on signed leaves (§3.8).

---

## 3.11 Request memoization (K16)

- At most **one** credential and principal resolution per dispatch, stored in the private request frame.
- Same-target previews, accessors and proofs reuse that frame. `.fresh()` (§3.9) and `recheck` (§3.5) are the two deliberate exceptions: the first re-reads outside the frame, the second re-reads inside a transaction.
- Cross-tenant previews and cross-target `authorize` calls may cost one more `grants` lookup per distinct actor/target, memoized for the request.
- Rewrites and later socket dispatches are **fresh** decisions. Cadre's **private admission and memoization frame** is created fresh for each dispatch, and no resolved principal, grant set or admission result carries over.
- Topcoat itself does carry some transport and request inputs across, and Cadre does not hide that. A rewrite keeps the caller-supplied and rewrite values, the original request parts and the client IP. A run over a runtime socket inherits the inputs the handshake permits (the handshake's request parts, including its cookies). The fresh frame re-resolves the credential from those inputs, so a credential revoked since the handshake fails resolution.
- Background jobs have **no request frame at all**. They authorize through `JobCx`, never through the functions in this chapter ([§5.4](5-system.md#54-background-jobs-transactional-outbox--scheduler)).

---

## 3.12 Contracts this chapter owns

| ID | Summary | Gate |
|---|---|---|
| K01 | Explicit or inherited access on every leaf. A missing admission frame fails closed before user code. | M1/M2 |
| K06 | Native POST keeps baked identity. Shard operations authorize on both paths. A native POST that returns `Ok` without a proof or `global_only` is a 500. | M0/M2 |
| K07 | Target-aware, three-valued `.can(cx)` over access expression, target membership and target-guard identity. Cross-guard identity is unknown. CSRF, quota and body are dispatch checks. Failures propagate. | M2 |
| K10–K14 | Token hashing, Argon2id admission, dummy verification, bearer intersection, local redirects | M2 |
| K15 | Only `cadre-auth` mints `Authorized`, `Granted` and `TenantProof`. Mutations consume an action-specific proof and `recheck` in the transaction. Write proofs fail closed on safe methods. | M2 (incl. wrong-action compile failure, record/tenant substitution, file-backed two-connection revocation) |
| K16 | One resolution per dispatch | M2 |
| K27 | Signed-URL canonical HMAC, GET/HEAD only | M1 (canonical signing vectors) |

None of these has passed a gate yet. They are acceptance conditions, not observations.
