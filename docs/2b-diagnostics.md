# 2b. Diagnostics catalog

*Cadre design · chapter 2b · [index](../README.md) · grammar and semantics: [2. The `router!` DSL](2-dsl.md) · upstream: [seams](seams.md)*

This catalog lists every check that `cadre::router!` and `cadre::App` must perform under C1–C8. Each entry gives a failing snippet, the span target, the required diagnostic text and the fix. The check phases follow the frozen ledger.

> **Status: contractual, unobserved.** Cadre has no implementation. Each message below is the **design contract** for a future `trybuild` UI test under release gate **M1**. None has been produced by a compiler. Only rustc-owned text (C8 and Rust trait-bound errors) is outside Cadre's control. For that text this catalog gives the expected failure class, not wording.

---

## How diagnostics are emitted

| Phase | Owner | Form |
|---|---|---|
| **Expansion** | `cadre-router-macros` | `syn::Error` → `compile_error!` at a span inside the `router!` input |
| **Rust type check** | rustc | Ordinary trait-bound or type-mismatch errors on generated code |
| **Materialization** | `App::router_builder()` | `Err(cadre::Error)` returned to the caller |
| **Startup** | `cadre::App::build()` | `Err(cadre::Error)` before a `Router` exists |
| **Request** | Generated extractors, managed layers | HTTP error response, using the effective format |

Expansion diagnostics have these properties:

- **Stable-Rust form.** Stable proc macros cannot attach `note:` or `help:` sub-diagnostics, because `proc_macro::Diagnostic` is unstable. Every expansion diagnostic is therefore a single `error:` line that carries its own fix after `; `.
- **Prefix.** Each message starts with `cadre[Cn]:`, so tests and humans can find it.
- **Batching.** The macro collects all independent errors from one invocation and emits them together, through `syn::Error::combine`.
- **Leaf names.** Leaves are named by their **stable leaf name**: the dotted scope chain plus the leaf ident (`org.orders.refund`). A native leaf uses the last segment of its marker path (`admin.search_results`).
- **Template variables.** In the message text, `` `{…}` `` marks a substituted value. Everything else is literal.
- **Snippets are partial.** They omit unrelated required items (`principal`, `guard`, `access`) unless the entry is about them. Each snippet triggers only the diagnostic it illustrates.

---

## C1 — fail-closed access

**Phase:** expansion. **Contract:** K01.

### C1-01 Leaf without effective access

```rust
cadre::router! {
    pub router App {
        principal User;
        guard session;
        scope orders {
            PAGE index() "/orders" => orders::index;
        }
    }
}
```

- **Span:** the leaf ident (`index`). For a native leaf, the marker path (`admin::search_results`).
- **Text:** ``cadre[C1]: leaf `{leaf}` has no effective `access` rule; add `access …;` to the leaf or an enclosing scope (use `access Public;` to admit guests explicitly)``
- **Fix:** add `access Authenticated;` to `scope orders`, or `access Public;` to the leaf.

An `access` that appears only on a sibling or child scope does not count, and the check applies equally to `PAGE`, HTTP routes, `shard` and `procedure`.

---

## C2 — inheritance table

