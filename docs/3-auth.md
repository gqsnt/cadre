# 3. Authentication, Roles, Permissions & Policies

*Cadre design · chapter 3 · [index](../README.md) · prev: [2. The `router!` DSL](2-dsl.md) · next: [4. Forms, Data & Testing](4-forms-data.md)*

How Cadre handles identity, multi-guard sessions/tokens, typed RBAC, multi-tenant memberships, record-level policies, and compile-time capability proofs—so backend enforcement and frontend UI gating can never drift apart.

---

## 3.1 Core principles

1. **Fail closed at compile time.** Every page, route, shard, and procedure in `router!` must declare or inherit an `access` rule.
2. **One check, two sides.** `App::admin().orders().refund(id).can(cx)` runs the **exact same `AccessRule`** that `AuthLayer` enforces on the `POST` request.
3. **Never block the Tokio runtime.** Password hashing (`argon2`) always runs via `tokio::task::spawn_blocking`.
4. **Never store raw secrets.** Session tokens, API bearer tokens, magic links, and password reset tokens are stored **only as SHA-256 hashes** (`topcoat::session::TokenHash` or `cadre::auth::TokenHash`).
5. **Separate coarse route access from fine-grained record policies.** Route `Access` runs before handlers (and powers `.can(cx)` with zero DB queries); `Policy<R>` runs once a record is loaded and returns an unforgeable proof token.

---

## 3.2 Multi-guard identity (`Guard`)

A real app rarely has only one way to authenticate. Cadre supports multiple explicit guards while preventing **guard confusion** (for example, an API endpoint accidentally accepting a browser session cookie without CSRF awareness):

| Guard | Transport | Storage | CSRF model |
|---|---|---|---|
| **`Guard::Session`** | Topcoat's `topcoat::session` cookie (`__Host-`, `Secure`, `HttpOnly`, `SameSite=Lax`) | Toasty `Session` model (or custom `AuthStore`) | Protected by Topcoat's `OriginPolicy` |
| **`Guard::Bearer`** | `Authorization: Bearer <prefix>_<secret>` | Toasty `ApiToken` model (SHA-256 hash + allowed scopes + expiry) | Stateless header (not sent automatically by browser) |
| **`Guard::Custom`** | mTLS, webhook HMAC, signed URL, etc. | Application-defined `Authenticator` trait | Defined by guard |

- `scope admin { access Authenticated; }` defaults to `Guard::Session` when `format Html`, and `Guard::Bearer` when `format Json`—or you declare it explicitly (`access Guard::Session;` / `access Guard::Bearer;`).
- **Session vs API token isolation:** By default, a `format Json` API scope does **not** accept browser cookies unless explicitly configured (`access AnyGuard(&[Guard::Bearer, Guard::Session])`), preventing accidental cross-origin cookie auth on API routes.

---

## 3.3 Session lifecycle & security hygiene

Built directly on Topcoat `0.12.1`'s `topcoat::session` ([seams.md](seams.md)):

### Opinionated Toasty models (opt-in, replaceable via `AuthStore`)

```rust
#[derive(Debug, toasty::Model)]
pub struct Session {
    #[key]
    pub token_hash: Vec<u8>,       // SHA-256 of Topcoat's 32-byte random token
    #[index]
    pub user_id: String,           // matches Principal::Id serialized
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    pub last_refreshed_at: Timestamp,
    pub reauthenticated_at: Timestamp, // for sudo / recent-auth checks
    pub user_agent: Option<String>,
    pub ip_prefix: Option<String>, // privacy-preserving audit hint
}

#[derive(Debug, toasty::Model)]
pub struct ApiToken {
    #[key]
    pub token_hash: Vec<u8>,       // SHA-256 of raw bearer token
    #[index]
    pub user_id: String,
    pub name: String,
    pub prefix: String,            // e.g. "cdr_live_9f3a" for UI display
    pub scopes: Vec<String>,       // narrows user permissions, never widens them
    pub expires_at: Option<Timestamp>,
    pub last_used_at: Option<Timestamp>,
}
```

