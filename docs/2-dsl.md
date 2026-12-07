# 2. The `router!` DSL

*Cadre design · chapter 2 · [index](../README.md) · prev: [1. Why](1-why.md) · next: [3. Auth & Permissions](3-auth.md) · diagnostics: [2b. Diagnostics catalog](2b-diagnostics.md) · upstream: [seams](seams.md)*

This chapter specifies `cadre::router!`: its grammar, the inheritance table, parameterized scopes, layout lowering, the handler binding contract, signed URLs and the three generated outputs. It follows the frozen Canonical Specification Ledger. Every `cadre` signature here is **normative design**. Cadre has no implementation yet, so "generates", "rejects" and "returns" describe what the macro and runtime **must** do. None of it has been observed. The supported target is stable Rust 1.99, Edition 2024, with `topcoat = "=0.12.1"` and `toasty = "=0.11.0"`.

In this chapter `Cx` means `topcoat::context::Cx`, `Result<T>` means `cadre::Result<T> = topcoat::Result<T>`, `Duration` means `std::time::Duration`, and `Method` means `topcoat::router::Method`.

---

## 2.1 Design rule

- **The signature is for the caller.** It names the leaf and its typed inputs (`id: OrderId`, `status?: OrderStatus`, `input: RefundForm`).
- **The block is for the wire and policy.** It says where each input comes from (`query`, `header`, `cookie`, `body`) and what governs the leaf (`access`, `guard`, `limit`, `layout`, `format`, `layer`, `meta`, `on_invalid`).
- **The macro owns the tree and nothing else.** Every behavior is an ordinary Rust value, type or function: `AccessRule::Perm(Perm::BillingRefund)`, `RateLimit::per_min(..)`, `ui::shell`, `orders::show`.
- **Day 1 has one tree.** One `router!` invocation owns every managed endpoint. Handlers, policies and views can still be split across normal Rust modules (tradeoff **T2**, §2.10).

---

## 2.2 Grammar

`Vis`, `Ident`, `Type`, `Expr`, `ExprPath` and `Str` are Rust syntax categories. Braces and semicolons in quotes are literal. `principal` occurs once, at the root. The root and each scope are lexical nodes, and an item applies to the whole node it appears in.

```ebnf
tree       = Vis "router" Ident "{" "principal" Type ";" { node_item } "}" ;
node_item  = scope | part | page | route | native | path | tenant | policy ;
scope      = "scope" Ident [ "(" [ captures ] ")" ] "{" { node_item } "}" ;
captures   = capture { "," capture } [ "," ] ;
capture    = Ident ":" Type ;
path       = "path" Str ";" ;
tenant     = "tenant" Ident ";" ;

part       = "part" Ident "(" [ fields ] ")" "{" { wire } "}" ;
fields     = field { "," field } [ "," ] ;
field      = Ident [ "?" ] ":" Type | ".." Ident ;

page       = "PAGE" Ident "(" [ fields ] ")" Str "=>" ExprPath tail ;
route      = method Ident "(" [ fields ] ")" Str [ "->" Type ] "=>" ExprPath tail ;
method     = "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" ;
tail       = ";" | "{" { wire | policy | invalid } "}" ;
native     = ("shard" | "procedure") ExprPath (";" | "{" { policy } "}") ;

policy     = access | guard | limit | layout | format | layer | meta ;
access     = [ "override" ] "access" Expr ";" ;
guard      = [ "override" ] "guard" ("none" | "session" | "bearer") ";" ;
limit      = "limit" Expr ";" | "override" "limit" (Expr | "none") ";" ;
layout     = "layout" ExprPath ";" | "override" "layout" (ExprPath | "none") ";" ;
format     = [ "override" ] "format" ("Html" | "Json") ";" ;
layer      = "layer" Expr ";" ;
meta       = "meta" Expr ";" ;
invalid    = "on_invalid" Expr ";" ;

wire       = "query" ("(" Ident ")" ";" | maps)
           | ("header" | "cookie") maps
           | "body" mode "(" Ident ")" ";" ;
maps       = "{" { (Ident | Str "=" Ident) ";" } "}" ;
mode       = "form" | "json" | "form_raw" | "json_raw" | "multipart" | "raw" ;
```

Notes on the grammar:

