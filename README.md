# Cadre

**The application frame around [Topcoat](https://github.com/tokio-rs/topcoat) and [Toasty](https://github.com/tokio-rs/toasty).**

One tree says who may reach what. Proofs say who may touch which record. Nothing is discovered, and nothing is forked.

```rust
cadre::router! {
    pub router App {
        principal Actor;
        guard session;

        scope org(org_id: OrgId) {
            path "/orgs/{org_id}";
            tenant org_id;
            access rule::authenticated();

            mount orders => crate::orders::OrdersRouter;
        }
    }
}

pub async fn show(cx: &Cx, org_id: OrgId, order_id: OrderId) -> Result<impl View> {
    let order = orders::find(cx, org_id, order_id).await?;
    let order = authorize_owned(cx, ViewOrder, order).await?;   // Granted<Order, ViewOrder>
    Ok(views::order_page(cx, order))
}

let router = App::build(services(db, clock, Profile::from_env(), origin, site)?)?;
```

- **One tree, mounted not discovered.** `cadre::router!` plus first-class `cadre::subrouter!` / `mount`. Every leaf has an access rule, checked **at compile time, across crates**. One inheritance rule: *lists add, values set once, every replacement is spelled `override`.*
- **Three outputs.** `App::build(services)?` gives a `topcoat::router::Router`. Typed handles give `href`, `can`, `can_for`, `see_other` and `signed`. `App::describe(&router)` gives the route table. `App::user(cx)?` gives `&Actor`, with no turbofish.
- **Actions decide.** `Action<R>` carries its own `decide`. There is no `Policy` trait. Proofs come in three shapes: `Authorized` (borrowed, for writes, with `recheck(&mut tx)`), `Granted<R, A>` (owned, moves into views), and `TenantProof` (lists and creates). Composable `rule::*` combinators read like English: `rule::role(Role::Admin) & rule::recent_auth(d)`.
- **Validated by type.** Every whole DTO decoded by `router!` is `Validated<T>` unless spelled `_raw`. Models use `toasty::Embed` typed IDs and enums directly, so there is no record copy.
- **Safe by default.** `Profile` (`Production` / `Development` / `Test`) with `__Host-` cookies and no default, `HeadersLayer`, `cors`, an explicit `body_limit` for raw bodies, and `B-SVC-*` startup checks.
- **Batteries.** Cursor pagination with `Paged<F>`, a transactional outbox, jobs with `JobCx`, rate limits, live regions, graceful shutdown, and `TestApp::<App>` on in-memory SQLite.
- **Seven packages by M2:** `cadre-core`, `cadre-auth`, `cadre-web`, `cadre-data`, `cadre-macros`, `cadre-testkit`, and the `cadre` facade.

Stable Rust 1.99, Edition 2024, `topcoat = "=0.12.1"`, `toasty = "=0.11.0"`.

## Documents

Read them in this order:

| # | Document | Covers |
|---|---|---|
| Start | [docs/tour.md](docs/tour.md) | Ten-minute, code-first tour |
| **Rules** | [**docs/rules.md**](docs/rules.md) | **The rules: every C / B / S rule you cannot guess** |
| 1 | [docs/1-why.md](docs/1-why.md) | Philosophy, strict boundaries, the two-boundary validation rule, R1–R10 |
| 2 | [docs/2-dsl.md](docs/2-dsl.md) | `router!` / `subrouter!` grammar, `mount`, the inheritance table, signed URLs, three outputs, C1–C8 |
| 2b | [docs/2b-diagnostics.md](docs/2b-diagnostics.md) | Diagnostics catalog: expansion, startup (`B-SVC-*`) and request phase |
| 3 | [docs/3-auth.md](docs/3-auth.md) | Guards, `rule::*`, `Action::decide`, `Authorized` / `Granted` / `TenantProof`, CSRF, sessions, `Profile`, `HeadersLayer`, CORS |
| 4 | [docs/4-forms-data.md](docs/4-forms-data.md) | `Validated<T>`, flash and cookies, `ErrorLayer`, Toasty integration, `Paged<F>`, transactions, `TestApp` |
| 5 | [docs/5-system.md](docs/5-system.md) | Cache, limits, storage, jobs with `JobCx`, outbox and scheduler, live regions, shutdown, CLI |
| 6 | [docs/6-contracts.md](docs/6-contracts.md) | Frozen K01–K27, T1–T6, the 7-package crate map and doc map, milestones M0–M4, locked decisions |
| 7 | [docs/7-boundaries.md](docs/7-boundaries.md) | Upstream lifecycle, Toasty and clock facts, and the Laravel → Cadre ownership matrix |
| 8 | [docs/8-reference-app.md](docs/8-reference-app.md) | Backroom: the complete multi-tenant reference app and M2 acceptance suite |
| Ref | [docs/seams.md](docs/seams.md) | Upstream seams verified in Topcoat 0.12.1 and Toasty 0.11.0 |

## Status

**Pre-code.** This repository holds 13 Markdown design documents and nothing else: no crates, no `.rs` files, no `Cargo.toml`. Every Cadre signature and contract is **normative design**. It becomes a claim only when its milestone gate in [6.4](docs/6-contracts.md#64-milestones-m0m4) passes. `subrouter!` and `mount` are part of the Day 1 design.
