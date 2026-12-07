# 2b. Diagnostics catalog

*Cadre design · chapter 2b · [index](../README.md) · grammar and semantics: [2. The `router!` DSL](2-dsl.md) · upstream: [seams](seams.md)*

This catalog lists every check that `cadre::router!` and `cadre::App` must perform under C1–C8. Each entry gives a failing snippet, the span target, the required diagnostic text and the fix. The check phases follow the frozen ledger.

> **Status: contractual, unobserved.** Cadre has no implementation. Each message below is the **design contract** for a future M1 test: a `trybuild` UI test for expansion and rustc cases, a builder test for `App::router_builder()` / `cadre::App::build()` cases, or a dispatch test for request-time cases. Every case is labelled with its **Verification** phase. None has been produced by a compiler or test run. Only rustc-owned text (C8 and Rust trait-bound errors) is outside Cadre's control. For that text this catalog gives the expected failure class, not wording.

---

## How diagnostics are emitted

| Phase | Owner | Form | M1 verification |
|---|---|---|---|
| **Expansion** | `cadre-router-macros` | `syn::Error` → `compile_error!` at a span inside the `router!` input | `trybuild` compile-fail (`trybuild/expansion`) |
| **Rust type check** | rustc | Ordinary trait-bound or type-mismatch errors on generated code | `trybuild` compile-fail (`trybuild/rustc`), failure class only |
| **Materialization** | `App::router_builder()` | `Err(cadre::Error)` returned to the caller | builder test (`#[test]` calling `App::router_builder()`) |
| **Startup** | `cadre::App::build()` | `Err(cadre::Error)` before a `Router` exists | builder test (`#[test]` calling `cadre::App::builder(..).build()`) |
| **Request** | Generated extractors, managed layers | HTTP error response, using the effective format | dispatch test (`TestClient` / raw `Router::handle`) |

Expansion diagnostics have these properties:

- **Stable-Rust form.** Stable proc macros cannot attach `note:` or `help:` sub-diagnostics, because `proc_macro::Diagnostic` is unstable. Every expansion diagnostic is therefore a single `error:` line that carries its own fix after `; `.
- **Prefix.** Each message starts with `cadre[Cn]:`, so tests and humans can find it.
- **Batching.** The macro collects all independent errors from one invocation and emits them together, through `syn::Error::combine`.
- **Leaf names.** Leaves are named by their **stable leaf name**: the dotted scope chain plus the leaf ident (`org.orders.refund`). A native leaf uses the last segment of its marker path (`admin.search_results`).
- **Template variables.** In the message text, `` `{…}` `` marks a substituted value. Everything else is literal.
- **Shared scaffolding.** A snippet marked *full input* is a complete `router!` invocation. Every other snippet is inserted at `/* SNIPPET */` in this valid scaffold, which on its own expands, type-checks and builds cleanly:

  ```rust
  cadre::router! {
      pub router App {
          principal User;          // User: Principal<TenantId = OrgId>
          guard session;
          access Authenticated;
          PAGE home() "/" => pages::home;
          /* SNIPPET */
      }
  }
  ```

  Handlers, DTOs and layers named in snippets are assumed to exist with the signatures that the fixed form requires. Each input contains **exactly one defect** and triggers only the diagnostic it illustrates; where an entry shows several inputs (A, B, …), each is a separate test case.

---

## C1 — fail-closed access

**Phase:** expansion. **Verification:** `trybuild/expansion`. **Contract:** K01.

### C1-01 Leaf without effective access

*Full input:*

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