- `none` is reserved in layout and limit position. It is accepted only after `override`.
- `override` is grammatical only on `access`, `guard`, `limit`, `layout` and `format`. It has no production for `path`, `tenant`, `layer`, `meta`, `on_invalid` or `principal`.
- `format` accepts only `Html` or `Json`. There is no custom format expression.
- Native leaves (`shard`, `procedure`) accept only `policy` items. They have no signature, path string, wire or `on_invalid`.
- `query(filter);` is **whole-query binding** to one DTO argument. `query { status; "q" = search; }` is **field-mapped** binding. `Str "=" Ident` maps a wire name to a signature argument.
- `guard` selects a credential transport: `none`, `session` or `bearer`. The values correspond to `cadre::auth::Guard::{None, Session, Bearer}`.
- `access` takes an expression of type `cadre::auth::AccessRule<U>`, where `U` is the `principal` type. Examples write `AccessRule::Perm(Perm::BillingRefund)` and `AccessRule::Role(Role::Admin)`. Variant imports may shorten the outer constructor (`use cadre::auth::AccessRule::{Public, Authenticated, SignedUrl};`).
- `subrouter!` and `mount` are **not part of the Day‑1 grammar** (§2.10).

---

## 2.3 Inheritance

**This is the sole C2/K02 inheritance table.** Other chapters link here instead of restating it.

| Directive | Root/omission | Ordinary declaration | `override` |
|---|---|---|---|
| `principal` | Required once | Binds the tree’s `U` | Illegal |
| `path` | Empty prefix | Append literal segments to parent | Illegal |
| `tenant` | Global, otherwise inherit | Bind one required local capture | Illegal |
| `guard` | Implicit `none`, otherwise inherit | Set first explicit guard | Replace explicit inherited guard and retain access |
| `access` | Unset, otherwise inherit | First sets the rule; child conjoins parent and local rule | Replace the inherited expression |
| `layout` | Empty chain, otherwise inherit | Append an inner layout | A path replaces the chain with one layout; `none` clears it |
| `layer` | Empty list, otherwise inherit | Append inside ancestors, top-to-bottom | Illegal |
| `limit` | Implicitly disabled, otherwise inherit | Set first explicit quota, possibly `RateLimit::both(a, b)` | Replace inherited quota or disable with `none` |
| `format` | Implicit `Html`, otherwise inherit | Set first explicit format | Replace explicit inherited format |
| `meta` | Empty, otherwise inherit | Merge by field; nearest wins | Illegal |
| `on_invalid` | Leaf-local | One validated HTML form fallback | Illegal |

Rules that follow from the table:

1. **An implicit default permits a first ordinary declaration.** At the root, `format Json;` is legal because the inherited `Html` is implicit.
2. **`override` requires an explicit inherited declaration.** `override format Json;` with no ancestor `format` is an error, and so is `override limit none;` with no ancestor `limit`.
3. **A bare nested `limit` or `format` over an explicit inherited value is an error,** even if the spelling is identical. The same "set first explicit" rule applies to `guard`.
4. **An ordinary nested `access` conjoins.** `access Authenticated;` on a scope plus `access AccessRule::Perm(Perm::BillingRefund);` on a leaf gives the leaf `Authenticated ∧ Perm(BillingRefund)`. Loosening needs `override access …;`.
5. **An ordinary nested `layout` composes.** `layout ui::shell;` at the root plus `layout ui::admin_shell;` in a scope gives `[shell, admin_shell]`.
6. **Only `layer` and `meta` may repeat at one node.** Repeated metadata fields at one node are errors.
7. **`RateLimit::both(a, b)` explicitly constructs a quota value.** It has no implicit operand that refers to the parent quota.
8. **`override access Public` cannot erase a tenant boundary.** Tenant binding imposes authenticated target membership independently of the replaceable access expression ([3. Auth](3-auth.md)).
9. **Access is fail-closed (C1).** Every page, HTTP route, shard and procedure must have an effective explicit access rule.

The [diagnostics catalog](2b-diagnostics.md) lists each rule with a failing snippet and its required error text.

---

## 2.4 Parameterized scopes and tenants

A scope can declare **captures**. A capture is a typed path parameter owned by the scope rather than by a leaf.

```rust
scope org(org_id: OrgId) {
    path "/orgs/{org_id}";
    tenant org_id;
    // …
}
```

This is the canonical parameterized scope.