### Hardened defaults baked into `cadre-auth`
1. **Session fixation immunity:** `auth::sign_in(cx, &user)` always calls `topcoat::session::start(cx)` to mint a brand-new token.
2. **Privilege-change rotation:** Password change, MFA enrollment, or email change calls `auth::rotate(cx)` (`topcoat::session::rotate(cx)` + atomic DB swap) and offers `auth::revoke_other_sessions(cx, user_id)`.
3. **Throttled sliding expiration:** `AuthLayer` refreshes `expires_at` only when more than **25% of `SessionLifetime`** has elapsed (and always **before** any response streaming begins, obeying Topcoat's cookie-seal rule!). This avoids writing `UPDATE sessions` on every `GET` request.
4. **Password hashing (`argon2`):**
   - Uses Argon2id with OWASP-recommended parameters inside `spawn_blocking`.
   - On unknown-email login attempts, runs a constant-time dummy Argon2 verify against a pre-hashed sentinel so response timing does not leak account existence.
   - Transparently re-hashes on login when parameters upgrade (`needs_rehash`).
5. **Recent-auth ("sudo mode"):** Sensitive actions (`change_email`, `delete_account`, `create_api_token`) can require `access RecentAuth::within(Duration::from_mins(15))`, prompting password/passkey re-confirmation without logging the user out.
6. **OAuth2 / OIDC & Magic Links:**
   - Thin adapters over `oauth2` / `openidconnect` using PKCE (`S256`) and storing `state` + `nonce` + PKCE verifier in an encrypted Topcoat `cookie_store` cookie (10-minute TTL).
   - Magic links and password resets use single-use, short-lived, SHA-256-hashed tokens invalidated atomically inside a Toasty transaction.
7. **Open-redirect protection:** When `AuthLayer` redirects an unauthenticated browser `GET` to `/login?next=...`, `auth::safe_next(next)` accepts **only** relative paths starting with a single `/` (rejecting `//evil.com`, `https://...`, and control characters).

---

## 3.4 Typed roles, permissions & token narrowing

No stringly-typed `"billing:refund"` scattered across the codebase. Applications define small, exhaustive Rust enums and implement `Principal`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role { Admin, Support, Member }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Perm { OrdersRead, OrdersWrite, BillingRefund, UsersManage }

pub trait Principal: Send + Sync + Clone + 'static {
    type Id: Eq + Hash + Clone + Send + Sync + 'static;
    type Role: Eq + Hash + Copy + Send + Sync + 'static;
    type Perm: Eq + Hash + Copy + Send + Sync + 'static;

    fn id(&self) -> &Self::Id;
    fn has_role(&self, role: Self::Role) -> bool;
    fn has_perm(&self, perm: Self::Perm) -> bool;
}
```

### Critical invariant: API tokens narrow, never widen
When a request authenticates via `Guard::Bearer`, Cadre loads both the `User` and the `ApiToken` scopes:
- `effective.has_perm(p)` is **`user.has_perm(p) && token.allows(p)`**.
- If an admin removes a user's `BillingRefund` role, every API token that user previously minted loses `BillingRefund` immediately—zero stale privilege escalation.

### Multi-tenancy (Org / Workspace roles)
For multi-tenant SaaS apps where Alice is `Role::Admin` in Org A and `Role::Viewer` in Org B:
- Attach a `TenantLayer` to `scope org { path "/orgs/{org_id}"; layer TenantLayer; ... }`.
- `TenantLayer` loads the `(User, Membership)` once per request into `Cx` (returning `404` when the user is not a member of `org_id`, preventing tenant ID enumeration).
- Scoped permission checks implement `TenantPrincipal` against that active `Membership`.
- On the frontend, `App::org(other_org.id).billing().can(cx)` evaluates against the active tenant—or accepts `.in_tenant(&membership)` when rendering a cross-org switcher!

---

## 3.5 The `Access` algebra & failure responses

Every `access` directive in `router!` takes any value implementing `AccessRule`:

| Rule | Meaning |
|---|---|
| `Public` | Explicitly open to everyone (including anonymous). |
| `GuestOnly` | Only unauthenticated visitors (signed-in users redirect to home/dashboard). |
| `Authenticated` | Must have a valid identity from the scope's guard. |
| `Role(Role::Admin)` | Requires `principal.has_role(Role::Admin)`. |
| `Perm(Perm::BillingRefund)` | Requires `principal.has_perm(Perm::BillingRefund)`. |
| `AnyOf([r1, r2])` | Passes if any inner rule passes. |
| `AllOf([r1, r2])` | Passes only if all inner rules pass (also the default when nesting `access` in child scopes!). |
| `RecentAuth::within(dur)` | Requires recent password/passkey verification on the current session. |
| `Custom(predicate)` | Async predicate `async fn(&Cx) -> Result<bool>` for app-specific rules (feature flags, IP allowlists). |

### Uniform failure behavior (by route kind & format)

| Route kind / format | Unauthenticated (`401`) | Unauthorized (`403`) | `GuestOnly` hit while signed in |
|---|---|---|---|
| `PAGE` (`Html`) | `303 See Other` → configured login route with safe `?next=...` | `403` HTML error page | `303 See Other` → configured home/dashboard |
| `POST`/`PUT`/`DELETE` (`Html` form) | `303 See Other` → login (never replays `POST` silently!) | `403` HTML error page | `303 See Other` → home |
| `format Json` (API) | `401 Unauthorized` (RFC 9457 JSON) | `403 Forbidden` (RFC 9457 JSON) | `403 Forbidden` (RFC 9457 JSON) |
| `shard` / `procedure` | `401 Unauthorized` (never returns login HTML into a shard/procedure!) | `403 Forbidden` | `403 Forbidden` |

---

## 3.6 Resource policies (`Policy<R>`) & unforgeable proofs

Coarse route rules (`Perm::OrdersWrite`) cannot answer *"Does Alice own Order #42, and is Order #42 still refundable?"* That belongs to `Policy<R>`:

```rust
pub enum Decision {
    Allow,
    Deny, // -> 403 Forbidden
    Hide, // -> 404 Not Found (anti-IDOR: hides record existence across tenants)
}