**Phase:** expansion for declarations. Rust checks expression types. Startup checks materialized values (see [Startup](#startup-and-materialization-checks)). **Contract:** K02. The single table lives in [2 §2.3](2-dsl.md#23-inheritance).

### C2-01 Missing or misplaced `principal`

```rust
cadre::router! { pub router App { guard session; /* … */ } }
```

- **Span:** the tree ident `App` when `principal` is missing. When `principal` appears in a scope or a second time, the extra `principal` keyword.
- **Text (missing):** ``cadre[C2]: router `{tree}` must declare `principal <Type>;` as its first item``
- **Text (misplaced or repeated):** ``cadre[C2]: `principal` may appear once, as the first item of the root; remove this declaration``
- **Fix:** write `principal User;` once, as the first item of the root.

### C2-02 `override` on a directive that cannot be overridden

```rust
scope admin {
    override layer AuditLayer::new();
    override path "/admin";
}
```

- **Span:** the `override` keyword.
- **Text:** ``cadre[C2]: `{directive}` cannot be overridden; `override` applies only to `access`, `guard`, `limit`, `layout` and `format```
- **Fix:** drop `override`. Layers append inside ancestors and cannot be removed. To skip an outer layer, move the leaf to a sibling scope. `path`, `tenant`, `meta` and `on_invalid` take no `override`.

### C2-03 `override` without an explicit inherited declaration

```rust
cadre::router! {
    pub router App {
        principal User;
        scope api {
            override format Json;   // ancestor format is the implicit Html
            override limit none;    // no ancestor limit
            override guard bearer;  // ancestor guard is the implicit none
        }
    }
}
```

- **Span:** the `override` keyword.
- **Text:** ``cadre[C2]: `override {directive}` has no explicit inherited `{directive}` to replace; write `{directive} …;` without `override` to set the first value``
- **Fix:** `format Json;`, `guard bearer;`. Delete `override limit none;`, because limits are already disabled by default.

### C2-04 Bare `limit`, `format` or `guard` over an explicit inherited value

```rust
scope api {
    format Json;
    scope v1 {
        format Json;               // identical spelling is still an error
        limit RateLimit::per_min(TEN);
    }
}
// with `limit RateLimit::per_min(FIVE);` declared on `api`
```

- **Span:** the directive keyword (`format`, `limit`, `guard`) of the nested declaration.
- **Text:** ``cadre[C2]: `{directive}` is already set explicitly by `{ancestor}`; write `override {directive} …;` to replace it``
- **Fix:** delete the redundant `format Json;`. Use `override limit RateLimit::per_min(TEN);` to replace the quota, or `override limit RateLimit::both(a, b);` for an explicit composition. `both` has no implicit parent operand.

### C2-05 Repeated single-valued directive at one node

```rust
scope orders {
    access Authenticated;
    access AccessRule::Perm(Perm::OrdersRead);
}
```

- **Span:** the second directive keyword.
- **Text:** ``cadre[C2]: `{directive}` is declared twice in `{node}`; only `layer` and `meta` may repeat at one node``
- **Fix:** combine the rules into one expression, `access AccessRule::AllOf(vec![Authenticated, AccessRule::Perm(Perm::OrdersRead)]);`, or move one declaration to a child scope, where it conjoins.

The check applies to `path`, `tenant`, `access`, `guard`, `limit`, `layout`, `format` and `on_invalid`.

### C2-06 Reserved `none` without `override`

```rust
scope print {
    layout none;
    limit none;
}
```

- **Span:** the `none` token.
- **Text:** ``cadre[C2]: `none` is reserved; write `override {directive} none;` to clear an inherited `{directive}` ``
- **Fix:** `override layout none;` or `override limit none;`. C2-03 still requires an explicit inherited value.

### C2-07 Invalid `tenant` binding

```rust
scope org(org_id: OrgId) {
    path "/orgs/{org_id}";
    tenant org;                 // not a local capture
    scope team(team_id?: TeamId) {
        path "/teams/{team_id}";
        tenant team_id;         // optional capture, and rebinding
    }
}
```

- **Span:** the ident after `tenant`.
- **Text (not a capture):** ``cadre[C2]: `tenant {name}` must name a required capture declared on this scope``
- **Text (optional):** ``cadre[C2]: `tenant {name}` names an optional capture; the tenant capture must be required``
- **Text (rebinding):** ``cadre[C2]: tenant is already bound to `{name}` by scope `{ancestor}`; a tenant binding cannot be rebound``
- **Fix:** `tenant org_id;` on the scope that declares `org_id`, with no tenant declaration below it.
- **Rust phase:** a capture whose type is not `U::TenantId` fails as an ordinary rustc type mismatch on the generated tenant binding.

### C2-08 Unsupported `format` value

```rust
format Xml;
```

- **Span:** the token after `format`.
- **Text:** ``cadre[C2]: `format` accepts only `Html` or `Json` ``
- **Fix:** `format Json;`. Day 1 has no custom format.

### C2-09 Expression type errors (Rust phase)

`access 42;`, `limit "fast";` or `layer some_fn;` (where `some_fn` is not a `Layer`) type-check against `AccessRule<U>`, the quota value and `topcoat::router::Layer` respectively. rustc reports these errors. Their wording and span are rustc's.

---

## C3 — complete, one-to-one parameter binding

**Phase:** expansion. Rust checks extractor and encoder bounds. Concrete values are checked at request time. **Contract:** K03.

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
query { "q" = search; "q" = term; }
```

- **Span:** the second string literal.
- **Text:** ``cadre[C3]: wire name `{wire}` is bound twice in `{map}` for `{leaf}` ``
- **Fix:** give each input a distinct wire name.

### C3-06 Case-insensitive header collision

```rust
header { "X-Request-Token" = token; "x-request-token" = token2; }
```

- **Span:** the second string literal.
- **Text:** ``cadre[C3]: header `{wire}` collides case-insensitively with `{other}` in `{leaf}` ``
- **Fix:** remove the duplicate header binding.

### C3-07 Whole-query binding mixed with field mapping

```rust
GET export(filter: ExportFilter, page?: u32) "/orders/export" -> ExportSummary => orders::export {
    format Json;
    query(filter);
    query { page; }
}
```

- **Span:** the second `query` keyword.
- **Text:** ``cadre[C3]: `query({name})` binds the whole query string and cannot be combined with field-mapped `query { … }` in `{leaf}` ``
- **Fix:** move `page` into `ExportFilter`, or use field mapping for every query input.

### C3-08 Unknown or cyclic part

```rust
part a(..b) { }
part b(..a) { }
PAGE index(..paging) "/orders" => orders::index;   // `paging` not visible here
```

- **Span:** the ident after `..`.
- **Text (unknown):** ``cadre[C3]: part `{name}` is not visible here; parts are lexical and must be declared in this node or an enclosing one``
- **Text (cycle):** ``cadre[C3]: part `{name}` expands into itself via {chain}``
- **Fix:** declare the part in an enclosing node, and break the cycle.

### C3-09 Shadowed or duplicate generated name

```rust
scope orders {
    PAGE show(id: OrderId) "/orders/{id}" => orders::show;
    GET show(id: OrderId) "/orders/{id}.json" => orders::show_json { format Json; }
    scope show { /* … */ }
}
// or: a leaf/part input that repeats an inherited scope capture
scope org(org_id: OrgId) { path "/orgs/{org_id}"; PAGE home(org_id: OrgId) "/" => org::home; }
```

- **Span:** the second ident.
- **Text (sibling):** ``cadre[C3]: `{name}` is already defined in `{node}`; leaf and scope names generate handle methods and must be unique per node``
- **Text (capture):** ``cadre[C3]: `{name}` is already captured by scope `{scope}`; an inherited capture appears once in the handle chain and handler arguments``
- **Fix:** rename the second leaf (`show_json`) and remove the duplicated capture from the leaf signature.

### C3-10 Scope capture not bound by the scope path

```rust
scope org(org_id: OrgId) {
    path "/orgs/{id}";
}
```

- **Span:** the capture ident in the scope header.
- **Text:** ``cadre[C3]: scope capture `{name}` does not appear in the path of scope `{scope}` ``
- **Fix:** `path "/orgs/{org_id}";`

### C3-11 Typed output without effective `Json`

```rust
GET export(filter: ExportFilter) "/orders/export" -> ExportSummary => orders::export {
    query(filter);
}
```

- **Span:** the type after `->`.
- **Text:** ``cadre[C3]: typed output `-> {Type}` on `{leaf}` requires effective `format Json` (effective format is `Html`); add `format Json;` or return an untyped response``
- **Fix:** add `format Json;` (or `override format Json;` beneath an explicit `format Html;`).

### C3-12 Extractor or encoder bound not met (Rust phase)

A path capture type without inbound parsing or outbound formatting, a query type that does not deserialize, or a validated body DTO missing `DeserializeOwned + garde::Validate<Context = ()> + Send` fails as a rustc trait-bound error on the generated extractor or encoder. The wording and span are rustc's. The fix is to implement the bound or to use `form_raw`/`json_raw`.

### C3-13 Request-time failures

| Condition | Outcome |
|---|---|
| Missing required input | Extraction fails; error response in effective format |
| Malformed scalar | Extraction fails |
| Repeated scalar query key | Rejected |
| Missing optional input | Handler receives `None` |
| Validated DTO fails `garde` | Collected errors returned (K17); HTML forms follow `on_invalid` |

---

## C4 — single, required, allowed body

**Phase:** expansion.

### C4-01 Body on a leaf that cannot carry one

```rust
PAGE search(input: SearchForm) "/search" => pages::search { body form(input); }
GET  find(input: SearchForm) "/find" => api::find { body json(input); }
```

- **Span:** the `body` keyword.
- **Text:** ``cadre[C4]: `{method}` leaf `{leaf}` cannot declare a `body`; bodies are allowed only on POST, PUT, PATCH and DELETE``
- **Fix:** bind through `query(input);`, or change the method to POST.

The same text, with `{method}` = `PAGE`, `GET`, `HEAD` or `OPTIONS`, covers every disallowed method. Native leaves are covered by C7-01.

### C4-02 Two bodies

```rust
POST upload(meta: UploadMeta, file: Multipart) "/upload" => files::upload {
    body json(meta);
    body multipart(file);
}
```

- **Span:** the second `body` keyword.
- **Text:** ``cadre[C4]: `{leaf}` declares more than one `body`; a leaf has at most one body``
- **Fix:** keep one body. Read the metadata from multipart fields, a query string or headers instead.

### C4-03 Optional body

```rust
POST refund(id: OrderId, input?: RefundForm) "/orders/{id}/refund" => orders::refund { body form(input); }
```

- **Span:** the `?` after the body input.
- **Text:** ``cadre[C4]: body input `{name}` of `{leaf}` cannot be optional; a declared body is required``
- **Fix:** `input: RefundForm`.

---

## C5 — no duplicate or conflicting endpoints

**Phase:** expansion for managed leaves. Materialization (`App::router_builder()`) for opaque native identities. **Contract:** K04.

### C5-01 Same method at the same stripped path

```rust
scope marketing { PAGE pricing() "/pricing" => site::pricing { access Public; } }
scope billing   { GET  pricing() "/pricing" => billing::pricing { access Public; } }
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
- **Fix:** spell both captures `{id}`. Matcher spellings are checked across **all** methods.

The managed trailing-slash policy is `Strict`, so `/orders` and `/orders/` are different endpoints and do not conflict.

### C5-03 Native identity conflict (materialization)

Two native markers that bake the same URL, or a marker URL that equals a managed endpoint (for example a managed `POST` declared at `/_topcoat/runtime/shards/abc`), cannot be seen by the proc macro. The macro cannot evaluate another macro's marker.

- **Phase:** `App::router_builder()` returns `Err`.
- **Text:** ``cadre[C5]: native `{leaf}` (`POST {url}`, id {id}) conflicts with `{other}`; give one marker an explicit static path``
- **Fix:** declare an explicit static path on one marker (`#[shard("/…")]`).

Raw additions to the returned builder bypass this preflight. Topcoat's own `build()` asserts on duplicates and **panics** (`builder.rs:425-448`).

---

## C6 — no dead layers or layouts

**Phase:** expansion. Upstream's unused-registration assertion panics only for non-root path-scoped **layers** (`builder.rs:459-468`). Cadre also rejects dead layouts.

### C6-01 Layer that reaches no leaf

```rust
scope admin {
    path "/admin";
    access AccessRule::Role(Role::Admin);
    layer AuditLayer::new();
}
```

- **Span:** the `layer` keyword.
- **Text:** ``cadre[C6]: `layer` in `{node}` wraps no leaf; add a leaf below it or remove the layer``
- **Fix:** add a leaf, or delete the layer.

### C6-02 Layout that survives on no PAGE

```rust
scope api {
    layout ui::api_docs_shell;       // only HTTP routes below
    format Json;
    GET me() "/me" -> MeDto => api::me;
}
scope print {
    layout ui::print_shell;
    PAGE a() "/a" => print::a { override layout none; }
    PAGE b() "/b" => print::b { override layout ui::bare; }
}
```

- **Span:** the layout path after `layout`.
- **Text:** ``cadre[C6]: layout `{layout}` declared in `{node}` applies to no PAGE (layouts wrap pages only, and every page below overrides it); remove it``
- **Fix:** remove the layout, or keep at least one page that inherits it.

---

## C7 — native leaf safety

**Phase:** expansion, plus startup verification. **Contract:** K06.

### C7-01 Wire, path or `on_invalid` on a native leaf

```rust
shard admin::search_results { query { q; } }
procedure admin::reindex { body json(input); }
```

- **Span:** the first wire keyword (`query`, `header`, `cookie`, `body`), `path` or `on_invalid` inside the native block.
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
    access Authenticated;
    shard orders::search_results;
}
```

- **Span:** the marker path.
- **Text:** ``cadre[C7]: native `{leaf}` cannot be placed under scope `{scope}`, which {declares captures | binds a tenant}; a native URL is baked at expansion and cannot carry captures``
- **Fix:** move the shard to a non-parameterized scope. Authorize the tenant inside the shared service, on both the inline and POST paths (K06).

### C7-04 Native marker verification (startup)

At `cadre::App::build()`, for each native leaf:

| Failed condition | Required text |
|---|---|
| Marker methods ≠ exactly `POST` | ``cadre[C7]: native `{leaf}` must be POST-only, found {methods}`` |
| `ScopedRoute::id()` ≠ marker ID | ``cadre[C7]: native `{leaf}` route id changed by scoping`` |
| Stripped scoped path ≠ marker's baked URL | ``cadre[C7]: native `{leaf}` would be served at `{stripped}` but its component posts to `{baked}` `` |

**Fix:** none in user code. These guard Cadre's own `ScopedRoute`, and a failure is a Cadre bug.

---

## C8 — handler signature

**Phase:** Rust type check of the generated adapter. The HTTP adapter returns `topcoat::router::RouteFuture<'a>`. The page adapter returns `BoxView<'a>`. **Diagnostic spans, and literal equality of Rust types beyond ordinary coercion, are outside the guarantee.** Error text is rustc's.

| Failing handler (for `POST refund(id: OrderId, input: RefundForm) … { body form(input); }` under `scope org(org_id: OrgId)`) | Expected rustc failure class | Fix |
|---|---|---|
| `async fn refund(cx: &Cx, id: OrderId, org_id: OrgId, input: Validated<RefundForm>)` | mismatched types (argument order) | captures first: `cx, org_id, id, input` |
| `async fn refund(cx: &Cx, org_id: OrgId, id: OrderId, input: RefundForm)` | mismatched types: expected `RefundForm`, found `Validated<RefundForm>` | take `Validated<RefundForm>` |
| `async fn refund(org_id: OrgId, id: OrderId, input: Validated<RefundForm>)` | wrong number of arguments | first parameter is `cx: &Cx` |
| `fn refund(...) -> Result<SeeOther>` (not `async`) | `Future` bound not satisfied | make it `async fn` |
| handler holding a non-`Send` value across `.await` | future is not `Send` | drop the value before awaiting, or use a `Send` type |
| `PAGE` handler returning `Result<String>` | `View` bound not satisfied | return `Result<impl topcoat::view::View>` |
| `-> ExportSummary` leaf returning `Result<Json<ExportSummary>>` | mismatched types | return `Result<ExportSummary>`, which Cadre serializes |

---

## Startup and materialization checks

These run when the tree is materialized (`App::router_builder()`) or when the managed router is built (`cadre::App::build()`). They return `Err` before any request is served.

| ID | Check (frozen source) | Failing example | Required text | Fix |
|---|---|---|---|---|
| **B-C2-1** | Empty combinators are rejected | `access AccessRule::AnyOf(vec![]);` | ``cadre[C2]: leaf `{leaf}` has an empty `{AllOf|AnyOf}` access rule`` | supply at least one rule |
| **B-C2-2** | Identity-dependent rule with `Guard::None` | `access Authenticated;` with no `guard` declared | ``cadre[C2]: leaf `{leaf}` requires identity (`{rule}`) but its effective guard is `none`; declare `guard session;` or `guard bearer;` `` | declare a guard |
| **B-C2-3** | `GuestOnly` needs a guard that can establish guest status | `access GuestOnly;` under `guard none` | ``cadre[C2]: leaf `{leaf}` uses `GuestOnly` but guard `none` cannot establish guest status`` | `guard session;` |
| **B-C2-4** | `RecentAuth` requires a session | `access AccessRule::RecentAuth(d);` under `guard bearer` | ``cadre[C2]: leaf `{leaf}` uses `RecentAuth` but its effective guard is `bearer`; recent authentication requires `guard session` `` | session guard |
| **B-C2-5** | Repeated metadata field at one node | two `meta` items setting the same field | ``cadre[C2]: metadata field `{field}` is set twice in `{node}` `` | set it once, or set it in a child |
| **B-C5** | Opaque native identities | see C5-03 | see C5-03 | explicit marker path |
| **B-C7** | Native marker verification | see C7-04 | see C7-04 | Cadre bug |
| **B-K01** | Missing private admission frame for a matched leaf | raw-builder route registered beside managed ones under a managed prefix | request fails closed before managed user code (including layouts) runs | register through `router!` |

B-C2-4 follows the ledger rule "`RecentAuth` requires a session with recorded reauthentication". The ledger fixes the check, but not which phase rejects a statically incompatible guard. This catalog places it at startup with the other guard-compatibility checks.

**Outside Cadre's guarantee.** Additions made directly to the `RouterBuilder` returned by `App::router_builder()` remain subject to Topcoat's consuming `build()`. That function panics on duplicate routes (`builder.rs:425-448`) and on non-root path-scoped layers that match no route (`builder.rs:459-468`).

---

## Gate

Release gate **M1** proves C1–C8 at the phases above and K27 with canonical signing vectors. Until then:

- every message in this catalog is a target, not an observation;
- a `trybuild` expected-output file must be generated from the real macro and reviewed against this text, and never edited to match a failing implementation.