- **Binding once.** An inherited capture appears once in the handle chain (`App::org(org_id)`) and once in the handler arguments. A descendant leaf does not redeclare it.
- **`tenant`** is permitted only on a scope with a required local capture whose type is `U::TenantId`. The macro checks the name and optionality. Rust checks the type. A tenant binding cannot be rebound by a descendant.
- **Tenant semantics.** Every leaf below a tenant-bound scope requires authenticated membership of the actor in that target tenant, in addition to its access expression.
- **Native leaves** (`shard`, `procedure`) cannot appear under a parameterized or tenant-bound scope (C7). Their URL is baked by the upstream macro and cannot carry a capture. A native leaf therefore sits under a global scope (for example `scope live { access AccessRule::Authenticated; … }`, request target `Target::Global`). Its wire arguments are `u64` / `Vec<u64>`, which implement Topcoat 0.12.1 `Surrogated`, and are converted immediately to `OrgId` / `OrderId`. Tenant permission and per-record policy then run through `cadre::auth::authorize_in(cx, &org_id, action, &record)`, never through target-implicit `authorize` ([3. Auth](3-auth.md)).
- **Scope captures are always required.** The `capture` production has no `?`, so `scope team(team_id?: TeamId)` is a capture grammar error ([2b C3-14](2b-diagnostics.md#c3-14-optional-path-or-scope-capture)).

---

## 2.5 Handler binding contract

Handlers are ordinary Rust `async fn`s with no routing attributes.

### Argument order

Arguments are `&Cx`, then outer-to-inner **scope captures**, then the leaf's inputs in **expanded declaration order**. `..part` expands in place.

### Binding rules

- **Parts.** The macro expands visible lexical parts in place before checking bindings. It rejects missing names, cycles, shadowed or duplicate generated names, duplicate wire aliases and case-insensitive header collisions.
- **Exactly one source per input (K03).** Each expanded input binds to exactly one source: a path capture, a `query` entry (or the whole-query DTO), a `header` entry, a `cookie` entry or the `body`. Scope captures bind once. Aliases and parts cannot claim the same scalar input twice.
- **Whole-query binding is exclusive** with field-mapped query binding on the same leaf.
- **Optionality.** A missing optional input yields `None`. A missing required input, or a malformed scalar, fails extraction. Repeated scalar keys are rejected.
- **Path captures.** A scalar path capture requires inbound parsing and outbound formatting. A path capture is always required: `PAGE show(id?: OrderId) "/{id}"` is rejected at expansion ([2b C3-14](2b-diagnostics.md#c3-14-optional-path-or-scope-capture)). URL construction rejects invalid segments.
- **Catch-all captures.** A `{*rest}` capture binds a signature input whose type is `topcoat::router::CatchAllSegments` (read by `path_param_segments(cx, name)`, [seams §7](seams.md#7-routeid-is_current-and-links)) or a type implementing `TryFrom<CatchAllSegments>` for inbound parsing and yielding an iterator of segments for outbound formatting. It preserves segment boundaries and encodes each segment separately. A catch-all must be the last segment of the effective path and cannot be optional.
- **Path syntax (validated before matching).** Expansion first validates every scope `path` and leaf path with Topcoat's full-segment rules (`topcoat-router-0.12.1/src/path.rs:818`, `validate_segment`): a capture `{name}` or `{*name}` must occupy a whole segment, segments are non-empty, and braces are balanced. `"/orders/{id}.json"` is therefore invalid, and `"/orders/{id}/json"` is valid. Only syntactically valid paths proceed to the C5 `matchit` check. An invalid path is its own diagnostic ([2b C3-15](2b-diagnostics.md#c3-15-invalid-topcoat-path-syntax)).
- **Path joining.** The effective path is the Topcoat `Path::join` of ancestor scope `path`s and the leaf path (`topcoat-router-0.12.1/src/path.rs:211-234`). Joining the root path `"/"` onto either side leaves the other side unchanged, so `path "/login";` plus a leaf `"/"` yields `/login`, and a root-level leaf `"/"` yields `/`. A trailing slash on the left side is dropped when segments follow it (`"/settings/"` + `"/export"` → `/settings/export`). An explicitly declared trailing slash on the final segment (a leaf `"/orders/"`) is preserved and, under the managed `TrailingSlash::Strict` policy (§2.7), is a different endpoint from `/orders`.
- **Body.** When declared, a body is required and unique. It is allowed only on `POST`, `PUT`, `PATCH` and `DELETE` (C4).

### Body modes and the argument type the handler receives

| `body` mode | Handler receives | Requirement |
|---|---|---|
| `form(input)` | `cadre::forms::Validated<T>` | `T: DeserializeOwned + garde::Validate<Context = ()> + Send` |
| `json(input)` | `cadre::forms::Validated<T>` | `T: DeserializeOwned + garde::Validate<Context = ()> + Send` |
| `form_raw(input)` | `T` after deserialization | explicit raw opt-out |
| `json_raw(input)` | `T` after deserialization | explicit raw opt-out |
| `multipart(input)` | `topcoat::router::content::multipart::Multipart` | requires the `topcoat/multipart` feature (not enabled by the plain pin; Cadre's proposed `multipart` feature forwards it) |
| `raw(input)` | `topcoat::router::Body` | — |

`Validated<T>` derefs to `T` and has `into_inner(self) -> T`. Only successful validation constructs it. It has no public unchecked constructor and no `Deserialize`, `From<T>` or `DerefMut`. Async or database-dependent checks are explicit service calls (T4). Only successfully decoded validated form or JSON input reaches a validated handler (K17).

### `on_invalid`

`on_invalid` is leaf-local and applies only to a leaf with a validated `body form(input)` and effective `format Html`. Its expression must have a generated **PAGE handle** type: every `PAGE` handle implements the sealed marker trait `cadre::router::PageHandle` (GET, HTML), and HTTP route handles (`POST`, `Json`, native) do not, so a non-GET or non-HTML target fails the Rust bound `impl PageHandle`. The expression is built from the already-decoded path captures and cannot depend on a successfully decoded invalid form. Expansion rejects `on_invalid` on a leaf without `body form(..)` (including `form_raw`, `json`, `json_raw`, `multipart`, `raw`) or with effective `format Json` ([2b C2-10](2b-diagnostics.md#c2-10-misplaced-on_invalid-or-wrong-target)). Without a fallback, Cadre responds with an inline HTML error page at status 422 carrying the collected field errors (K17).

### Return types

| Leaf | Handler return type |
|---|---|
| `PAGE` (always GET) | `Result<impl topcoat::view::View>` |
| HTTP route without `-> O` | `Result<impl topcoat::router::response::AsyncIntoResponse + Send>` |
| HTTP route with `-> O` | `Result<O>` with `O: Serialize + Send`; requires effective `format Json` |

A typed route succeeds with 200. A handler that needs another status or custom headers uses the untyped response surface.

### Identity

Identity comes from `cx`, not from a positional parameter. Changing a scope's `access` therefore never changes a handler's argument list:

```rust
pub fn auth<U: Principal>(cx: &Cx) -> Result<&Auth<U>>;
pub fn user<U: Principal>(cx: &Cx) -> Result<&U>;
pub fn try_user<U: Principal>(cx: &Cx) -> Option<&U>;
```

`auth` and `user` are synchronous after guard resolution. `try_user` is the lossy display accessor.

### Compiler-checked adapter (C8)

The macro generates an adapter that calls the handler with the arguments above. Rust checks the call, argument order, awaited output, lifetimes and the required `Send` boundary. The HTTP adapter returns `topcoat::router::RouteFuture<'a>`. The page adapter returns `BoxView<'a>`. Diagnostic spans, and literal equality of Rust types beyond ordinary coercion, are outside the guarantee.

---

## 2.6 Worked example

```rust
use std::num::NonZeroU32;
use cadre::auth::AccessRule::{self, Authenticated, GuestOnly, Public, SignedUrl};
use cadre::limit::{LimitKey, RateLimit};

const TEN: NonZeroU32 = NonZeroU32::new(10).unwrap();

cadre::router! {
    pub router App {
        principal User;
        guard session;
        layout ui::shell;

        part paging(page?: u32, per_page?: u32) {
            query { page; per_page; }
        }

        PAGE home() "/" => pages::home { access Public; }
        GET healthz() "/healthz" => ops::healthz { access Public; }

        scope account {
            path "/account";
            access GuestOnly;

            PAGE login() "/login" => account::login_page;
            POST login_submit(input: LoginForm) "/login" => account::login {
                limit RateLimit::per_min(TEN).burst(TEN).by(LimitKey::Ip);
                body form(input);
                on_invalid App::account().login();
            }
        }

        scope org(org_id: OrgId) {
            path "/orgs/{org_id}";
            tenant org_id;
            access Authenticated;
            layout ui::org_shell;
            layer AuditLayer::new();

            scope orders {
                PAGE index(status?: OrderStatus, ..paging) "/orders" => orders::index {
                    query { status; }
                }
                PAGE show(id: OrderId) "/orders/{id}" => orders::show;
                POST refund(id: OrderId, input: RefundForm) "/orders/{id}/refund" => orders::refund {
                    access AccessRule::Perm(Perm::BillingRefund);
                    limit RateLimit::per_min(TEN).by(LimitKey::UserOrIp);
                    body form(input);
                    on_invalid App::org(org_id).orders().show(id);
                }
                GET export(filter: ExportFilter) "/orders/export" -> ExportSummary => orders::export {
                    format Json;          // first explicit format: no `override`
                    query(filter);        // whole-query binding
                }
            }
        }

        scope admin {
            path "/admin";
            access AccessRule::Role(Role::Admin);
            layout ui::admin_shell;

            PAGE dashboard() "/dashboard" => admin::dashboard;
            PAGE print_report() "/report/print" => admin::print_report {
                override layout ui::bare;     // chain becomes [bare]
            }
            PAGE raw_report() "/report/raw" => admin::raw_report {
                override layout none;         // chain becomes []
            }
            shard admin::search_results;
            procedure admin::reindex {
                access AccessRule::Perm(Perm::SearchReindex);
            }
        }

        scope files {
            path "/files";
            GET download(file: FileId) "/{file}" => files::download { access SignedUrl; }
        }

        scope api {
            path "/api";
            override guard bearer;    // replaces explicit root `guard session`
            access Authenticated;
            format Json;
            GET me() "/me" -> MeDto => api::me;
        }
    }
}
```

Effective values for selected leaves:

| Leaf name | Method · public path | Effective access | Guard | Layout chain | Format |
|---|---|---|---|---|---|
| `org.orders.index` | GET `/orgs/{org_id}/orders` | `Authenticated` + tenant `org_id` | session | `[shell, org_shell]` | Html |
| `org.orders.refund` | POST `/orgs/{org_id}/orders/{id}/refund` | `Authenticated ∧ Perm(BillingRefund)` + tenant | session | — (not a page) | Html |
| `org.orders.export` | GET `/orgs/{org_id}/orders/export` | `Authenticated` + tenant | session | — | Json |
| `admin.print_report` | GET `/admin/report/print` | `Role(Admin)` | session | `[bare]` | Html |
| `admin.raw_report` | GET `/admin/report/raw` | `Role(Admin)` | session | `[]` | Html |
| `admin.search_results` | POST baked `/_topcoat/runtime/shards/<16 hex>` | `Role(Admin)` | session | — (native) | Html |
| `api.me` | GET `/api/me` | `Authenticated` | bearer | — | Json |

`/orgs/{org_id}/orders/{id}` and `/orgs/{org_id}/orders/export` are distinct matcher spellings. C5 checks every such pair with the locked `matchit` 0.9.2 across all methods. [2b, C5](2b-diagnostics.md#c5--no-duplicate-or-conflicting-endpoints) shows spellings that do conflict.

Handlers for the `orders` scope:

```rust
use cadre::forms::Validated;

// PAGE index(status?: OrderStatus, ..paging) under scope org(org_id: OrgId)
pub async fn index(
    cx: &Cx,
    org_id: OrgId,
    status: Option<OrderStatus>,
    page: Option<u32>,
    per_page: Option<u32>,
) -> Result<impl topcoat::view::View> { /* … */ }

// POST refund(id: OrderId, input: RefundForm) with `body form(input)`
pub async fn refund(
    cx: &Cx,
    org_id: OrgId,
    id: OrderId,
    input: Validated<RefundForm>,
) -> Result<impl topcoat::router::response::AsyncIntoResponse + Send> {
    let order = orders::load(cx, &org_id, &id).await?;
    let proof = cadre::auth::authorize(cx, Refund, &order).await?;
    billing::issue_refund(proof, input).await?;
    Ok(topcoat::router::error::see_other(App::org(org_id).orders().show(id).resolve(cx)?))
}

// GET export(filter: ExportFilter) -> ExportSummary with `format Json; query(filter);`
pub async fn export(cx: &Cx, org_id: OrgId, filter: ExportFilter) -> Result<ExportSummary> { /* … */ }
```

`topcoat::router::error::see_other` is Topcoat's redirect helper (`topcoat-router-0.12.1/src/error/redirect.rs:161`). `issue_refund` consumes the action-specific proof `Authorized<'_, Order, Refund>` and takes target identity from it (K15; [3. Auth](3-auth.md)).

---

## 2.7 Lowering onto Topcoat

### Layout lowering (T3)

Topcoat 0.12.1 selects a page's layouts by **path prefix**. A Topcoat layout has no opt-out (`page.rs:279-290`). Virtual group segments `(name)` are stripped from the public URL (`path.rs:170`) but kept for prefix matching. Cadre uses this as follows:

1. Assign reserved virtual groups to the managed root (`/(cadre_managed)`, see below), each lexical scope and each leaf.
2. Each page's registered path is the complete scope-group chain, then a unique leaf group, then one nested group for each element of the page's **effective** layout chain, then the public path.
3. Each layout is registered at its corresponding page-specific prefix.
4. Scope layers are registered at scope-group prefixes. Leaf layers are registered at the leaf prefix.

So the chains `[shell, admin]`, `[]` and `[bare]` produce two, zero and one layout respectively, and every ancestor scope layer still applies. One endpoint is emitted per declared method and leaf.

Schematically, with group spellings left private (`<…>` stands for a reserved group):

```text
admin.dashboard     /(<root>)/(<admin>)/(<leaf>)/(<L0>)/(<L1>)/admin/dashboard   layouts: shell@…/(<L0>), admin_shell@…/(<L1>)
admin.print_report  /(<root>)/(<admin>)/(<leaf>)/(<L0>)/admin/report/print      layouts: bare@…/(<L0>)
admin.raw_report    /(<root>)/(<admin>)/(<leaf>)/admin/report/raw               layouts: none
scope layer on admin is registered at /(<root>)/(<admin>), which prefixes all three
```

Registering a raw `/` layout would wrap every managed page, including a page whose effective chain is empty. Cadre therefore never does it.

### Pages and routes

- `PAGE` lowers to a generated `topcoat::router::Page` that occupies GET.
- An HTTP leaf lowers to a generated `topcoat::router::Route` with exactly its declared method.
- Both hold the leaf's shared `RouteId`, which the generated handle also uses (K08).
- An explicit `HEAD` leaf may share the exact path of a GET leaf. Otherwise Topcoat aliases HEAD to GET (`endpoint.rs:127`).
- **Trailing slash.** Topcoat's default `TrailingSlash` is `Redirect` (`topcoat-router-0.12.1/src/trailing_slash.rs:36-37`). `cadre::App::build()` explicitly installs `TrailingSlash::Strict` (`RouterBuilder::trailing_slash`, `builder.rs:239`), so the declared form is the only matching form. `App::router_builder()` alone does not set it; a raw `build()` on that builder keeps `Redirect`.

### Managed admission boundary (K01)

Every managed leaf — page, HTTP route and native `ScopedRoute` — is registered beneath one reserved internal virtual group prefix, `/(cadre_managed)`, ahead of every scope, leaf and layout group. The macro generates a `ManagedAdmissionLayer` registered at `/(cadre_managed)`. Because that prefix is shorter than every scope-group prefix, the layer runs **outside all user scope layers, leaf layers and layouts** of every managed leaf (path-bound layers nest least-specific first, [seams §3](seams.md#3-layer-selection-specificity-first-lifo-only-on-ties)). It requires the private request frame that only `cadre::App::build()`'s `AuthLayer` installs. If a caller builds the output of `App::router_builder()` with raw `RouterBuilder::build()`, no frame exists, and `ManagedAdmissionLayer` fails closed (generic 500 response, no handler call) **before any user scope layer, layout or handler runs**. The group is stripped from the public URL. Ordinary raw routes that an integrator adds to the builder outside `/(cadre_managed)` are not managed leaves and stay under K09.

### Native leaves (K06)

`shard` and `procedure` wrap the upstream marker in `ScopedRoute<R>`.

- `ScopedRoute` prefixes **only virtual groups**. It delegates the ID and the handler, and installs native context before managed metadata.
- The marker's baked URL, method, ID and native context are preserved. Static public scope prefixes such as `path "/admin"` are **not** prepended to the baked URL.
- At startup Cadre verifies that the marker is POST-only, that its ID is preserved, and that its stripped URL is unchanged (C7).

A shard has two entry paths: inline rendering inside the enclosing page's `Cx`, and an independently dispatched re-render POST ([seams §8](seams.md#8-shard-and-procedure-two-execution-paths)). Sensitive shared reads and writes authorize inside the service on both paths.

---

## 2.8 Signed URLs (K27)

A leaf whose effective access includes `SignedUrl` (for example `access SignedUrl;`) accepts a stateless signed link. Handles sign through:

```rust
fn signed(&self, cx: &Cx, ttl: Duration) -> Result<SignedHref>;
```

`SignedHref` implements `topcoat::view::AttributeValueViewParts + Send`, like `RouteUrl`, so it can be used directly in `href=(…)` and with both `link_attrs` and the `link` component.

`signed` uses the configured audience and origin. It fails on an unsupported leaf. **Day‑1 signing is restricted to safe read links**, and sensitive state changes require separately authorized submission:

- Startup rejects a leaf whose materialized access rule contains `SignedUrl` on `POST`, `PUT`, `PATCH` or `DELETE`, and expansion rejects a literal `access SignedUrl;` / `AccessRule::SignedUrl` on those methods ([2b B-K27-1](2b-diagnostics.md#startup-and-materialization-checks)).
- The wire names `kid`, `exp` and `sig` are reserved at expansion in explicit `query { … }` maps on **every** managed leaf (as an ident or as a `"…" =` alias). For whole-query DTOs (`query(filter)`), Serde provides no exhaustive compile-time field-name reflection, so the reservation applies to **signed paths** and is enforced at outbound signing (`signed()` fails if serialized query keys contain `kid`, `exp` or `sig`) and at inbound `SignedUrl` verification (which strips the single canonical `kid`, `exp` and `sig` before DTO decoding and rejects duplicate reserved keys) ([2b C3-17](2b-diagnostics.md#c3-17-reserved-signed-url-query-name)).

**Canonical MAC input.** The tag is a full HMAC‑SHA256 over a versioned, length-framed encoding of:

1. audience
2. stable leaf name (for example `files.download`)
3. actual method
4. canonical concrete path
5. application query
6. key ID
7. expiry

**Verification.** Verification compares the full tag in constant time. It requires:

- unique decoded query names, with deterministic order and encoding
- exactly one `kid`, one `exp` and one `sig`
- a valid key ID
- a bounded positive TTL, computed with checked arithmetic
- `now < exp`, in Unix seconds

The reserved fields `kid`, `exp` and `sig` are removed before DTO decoding. Noncanonical paths and encodings are rejected. Fragments are presentation-only and excluded from signatures. A GET signature does not authorize HEAD. A link can be replayed until it expires, so one-use operations require transactional redemption. Expiry is read through Cadre's injected `Clock` (UTC wall time).

---

## 2.9 The three generated outputs

`router! { pub router App { … } }` emits one type family with three coordinated surfaces.

### Output 1 — backend registration

```rust
impl App {
    pub fn router_builder() -> Result<topcoat::router::RouterBuilder>;
}
```

`router_builder()` returns a Topcoat `RouterBuilder` pre-populated with the managed pages, routes, layouts, scoped layers and the generated `ManagedAdmissionLayer` at `/(cadre_managed)` (§2.7, K01). It never calls `.discover()` (K09). It also runs the **opaque-identity preflight** that a proc macro cannot do: it adds the actual native marker paths, IDs and methods to the C5 preflight and returns an error on conflicts.

The production construction expression is:

```rust
cadre::App::builder(App::router_builder()?, services).build()?
```

| Owner | Signature |
|---|---|
| `cadre::App<U: Principal>` | `pub fn builder(routes: topcoat::router::RouterBuilder, services: cadre::app::AppServices<U>) -> Self` |
| `cadre::App<U>` | `pub fn build(self) -> Result<topcoat::router::Router>` |
| `cadre::app::AppServices<U>` | `pub fn new(store: Arc<dyn AuthStore<U>>, clock: Arc<dyn Clock>) -> Self`; `pub fn with<T: Send + Sync + 'static>(self, service: T) -> Self` |

`cadre::App::build` installs the managed layer stack in its fixed order, sets `TrailingSlash::Strict`, runs the startup checks ([2b §Startup](2b-diagnostics.md#startup-and-materialization-checks)), and calls Topcoat's `build()`. The resulting router's `handle` is the hosting entry point. `App::router_builder()` is also the explicit upstream integration boundary (T3). Raw additions made to the builder are the integrator's policy boundary, and they remain subject to Topcoat's consuming `build()`, which can panic.

### Output 2 — typed route handles

Every scope generates an accessor and every leaf generates a handle. Constructors take required **path** arguments at the scope or leaf that declares them:

```rust
let refund = App::org(org_id).orders().refund(order_id);
let listing = App::org(org_id).orders().index().status(OrderStatus::Open).page(2);
let export = App::org(org_id).orders().export().filter(ExportFilter::default());
```

- Each query field has a consuming named setter. Whole-query binding generates one setter named for the argument (`.filter(..)` above). A setter name that equals a generated handle method (`href`, `method`, `is_current`, `can`, `resolve`, `signed`, `with_body`, `request`) or a child accessor is rejected at expansion ([2b C3-16](2b-diagnostics.md#c3-16-generated-method-name-collision)).
- A missing required query value makes URL construction fail.

Every handle implements `cadre::router::RouteHandle`:

```rust
fn href(&self) -> Result<RouteUrl>;
fn method(&self) -> Method;
fn is_current(&self, cx: &Cx) -> bool;
fn can(&self, cx: &Cx) -> impl Future<Output = Result<bool>> + Send;
fn resolve(&self, cx: &Cx) -> Result<String>;
fn signed(&self, cx: &Cx, ttl: Duration) -> Result<SignedHref>;
```

- **`href()`** yields an encoded `RouteUrl` (exposing `.as_str(&self) -> &str` and implementing `AttributeValueViewParts + Send`) for Topcoat links. `link_attrs` takes `href: impl AttributeValueViewParts` (`topcoat-runtime-0.12.1/src/link.rs:72`); the `link` component separately requires `H: AttributeValueViewParts + Send` (`link.rs:102`). `RouteUrl` and `SignedHref` satisfy both. Use `method().as_str()` where a method string is required. Native HTML forms submit GET or POST; other methods need an HTTP client.
- **`resolve(cx)`** applies the application base path. Absolute mail links use the configured origin.
- **`is_current(cx)`** compares the shared `RouteId` through `try_route(cx)` in O(1) (K08). Different parameter values of one leaf compare current. A missing matched route (for example on a 404) returns `false`.
- **`can(cx)`** (K07) evaluates exactly three things: the target leaf's registered `AccessRule` expression, target membership (the tenant bound by the handle's captures), and identity evidence valid for the **target leaf's guard**. `SignedUrl` evaluates as unknown (`false` in that branch). Identity evidence from a different guard (for example the current session when the target is `guard bearer`) is unknown and is never reused as proof. Only a definitely allowed branch yields `true`; store failures propagate. CSRF, `RateLimit` quota and body extraction are **not** `.can(cx)` conjuncts: they are independent dispatch checks, so an eligible session admin sees the refund control even though the actual submission must still carry CSRF evidence. Dispatch also independently verifies resource policy. A refund button that depends on record eligibility checks both `refund.can(cx)` and `cadre::auth::can(cx, Refund, &order)`.
- **Native leaves** get handles too (`App::admin().search_results().can(cx)`). `.href()` returns the marker's stripped baked URL (`/_topcoat/runtime/…`), and `.can(cx)` previews access without constructing a native POST body. Opaque native markers keep their own calling convention.

**Typed requests.** An HTTP handle whose leaf declares a body provides `handle.with_body(input: T) -> TypedRequest<O>`, which accepts the wire DTO. A bodyless leaf provides `handle.request() -> TypedRequest<O>`. Named header and cookie setters belong to the request. A missing required wire input makes request materialization fail. `TestClient::call<O>(request: TypedRequest<O>)` dispatches it through the real router ([6. Contracts](6-contracts.md)).

### Output 3 — route description

```rust
impl App {
    pub fn describe(router: &topcoat::router::Router) -> Vec<cadre::router::RouteDescriptor>;
}
```

`RouteDescriptor` has the fields `name`, `id`, `kind`, `method`, `public_path`, `scoped_path`, `format`, `access_label`, `limit_label`, `has_body` and `query_params`.

- Descriptions come from the **materialized managed registrations** of a built router, not from the macro's text.
- Display labels (`access_label`, `limit_label`) have no security or schema semantics.
- An optional OpenAPI bridge must attach structured operation, schema, status and security metadata. The inspected upstream generator skips routes without a combined `Operation`. That observation comes from the **reference checkout** (`ref/topcoat/crates/topcoat-openapi/src/generate.rs:32`), not from a published registry artifact; matching it against a published `topcoat-openapi` release is an open verification gap.
- Sitemap auto-inclusion requires a public GET page with a constructible URL and no credential or request-evidence dependency.
- No CLI flag or OpenAPI output is accepted solely from a documentation example (release gates).

---

## 2.10 Compile-time guarantees and deferrals

| Check | Enforcement point (frozen) |
|---|---|
| **C1** | Expansion rejects any page, HTTP route, shard or procedure without effective explicit access. |
| **C2** | Expansion applies the inheritance table (§2.3). Rust checks expression types. Startup checks materialized values such as empty rule lists and guard compatibility. |
| **C3** | Expansion validates Topcoat path syntax first, then checks captures, part expansion, names, generated-method collisions, aliases, optionality and exactly one wire source per input. Rust checks extractor and encoder bounds. Concrete request values are checked at request time. |
| **C4** | Expansion rejects duplicate, optional or disallowed bodies, including bodies on PAGE, GET, HEAD, OPTIONS and native leaves. |
| **C5** | Expansion checks literal endpoints after group stripping, groups exact matcher spellings, and checks distinct spellings with locked `matchit` 0.9.2 across **all** methods. PAGE occupies GET. Explicit HEAD may share the exact GET path. Differently named captures with conflicting shapes may collide across methods. |
| **C5, opaque identities** | `App::router_builder()` adds actual marker paths, IDs and methods to the preflight and returns an error on conflicts. |
| **C6** | Expansion rejects a declared layer that reaches no leaf, and a declared layout that survives on no PAGE (zero pages below it, or every page below overrides it). |
| **C7** | Expansion rejects native wire/path overrides, native leaf layouts, and native leaves under parameterized or tenant-bound scopes. Startup verifies the marker is POST-only, preserves its ID, and checks its stripped URL. |
| **C8** | Rust checks the generated adapter's call, argument order, awaited output, lifetime and `Send` boundary. Spans and literal type equality beyond ordinary coercion are outside the guarantee. |

Every check, with a failing snippet, span target, required diagnostic text and fix, is listed in **[2b. Diagnostics catalog](2b-diagnostics.md)**. Release gate **M1** must prove C1–C8 at these phases before any of them is described as working: `trybuild` for expansion and rustc failures (including every C8 argument, output, lifetime and `Send` case), builder tests for `App::router_builder()` and `cadre::App::build()` errors, and dispatch tests for request-time extraction. 2b labels each case with its phase.

**Deferred beyond Day 1 (T2): `subrouter!` and `mount`.** Day 1 keeps a single root tree so that one invocation sees every managed endpoint, duplicate, dead layer and access hole. Multi-file or multi-crate composition through `subrouter!`/`mount` is a Phase 2+ item and is not part of this grammar.