pub trait Policy<R>: Send + Sync {
    type Actor: Principal;
    type Action: Copy + Send + Sync;

    fn decide(&self, actor: &Self::Actor, action: Self::Action, resource: &R) -> Decision;
}
```

### Unforgeable capability proofs (compile-time enforcement in domain code)
`cadre-auth` defines two zero-cost proof types with **private fields** so application code cannot fabricate them:
- `Auth<U>` — proves the request is authenticated as `&U`.
- `Authorized<R, A>` — proves `Policy<R>::decide` returned `Decision::Allow` for action `A` on this exact record `R` (carrying the record ID / phantom marker).

```rust
// Domain service refuses to compile without proof:
pub async fn issue_refund(
    cx: &Cx,
    _proof: &Authorized<Order, OrderAction>,
    order: &Order,
    reason: &str,
) -> Result<()> { ... }
```

Even if a developer calls `issue_refund` from a `#[shard]`, a `#[procedure]`, a background job, or a new API route, the Rust compiler **forces** them to pass through `authorize(cx, &OrderPolicy, OrderAction::Refund, &order).await?` first.

---

## 3.7 Request memoization & caching

- `AuthLayer` resolves the current `Session` / `ApiToken` + `User` + roles/perms **at most once per request** and stores the result in `Cx`.
- Calling `App::admin().orders().refund(id).can(cx).await?` 20 times while rendering a table or sidebar performs **zero extra database queries**—it reads the already-resolved principal in `Cx`.
- For high-traffic apps, `ToastySessions` accepts an optional `cadre-cache` layer (`SessionCache`) keyed by `token_hash` with a short TTL (e.g., 30–60s) and immediate invalidation on `sign_out`, `rotate`, `revoke_all`, or role change.
