# 2b. Diagnostics catalog

*Cadre design · chapter 2b · [index](../README.md) · [North Star](0-north-star.md) · grammar and semantics: [2. The `router!` DSL](2-dsl.md) · upstream: [seams](seams.md)*

> [!NOTE]
> **Status — Deferred V2 Exploration.** Because `router!` / `subrouter!` proc macros are deferred ([0. North Star](0-north-star.md#01-how-we-build-cadre-raw--modular-refinement--macros-last)), this catalog is preserved as reference material for diagnostic standards (span precision, remedies in messages, `trybuild` readability) rather than an active Day-1 macro requirement.

For the quick-reference table of compile-time (C), build/startup (B) and silent (S) rules, see [rules.md](rules.md). The [C1–C8 phase matrix](2-dsl.md#c1c8-phase-matrix) explains which checks cross a mount at compile time.

This catalog specifies diagnostic contracts for `router!`, `subrouter!` and the generated tree. Cadre is a pre-code design. Message templates below are targets for M1 fixtures. Rust owns the wording of trait-bound, const-evaluation and handler type errors.

---

## How diagnostics are emitted

| Phase | Owner | Observable result and M1 fixture |
|---|---|---|
| C · expansion | `cadre-macros` | `syn::Error` emits `compile_error!` at a declaration in one invocation. Verify with a compile-fail fixture. |
| C · Rust type check | rustc | A generated trait obligation or adapter call fails. Verify the failure class with `trybuild`. |
| C · const evaluation | The application's unconditional `const _: ()` calls concrete fragments' inherent `__check` | The assembled tree fails to compile even if its handles are unused. Compile the parent against the separate fragment crate. |
| B · materialization | `App::router_builder()?` | Return `Err` for an invalid managed registration plan, before calling Topcoat's consuming `build`. |
| B · managed startup | `App::build(services)` or `cadre::app::build_from(routes, services)` | Return `Err` for incompatible materialized values or services before serving requests. |
| Request / navigation | Extractors, admission, handles | Dispatch through the built router or materialize the typed URL/request and observe the specified response or error. |

Expansion combines independent errors in one invocation with `syn::Error::combine`. Each Cadre-owned expansion message starts with `cadre[Cn]:` and includes its remedy in the message. A local error points to the offending token. A cross-crate const failure identifies the failed invariant in the fragment and the generated call at the mount. A builder error can identify both fully qualified occurrences (`org.orders.refund`, for example) including their mount chains. Braced placeholders in message templates are substitutions.

Except for inputs marked *full input* or *fragment*, insert each snippet at `// SNIPPET` in this scaffold. Named handlers, DTOs, policies and layers stand for application definitions satisfying the corrected input.

```rust
use cadre::auth::rule;

cadre::router! {
    pub router App {
        principal Actor;
        guard session;
        access rule::authenticated();
        PAGE home() "/" => pages::home;
        // SNIPPET
    }
}
```

---

## C1 — fail-closed access

**Phase:** expansion for C1-01, root const evaluation for C1-02. **Verification:** compile-fail fixtures. **Contract:** K01.

### C1-01 Leaf without effective access

*Full input:*

```rust
cadre::router! {
    pub router App {
        principal Actor;
        guard session;
        scope orders {
            PAGE index() "/orders" => orders::index;
        }
    }
}
```

- **Span:** the leaf ident (`index`). For a native leaf, the marker path (`admin::search_results`).
- **Text:** ``cadre[C1]: leaf `{leaf}` has no effective `access` rule; add `access …;` to the leaf or an enclosing scope (use `access rule::public();` to admit guests explicitly)``
- **Fix:** add `access rule::authenticated();` to `scope orders`, or `access rule::public();` to the leaf.

An `access` that appears only on a sibling or child scope does not count, and the check applies equally to `PAGE`, HTTP routes, `shard` and `procedure`.

### C1-02 Access hole through a mount

*Full input, with the fragment compiled separately:*

```rust
cadre::subrouter! {
    pub subrouter OrdersRouter {
        principal Actor;
        PAGE index() "/orders" => handlers::index;
    }
}
cadre::router! {
    pub router App {
        principal Actor;
        guard session;
        mount orders => orders::OrdersRouter;
    }
}
```

The child can validly inherit a rule. The root's unconditional const calls `OrdersRouter::__check(parent)` and fails for the unprotected `orders.index` occurrence. Verify a compile failure even with no call to `App::orders()`. Put `access rule::authenticated();` on the mounting branch or declare the intended rule inside the fragment. The same check applies to a native marker reachable through a mount.

---

## C2 — inheritance table

**Phase:** expansion checks local declarations. At mounts, root const evaluation checks inherited structure and rustc checks type obligations. Materialized values are checked at managed startup. **Verification:** C2-01–C2-08 cover local declarations, C2-09 expression types, C2-10 leaf structure and the Rust fallback bound, and C2-11–C2-13 the fragment interface, metadata and CORS. **Contract:** K02. [Inheritance table](2-dsl.md#23-inheritance-table)

### C2-01 Missing or misplaced `principal`

*Full input:*

```rust
cadre::router! { pub router App { guard session; access rule::public(); PAGE home() "/" => pages::home; } }
```

- **Span:** the tree ident `App` when `principal` is missing. When `principal` appears in a scope or a second time, the extra `principal` keyword.
- **Text (missing):** ``cadre[C2]: router `{tree}` must declare `principal <Type>;` as its first item``
- **Text (misplaced or repeated):** ``cadre[C2]: `principal` may appear once, as the first item of the root; remove this declaration``
- **Fix:** write `principal Actor;` once, as the first item of each router or fragment.

### C2-02 `override` on a directive that cannot be overridden

Input A:

```rust
scope admin {
    override layer AuditLayer::new();
    PAGE dashboard() "/admin/dashboard" => admin::dashboard;
}
```

Input B:

```rust
scope admin {
    override path "/admin";
    PAGE dashboard() "/dashboard" => admin::dashboard;
}
```

- **Span:** the `override` keyword.
- **Text:** ``cadre[C2]: `{directive}` cannot be overridden; `override` applies to replace inherited policy values or metadata``
- **Fix:** drop `override`. Layers append inside ancestors and cannot be removed. To skip an outer layer, move the leaf to a sibling scope. `path`, `tenant` and `on_invalid` take no `override`. Use `override meta` for an inherited key.

### C2-03 `override` without an explicit inherited declaration

*Full inputs* (each a separate case; the ancestor value is the implicit default):

```rust
// Input A — ancestor format is the implicit Html
cadre::router! { pub router App { principal Actor; guard bearer; access rule::authenticated();
    scope api { override format Json; GET me() "/api/me" -> MeDto => api::me; } } }
// Input B — no ancestor limit
cadre::router! { pub router App { principal Actor; guard session; access rule::authenticated();
    scope print { override limit none; PAGE a() "/a" => print::a; } } }
// Input C — ancestor guard is the implicit none
cadre::router! { pub router App { principal Actor; access rule::authenticated();
    scope api { override guard bearer; format Json; GET me() "/api/me" -> MeDto => api::me; } } }
```

- **Span:** the `override` keyword.
- **Text:** ``cadre[C2]: `override {directive}` has no explicit inherited `{directive}` to replace; write `{directive} …;` without `override` to set the first value``
- **Fix:** A: `format Json;`. B: delete `override limit none;`, because limits are already disabled by default. C: `guard bearer;`.

### C2-04 Bare single value over an explicit inherited value

Input A:

```rust
scope api {
    format Json;
    scope v1 {
        format Json;               // identical spelling is still an error
        GET me() "/api/v1/me" -> MeDto => api::me;
    }
}
```

Input B:

```rust
scope api {
    limit RateLimit::per_min(FIVE);
    scope v1 {
        limit RateLimit::per_min(TEN);
        GET status() "/api/v1/status" => api::status;
    }
}
```

- **Span:** the directive keyword (`guard`, `format`, `limit`, `body_limit` or `cors`) of the nested declaration.
- **Text:** ``cadre[C2]: `{directive}` is already set explicitly by `{ancestor}`; write `override {directive} …;` to replace it``
- **Fix:** A: delete the redundant inner `format Json;`. B: use `override limit RateLimit::per_min(TEN);` to replace the quota, or `override limit RateLimit::both(a, b);` for an explicit composition. `both` has no implicit parent operand.

### C2-05 Repeated single-valued directive at one node

```rust
scope orders {
    body_limit 64 * 1024;
    body_limit 128 * 1024;
    PAGE index() "/orders" => orders::index;
}
```

- **Span:** the second directive keyword.
- **Text:** ``cadre[C2]: `{directive}` is declared twice in `{node}`; set it once here``.
- **Fix:** choose the byte cap at this node. To give a child a different cap, declare `override body_limit 128 * 1024;` there.

The same duplicate check applies to `guard`, `format`, `limit` and `cors`. At a single node only `layer` and `meta` may repeat, with distinct local fields for `meta`. Combine two local access conditions in one expression, for example `rule::role(Role::Admin) & rule::recent_auth(duration)`.

### C2-06 Reserved `none` without `override`

Input A / Input B:

```rust
scope print { layout none; PAGE a() "/a" => print::a; }   // A
scope print { limit none;  PAGE a() "/a" => print::a; }   // B
```

- **Span:** the `none` token.
- **Text:** ``cadre[C2]: `none` is reserved; write `override {directive} none;` to clear an inherited `{directive}` ``
- **Fix:** remove the directive in the scaffold above. Beneath an explicitly declared layout or quota use `override layout none;` or `override limit none;`. C2-03 requires an explicit inherited declaration. The transport `guard none;` is valid as a first guard.

### C2-07 Invalid `tenant` binding

Input A (not a local capture):

```rust
scope org(org_id: OrgId) {
    path "/orgs/{org_id}";
    tenant org;
    PAGE home() "/" => org::home;
}
```

Input B (rebinding beneath a valid parent tenant; the child capture is required and has type `OrgId`, so only the rebinding is wrong):

```rust
scope org(org_id: OrgId) {
    path "/orgs/{org_id}";
    tenant org_id;
    scope branch(branch_org: OrgId) {
        path "/branches/{branch_org}";
        tenant branch_org;
        PAGE show() "/" => branches::show;
    }
}
```

- **Span:** the ident after `tenant`.
- **Text (not a capture):** ``cadre[C2]: `tenant {name}` must name a required capture declared on this scope``
- **Text (rebinding):** ``cadre[C2]: tenant is already bound to `{name}` by scope `{ancestor}`; a tenant binding cannot be rebound``
- **Fix:** A: `tenant org_id;`. B: delete `tenant branch_org;` (the leaf stays under tenant `org_id`), or move `scope branch` out of `scope org` if it is its own tenant.
- **Optional captures** cannot reach this check: `scope org(org_id?: OrgId)` is a capture grammar error, [C3-14](#c3-14-optional-path-or-scope-capture).
- **Rust phase:** a capture whose type is not `U::TenantId` fails as an ordinary rustc type mismatch on the generated tenant binding.

### C2-08 Unsupported `format` value

```rust
scope api { format Xml; GET me() "/api/me" => api::me; }
```

- **Span:** the token after `format`.
- **Text:** ``cadre[C2]: `format` accepts only `Html` or `Json`; use `override format none;` to clear an explicit inherited format``
- **Fix:** `format Json;`. Day 1 has no custom format.

### C2-09 Expression type errors (Rust phase)

`access 42;`, `limit "fast";` or `layer some_fn;` (where `some_fn` is not a `Layer`) type-check against `AccessRule<U>`, the quota value and `topcoat::router::Layer` respectively. rustc reports these errors. Their wording and span are rustc's. **Verification:** `trybuild/rustc`, one input per expression.

### C2-10 Misplaced `on_invalid` or wrong target

Input A (no validated form body):

```rust
POST archive(id: OrderId, input: ArchiveForm) "/orders/{id}/archive" => orders::archive {
    body form_raw(input);
    on_invalid App::home();
}
```

Input B (non-HTML leaf):

```rust
scope api {
    format Json;
    POST create(input: CreateDto) "/api/orders" => api::create {
        body json(input);
        on_invalid App::home();
    }
}
```

Input C (target is not a PAGE handle; the leaf itself is valid):

```rust
PAGE show(id: OrderId) "/orders/{id}" => orders::show;
POST refund(id: OrderId, input: RefundForm) "/orders/{id}/refund" => orders::refund {
    body form(input);
    on_invalid App::refund(id);     // a POST handle
}
```

- **Phase:** A and B expansion (`trybuild/expansion`); C Rust type check (`trybuild/rustc`). In a mounted fragment, root const evaluation also checks an inherited format.
- **Span:** A, B: the `on_invalid` keyword. C: rustc's.
- **Text (A, B):** ``cadre[C2]: `on_invalid` on `{leaf}` requires a validated `body form(..)` and effective `format Html` (found {body_mode_or_format}); remove `on_invalid` ``
- **C (rustc class):** trait bound `cadre::router::PageHandle` not satisfied by the POST/`Json`/native handle type.
- **Fix:** A: `body form(input);` with a validated `ArchiveForm`, or remove `on_invalid`. B: remove `on_invalid`; JSON validation failures return the 422 `errors` map. C: `on_invalid App::show(id);`. In a fragment use `on_invalid |nav| nav.show(id);`. Rust checks the single navigation argument and the returned GET HTML `PageHandle`; a closure returning `nav.refund(id)` fails the same bound.

### C2-11 Fragment capture, principal or tenant mismatch

Start with the `OrdersRouter` and mounting scope in the [composition example](2-dsl.md#29-modular-composition-subrouter-and-mount). Each row changes one side of that interface.

| Single change | Compile-time failure class | Fix |
|---|---|---|
| Mount under a distinct `another_crate::Actor` | Rust cannot satisfy `Fragment<another_crate::Actor, (OrgId,)>`. | Use the same principal type on both sides. |
| Import `OrderId` where the parent supplies `OrgId`, omit a capture, or reorder distinct types | `Fragment<Actor, Captures>` fails for the parent's ordered tuple. | Declare the full tuple in outer-to-inner order. |
| Rename `org_id`, swap two same-typed IDs, or import a scalar as `*org_id: OrgId` | The concrete `__check` sees a different name, position or scalar/catch-all kind. | Match the parent's capture declarations exactly. |
| Keep the `OrgId` capture but remove `tenant org_id;`, or bind a different same-typed slot | Const evaluation fails at `requires tenant org_id;`. | Bind that exact slot on the ancestor that declares it. |
| Bind a fresh local `tenant` inside a fragment below an already bound parent | Const evaluation fails on tenant rebinding. Rust separately checks each binding against the principal's `TenantId`. | Inherit the established tenant, or mount under a compatible branch. |

### C2-12 Metadata key replaced without `override meta`

A parent declares `meta orders_meta;` and a mounted child declares `meta refund_meta;`. If both values set the key `title`, the child must write `override meta refund_meta;` to replace the inherited title. Other inherited keys survive. At the same node each key may be set once.

- **Diagnostic target** — the second declaration and the inherited key's owner. `cadre[C2]: metadata field {key} is inherited from {ancestor}; use override meta to replace it`.
- **Verification** — reject a locally evident duplicate at expansion. For keys supplied by opaque Rust expressions, build the tree and check B-C2-5 after evaluating them. The const checker does not execute user expressions.

### C2-13 Conflicting CORS declarations

If a parent declares `cors orders_api_cors;` and a mounted child declares `cors restricted_orders_cors;`, the child must use `override cors restricted_orders_cors;` or inherit the first policy. Two `cors` declarations on the same node also fail. Rust checks the expression against `CorsPolicy`.

- **Verification** — use C2-04 for a bare child declaration and C2-05 for a duplicate at one node. For inheritance across crates the unconditional `__check` checks the explicit slot. Include `override cors none;` as a valid clear under an explicit policy.
- **Preflight route** — the effective policy supplies a public `OPTIONS` handler for negotiation. A collision with an explicit `OPTIONS` for the same path is a C5 endpoint conflict. No last-writer-wins origin widening is permitted.

---

## C3 — complete, one-to-one parameter binding

**Phase:** expansion for local bindings. At mounts the const walk checks imported names/kinds, terminal catch-alls and inherited format. Rust checks extractor, validator and encoder bounds. Concrete values are checked at URL construction or dispatch. **Verification:** C3-01–C3-11, C3-14–C3-16, and C3-17 (explicit `query { … }` maps) `trybuild/expansion`; C3-12 `trybuild/rustc`; C3-13 dispatch tests; C3-17 whole-query DTO signed-path cases at outbound `signed()` and inbound `SignedUrl` dispatch tests. **Contract:** K03.

### C3-01 Path capture not declared

```rust
PAGE show() "/orders/{id}" => orders::show;
```

- **Span:** the path string literal.
- **Text:** ``cadre[C3]: path capture `{name}` in `{path}` is not declared; add `{name}: Type` to the signature of `{leaf}` or to an enclosing scope's captures``
- **Fix:** `PAGE show(id: OrderId) "/orders/{id}" => orders::show;`

### C3-02 Declared input with no wire source

```rust
PAGE index(status?: OrderStatus) "/orders" => orders::index;
```

- **Span:** the parameter ident (`status`).
- **Text:** ``cadre[C3]: input `{name}` of `{leaf}` is not bound to any source; bind it with a path capture, `query`, `header`, `cookie` or `body` ``
- **Fix:** add `{ query { status; } }`.

### C3-03 Input bound more than once

```rust
POST refund(id: OrderId, input: RefundForm) "/orders/{id}/refund" => orders::refund {
    query { id; }
    body form(input);
}
```

- **Span:** the second binding (here `id` inside `query`).
- **Text:** ``cadre[C3]: input `{name}` of `{leaf}` is already bound by {first_source}; each input binds to exactly one source``
- **Fix:** remove `query { id; }`. The path capture already binds `id`.

### C3-04 Wire entry names an unknown input

```rust
PAGE index(status?: OrderStatus) "/orders" => orders::index {
    query { state; }
}
```

- **Span:** the unknown ident (`state`).
- **Text:** ``cadre[C3]: `{name}` is not an input of `{leaf}`; wire entries must name a signature input (use `"{wire}" = {input};` to rename)``
- **Fix:** `query { "state" = status; }` or `query { status; }`.

### C3-05 Duplicate wire alias

```rust
PAGE search(search?: String, term?: String) "/search" => pages::search {
    query { "q" = search; "q" = term; }
}
```

- **Span:** the second string literal.
- **Text:** ``cadre[C3]: wire name `{wire}` is bound twice in `{map}` for `{leaf}` ``
- **Fix:** `query { "q" = search; "t" = term; }`.

### C3-06 Case-insensitive header collision

```rust
GET probe(token?: String, token2?: String) "/probe" => ops::probe {
    header { "X-Request-Token" = token; "x-request-token" = token2; }
}
```

- **Span:** the second string literal.
- **Text:** ``cadre[C3]: header `{wire}` collides case-insensitively with `{other}` in `{leaf}` ``
- **Fix:** `GET probe(token?: String) "/probe" => ops::probe { header { "X-Request-Token" = token; } }`, with `token2` removed from the signature and handler.

### C3-07 Whole-query binding mixed with field mapping

```rust
GET export(filter: OrderFilter, page?: u32) "/orders/export" -> OrderSummary => orders::export {
    format Json;
    query(filter);
    query { page; }
}
```

- **Span:** the second query binding.
- **Text:** ``cadre[C3]: `query({name})` binds the whole query string and cannot be combined with field-mapped `query { … }` in `{leaf}` ``
- **Fix:** move `page` into `OrderFilter`, or use field mapping for every query input. `query_raw(q)` has the same exclusivity rule as `query(q)`.

### C3-08 Unknown or cyclic part

Input A (unknown):

```rust
scope admin { part paging(page?: u32) { query { page; } } }
PAGE index(..paging) "/orders" => orders::index;   // `paging` is declared only inside `admin`
```

Input B (cycle):

```rust
part a(..b) { }
part b(..a) { }
PAGE index(..a) "/orders" => orders::index;
```

- **Span:** the ident after `..`.
- **Text (unknown):** ``cadre[C3]: part `{name}` is not visible here; parts are lexical and must be declared in this node or an enclosing one``
- **Text (cycle):** ``cadre[C3]: part `{name}` expands into itself via {chain}``
- **Fix:** A: move `part paging` to the root. B: give one part concrete fields, e.g. `part a(page?: u32) { query { page; } }`.

### C3-09 Shadowed or duplicate generated name

Input A (leaf/leaf):

```rust
scope orders {
    PAGE show(id: OrderId) "/orders/{id}" => orders::show;
    GET show(id: OrderId) "/orders/{id}/json" -> OrderDto => orders::show_json { format Json; }
}
```

Input B (leaf/scope):

```rust
scope orders {
    PAGE show(id: OrderId) "/orders/{id}" => orders::show;
    scope show { PAGE help() "/orders/help" => orders::help; }
}
```

Input C (leaf input repeats an inherited capture):

```rust
scope org(org_id: OrgId) { path "/orgs/{org_id}"; tenant org_id; PAGE home(org_id: OrgId) "/" => org::home; }
```

- **Span:** the second ident.
- **Text (sibling):** ``cadre[C3]: `{name}` is already defined in `{node}`; leaf names, scope names and mount aliases generate handle methods and must be unique per node``
- **Text (capture):** ``cadre[C3]: `{name}` is already captured by scope `{scope}`; an inherited capture appears once in the handle chain and handler arguments``
- **Fixed inputs:**

  ```rust
  // A
  scope orders {
      PAGE show(id: OrderId) "/orders/{id}" => orders::show;
      GET show_json(id: OrderId) "/orders/{id}/json" -> OrderDto => orders::show_json { format Json; }
  }
  // B
  scope orders {
      PAGE show(id: OrderId) "/orders/{id}" => orders::show;
      scope show_help { PAGE help() "/orders/help" => orders::help; }
  }
  // C — `org::home(cx: &Cx, org_id: OrgId)` still receives the capture
  scope org(org_id: OrgId) { path "/orgs/{org_id}"; tenant org_id; PAGE home() "/" => org::home; }
  ```

### C3-10 Scope capture not bound by the scope path

```rust
scope org(org_id: OrgId) {
    path "/orgs/{id}";
    PAGE home() "/" => org::home;
}
```

- **Span:** the capture ident in the scope header.
- **Text:** ``cadre[C3]: scope capture `{name}` does not appear in the path of scope `{scope}` ``
- **Fix:** `path "/orgs/{org_id}";`

### C3-11 Typed output without effective `Json`

```rust
GET export(filter: OrderFilter) "/orders/export" -> OrderSummary => orders::export {
    query(filter);
}
```

- **Span:** the type after `->`.
- **Text:** ``cadre[C3]: typed output `-> {Type}` on `{leaf}` requires effective `format Json` (effective format is `Html`); add `format Json;` or return an untyped response``
- **Fix:** add `format Json;` (or `override format Json;` beneath an explicit `format Html;`).

### C3-12 Extractor or encoder bound not met (Rust phase)

| Input | Missing Rust obligation | Correction |
|---|---|---|
| A path capture or whole-query setter | Inbound parsing/decoding or outbound formatting/serialization | Implement the missing wire conversion on the declared type. |
| `query(q)` with an unvalidated `OrderFilter` | `garde::Validate<Context = ()>` on the DTO | Implement validation and accept `Validated<OrderFilter>`, or explicitly use `query_raw(q)` and accept `OrderFilter`. |
| `body form(input)` or `body json(input)` | `DeserializeOwned + garde::Validate<Context = ()> + Send` | Supply the bounds and accept `Validated<T>`. The `_raw` modes keep `DeserializeOwned + Send` and deliver `T`. |

**Verification:** compile-fail one generated extractor/encoder per missing bound. An inbound raw or multipart **stream** uses `Body` or `Multipart`, without a DTO deserializer. A whole `query_raw(q)` DTO still needs deserialization, and its URL setter still needs serialization.

### C3-13 Request-time failures

| Condition | Outcome |
|---|---|
| Missing required input | Extraction fails; error response in effective format |
| Malformed scalar | Extraction fails |
| Repeated scalar query key | Rejected |
| Missing optional input | Handler receives `None` |
| `query(q)` DTO fails validation | 400 with collected errors before the handler |
| `query_raw(q)` decodes successfully | The handler receives raw `T` |
| Validated form or JSON body fails validation | JSON returns 422 with collected errors. HTML follows `on_invalid` by 303 or renders inline errors with 422 (K17). |

**Verification:** dispatch tests, one request per row, through the built router.

### C3-14 Optional path or scope capture

Input A / Input B:

```rust
PAGE show(id?: OrderId) "/orders/{id}" => orders::show;                                   // A
scope org(org_id?: OrgId) { path "/orgs/{org_id}"; PAGE home() "/" => org::home; } // B
```

- **Span:** the `?` token.
- **Text (A):** ``cadre[C3]: path capture `{name}` of `{leaf}` cannot be optional; a path segment is always present — declare a separate leaf without the segment, or bind the value through `query` ``
- **Text (B):** ``cadre[C3]: scope capture `{name}` cannot be optional; scope captures are required path segments``
- **Fix:** A: `PAGE show(id: OrderId) "/orders/{id}" => orders::show;`. B: `scope org(org_id: OrgId) { … }`.

### C3-15 Invalid Topcoat path syntax

```rust
GET show_json(id: OrderId) "/orders/{id}.json" -> OrderDto => orders::show_json { format Json; }
```

- **Span:** the path string literal.
- **Text:** ``cadre[C3]: path `{path}` of `{node}` is not a valid Topcoat path: {reason}; a capture must occupy a whole segment, e.g. `/orders/{id}/json` ``
- `{reason}` names the Topcoat rule (capture not a full segment, empty segment, missing closing brace, catch-all not last). Expansion applies these rules, matching `topcoat-router-0.12.1/src/path.rs:818`, **before** any C5 `matchit` check, so `matchit` never sees an invalid path.
- **Fix:** `"/orders/{id}/json"`.

### C3-16 Generated method name collision

```rust
PAGE index(can_for?: bool) "/orders" => orders::index { query { can_for; } }
// Independent root case:
mount describe => crate::orders::PublicOrdersRouter;
```

- **Span:** the colliding input, alias, leaf or scope ident.
- **Text (handle):** ``cadre[C3]: query setter `{name}` of `{leaf}` collides with the generated handle method `{name}`; rename the input and keep the wire name with `"{name}" = {new_name};` ``.
- **Text (root):** ``cadre[C3]: root accessor `{name}` collides with a generated root method; rename the leaf, scope or mount alias``.
- **Reserved on handles:** `href`, `method`, `is_current`, `can`, `can_for`, `resolve`, `see_other`, `signed`, `with_body`, `request`. Child accessors at the same node also occupy their names.
- **Reserved at the root:** `build`, `router_builder`, `describe`, `user`, `try_user`, `auth`.
- **Fix:** rename the input to `show_eligibility` and use `query { "can_for" = show_eligibility; }`. For the root case, `mount orders => crate::orders::PublicOrdersRouter;` preserves the fragment's public path.

### C3-17 Reserved signed-url query name

```rust
GET receipt(order_id: OrderId, kid?: String) "/receipts/{order_id}" => receipts::show {
    access rule::signed_url();
    query { kid; }
}
```

- **Span:** the ident or string literal naming `kid`, `exp` or `sig`.
- **Text:** ``cadre[C3]: query name `{wire}` on `{leaf}` is reserved for signed URLs (`kid`, `exp`, `sig`); choose another wire name``
- **Phase:** expansion for field-mapped `query { … }` on **every** managed leaf (`trybuild/expansion`). For whole-query DTOs (`query(q)` or `query_raw(q)`), Serde provides no exhaustive field-name metadata at macro or startup time (for example under `#[serde(flatten)]` or custom `Deserialize`), so the reservation applies to **signed paths** and is enforced in two M1 test cases: outbound `signed()` collision rejection (when serialized query output contains `kid`, `exp` or `sig`) and inbound `SignedUrl` dispatch rejection (duplicate reserved keys rejected with 400/403 before DTO decoding).
- **Fix:** remove the input, or rename the wire name (`"key_id" = kid;`).

---

## C4 — single, required, allowed body

**Phase:** expansion for locally known bodies and caps, root const evaluation for a cap inherited across mounts. **Verification:** compile-fail fixtures.

### C4-01 Body on a leaf that cannot carry one

Input A / Input B:

```rust
PAGE search(input: SearchForm) "/search" => pages::search { body form(input); }    // A
GET  find(input: SearchForm) "/find" => api::find { body json(input); }            // B
```

- **Span:** the `body` keyword.
- **Text:** ``cadre[C4]: `{method}` leaf `{leaf}` cannot declare a `body`; bodies are allowed only on POST, PUT, PATCH and DELETE``
- **Fix (query):** `PAGE search(input: SearchForm) "/search" => pages::search { query(input); }`, where the handler accepts `Validated<SearchForm>` and the DTO implements `DeserializeOwned + garde::Validate<Context = ()> + Send`. Use `query_raw(input);` for a raw DTO.
- **Fix (POST):** a `PAGE` cannot change method. Replace it with an HTTP leaf and a compatible handler:

  ```rust
  POST search_submit(input: SearchForm) "/search" => pages::search_submit { body form(input); }
  // pages::search_submit(cx: &Cx, input: Validated<SearchForm>)
  //     -> Result<impl topcoat::router::response::AsyncIntoResponse + Send>
  ```

  For B, `POST find(input: SearchForm) "/find" => api::find { body json(input); }` with `api::find(cx: &Cx, input: Validated<SearchForm>)` returning an untyped response (or `-> O` plus `format Json`).

The same text, with `{method}` = `PAGE`, `GET`, `HEAD` or `OPTIONS`, covers every disallowed method. Native leaves are covered by C7-01.

### C4-02 Two bodies

```rust
POST upload(meta: UploadMeta, file: Multipart) "/upload" => files::upload {
    body_limit 8 * 1024 * 1024;
    body json(meta);
    body multipart(file);
}
```

- **Span:** the second `body` keyword.
- **Text:** ``cadre[C4]: `{leaf}` declares more than one `body`; a leaf has at most one body``
- **Fix:** `POST upload(file: Multipart) "/upload" => files::upload { body_limit 8 * 1024 * 1024; body multipart(file); }` with `files::upload(cx: &Cx, file: Multipart)` (requires `topcoat/multipart`). Read the metadata from multipart fields, a query string or headers instead.

### C4-03 Optional body

```rust
POST refund(id: OrderId, input?: RefundForm) "/orders/{id}/refund" => orders::refund { body form(input); }
```

- **Span:** the `?` after the body input.
- **Text:** ``cadre[C4]: body input `{name}` of `{leaf}` cannot be optional; a declared body is required``
- **Fix:** `input: RefundForm`.

### C4-04 Missing effective `body_limit` on `raw` or `multipart`

```rust
// Independent inputs. The parent provides no byte cap.
POST import(input: Body) "/orders/import" => orders::import { body raw(input); }
POST upload(input: Multipart) "/orders/upload" => orders::upload { body multipart(input); }
```

- **Span:** the `body` mode on the affected leaf.
- **Text:** ``cadre[C4]: `{leaf}` uses body {mode} without an explicit body_limit; declare body_limit <bytes>; here or on an ancestor``.
- **Fix:** add `body_limit 8 * 1024 * 1024;` at the leaf or on its branch. When replacing an inherited explicit value use `override body_limit …;`. A clear leaves no effective byte cap.
- **Verification:** expansion for a closed local tree. Where the fragment can inherit a cap, the root's unconditional const walk rejects a mount lacking one. Test both a missing cap and a compatible ancestor cap. The implicit 2 MiB Topcoat default cannot satisfy C4.

---

## C5 — no duplicate or conflicting endpoints

**Phase:** expansion for literal conflicts provable in one invocation. Materialization in `App::router_builder()?` for all final managed paths and IDs. **Verification:** C5-01/C5-02 compile-fail, C5-03/C5-04 builder tests. **Contract:** K04.

### C5-01 Same method at the same stripped path

```rust
scope marketing { PAGE pricing() "/pricing" => site::pricing { access rule::public(); } }
scope billing   { GET  pricing() "/pricing" => billing::pricing { access rule::public(); } }
```

- **Span:** the path literal of the later leaf.
- **Text:** ``cadre[C5]: `{method} {public_path}` of `{leaf}` duplicates `{other_leaf}`; virtual scopes do not change the public URL``
- **Fix:** change one path. A PAGE occupies GET, so a PAGE and a GET at the same path always collide.

An **explicit HEAD** may share the exact path of a GET leaf. That is not an error. Without one, Topcoat aliases HEAD to GET.

### C5-02 Conflicting matcher spellings across methods

```rust
PAGE show(id: OrderId) "/orders/{id}" => orders::show;
POST cancel(order_id: OrderId) "/orders/{order_id}" => orders::cancel;
```

- **Span:** the path literal of the later leaf.
- **Text:** ``cadre[C5]: `{public_path}` of `{leaf}` conflicts with `{other_path}` of `{other_leaf}` in the router matcher (matchit 0.9.2): {matchit_reason}; use the same capture spelling for the same shape``
- **Fix:** rename the capture **and** its signature binding: `POST cancel(id: OrderId) "/orders/{id}" => orders::cancel;`. The handler `orders::cancel(cx: &Cx, id: OrderId)` binds positionally, so its parameter name may stay, but the DSL input must match the path capture (C3-01). Matcher spellings are checked across **all** methods.

`App::build(services)` installs `TrailingSlash::Strict` (Topcoat's default is `Redirect`), so `/orders` and `/orders/` are different endpoints and do not conflict.

### C5-03 Native identity conflict (materialization)

`App::router_builder()?` includes the marker's actual method, stripped URL and opaque ID. A proc macro cannot evaluate them. A repeated marker is one conflict even when detected both by method/path and by ID.

| Failing placement | Required diagnostic class | Fix |
|---|---|---|
| Two different markers baking the same POST URL, or a managed POST occupying a marker's URL | ``cadre[C5]: native `{leaf}` (`POST {url}`) duplicates `POST {url}` of `{other}` `` | Give distinct markers distinct baked paths, or move the competing managed POST. |
| The same marker reachable under two aliases, even under `/left` and `/right` | ``cadre[C5]: native marker `{marker}` (id {id}) is registered twice, by `{leaf}` and `{other}`; a marker may be registered once`` | Register the native leaf once. Extract a reusable fragment for ordinary leaves if both branches need them. |

All marker paths also enter the shared matcher preflight. For an incompatible spelling the error is ``cadre[C5]: native `{leaf}` path `{url}` conflicts with `{other_path}` of `{other}` in the router matcher (matchit 0.9.2): {matchit_reason}``. Topcoat's native macro accepts static paths and virtual groups. A static marker and a separate parameterized route can coexist when the matcher accepts both.

### C5-04 Cross-fragment endpoint conflict (materialization)

*Independent fragments under compatible mount sites* each compile in isolation. If they contribute `GET /orders/{id}` and `POST /orders/{order_id}` at the final joined prefix, `App::router_builder()?` must return `Err` naming both mount chains and the matcher conflict. Use the same parameter spelling with different methods, or give one a distinct path. Two occurrences that both contribute `GET /orders` fail the duplicate-method check even if their Rust aliases differ.

**Verification:** builder tests for both conflicts, a generated CORS preflight colliding with an explicit `OPTIONS`, and a positive double mount on distinct public paths. Assert distinct `RouteId`s for ordinary occurrences and `Err` for the same native marker mounted twice. A real tree always checks every distinct matcher spelling in **one** `matchit` 0.9.2 router across all methods. Raw additions after preflight are subject to Topcoat's own `build()`.

---

## C6 — no dead layers or layouts

**Phase:** expansion for local reach, root const evaluation for reach across mounts. **Verification:** C6-01/C6-02 local compile-fail, C6-03 cross-crate compile-fail. Upstream's unused-registration assertion panics only for non-root path-scoped **layers** (`builder.rs:459-468`). Cadre also rejects dead layouts.

### C6-01 Layer that reaches no leaf

```rust
scope admin {
    path "/admin";
    access rule::role(Role::Admin);
    layer AuditLayer::new();
}
```

- **Span:** the `layer` keyword.
- **Text:** ``cadre[C6]: `layer` in `{node}` wraps no leaf; add a leaf below it or remove the layer``
- **Fix:** add a leaf, or delete the layer.

### C6-02 Layout that survives on no PAGE

Input A (zero pages below):

```rust
scope api {
    layout ui::api_docs_shell;       // only HTTP routes below
    format Json;
    GET me() "/api/me" -> MeDto => api::me;
}
```

Input B (every page below overrides it):

```rust
scope print {
    layout ui::print_shell;
    PAGE a() "/print/a" => print::a { override layout none; }
    PAGE b() "/print/b" => print::b { override layout ui::bare; }
}
```

- **Span:** the layout path after `layout`.
- **Text:** ``cadre[C6]: layout `{layout}` declared in `{node}` survives on no PAGE ({reason}); remove it``, where `{reason}` is `no PAGE below it` (A) or `every PAGE below overrides it` (B).
- **Fix:** A: remove the layout. B: remove the layout, or drop the `override layout` on at least one page so it inherits `ui::print_shell`.

### C6-03 Dead declaration across mounts

Take a parent with `layer AuditLayer::new();` whose only child is `mount orders => EmptyOrdersRouter;`. If that child has no reachable leaves, const evaluation fails the parent layer declaration (C6-01). In a separate input, a parent installs `layout layouts::root;` and mounts a fragment whose every PAGE writes `override layout none;`. The fragment reports reachable pages but no surviving incoming layout. The parent declaration fails C6-02.

**Verification:** compile the root with a nested mount so both child `Reach` values must propagate through `__check`. Keep one page inheriting the layout as the positive case. A builder cross-checks the resulting registration plan. Remove a genuinely unused declaration or supply the leaf/PAGE intended to use it.

---

## C7 — native leaf safety

**Phase:** expansion for C7-01–C7-03, managed startup for C7-04, root const evaluation for C7-05, dispatch for C7-06. **Verification:** local and cross-crate compile-fail fixtures, a marker builder test and a native POST dispatch test. **Contract:** K06.

### C7-01 Wire, path or `on_invalid` on a native leaf

Input A / Input B (each under `scope admin { path "/admin"; … }`):

```rust
shard admin::search_results { query { q; } }      // A
procedure admin::reindex { body json(input); }    // B
```

- **Span:** the first wire keyword (`query`, `query_raw`, `header`, `cookie`, `body`), `path` or `on_invalid` inside the native block.
- **Text:** ``cadre[C7]: native `{leaf}` cannot declare `{item}`; Topcoat owns a shard/procedure's URL and wire format, and Cadre only scopes its policy and layers``
- **Fix:** remove the item. Pass inputs through the native component's own arguments.

### C7-02 Layout on a native leaf

```rust
shard admin::search_results { layout ui::bare; }
```

- **Span:** the `layout` keyword.
- **Text:** ``cadre[C7]: native `{leaf}` cannot declare `layout`; shard and procedure endpoints are not pages``
- **Fix:** remove it.

### C7-03 Native leaf under a parameterized or tenant-bound scope

```rust
scope org(org_id: OrgId) {
    path "/orgs/{org_id}";
    tenant org_id;
    access rule::authenticated();
    shard orders::search_results;
}
```

- **Span:** the marker path.
- **Text:** ``cadre[C7]: native `{leaf}` cannot be placed under scope `{scope}`, which {declares captures | binds a tenant}; a native URL is baked at expansion and cannot carry captures``
- **Fix:** move the shard to a non-parameterized scope such as `scope live { access rule::authenticated(); shard orders::search_results; }`. The marker takes `u64` (`Surrogated`) and converts to `OrgId` immediately; the shared service authorizes the loaded `Order` with `cadre::auth::authorize(cx, ArchiveOrder, &order).await?` on both the inline and POST paths (K06).

### C7-04 Native marker verification (startup)

At `App::build(services)`, for each native leaf:

| Failed condition | Required text |
|---|---|
| Marker methods ≠ exactly `POST` | ``cadre[C7]: native `{leaf}` must be POST-only, found {methods}`` |
| `ScopedRoute::id()` ≠ marker ID | ``cadre[C7]: native `{leaf}` route id changed by scoping`` |
| Stripped scoped path ≠ marker's baked URL | ``cadre[C7]: native `{leaf}` would be served at `{stripped}` but its component posts to `{baked}` `` |

**Fix:** none in user code. These guard Cadre's own `ScopedRoute`, and a failure is a Cadre bug. The M1 builder test injects a deliberately broken test `ScopedRoute` to exercise each row.

### C7-05 Transitive native descendant

A fragment with compatible imports may contain another mount whose subtree has a native leaf. Each `__check` propagates `has_native` in its `Reach` result. At every captured **or** tenant-bound ancestor the root's const traversal requires `!child.has_native`. A grandchild can violate this invariant even when the direct child declares only mounts.

**Verification:** a cross-crate compile-fail fixture places a native grandchild below `scope org(org_id: OrgId)` with matching capture imports at both mounts. The invariant fails even without a `tenant` directive. Move the marker to a global branch and give it a compatible fragment interface.

### C7-06 Successful native POST without a proof (dispatch)

A managed `#[shard]` or `#[procedure]` POST passes admission, then returns `Ok` without minting any request-local proof. `ManagedAdmissionLayer` must return 500. Exercise a successful `authorize`, `authorize_owned` or `authorize_tenant` call as the positive case. An explicitly global handler can instead call `cadre::auth::global_only(cx)`. Inline shard rendering uses its enclosing page's context and must authorize sensitive work in the shared service.

---

## C8 — handler signature

**Phase:** Rust type check of the generated adapter. **Verification:** `trybuild/rustc`, one input per row, including the argument, output, lifetime and `Send` rows. The HTTP adapter returns `topcoat::router::RouteFuture<'a>`. The page adapter returns `BoxView<'a>`. **Diagnostic spans, and literal equality of Rust types beyond ordinary coercion, are outside the guarantee.** Error text is rustc's. The fragment compiles its adapter with all imported captures. The parent supplies the exact capture tuple through `Fragment<U, Captures>`.

| Failing handler (for `POST refund(id: OrderId, input: RefundForm) … { body form(input); }` under `scope org(org_id: OrgId)`) | Expected rustc failure class | Fix |
|---|---|---|
| `async fn refund(cx: &Cx, id: OrderId, org_id: OrgId, input: Validated<RefundForm>)` | mismatched types (argument order) | captures first: `cx, org_id, id, input` |
| `async fn refund(cx: &Cx, org_id: OrgId, id: OrderId, input: RefundForm)` | mismatched types: expected `RefundForm`, found `Validated<RefundForm>` | take `Validated<RefundForm>` |
| `async fn refund(org_id: OrgId, id: OrderId, input: Validated<RefundForm>)` | wrong number of arguments | first parameter is `cx: &Cx` |
| `fn refund(...) -> Result<SeeOther>` (not `async`) | `Future` bound not satisfied | make it `async fn` |
| handler holding a non-`Send` value across `.await` | future is not `Send` | drop the value before awaiting, or use a `Send` type |
| `async fn refund<'a>(cx: &'a Cx, …) -> Result<Borrowed<'static>>` returning data borrowed from `cx` beyond `'a`, or a `PAGE` view that borrows a local | lifetime error (borrowed value does not live long enough / `'a` must outlive `'static`) | return owned data, or a view tied only to `cx`'s lifetime (`impl View + '_`) |
| HTTP route without `-> O` returning `Result<u32>` | `AsyncIntoResponse` bound not satisfied | return a response type, or declare `-> O` with `format Json` |
| `PAGE` handler returning `Result<String>` | `View` bound not satisfied | return `Result<impl topcoat::view::View>` |
| `-> OrderSummary` leaf returning `Result<Json<OrderSummary>>` | mismatched types | return `Result<OrderSummary>`, which Cadre serializes |

---

## Startup and materialization checks

`App::router_builder()?` assembles and preflights the complete set of managed occurrences. `App::build(services)` includes that step and uses `cadre::app::build_from(routes, services)` for managed startup. Both builder phases return `Err` before serving. A B-SVC failure must identify the missing service, conflicting type, profile requirement or affected occurrence so the caller can correct the configuration.

| ID | Failing condition | Required result and correction |
|---|---|---|
| **B-SVC-1** | Any effective `limit` with no usable limiter | Startup `Err` names a limited leaf. The default local Governor limiter satisfies the requirement. If unavailable, supply `.limiter(...)`. |
| **B-SVC-2** | Any effective `SignedUrl` branch with missing signing keys | Startup `Err` names the signed leaf. Supply the site's signing keys. |
| **B-SVC-3** | Any `on_invalid` with no flash key | Startup `Err` names the form leaf. Configure the site's flash key. |
| **B-SVC-4** | Framework models are missing from the supplied `toasty::Db` | Startup `Err` identifies the missing model registration. Pass `cadre::data::with_framework_models(toasty::models!(crate::*))`'s merged model set to `Db::builder().models(...)`. |
| **B-SVC-5** | Non-HTTPS `origin` in `Profile::Production` | Startup `Err` identifies the origin and HTTPS requirement. Set the site's canonical HTTPS origin. |
| **B-SVC-6** | Non-loopback `origin` in `Profile::Development(LoopbackOrigin)` | Reject the profile/origin pairing. Use a loopback origin for development. |
| **B-SVC-7** | Duplicate `.with::<T>()` registration | Report the duplicate service type on startup and require one registration per type. Both registrations must be visible to this check before the service map can overwrite one. |
| **B-SVC-8** | Materialized `SignedUrl` on a method outside **GET/HEAD** | Reject **POST, PUT, PATCH, DELETE and OPTIONS**, even when the rule is nested or inherited. B-K27-1 specifies the diagnostic. |
| **B-SVC-9** | Wrong-principal builder passed to `build_from` | The Topcoat `RouterBuilder` erases its principal type. Fail startup if its private `Registry<U>` does not match `AppServices<U>`. Pair `App::router_builder()?` with services for the same principal, or use `App::build(services)` directly. |

**Verification:** builder tests exercise each B-SVC row against the effective tree, including mounted declarations. For B-SVC-9 use two distinct principals and call the erased-builder entry point. The inherent `App::build` signature already ties services to the root's `Actor`.

| ID | Failing example | Required diagnostic or outcome | Fix |
|---|---|---|---|
| **B-C2-1** | `access configured_rule;` materializes an empty `AllOf` or `AnyOf`, including a nested one | ``cadre[C2]: leaf `{leaf}` has an empty `{combinator}` access rule`` | Supply at least one rule for every combinator. |
| **B-C2-2** | `access rule::authenticated();` with effective guard `none` | ``cadre[C2]: leaf `{leaf}` requires identity (`{rule}`) but its effective guard is `none`; declare `guard session;` or `guard bearer;` `` | Set a session or bearer guard. |
| **B-C2-3** | `access rule::guest_only();` with guard `none` | ``cadre[C2]: leaf `{leaf}` uses `GuestOnly` but guard `none` cannot establish guest status`` | Use a guard that can establish guest status. |
| **B-C2-4** | `access rule::recent_auth(d);` under `guard bearer` | ``cadre[C2]: leaf `{leaf}` uses `RecentAuth` but its effective guard is `bearer`; recent authentication requires `guard session` `` | Use `guard session` with recorded reauthentication. |
| **B-C2-5** | Two evaluated metadata expressions supply the same field at one node, or a child repeats an inherited key with bare `meta` | ``cadre[C2]: metadata field `{field}` is set twice in `{node}` `` at the same node. For an inherited field use the C2-12 message. | Set a local field once. Use `override meta` for the inherited key. |
| **B-C2-6** | A tenant-bound leaf uses `override access rule::public(); override guard none;` | ``cadre[C2]: leaf `{leaf}` is bound to tenant `{tenant}` but its effective guard is `none`; tenant membership requires identity — remove `override guard none;` `` | Keep a session or bearer guard, or place the guest leaf outside the tenant scope. |
| **B-C5** | Cross-fragment duplicate method/path, incompatible matcher spellings, or a second registration of a native marker | `App::router_builder()?` returns the C5 error naming both occurrences | Correct the public endpoints or register the native marker once (C5-03/C5-04). |
| **B-C7** | A scoped native marker changes method, ID or stripped URL | See C7-04 | Correct Cadre's native wrapper. |
| **B-K27-1** | A composed access rule admits signed links on a forbidden method (B-SVC-8) | ``cadre[K27]: leaf `{leaf}` admits `SignedUrl` on `{method}`; signed links are restricted to safe reads (GET, HEAD)`` | Use GET or HEAD for the read. A direct `access rule::signed_url();` on a forbidden method can also be rejected at expansion. |
| **B-K01** | Raw `App::router_builder()?.build()` then a request to a managed page | `ManagedAdmissionLayer` at `/(cadre_managed)` returns generic 500 for the missing private frame. Scope layer, leaf layer, layout and handler counters all stay at zero. | Use `App::build(services)` or `cadre::app::build_from(routes, services)`. |

B-C2-6 checks tenant membership independently of the access expression inspected by B-C2-2. B-K01 is a **dispatch** test, including for a mounted leaf. Manually added routes outside the managed group have the integrator's policy (K09). Topcoat's consuming `RouterBuilder::build()` can panic on a raw duplicate method/path or an unused non-root path-scoped layer (`topcoat-router-0.12.1/src/builder.rs`).

---

## Gate

M1 requires local and cross-crate compile-fail tests, materialization/startup tests, signed-link vectors and dispatch tests at the phases above. Compile the same orders subtree inline, mounted from another module and mounted from another crate. Check equivalent handles, URLs, policy and actual dispatch, distinct ordinary double-mount IDs, and a rejected duplicate native mount. Generate `trybuild` expected output from the real macro and review it against this catalog. A failing implementation requires a fix with the assertions intact.
