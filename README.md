# Cadre

**The application frame around [Topcoat](https://github.com/tokio-rs/topcoat) and [Toasty](https://github.com/tokio-rs/toasty).**

Cadre is designed as one `router!` tree, one lifecycle owner, one effective access rule per leaf, and one proof type per action. It targets stable Rust 1.99, Edition 2024, `topcoat = "=0.12.1"` and `toasty = "=0.11.0"`, and forks neither.

```rust
let router = cadre::App::builder(App::router_builder()?, services).build()?;
```

- **`cadre::router!`.** One nested tree with `principal`, explicit `guard`s, conjoined `access`, parameterized `scope org(org_id: OrgId)` with `tenant org_id;`, layouts, layers, limits, `shard`/`procedure`, and validated bodies. It produces three things:
  1. `App::router_builder() -> Result<topcoat::router::RouterBuilder>` (unwrap it with `App::router_builder()?`);
  2. path-only handles (`href`, `is_current`, `can`, `signed`, `with_body`);
  3. `App::describe(&router)`.
- **`cadre::auth`.** `Principal`, `Guard`, `AccessRule`, ZST `Action<R>` markers, synchronous `Policy::decide` → `Decision::{Allow, Deny, Hide}`, and unforgeable `Authorized<'r, R, A>` proofs.
- **`cadre::forms` / `cadre::data`.** `Validated<T>` over `garde`, safe flash, HTML / RFC 9457 errors, and cursor transport over `toasty::stmt::Page`.
- **Batteries.** Typed cache, rate limits, staged storage, the transactional outbox (`enqueue_in`), events, and `TestApp`.

## Documents

Read them in this order:

| # | Document | Covers |
|---|---|---|
| Start | [docs/tour.md](docs/tour.md) | Ten-minute, code-first tour |
| 1 | [docs/1-why.md](docs/1-why.md) | Philosophy, strict boundaries, the two-boundary validation rule, R1–R10 |
| 2 | [docs/2-dsl.md](docs/2-dsl.md) | `router!` grammar, the inheritance table, handler contract, three outputs, C1–C8 |
| 2b | [docs/2b-diagnostics.md](docs/2b-diagnostics.md) | Diagnostics catalog for C1–C8 (expansion, startup, request phase) |
| 3 | [docs/3-auth.md](docs/3-auth.md) | Guards, `AuthStore`, RBAC and bearer narrowing, tenancy, `Policy<R>`, proofs |
| 4 | [docs/4-forms-data.md](docs/4-forms-data.md) | `Validated<T>`, flash and cookies, `ErrorLayer`, pagination, transactions, `TestApp` |
| 5 | [docs/5-system.md](docs/5-system.md) | Cache, limits, storage, jobs and scheduling, events, config, CLI |
| 6 | [docs/6-contracts.md](docs/6-contracts.md) | Frozen K01–K27, T1–T6, crate and doc maps, milestones M0–M4, locked decisions |
| 7 | [docs/7-boundaries.md](docs/7-boundaries.md) | Upstream lifecycle, Toasty and clock facts, and the Laravel → Cadre ownership matrix |
| 8 | [docs/8-reference-app.md](docs/8-reference-app.md) | Backroom: the complete multi-tenant reference app and M2 acceptance suite |
| Ref | [docs/seams.md](docs/seams.md) | Upstream seams verified in Topcoat 0.12.1 and Toasty 0.11.0 |

## Status

Pre-code. The repository contains design documents only, with no crates and no `Cargo.toml`. Every Cadre signature and contract is **normative design** and becomes a claim only when its milestone gate in [6.4](docs/6-contracts.md#64-milestones-m0m4) passes. Day 1 has a single tree; `subrouter!` and `mount` are deferred to Phase 2+.