**Phase:** expansion for declarations. Rust checks expression types. Startup checks materialized values (see [Startup](#startup-and-materialization-checks)). **Verification:** C2-01–C2-08 and C2-10 `trybuild/expansion` (C2-10 input C `trybuild/rustc`); C2-09 `trybuild/rustc`; B-C2-* builder tests. **Contract:** K02. The single table lives in [2 §2.3](2-dsl.md#23-inheritance).

### C2-01 Missing or misplaced `principal`

*Full input:*

```rust
cadre::router! { pub router App { guard session; access Public; PAGE home() "/" => pages::home; } }
```

- **Span:** the tree ident `App` when `principal` is missing. When `principal` appears in a scope or a second time, the extra `principal` keyword.
- **Text (missing):** ``cadre[C2]: router `{tree}` must declare `principal <Type>;` as its first item``
- **Text (misplaced or repeated):** ``cadre[C2]: `principal` may appear once, as the first item of the root; remove this declaration``
- **Fix:** write `principal User;` once, as the first item of the root.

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
- **Text:** ``cadre[C2]: `{directive}` cannot be overridden; `override` applies only to `access`, `guard`, `limit`, `layout` and `format```
- **Fix:** drop `override`. Layers append inside ancestors and cannot be removed. To skip an outer layer, move the leaf to a sibling scope. `path`, `tenant`, `meta` and `on_invalid` take no `override`.

### C2-03 `override` without an explicit inherited declaration

*Full inputs* (each a separate case; the ancestor value is the implicit default):

```rust
// Input A — ancestor format is the implicit Html
cadre::router! { pub router App { principal User; guard bearer; access Authenticated;
    scope api { override format Json; GET me() "/api/me" -> MeDto => api::me; } } }
// Input B — no ancestor limit
cadre::router! { pub router App { principal User; guard session; access Authenticated;
    scope print { override limit none; PAGE a() "/a" => print::a; } } }
// Input C — ancestor guard is the implicit none
cadre::router! { pub router App { principal User; access Authenticated;
    scope api { override guard bearer; format Json; GET me() "/api/me" -> MeDto => api::me; } } }
```

- **Span:** the `override` keyword.
- **Text:** ``cadre[C2]: `override {directive}` has no explicit inherited `{directive}` to replace; write `{directive} …;` without `override` to set the first value``
- **Fix:** A: `format Json;`. B: delete `override limit none;`, because limits are already disabled by default. C: `guard bearer;`.

### C2-04 Bare `limit`, `format` or `guard` over an explicit inherited value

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

- **Span:** the directive keyword (`format`, `limit`, `guard`) of the nested declaration.
- **Text:** ``cadre[C2]: `{directive}` is already set explicitly by `{ancestor}`; write `override {directive} …;` to replace it``
- **Fix:** A: delete the redundant inner `format Json;`. B: use `override limit RateLimit::per_min(TEN);` to replace the quota, or `override limit RateLimit::both(a, b);` for an explicit composition. `both` has no implicit parent operand.

### C2-05 Repeated single-valued directive at one node

```rust
scope orders {
    access Authenticated;
    access AccessRule::Perm(Perm::OrdersRead);
    PAGE index() "/orders" => orders::index;
}
```

- **Span:** the second directive keyword.
- **Text:** ``cadre[C2]: `{directive}` is declared twice in `{node}`; only `layer` and `meta` may repeat at one node``
- **Fix:** combine the rules into one expression, `access AccessRule::AllOf(vec![Authenticated, AccessRule::Perm(Perm::OrdersRead)]);`, or move one declaration to a child scope, where it conjoins.

The check applies to `path`, `tenant`, `access`, `guard`, `limit`, `layout`, `format` and `on_invalid`.

### C2-06 Reserved `none` without `override`

Input A / Input B:

```rust
scope print { layout none; PAGE a() "/a" => print::a; }   // A
scope print { limit none;  PAGE a() "/a" => print::a; }   // B
```

- **Span:** the `none` token.
- **Text:** ``cadre[C2]: `none` is reserved; write `override {directive} none;` to clear an inherited `{directive}` ``
- **Fix:** `override layout none;` or `override limit none;`. C2-03 still requires an explicit inherited value.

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
- **Optional captures** cannot reach this check: `scope team(team_id?: TeamId)` is a capture grammar error, [C3-14](#c3-14-optional-path-or-scope-capture).
- **Rust phase:** a capture whose type is not `U::TenantId` fails as an ordinary rustc type mismatch on the generated tenant binding.

### C2-08 Unsupported `format` value

```rust
scope api { format Xml; GET me() "/api/me" => api::me; }
```

- **Span:** the token after `format`.
- **Text:** ``cadre[C2]: `format` accepts only `Html` or `Json` ``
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

- **Phase:** A and B expansion (`trybuild/expansion`); C Rust type check (`trybuild/rustc`).
- **Span:** A, B: the `on_invalid` keyword. C: rustc's.
- **Text (A, B):** ``cadre[C2]: `on_invalid` on `{leaf}` requires a validated `body form(..)` and effective `format Html` (found {body_mode_or_format}); remove `on_invalid` ``
- **C (rustc class):** trait bound `cadre::router::PageHandle` not satisfied by the POST/`Json`/native handle type.
- **Fix:** A: `body form(input);` with a validated `ArchiveForm`, or remove `on_invalid`. B: remove `on_invalid`; JSON validation failures return the 422 `errors` map. C: `on_invalid App::show(id);` (a GET HTML `PAGE` handle).

---

## C3 — complete, one-to-one parameter binding

**Phase:** expansion. Rust checks extractor and encoder bounds. Concrete values are checked at request time. **Verification:** C3-01–C3-11, C3-14–C3-16, and C3-17 (explicit `query { … }` maps) `trybuild/expansion`; C3-12 `trybuild/rustc`; C3-13 dispatch tests; C3-17 whole-query DTO signed-path cases at outbound `signed()` and inbound `SignedUrl` dispatch tests. **Contract:** K03.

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
- **Text (sibling):** ``cadre[C3]: `{name}` is already defined in `{node}`; leaf and scope names generate handle methods and must be unique per node``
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
GET export(filter: ExportFilter) "/orders/export" -> ExportSummary => orders::export {
    query(filter);
}
```

- **Span:** the type after `->`.
- **Text:** ``cadre[C3]: typed output `-> {Type}` on `{leaf}` requires effective `format Json` (effective format is `Html`); add `format Json;` or return an untyped response``
- **Fix:** add `format Json;` (or `override format Json;` beneath an explicit `format Html;`).

### C3-12 Extractor or encoder bound not met (Rust phase)

A path capture type without inbound parsing or outbound formatting, a query type that does not deserialize, or a validated body DTO missing `DeserializeOwned + garde::Validate<Context = ()> + Send` fails as a rustc trait-bound error on the generated extractor or encoder. The wording and span are rustc's. **Verification:** `trybuild/rustc`, one input per missing bound.

- **Fix:** implement the missing bound. `form_raw` / `json_raw` remove **only** the `garde::Validate<Context = ()>` bound (the handler then receives `T`, not `Validated<T>`); they still require `T: DeserializeOwned + Send`. Only `multipart` and `raw` remove the deserialization bound, because the handler receives `Multipart` or `Body`.

### C3-13 Request-time failures

| Condition | Outcome |
|---|---|
| Missing required input | Extraction fails; error response in effective format |
| Malformed scalar | Extraction fails |
| Repeated scalar query key | Rejected |
| Missing optional input | Handler receives `None` |
| Validated DTO fails `garde` | Collected errors returned with 422 (K17); HTML forms follow `on_invalid`, or render an inline 422 HTML error without one |

**Verification:** dispatch tests, one request per row, through the built router.

### C3-14 Optional path or scope capture

Input A / Input B:

```rust
PAGE show(id?: OrderId) "/orders/{id}" => orders::show;                                   // A
scope team(team_id?: TeamId) { path "/teams/{team_id}"; PAGE home() "/" => teams::home; } // B
```

- **Span:** the `?` token.
- **Text (A):** ``cadre[C3]: path capture `{name}` of `{leaf}` cannot be optional; a path segment is always present — declare a separate leaf without the segment, or bind the value through `query` ``
- **Text (B):** ``cadre[C3]: scope capture `{name}` cannot be optional; scope captures are required path segments``
- **Fix:** A: `PAGE show(id: OrderId) "/orders/{id}" => orders::show;`. B: `scope team(team_id: TeamId) { … }`.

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
PAGE index(signed?: bool) "/orders" => orders::index { query { signed; } }
```

- **Span:** the input ident.
- **Text:** ``cadre[C3]: query setter `{name}` of `{leaf}` collides with the generated handle method `{name}`; rename the input and keep the wire name with `"{name}" = {new_name};` ``
- Reserved handle method names: `href`, `method`, `is_current`, `can`, `resolve`, `signed`, `with_body`, `request`, plus every child accessor of the same node.
- **Fix:** `PAGE index(signed_only?: bool) "/orders" => orders::index { query { "signed" = signed_only; } }`. (Here the wire name `signed` is allowed; the reserved wire names are only those of C3-17.)

### C3-17 Reserved signed-URL query name

```rust
GET download(file: FileId, kid?: String) "/files/{file}" => files::download {
    access SignedUrl;
    query { kid; }
}
```

- **Span:** the ident or string literal naming `kid`, `exp` or `sig`.
- **Text:** ``cadre[C3]: query name `{wire}` on `{leaf}` is reserved for signed URLs (`kid`, `exp`, `sig`); choose another wire name``
- **Phase:** expansion for field-mapped `query { … }` on **every** managed leaf (`trybuild/expansion`). For whole-query DTOs (`query(filter)`), Serde provides no exhaustive field-name metadata at macro or startup time (for example under `#[serde(flatten)]` or custom `Deserialize`), so the reservation applies to **signed paths** and is enforced in two M1 test cases: outbound `signed()` collision rejection (when serialized query output contains `kid`, `exp` or `sig`) and inbound `SignedUrl` dispatch rejection (duplicate reserved keys rejected with 400/403 before DTO decoding).
- **Fix:** remove the input, or rename the wire name (`"key_id" = kid;`).

---

## C4 — single, required, allowed body

**Phase:** expansion. **Verification:** `trybuild/expansion`.

### C4-01 Body on a leaf that cannot carry one

Input A / Input B:

```rust
PAGE search(input: SearchForm) "/search" => pages::search { body form(input); }    // A
GET  find(input: SearchForm) "/find" => api::find { body json(input); }            // B
```

- **Span:** the `body` keyword.
- **Text:** ``cadre[C4]: `{method}` leaf `{leaf}` cannot declare a `body`; bodies are allowed only on POST, PUT, PATCH and DELETE``
- **Fix (query):** `PAGE search(input: SearchForm) "/search" => pages::search { query(input); }`, where `SearchForm: DeserializeOwned` and `pages::search(cx: &Cx, input: SearchForm) -> Result<impl View>`.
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
POST upload(meta: UploadMeta, file: Upload) "/upload" => files::upload {
    body json(meta);
    body multipart(file);
}
```

- **Span:** the second `body` keyword.
- **Text:** ``cadre[C4]: `{leaf}` declares more than one `body`; a leaf has at most one body``
- **Fix:** `POST upload(file: Upload) "/upload" => files::upload { body multipart(file); }` with `files::upload(cx: &Cx, file: Multipart)` (requires `topcoat/multipart`). Read the metadata from multipart fields, a query string or headers instead.

### C4-03 Optional body

```rust
POST refund(id: OrderId, input?: RefundForm) "/orders/{id}/refund" => orders::refund { body form(input); }
```

- **Span:** the `?` after the body input.
- **Text:** ``cadre[C4]: body input `{name}` of `{leaf}` cannot be optional; a declared body is required``
- **Fix:** `input: RefundForm`.

---

## C5 — no duplicate or conflicting endpoints

**Phase:** expansion for managed leaves. Materialization (`App::router_builder()`) for opaque native identities. **Verification:** C5-01/C5-02 `trybuild/expansion`; C5-03 builder tests. **Contract:** K04.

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
- **Fix:** rename the capture **and** its signature binding: `POST cancel(id: OrderId) "/orders/{id}" => orders::cancel;`. The handler `orders::cancel(cx: &Cx, id: OrderId)` binds positionally, so its parameter name may stay, but the DSL input must match the path capture (C3-01). Matcher spellings are checked across **all** methods.

`cadre::App::build()` installs `TrailingSlash::Strict` (Topcoat's default is `Redirect`), so `/orders` and `/orders/` are different endpoints and do not conflict.

### C5-03 Native identity conflict (materialization)

The proc macro cannot evaluate another macro's marker, so these conflicts are checked by `App::router_builder()`, which returns `Err`. Exact path sharing across **different** methods is supported and is not a conflict. The preflight distinguishes three cases:

| Case | Example | Required text | Fix |
|---|---|---|---|
| Duplicate method and stripped path | two markers baking `POST /_topcoat/runtime/shards/abc`, or a managed `POST` declared at that URL | ``cadre[C5]: native `{leaf}` (`POST {url}`) duplicates `POST {url}` of `{other}` `` | give one marker an explicit static path: `#[shard("/…")]` or, for a procedure, `#[procedure("/…")]` |
| Incompatible matcher pattern | a marker static path that conflicts with a managed capture spelling in `matchit` 0.9.2 | ``cadre[C5]: native `{leaf}` path `{url}` conflicts with `{other_path}` of `{other}` in the router matcher (matchit 0.9.2): {matchit_reason}`` | choose a `#[shard("/…")]` / `#[procedure("/…")]` path that does not overlap the managed spelling |
| Duplicate marker ID | the same marker listed twice (`shard admin::search_results;` in two scopes) | ``cadre[C5]: native marker `{marker}` (id {id}) is registered twice, by `{leaf}` and `{other}`; a marker may be registered once`` | remove the duplicate registration |

Raw additions to the returned builder bypass this preflight. Topcoat's own `build()` asserts on duplicates and **panics** (`builder.rs:425-448`); that panic is outside Cadre's guarantee and is not an M1 case.

---

## C6 — no dead layers or layouts

**Phase:** expansion. **Verification:** `trybuild/expansion`. Upstream's unused-registration assertion panics only for non-root path-scoped **layers** (`builder.rs:459-468`). Cadre also rejects dead layouts.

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

---

## C7 — native leaf safety

**Phase:** expansion, plus startup verification. **Verification:** C7-01–C7-03 `trybuild/expansion`; C7-04 builder tests (`cadre::App::build()`). **Contract:** K06.

### C7-01 Wire, path or `on_invalid` on a native leaf

Input A / Input B (each under `scope admin { path "/admin"; … }`):

```rust
shard admin::search_results { query { q; } }      // A
procedure admin::reindex { body json(input); }    // B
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
- **Fix:** move the shard to a non-parameterized scope such as `scope live { access AccessRule::Authenticated; shard orders::search_results; }`. The marker takes `u64` (`Surrogated`) and converts to `OrgId` immediately; the shared service authorizes with `cadre::auth::authorize_in(cx, &org_id, action, &record)` on both the inline and POST paths (K06).

### C7-04 Native marker verification (startup)

At `cadre::App::build()`, for each native leaf:

| Failed condition | Required text |
|---|---|
| Marker methods ≠ exactly `POST` | ``cadre[C7]: native `{leaf}` must be POST-only, found {methods}`` |
| `ScopedRoute::id()` ≠ marker ID | ``cadre[C7]: native `{leaf}` route id changed by scoping`` |
| Stripped scoped path ≠ marker's baked URL | ``cadre[C7]: native `{leaf}` would be served at `{stripped}` but its component posts to `{baked}` `` |

**Fix:** none in user code. These guard Cadre's own `ScopedRoute`, and a failure is a Cadre bug. The M1 builder test injects a deliberately broken test `ScopedRoute` to exercise each row.

---

## C8 — handler signature

**Phase:** Rust type check of the generated adapter. **Verification:** `trybuild/rustc`, one input per row, including the argument, output, lifetime and `Send` rows. The HTTP adapter returns `topcoat::router::RouteFuture<'a>`. The page adapter returns `BoxView<'a>`. **Diagnostic spans, and literal equality of Rust types beyond ordinary coercion, are outside the guarantee.** Error text is rustc's.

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
| `-> ExportSummary` leaf returning `Result<Json<ExportSummary>>` | mismatched types | return `Result<ExportSummary>`, which Cadre serializes |

---

## Startup and materialization checks

These run when the tree is materialized (`App::router_builder()`) or when the managed router is built (`cadre::App::build()`). They return `Err` before any request is served. **Verification:** builder tests, except B-K01, which is a dispatch test against a router built with raw `RouterBuilder::build()`.

| ID | Check (frozen source) | Failing example | Required text | Fix |
|---|---|---|---|---|
| **B-C2-1** | Empty combinators are rejected | `access AccessRule::AnyOf(vec![]);` | ``cadre[C2]: leaf `{leaf}` has an empty `{AllOf|AnyOf}` access rule`` | supply at least one rule |
| **B-C2-2** | Identity-dependent rule with `Guard::None` | `access Authenticated;` with no `guard` declared | ``cadre[C2]: leaf `{leaf}` requires identity (`{rule}`) but its effective guard is `none`; declare `guard session;` or `guard bearer;` `` | declare a guard |
| **B-C2-3** | `GuestOnly` needs a guard that can establish guest status | `access GuestOnly;` under `guard none` | ``cadre[C2]: leaf `{leaf}` uses `GuestOnly` but guard `none` cannot establish guest status`` | `guard session;` |
| **B-C2-4** | `RecentAuth` requires a session | `access AccessRule::RecentAuth(d);` under `guard bearer` | ``cadre[C2]: leaf `{leaf}` uses `RecentAuth` but its effective guard is `bearer`; recent authentication requires `guard session` `` | session guard |
| **B-C2-6** | Tenant-bound leaf with `Guard::None`, checked independently of the access expression | `scope org(org_id: OrgId) { path "/orgs/{org_id}"; tenant org_id; guard session; access Authenticated; PAGE card() "/card" => org::card { override access AccessRule::Public; override guard none; } }` | ``cadre[C2]: leaf `{leaf}` is bound to tenant `{tenant}` but its effective guard is `none`; tenant membership requires identity — remove `override guard none;` `` | keep a session or bearer guard; a guest page belongs outside the tenant scope |
| **B-C2-5** | Repeated metadata field at one node | two `meta` items setting the same field | ``cadre[C2]: metadata field `{field}` is set twice in `{node}` `` | set it once, or set it in a child |
| **B-C5** | Opaque native identities | see C5-03 | see C5-03 | explicit marker path |
| **B-C7** | Native marker verification | see C7-04 | see C7-04 | Cadre bug |
| **B-K27-1** | `SignedUrl` on an unsafe method | `POST revoke(file: FileId) "/files/{file}/revoke" => files::revoke { access SignedUrl; }` (a literal `SignedUrl` is also rejected at expansion with the same text) | ``cadre[K27]: leaf `{leaf}` admits `SignedUrl` on `{method}`; signed links are restricted to safe reads (GET, HEAD)`` | use `GET` for the read, and an authorized `POST` for the state change |
| **B-K01** | Generated managed leaf built without `cadre::App::build()` | `App::router_builder()?.build()` (raw Topcoat `build()`), then a request to a generated page `org.orders.show` whose scope layer, leaf layer, layout and handler each increment an instrumented counter | `ManagedAdmissionLayer` at `/(cadre_managed)` finds no private request frame and fails closed with a generic 500; **all four counters stay at zero** | build through `cadre::App::builder(App::router_builder()?, services).build()?` |

B-C2-2 and B-C2-6 are independent: B-C2-2 inspects the effective access expression, and B-C2-6 inspects effective tenant binding, so `override access AccessRule::Public;` cannot hide a tenant-bound leaf from B-C2-6.

B-K01 tests the generated-leaf boundary only. Ordinary routes added to the raw builder outside `/(cadre_managed)` are not managed leaves and stay under K09 (no Cadre admission); that is not a B-K01 case.

B-C2-4 follows the ledger rule "`RecentAuth` requires a session with recorded reauthentication". The ledger fixes the check, but not which phase rejects a statically incompatible guard. This catalog places it at startup with the other guard-compatibility checks.

**Outside Cadre's guarantee.** Additions made directly to the `RouterBuilder` returned by `App::router_builder()` remain subject to Topcoat's consuming `build()`. That function panics on duplicate routes (`builder.rs:425-448`) and on non-root path-scoped layers that match no route (`builder.rs:459-468`).

---

## Gate

Release gate **M1** proves C1–C8 at the phases above — `trybuild` for expansion and rustc cases, builder tests for materialization and startup, dispatch tests for request-time cases and B-K01 — and K27 with canonical signing vectors. Until then:

- every message in this catalog is a target, not an observation;
- a `trybuild` expected-output file must be generated from the real macro and reviewed against this text, and never edited to match a failing implementation.
