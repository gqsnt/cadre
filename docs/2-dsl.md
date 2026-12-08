# 2. The `router!` DSL

*Cadre design · chapter 2 · [index](../README.md) · [North Star](0-north-star.md) · [diagnostics](2b-diagnostics.md) · [upstream seams](seams.md)*

> [!NOTE]
> **Status — Deferred V2 Exploration.** Per [0. North Star](0-north-star.md#01-how-we-build-cadre-raw--modular-refinement--macros-last), `router!` and `subrouter!` proc macros are deferred while Cadre builds its core modules raw-first in ordinary Rust. This chapter is preserved as design research to revisit only once the plain-Rust modules have landed and earned whether a macro belongs.

`router!` names an application tree. `subrouter!` names a fragment that the application can mount from another module or crate. Both use the same declarations for routes, authorization and wire inputs. This is the contract for a pre-code design targeting stable Rust 1.99, Edition 2024, `topcoat = "=0.12.1"`, `toasty = "=0.11.0"`, `matchit = "=0.9.2"` and `http = "1"`. Cadre signatures and diagnostic outcomes below are implementation requirements.

`Cx` denotes `topcoat::context::Cx`, `Result<T>` denotes `cadre::Result<T>`, `Duration` denotes `std::time::Duration` and `Method` denotes `topcoat::router::Method`.

---

## 2.1 Design rule

- A signature names the caller's inputs, such as `order_id: OrderId`, `status?: OrderStatus` and `input: RefundForm`.
- A leaf block binds those inputs to the wire and declares the policy for invoking the handler. Handlers, layouts, quota values and access expressions are ordinary Rust.
- The root owns the list of registrations. A `mount` adds a named subtree to that list without runtime discovery. The mount alias also names the accessor in the typed handle chain.

---

## 2.2 Grammar

`Vis`, `Ident`, `Type`, `TypePath`, `Expr`, `ExprPath` and `Str` denote Rust syntax. Quoted punctuation is literal. `tree` is the input to `cadre::router!`; `fragment` is the input to `cadre::subrouter!`.

```ebnf
tree       = Vis "router" Ident "{" "principal" Type ";" { node_item } "}" ;
fragment   = Vis "subrouter" Ident "{" "principal" Type ";"
             [ "params" "(" [ imports ] ")" ";" ]
             [ "requires" "tenant" Ident ";" ] { node_item } "}" ;
imports    = import { "," import } [ "," ] ;
import     = [ "*" ] Ident ":" Type ;
node_item  = scope | mount | part | page | route | native | path | tenant | policy ;
mount      = "mount" Ident "=>" TypePath ";" ;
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

policy     = access | guard | limit | body_limit | cors | layout | format | layer | meta ;
access     = "access" Expr ";" | "override" "access" (Expr | "none") ";" ;
guard      = [ "override" ] "guard" ("none" | "session" | "bearer") ";" ;
limit      = "limit" Expr ";" | "override" "limit" (Expr | "none") ";" ;
body_limit = "body_limit" Expr ";" | "override" "body_limit" (Expr | "none") ";" ;
cors       = "cors" Expr ";" | "override" "cors" (Expr | "none") ";" ;
layout     = "layout" ExprPath ";" | "override" "layout" (ExprPath | "none") ";" ;
format     = "format" ("Html" | "Json") ";" | "override" "format" ("Html" | "Json" | "none") ";" ;
layer      = "layer" Expr ";" ;
meta       = "meta" Expr ";" | "override" "meta" (Expr | "none") ";" ;
invalid    = "on_invalid" Expr ";" ;

wire       = "query" ("(" Ident ")" ";" | maps)
           | "query_raw" "(" Ident ")" ";"
           | ("header" | "cookie") maps
           | "body" mode "(" Ident ")" ";" ;
maps       = "{" { (Ident | Str "=" Ident) ";" } "}" ;
mode       = "form" | "json" | "form_raw" | "json_raw" | "multipart" | "raw" ;
```

`principal` is the first declaration in each root or fragment. `params` and `requires tenant` describe the mount interface. Only a scope with a required local capture can establish a tenant. A native leaf takes a marker path and policies applicable to a native endpoint. Topcoat supplies its URL, method and wire contract.

`guard` selects the credential transport from `cadre::auth::Guard::{None, Session, Bearer}`. Write access expressions with the `cadre::auth::rule::*` combinators. In the examples, `use cadre::auth::rule;` puts their module in scope. `public()`, `authenticated()`, `guest_only()`, `signed_url()`, `role(r)`, `perm(p)` and `recent_auth(dur)` produce rules. Combine them with `&` for conjunction and `|` for alternatives. The `AccessRule<U>` enum stays public for matching and inspection.

`query { status; "q" = search; }` maps individual wire names to inputs. `query(q)` and `query_raw(q)` each consume the whole query. `body_limit <bytes>;` takes a byte count and `cors <CorsPolicy>;` takes a policy value. `on_invalid` accepts a page-handle expression or a one-argument closure over the fragment's bound navigation handle.

---

## 2.3 Inheritance table

**Lists add, values set once. Every replacement is spelled `override`; `override X none;` clears.**

| Category | Directives | What a child inherits |
|---|---|---|
| Lists and conjunctions | `path`, `access`, `layout`, `layer`, `meta` | Join path segments, conjoin access (`∧`), append inner layouts and layers, and merge metadata by key. To replace a rule or layout, write `override access` or `override layout`. A lower declaration that sets an inherited metadata key needs `override meta`. |
| Single values | `guard`, `format`, `limit`, `body_limit`, `cors` | The first explicit declaration sets the value. Every lower re-declaration requires `override`, even for the same value or on the other side of a mount. |

Implicit defaults admit a first declaration. The effective guard starts at `none`, the format at `Html`, and the quota, explicit body cap and CORS policy start unset. `guard none;` is an explicit transport choice. A clear such as `override limit none;` requires an explicit inherited declaration and retains that record of explicitness below the clear. `override limit RateLimit::both(a, b);` composes the two named quotas.

Structural path prefixes and outer layers accumulate along a branch. A layout reset clears the page's layout chain while preserving scope layers and managed admission. Within one node, `layer` may repeat in source order and `meta` may contribute different fields. Combine same-node access conditions in one expression. To update an inherited field, write `override meta expr;`, preserving other keys. Repeating a field at the same node is a C2 error.

`principal` and the ordered `params` are type contracts. `tenant` binds once, and `on_invalid` belongs to one leaf. Every managed leaf needs an effective explicit access rule (C1). Clearing access leaves a hole until a rule is supplied. Even `override access rule::public();` on a tenant-bound branch still requires authenticated membership in the bound tenant.

---

## 2.4 Parameterized scopes and tenants

A scope capture is a typed path parameter shared by its descendants.

```rust
scope org(org_id: OrgId) {
    path "/orgs/{org_id}";
    tenant org_id;
    // …
}
```

- **Binding once.** An inherited capture appears once in the handle chain (`App::org(org_id)`) and once in the handler arguments. A descendant leaf does not redeclare it.
- **`tenant`** is permitted only on a scope with a required local capture whose type is `U::TenantId`. The macro checks the name and optionality. Rust checks the type. A tenant binding cannot be rebound by a descendant.
- **Tenant semantics.** Every leaf below a tenant-bound scope requires authenticated membership of the actor in that target tenant, in addition to its access expression.
- **Native leaves.** A captured or tenant-bound ancestor excludes native leaves at any mount depth (C7). A global native handler loads the target `Order` and calls `cadre::auth::authorize(cx, ArchiveOrder, &order).await?` for a record operation, or `authorize_tenant(cx, &org_id, ListOrders).await?` for a collection. The resource carries its tenant. A tenant-bound request must match it. [Authorization contract](3-auth.md)
- **Scope captures are required.** `scope org(org_id?: OrgId)` fails at the `?`. [C3-14](2b-diagnostics.md#c3-14-optional-path-or-scope-capture)

---

## 2.5 Handler binding contract

Handlers are ordinary Rust `async fn`s with no routing attributes.

### Argument order

Arguments are `&Cx`, then outer-to-inner **scope captures**, then the leaf's inputs in **expanded declaration order**. `..part` expands in place.

### Binding rules

- **Parts.** The macro expands visible lexical parts within the declaring invocation before checking bindings. It rejects missing names, cycles, shadowed or duplicate generated names, duplicate wire aliases and case-insensitive header collisions.
- **Exactly one source per input (K03).** Each expanded input binds to exactly one source: a path capture, a `query` entry (or the whole-query DTO), a `header` entry, a `cookie` entry or the `body`. Scope captures bind once. Aliases and parts cannot claim the same scalar input twice.
- **Whole-query binding is exclusive** with field-mapped query binding on the same leaf.
- **Optionality.** A missing optional input yields `None`. A missing required input or malformed scalar fails extraction. Repeated scalar keys are rejected.
- **Path captures.** A scalar path capture requires inbound parsing and outbound formatting. A path capture is always required: `PAGE show(id?: OrderId) "/{id}"` is rejected at expansion ([2b C3-14](2b-diagnostics.md#c3-14-optional-path-or-scope-capture)). URL construction rejects invalid segments.
- **Catch-all captures.** A `{*rest}` capture binds a signature input whose type is `topcoat::router::CatchAllSegments` (read by `path_param_segments(cx, name)`, [seams §7](seams.md#7-routeid-is_current-and-links)) or a type implementing `TryFrom<CatchAllSegments>` for inbound parsing and yielding an iterator of segments for outbound formatting. It preserves segment boundaries and encodes each segment separately. A catch-all must be the last segment of the effective path and cannot be optional.
- **Path syntax (validated before matching).** Expansion first validates every scope `path` and leaf path with Topcoat's full-segment rules (`topcoat-router-0.12.1/src/path.rs:818`, `validate_segment`): a capture `{name}` or `{*name}` must occupy a whole segment, segments are non-empty, and braces are balanced. `"/orders/{id}.json"` is therefore invalid, and `"/orders/{id}/json"` is valid. Only syntactically valid paths proceed to the C5 `matchit` check. An invalid path is its own diagnostic ([2b C3-15](2b-diagnostics.md#c3-15-invalid-topcoat-path-syntax)).
- **Path joining.** The effective path is the Topcoat `Path::join` of ancestor scope `path`s and the leaf path (`topcoat-router-0.12.1/src/path.rs:211-234`). Joining the root path `"/"` onto either side leaves the other side unchanged, so `path "/login";` plus a leaf `"/"` yields `/login`, and a root-level leaf `"/"` yields `/`. A trailing slash on the left side is dropped when segments follow it (`"/settings/"` + `"/export"` → `/settings/export`). An explicitly declared trailing slash on the final segment (a leaf `"/orders/"`) is preserved and, under the managed `TrailingSlash::Strict` policy (§2.7), is a different endpoint from `/orders`.
- **Body.** When declared, a body is required and unique. It is allowed only on `POST`, `PUT`, `PATCH` and `DELETE` (C4).

### Whole-query and body DTOs

| Declaration | Handler argument | Extraction contract |
|---|---|---|
| `query(q)` | `Validated<T>` | Malformed input gives 400. Failed validation gives 400 with the collected field errors. |
| `query_raw(q)` | `T` | Decode errors give 400. The handler owns further validation. |
| `body form(input)` or `body json(input)` | `Validated<T>` | Validation errors use the 422 form/JSON contract, including HTML `on_invalid` when declared. |
| `body form_raw(input)` or `body json_raw(input)` | `T` | Decode the wire DTO directly. |
| `body multipart(input)` | `topcoat::router::content::multipart::Multipart` | Requires an effective explicit byte cap and the `multipart` feature. |
| `body raw(input)` | `topcoat::router::Body` | Requires an effective explicit byte cap on the stream delivered to the handler. |

Every whole DTO is validated unless its directive spells `_raw`. Inbound validated DTOs require `T: DeserializeOwned + garde::Validate<Context = ()> + Send`. Raw DTOs still require `DeserializeOwned + Send`. Whole-query handle setters accept the wire DTO and require outbound serialization. `cadre::forms::Validated<T>` dereferences to `T` and supports `into_inner(self) -> T`. Construction requires successful validation. The wrapper exposes no unchecked constructor, `Deserialize`, `From<T>` or `DerefMut`. Database-dependent checks belong in the service. [Garde `Validate` source](https://docs.rs/garde/latest/src/garde/validate.rs.html)

`body_limit 8 * 1024 * 1024;` sets an 8 MiB cap. A `raw` or `multipart` declaration needs a limit here or on an ancestor, including a mounting ancestor (C4). An absent or cleared limit is an error. Topcoat's `body_limit(cx)` otherwise defaults to 2 MiB. Cadre installs `BodyLimit::max(bytes)` in route context. Topcoat's multipart extractor already bounds the stream. For raw bodies the generated adapter must also enforce the cap as bytes are read. Merely storing a number in context does not bound a `Body`. See `topcoat-router-0.12.1/src/{body_limit.rs,content/multipart.rs}`.

This branch gives both streaming adapters an explicit cap. The preview handler opts into a raw query DTO.

```rust
scope imports {
    path "/imports";
    guard bearer;
    access rule::role(Role::Admin);
    body_limit 8 * 1024 * 1024;
    POST upload(input: Multipart) "/" => imports::upload { body multipart(input); }
    POST ingest(input: Body) "/raw" => imports::ingest { body raw(input); }
    GET preview(q: OrderFilter) "/preview" -> OrderSummary => imports::preview {
        format Json;
        query_raw(q);
    }
}
```

### `on_invalid`

Use `on_invalid` on a validated `body form(input)` with effective `format Html`. A root-owned leaf can write `on_invalid App::account().login();`. A reusable fragment can write `on_invalid |nav| nav.show(order_id);`. The closure receives exactly one argument, the bound navigation handle for **this occurrence**. It can use decoded path captures even when the form is invalid. The result of either expression must implement `cadre::router::PageHandle`, the sealed marker for GET HTML pages.

A failed form validation flashes the collected errors and redacted old input, then redirects with 303 to the selected page. Without a fallback the response is an inline HTML 422. JSON body validation returns a 422 errors map. Whole-query validation returns 400 and never follows a form fallback. [Fallback diagnostics](2b-diagnostics.md#c2-10-misplaced-on_invalid-or-wrong-target)

### Return types

| Leaf | Handler return type |
|---|---|
| `PAGE` (always GET) | `Result<impl topcoat::view::View>` |
| HTTP route without `-> O` | `Result<impl topcoat::router::response::AsyncIntoResponse + Send>` |
| HTTP route with `-> O` | `Result<O>` with `O: Serialize + Send`; requires effective `format Json` |

A typed route succeeds with 200. A handler that needs another status or custom headers uses the untyped response surface.

### Identity

`App::user(cx)?` returns the established `&Actor`, and `App::auth(cx)?` returns the managed authentication context. Use the lossy `App::try_user(cx)` for optional display. Identity comes from the request frame so the handler's positional signature stays the same when access changes.

### Compiler-checked adapter (C8)

The macro generates an adapter that calls the handler with the arguments above. Rust checks the call, argument order, awaited output, lifetimes and the required `Send` boundary. The HTTP adapter returns `topcoat::router::RouteFuture<'a>`. The page adapter returns `BoxView<'a>`. Diagnostic spans, and literal equality of Rust types beyond ordinary coercion, are outside the guarantee.

---

## 2.6 Worked example

The organization scope establishes the tenant and mounts the orders fragment defined in [§2.9](#29-modular-composition-subrouter-and-mount). The receipt and native endpoints each have their own guard and access boundary.

```rust
use cadre::auth::rule;
use std::time::Duration;

cadre::router! {
    pub router App {
        principal Actor;
        guard session;
        layout layouts::root;
        meta site_meta;

        PAGE home() "/" => pages::home { access rule::public(); }

        scope org(org_id: OrgId) {
            path "/orgs/{org_id}";
            tenant org_id;
            access rule::authenticated();
            layer AuditLayer::new();
            mount orders => crate::orders::OrdersRouter;
        }

        scope admin {
            path "/admin";
            access rule::role(Role::Admin) & rule::recent_auth(Duration::from_secs(900));
            layout layouts::admin_nav;
            override meta admin_meta;
            PAGE dashboard() "/" => admin::dashboard;
            PAGE print_report() "/print" => admin::print_report { override layout layouts::bare; }
            PAGE raw_report() "/raw" => admin::raw_report { override layout none; }
            procedure admin::archive_orders { access rule::perm(Perm::OrdersArchive); }
        }

        scope receipts {
            path "/receipts";
            override guard none;
            access rule::signed_url();
            PAGE show(order_id: OrderId) "/{order_id}" => pages::receipt;
        }

        scope api {
            path "/api";
            override guard bearer;
            access rule::role(Role::Admin) | rule::perm(Perm::OrdersRead);
            format Json;
            cors orders_api_cors;
            GET list(q: Paged<OrderFilter>) "/orders" -> OrderPage => api::list { query(q); }
            POST refund(order_id: OrderId, input: RefundForm) "/orders/{order_id}/refund"
                -> RefundId => api::refund {
                access rule::perm(Perm::BillingRefund);
                body json(input);
            }
        }
    }
}
```

Here `orders_api_cors` is an application `CorsPolicy` value. Both `site_meta` and `admin_meta` set the title, so `admin` marks its replacement explicitly. The `&` in `admin` requires both conditions. Either branch of the `|` satisfies the API scope's rule. Its refund leaf also requires `BillingRefund`. Accessing a tenant's orders still requires the appropriate proof.

| Leaf | Method and public path | Effective policy or layout |
|---|---|---|
| `org.orders.show` | GET `/orgs/{org_id}/orders/{order_id}` | Session, tenant membership and `OrdersRead`. Layouts `[root, org_nav]`. |
| `org.orders.refund` | POST `/orgs/{org_id}/orders/{order_id}/refund` | Same tenant and `OrdersRead`, plus `BillingRefund`, CSRF and the write quota. |
| `admin.print_report` | GET `/admin/print` | Admin with recent session authentication. Layouts `[bare]`. |
| `admin.raw_report` | GET `/admin/raw` | Same admission. Empty layout chain. |
| `admin.archive_orders` | POST at the marker's baked URL | Admin with recent session authentication and `OrdersArchive`. Each affected `Order` needs its `ArchiveOrder` proof. |
| `receipts.show` | GET `/receipts/{order_id}` | Verified signed read link, `guard none`. |

The list handler receives the imported capture once and the validated DTO in declaration order. The service receives the tenant proof.

```rust
pub async fn index(
    cx: &Cx,
    org_id: OrgId,
    q: Validated<Paged<OrderFilter>>,
) -> Result<impl topcoat::view::View + '_> {
    let proof = cadre::auth::authorize_tenant(cx, &org_id, ListOrders).await?;
    let page = orders::list(&proof, q.into_inner()).await?;
    Ok(views::orders_table(cx, page))
}
```

For detail views, `authorize_owned(cx, ViewOrder, order).await?` gives the view a `Granted<Order, ViewOrder>` it can own. For a refund, `authorize(cx, RefundOrder, &order).await?` produces the `Authorized<'_, Order, RefundOrder>` consumed by the write service. A navigation handle identifies the destination. Proofs establish permission to act on the target. [Auth and permissions](3-auth.md)

---

## 2.7 Lowering onto Topcoat

### Layout lowering (T3)

Topcoat 0.12.1 selects a page's layouts by **path prefix**. A Topcoat layout has no opt-out (`page.rs:279-290`). Virtual group segments `(name)` are stripped from the public URL (`path.rs:170`) but kept for prefix matching. Cadre uses this as follows:

1. Assign reserved virtual groups to the managed root (`/(cadre_managed)`), each scope or mount occurrence, and each leaf.
2. Each page's registered path is the complete scope-group chain, then a unique leaf group, then one nested group for each element of the page's **effective** layout chain, then the public path.
3. Each layout is registered at its corresponding page-specific prefix.
4. Scope layers are registered at scope-group prefixes. Leaf layers are registered at the leaf prefix.

So the chains `[root, admin_nav]`, `[]` and `[bare]` produce two, zero and one layout respectively, and every ancestor scope layer still applies. One endpoint is emitted per declared method and leaf.

Schematically, with group spellings left private (`<…>` stands for a reserved group):

```text
admin.dashboard     /(<root>)/(<admin>)/(<leaf>)/(<L0>)/(<L1>)/admin   layouts: root@…/(<L0>), admin_nav@…/(<L1>)
admin.print_report  /(<root>)/(<admin>)/(<leaf>)/(<L0>)/admin/print      layouts: bare@…/(<L0>)
admin.raw_report    /(<root>)/(<admin>)/(<leaf>)/admin/raw               layouts: none
scope layer on admin is registered at /(<root>)/(<admin>), which prefixes all three
```

Registering a raw `/` layout would wrap every managed page, including a page whose effective chain is empty. Cadre therefore never does it.

### Pages and routes

- `PAGE` lowers to a generated `topcoat::router::Page` that occupies GET.
- An HTTP leaf lowers to a generated `topcoat::router::Route` with exactly its declared method.
- Both hold the leaf's shared `RouteId`, which the generated handle also uses (K08).
- An explicit `HEAD` leaf may share the exact path of a GET leaf. Otherwise Topcoat aliases HEAD to GET (`endpoint.rs:127`).
- **Trailing slash.** Topcoat's default `TrailingSlash` is `Redirect` (`topcoat-router-0.12.1/src/trailing_slash.rs:36-37`). `App::build(services)` and `cadre::app::build_from(routes, services)` explicitly install `TrailingSlash::Strict` (`RouterBuilder::trailing_slash`, `builder.rs:239`), so the declared form is the only matching form. `App::router_builder()` alone does not set it; a raw `build()` on that builder keeps `Redirect`.

### Managed admission boundary (K01)

All registrations in a nonempty managed tree start at `/(cadre_managed)`. Its `ManagedAdmissionLayer` runs before user scope layers, leaf layers, layouts and handlers. Topcoat orders path-scoped layers by prefix specificity, with the most recently registered outermost among ties. Cadre registers same-prefix user layers in reverse declaration order so their observed order follows the DSL. The managed build's `AuthLayer` installs the private request frame. A raw `App::router_builder()?.build()` omits it. A matched managed leaf then returns a generic 500 before any user code runs. Raw additions outside the managed group have the integrator's policy. [Topcoat layer selection](seams.md#3-layer-selection-specificity-first-lifo-only-on-ties)

On the return path the same layer checks a **native POST proof tripwire**. If a `#[shard]` or `#[procedure]` POST returns `Ok` without minting a proof in this request, the layer returns 500. A successful `authorize`, `authorize_owned` or `authorize_tenant` records the mint in the private frame. A genuinely global handler may explicitly call `cadre::auth::global_only(cx)`. A failed authorization or a call to a preview method cannot satisfy the tripwire. The write service must still require the proof for its particular action and target.

### Route-local CORS

`cors orders_api_cors;` on the bearer API supplies the allowed origins for those routes. Cadre attaches `OriginPolicy::trust_origins(...)` to the matched route's context. Topcoat installs that context and verifies the origin **before** running any layer (`topcoat-router-0.12.1/src/router.rs`, `dispatch`, and `src/origin.rs`). A CORS response layer alone cannot admit a trusted cross-origin POST.

Cadre also registers `OPTIONS` preflight handling with `guard none`, `rule::public()` and `Vary: Origin`. It checks the origin, the requested method and requested header names, including `Authorization` and `Content-Type`, against the target's policy. Only an allowed negotiation receives the corresponding CORS allow headers. The preflight serves no protected resource. Actual requests still run the leaf's guard, tenant, access and body checks and vary their CORS response by origin. Trust stays scoped to the declaring branch. Session pages and native POSTs elsewhere retain their own origin policy. The generated `OPTIONS` registration participates in C5 preflight.

### Native leaves (K06)

`shard` and `procedure` wrap the upstream marker in `ScopedRoute<R>`.

- `ScopedRoute` prefixes **only virtual groups**. It delegates the ID and the handler, and installs native context before managed metadata.
- The marker's baked URL, method, ID and native context are preserved. Static public scope prefixes such as `path "/admin"` are **not** prepended to the baked URL.
- At startup Cadre verifies that the marker is POST-only, that its ID is preserved, and that its stripped URL is unchanged (C7).

A shard has two entry paths: inline rendering inside the enclosing page's `Cx`, and an independently dispatched re-render POST ([seams §8](seams.md#8-shard-and-procedure-two-execution-paths)). Sensitive shared reads and writes authorize inside the service on both paths.

---

## 2.8 Signed URLs (K27)

A leaf whose effective access contains `SignedUrl`, for example `access rule::signed_url();`, accepts a stateless signed link. `handle.signed(cx, ttl)` uses the configured audience, origin and signing keys and returns `Result<SignedHref>`. `SignedHref` implements `topcoat::view::AttributeValueViewParts + Send`.

**The allowlist is GET/HEAD.** Reject `POST`, `PUT`, `PATCH`, `DELETE` and `OPTIONS`. Expansion diagnoses a directly recognizable signed rule on a forbidden method. Startup inspects the full materialized expression, including composed and inherited rules. A call to `signed()` also fails for an unsupported leaf. [Startup checks](2b-diagnostics.md#startup-and-materialization-checks)

The wire names `kid`, `exp` and `sig` are reserved in explicit query maps on every managed leaf, including aliases. For `query(q)` and `query_raw(q)`, the keys can depend on custom Serde code. On signed paths, outbound signing checks the serialized keys. Inbound verification rejects duplicate reserved keys and strips the canonical signing fields before decoding the application query. [C3-17](2b-diagnostics.md#c3-17-reserved-signed-url-query-name)

**Canonical MAC input.** The tag is a full HMAC‑SHA256 over a versioned, length-framed encoding of:

1. audience
2. stable leaf name (for example `receipts.show`)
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

## 2.9 Modular composition: subrouter! and mount

Extract the orders scope from §2.6 into its own module or crate. The application still calls `App::org(org_id).orders().show(order_id)`. The alias contributes `orders` to the stable name `org.orders.show`; the fragment's `path` contributes `/orders` to the URL.

```rust
use cadre::auth::rule;
use cadre::data::Paged;
use cadre::limit::{LimitKey, RateLimit};

cadre::subrouter! {
    pub subrouter OrdersRouter {
        principal Actor;
        params(org_id: OrgId);
        requires tenant org_id;

        path "/orders";
        access rule::perm(Perm::OrdersRead);
        layout layouts::org_nav;

        PAGE index(q: Paged<OrderFilter>) "/" => handlers::index { query(q); }
        PAGE show(order_id: OrderId) "/{order_id}" => handlers::show;
        POST refund(order_id: OrderId, input: RefundForm) "/{order_id}/refund" => handlers::refund {
            access rule::perm(Perm::BillingRefund);
            body form(input);
            on_invalid |orders| orders.show(order_id);
            limit RateLimit::per_min(WRITES_PER_MIN).by(LimitKey::UserOrIp);
        }
    }
}

// Inside the org scope of router!, or a compatible subrouter!:
mount orders => crate::orders::OrdersRouter;
```

`params` declares **all** incoming captures in order, outermost first. Omission means `()`. `params(org_id: OrgId);` requires exactly `(OrgId,)`. An import written `*rest: T` expects a catch-all. Names and scalar/catch-all kinds must agree as well as positional Rust types. Imports consume no path segments and add no duplicate handler arguments. `requires tenant org_id;` checks that the ancestor actually bound its tenant to that slot. Omitting the assertion still inherits the actual tenant. Descendants can bind a new tenant only on a scope with a local capture and no existing tenant.

The parent compiles the mount alias and the child compiles its own accessors, handlers and fallback closure. A fragment can link to its own page without depending on the downstream `App`. Parts stay lexical to their invocation. Moving a scope that uses `..paging` requires moving its part or declaring the equivalent locally. Moving the fragment type between modules preserves the stable leaf name. Changing the mount alias changes that name and invalidates signatures tied to the old occurrence.

### What Rust checks at a mount

The generated-code interface has two entry points. `Fragment<U, Captures>` types the navigation and registration. The second entry point is an **inherent** `const fn` on the concrete fragment. These excerpts specialize the structural walk for this three-leaf fragment. The types and const operations used across crates have public, doc-hidden linkage. The plan and import helpers are generated in the fragment's crate.

```rust
pub struct Binding<U: Principal, Captures> {
    cursor: Cursor<U>,
    captures: PhantomData<fn(Captures) -> Captures>,
}

pub trait Fragment<U: Principal, Captures> {
    type Nav;
    fn bind(input: Binding<U, Captures>) -> Self::Nav;
    fn declare(plan: &mut PlanBuilder<U>, site: SiteId) -> cadre::Result<()>;
}

pub struct OrdersNav(Binding<Actor, (OrgId,)>);

impl Fragment<Actor, (OrgId,)> for OrdersRouter {
    type Nav = OrdersNav;

    fn bind(input: Binding<Actor, (OrgId,)>) -> OrdersNav {
        OrdersNav(input)
    }

    fn declare(plan: &mut PlanBuilder<Actor>, site: SiteId) -> cadre::Result<()> {
        __declare_orders(plan, site)
    }
}

impl OrdersRouter {
    #[doc(hidden)]
    pub const fn __check(parent: StructuralState) -> Reach {
        // Check the exact name and scalar kind. The Fragment bound checks the type.
        assert!(__has_orders_imports(&parent), "C2: expected scalar org_id in slot 0");
        assert!(matches!(parent.tenant_slot, Some(0)), "C2: requires tenant org_id");
        assert!(!parent.ends_in_catch_all, "C3: /orders follows a catch-all");
        assert!(matches!(parent.format, Format::Html), "C2: refund fallback needs Html");
        assert!(!parent.limit_explicit, "C2: refund must override an inherited limit");

        // The fragment supplies access to all three leaves. Its two pages append
        // org_nav, preserving their incoming layouts. None of its leaves is native.
        Reach {
            has_leaf: true,
            has_page: true,
            preserves_incoming_layout: true,
            has_native: false,
        }
    }
}

impl OrgNav {
    pub fn orders(self) -> <OrdersRouter as Fragment<Actor, (OrgId,)>>::Nav {
        OrdersRouter::bind(self.binding.child(ORDERS))
    }
}

impl OrdersNav {
    pub fn show(self, order_id: OrderId) -> Show {
        Show(self.0.leaf(SHOW).capture(order_id))
    }

    pub fn refund(self, order_id: OrderId) -> Refund {
        Refund(self.0.leaf(REFUND).capture(order_id))
    }
}
```

`ORDERS`, `SHOW` and `REFUND` are local slot indices. `Show` and `Refund` are the fragment's generated handle types. The cursor carries the root and placement, bound segments (or an encoding error), and the tenant target. Rust must resolve `Fragment<Actor, (OrgId,)>` and check `Actor::TenantId` against the bound capture type. The associated `Nav` is concrete across crates, so `.show(order_id)` and the actual handler calls get ordinary Rust type checking.

The root emits an **unconditional** constant. For the §2.6 tree the generated walk includes the following steps, even if the program never constructs an orders handle.

```rust
const _: () = {
    let root = StructuralState::ROOT;
    let parent = __state_at_org(root);
    let child = crate::orders::OrdersRouter::__check(parent);
    assert!(!child.has_native); // org has a capture and an established tenant
    __check_org_reach(&child);  // AuditLayer reaches a leaf
    __check_remaining_root(root, child);
};
```

`StructuralState` carries explicit-declaration flags separately from effective values, including guard, format, effective access presence, body-cap presence, ordered capture names/kinds, tenant slot and terminal catch-all state. Each fragment folds its local declarations and calls each concrete nested fragment's `__check` with the resulting state. The checker compares capture names byte-for-byte, so renaming or swapping two same-typed IDs is observable. Arbitrary access, metadata, quota and CORS expressions run during materialization. The const walk uses only structural information.

`Reach` reports whether there is any leaf, any PAGE, any PAGE preserving the **incoming** layout chain, and `has_native`. A layer needs a reachable leaf. A layout declaration needs a surviving PAGE. Appending a layout passes a survival witness to its parent, while a replacement or clear cuts off that witness for inherited layouts. Check each declaration occurrence separately. A captured or tenant-bound ancestor requires `!child.has_native` for every mount, including grandchildren. This lowering needs direct calls on concrete types and ordinary trait checking on stable Rust.

### Occurrence identity and registration

| Owner | What it holds | Consequence |
|---|---|---|
| Root-owned `Site` / `LeafSite` | One site per mount occurrence and a local slot per leaf. Each ordinary PAGE or HTTP slot lazily allocates its own Topcoat `RouteId`. Handles and registrations use that same slot. | Two ordinary mounts on different public paths have different IDs. `is_current` distinguishes the placements, and `href()` can build their URLs before a router exists. |
| Native `LeafSite` | Delegates the baked URL, method and ID to the upstream marker. | A second mount of the same native marker fails materialization, even with a different alias or static prefix. |
| Per-router `Registry<U>` | Materialized rules, guard, tenant extractor, format, quota, body cap, CORS, layers, layouts, metadata and descriptors for each occurrence. | Each build evaluates policy expressions once per declaration occurrence. Dispatch and preview read the same effective entry from the serving router's registry. |

Topcoat's `RouteId::new()` allocates from a process counter and its route table inserts `route.id()` into an ID-to-endpoint map (`topcoat-router-0.12.1/src/route.rs`). A single static ID in `OrdersRouter::show` would alias two registrations. Use the process-local occurrence ID for matching and the dotted occurrence name for signing.

`App::router_builder()?` walks `Fragment::declare` into one root-owned plan, checks mount cycles on the active declaration chain, and preflights the entire assembled tree. Reusing an ordinary fragment on another branch is supported. Join public paths, strip virtual groups, group identical matcher spellings and reject a repeated method in each group (PAGE occupies GET). Insert each **distinct spelling once** into one `matchit::Router` across all methods. Include CORS preflights and actual native markers and check ID uniqueness independently. A conflict names both dotted leaf occurrences and their mount chains. The builder carries the private `Arc<Registry<U>>` in Topcoat context.

### C1–C8 phase matrix

| Check | C · within one invocation | C · across a mount | B · materialization/startup, or later |
|---|---|---|---|
| **C1 Access** | Reject a known access hole on any leaf kind. | The root const walk rejects a leaf still lacking an effective explicit rule. | Check all effective registrations. At dispatch, admission requires a private frame. |
| **C2 Inheritance** | Check placement, repeats and explicit overrides. Rust checks expression types. | Const-check explicitness, effective guard/format, capture names/kinds and tenant slot, including `requires tenant` and rebinding. Rust checks principal and ordered capture types. | Inspect materialized rule values, guard compatibility and metadata keys from opaque expressions. |
| **C3 Binding** | Check path syntax, parts, aliases, names, generated methods and one source per input. Rust checks extractor, validator and encoder bounds. | Check imported captures, terminal catch-alls and effective format for typed output. | Preflight the joined path. Check concrete inputs at dispatch/URL construction and whole-DTO signing keys on signed paths. |
| **C4 Body** | Reject disallowed, duplicate or optional bodies and a known missing `body_limit` on `raw`/`multipart`. | The local body declaration stays in the child. Const-check an explicit effective cap if its presence depends on the parent. | Bound, decode and validate the actual body at dispatch. |
| **C5 Endpoint identity** | Reject literal method duplicates and conflicting matcher spellings provable locally. | Independently compiled catalogs meet in the builder. | `App::router_builder()?` checks all final paths across all methods, marker IDs and duplicate native mounts. |
| **C6 Reach** | Reject locally dead layers and layouts. | The root const walk checks leaf reach and incoming layout survival through nested mounts. | Cross-check the materialized layer and page-layout reach. |
| **C7 Native safety** | Reject native wire/path/fallback/layout declarations and locally forbidden ancestry. | Require `!child.has_native` transitively under captures or tenant binding. | Check marker ID, POST-only method and stripped URL. At dispatch enforce the native-POST proof tripwire. |
| **C8 Adapter** | Rust checks arguments, order, awaited output, lifetime and `Send`. | The child checks the handler with its full capture tuple. The parent must supply that tuple. | HTTP uses `RouteFuture<'cx>` and PAGE uses `BoxView<'cx>`. |

---

## 2.10 The three generated outputs

The root exposes registration, typed navigation and a description of its built routes.

### Output 1 — backend registration

The root implements `cadre::router::Tree` with `type Principal = Actor`. `App` below is the type named in `pub router App`.

```rust
// cadre::router
pub trait Tree: 'static {
    type Principal: cadre::auth::Principal;
    fn router_builder() -> cadre::Result<topcoat::router::RouterBuilder>;
    fn describe(router: &topcoat::router::Router) -> Vec<cadre::router::RouteDescriptor>;
}

// Generated inherent signatures
impl App {
    pub fn build(services: cadre::app::AppServices<Actor>) -> cadre::Result<topcoat::router::Router>;
    pub fn router_builder() -> cadre::Result<topcoat::router::RouterBuilder>;
    pub fn describe(router: &topcoat::router::Router) -> Vec<cadre::router::RouteDescriptor>;
    pub fn user(cx: &topcoat::context::Cx) -> cadre::Result<&Actor>;
    pub fn try_user(cx: &topcoat::context::Cx) -> Option<&Actor>;
    pub fn auth(cx: &topcoat::context::Cx) -> cadre::Result<&cadre::auth::Auth<Actor>>;
}

// cadre::app
pub fn build_from<U: cadre::auth::Principal>(
    routes: topcoat::router::RouterBuilder,
    services: cadre::app::AppServices<U>,
) -> cadre::Result<topcoat::router::Router>;
```

Use `let router = App::build(services)?;` for the managed build. It calls `App::router_builder()?` and completes assembly with `cadre::app::build_from(routes, services)`. The builder contains the managed pages, routes, layouts, layers and occurrence registry after the C5 preflight. Registration is explicit through the root and its mounts (K09).

To add a raw Topcoat route before the managed build, use the same two steps directly.

```rust
let routes = App::router_builder()?.route(raw_route);
let router = cadre::app::build_from(routes, services)?;
let descriptions = App::describe(&router);
```

`build_from` checks the erased builder's registry against the principal of `AppServices<U>`, checks services and materialized policy, installs the managed layer stack and `TrailingSlash::Strict`, and consumes the builder. Raw additions are the integrator's policy boundary and participate in Topcoat's final `build()`, which can panic on a raw registration conflict. `Router::handle` dispatches requests. [Startup and materialization checks](2b-diagnostics.md#startup-and-materialization-checks)

### Output 2 — typed route handles

A scope binds its own required path inputs. A mounted fragment receives them once and adds named child accessors. Query setters consume the handle and accept wire values. Both whole-query modes generate a single setter named for their DTO argument. A missing required query value fails URL construction.

```rust
let refund = App::org(org_id).orders().refund(order_id);
let listing = App::org(org_id).orders().index().q(query);
let url = listing.href()?;
let path: &str = url.as_str();
```

The `cadre::router::RouteHandle` interface uses these signatures.

```rust
fn href(&self) -> Result<RouteUrl>;
fn method(&self) -> Method;
fn is_current(&self, cx: &Cx) -> bool;
fn can(&self, cx: &Cx) -> impl Future<Output = Result<bool>> + Send;
fn can_for<R: Resource, A: Action<R>>(&self, cx: &Cx, action: A, resource: &R) -> impl Future<Output = Result<bool>> + Send;
fn resolve(&self, cx: &Cx) -> Result<String>;
fn see_other(&self, cx: &Cx) -> Result<topcoat::router::error::SeeOther>;
fn signed(&self, cx: &Cx, ttl: Duration) -> Result<SignedHref>;
```

- `RouteUrl::as_str(&self) -> &str` exposes the encoded URL. `RouteUrl` and `SignedHref` implement `topcoat::view::AttributeValueViewParts + Send`, satisfying both `link_attrs` and the `link` component (`topcoat-runtime-0.12.1/src/link.rs`). `resolve(cx)` applies the application base once. `see_other(cx)` builds a 303 redirect to that resolved URL.
- `is_current(cx)` compares the occurrence's shared `RouteId` with the matched `try_route(cx)` ID in O(1). Different parameter values of a single leaf compare current. A different mount or a missing matched route returns `false`.
- `can(cx)` evaluates the target occurrence's registered access expression, target-tenant membership and available evidence for the **target guard**. A `SignedUrl` branch or credentials for another guard contribute unknown. Only a definitely allowed branch yields `true`. Store failures propagate. CSRF, quota, input decoding and resource authorization run independently at dispatch.
- `refund.can_for(cx, RefundOrder, &order).await?` evaluates **both** the destination leaf's registered access rule and `action.decide(actor, resource)` + `A::PERMISSION` against the **destination handle's guard and target tenant** (requiring `resource.tenant_id() == Some(dest_tenant)` whenever the destination leaf is tenant-bound, else `false`), returning `true` only when both are definitely allowed for that single destination. It never mixes the handle's destination with the current request's tenant or guard. This is a UI decision; a write still needs its action-specific proof at dispatch.
- Both preview futures are `Send`. A generated handle borrowed across an await must be `Sync`. Otherwise the method constructs an **owned `Send` preview plan** before it returns the future, without carrying a reference to a non-`Sync` handle across an await.
- A native handle can preview admission and render its baked URL. The native marker owns the wire call. For ordinary HTTP leaves the body declaration selects `.with_body(dto)` for a body or `.request()` for a bodyless request. These produce a `TypedRequest<O>` with request-level header and cookie setters. Required wire inputs are checked at materialization. The test client dispatches typed requests through the real router.
- Every `subrouter!` also generates an inherent `FragmentType::nav(cx: &Cx) -> Result<FragmentNav>` accessor that recovers the active mount occurrence's bound navigation handle from the matched request frame. Handlers and views inside a mounted fragment use `OrdersRouter::nav(cx)?` (or accept `OrdersNav`) instead of hard-coding `App::org(org_id).orders()`, keeping the fragment crate-portable and safe when mounted at multiple placements.
- For `cors`, Cadre emits **one** `OPTIONS` preflight handler per final stripped path that inspects `Access-Control-Request-Method` and selects the `cors` policy of the leaf matching `(path, requested_method)` (so distinct methods sharing a path keep independent policies). Topcoat `topcoat-runtime` WebSocket upgrades are gated by an outermost `RuntimeUpgradeOriginLayer` that requires exact canonical `Origin == public_origin` regardless of any route-level bearer `cors` policy ([§3.8](3-auth.md#38-security-response-headers-and-cors)).

C3-16 reserves `href`, `method`, `is_current`, `can`, `can_for`, `resolve`, `see_other`, `signed`, `with_body`, `request` on handles. At the root it reserves `build`, `router_builder`, `describe`, `user`, `try_user`, `auth`. Leaf, scope and mount names also share their node's accessor namespace. [Name collision diagnostics](2b-diagnostics.md#c3-16-generated-method-name-collision)

### Output 3 — route description

```rust
impl App {
    pub fn describe(router: &topcoat::router::Router) -> Vec<cadre::router::RouteDescriptor>;
}
```

`RouteDescriptor` has the fields `name`, `id`, `kind`, `method`, `public_path`, `scoped_path`, `format`, `access_label`, `limit_label`, `has_body` and `query_params`.

- Descriptions come from the **materialized managed registrations** of the built router. Two mounts contribute their own dotted names, public paths and occurrence IDs.
- Display labels (`access_label`, `limit_label`) have no security or schema semantics.
- An optional OpenAPI bridge must attach structured operation, schema, status and security metadata. Its release gate must verify generated operations against the selected generator's released source.
- Sitemap auto-inclusion requires a public GET page with a constructible URL and no credential or request-evidence dependency.
- No CLI flag or OpenAPI output is accepted solely from a documentation example (release gates).

---

## 2.11 Compile-time guarantees and phases

A closed inline tree can diagnose its literal declarations at expansion. A `subrouter!` compiles against its declared interface. The application's unconditional const check then proves structural properties for the assembled tree, even when no caller references a generated handle. Executing policy expressions and checking independently compiled endpoint catalogs require a builder. [C1–C8 phase matrix](#c1c8-phase-matrix)

| Gate | Fixture and observable result |
|---|---|
| C · expansion | `trybuild` checks locally decidable C1–C7 cases at the offending DSL token. |
| C · type checking and const evaluation | Compile-fail consumers exercise principal/capture type mismatches, same-typed capture renames, tenant requirements, access holes, dead parent layouts, transitive native ancestry, and C8 handler ABI errors. |
| B · materialization | Call `App::router_builder()?` on the assembled tree. Assert `Err` for cross-fragment matcher conflicts and a duplicate native marker, and distinct occurrence IDs for two compatible ordinary mounts. |
| B · managed startup | `App::build(services)` and the `build_from` integration path exercise materialized rule, marker, service and principal checks before serving. |
| Dispatch and navigation | Compare the inline, separate-module and cross-crate versions of the orders tree for URLs, descriptors, fallback target, preview and dispatch. Exercise actual validation errors, signed links, native proofs, CORS preflight and raw-builder denial. |

The diagnostics catalog assigns cases to M1 compile-fail, builder and dispatch tests. Those tests are release requirements for this pre-code design. [Diagnostics catalog](2b-diagnostics.md)
