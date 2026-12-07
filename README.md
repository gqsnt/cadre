# Cadre

**The application frame around [Topcoat](https://github.com/tokio-rs/topcoat) and [Toasty](https://github.com/tokio-rs/toasty).**

Topcoat gives Rust a fast, zero-WASM SSR + signals web core. Toasty gives it an async SQL + NoSQL ORM. **Cadre** builds what belongs around them—with strict boundaries, zero fork, and Concord-style locality:

- **`cadre::router!`** — One nested tree for your entire app (pages, API routes, path/query/body inputs, layouts, layers, auth/roles/perms, rate limits, shards, and procedures) that compiles directly to Topcoat's manual `Router::builder()` and generates:
  1. the **backend Topcoat `Router`**,
  2. **frontend route handles** (typed URLs, query builders, form actions, `is_current(cx)`, and `.can(cx)` permission checks backed by the exact same backend rules), and
  3. **route utilities** (`describe()`, `app routes`, OpenAPI 3.1, sitemaps, and typed `TestApp` calls).
- **`cadre-auth`** — Multi-guard auth (Toasty sessions + `argon2` + bearer tokens + OIDC), typed RBAC with token narrowing, multi-tenant memberships, fail-closed `Access` algebra, resource `Policy<R>`, and unforgeable capability proofs.
- **`cadre-forms` & `cadre-data`** — Sync + async `garde` validation, cookie-safe PRG flash, HTML vs RFC 9457 JSON error negotiation, Toasty pagination/transactions, and zero-Docker `TestApp`.
- **System batteries** — Versioned stampede-safe cache (`moka`/`fred`), `router!`-integrated rate limiting (`governor`), streaming magic-byte-verified storage (`opendal`), Toasty transactional outbox jobs + distributed-lease cron, typed live events, `figment`/`tracing`, and one unified `clap` CLI.

## Design documents

Read in order before coding:

| Chapter | Document | What it covers |
|---|---|---|
| Start | [docs/tour.md](docs/tour.md) | Cadre in ten minutes—code first, one idea at a time. |
| 1 | [docs/1-why.md](docs/1-why.md) | Philosophy, strict ownership boundaries, validation vs DB models, and R1–R10. |
| 2 | [docs/2-dsl.md](docs/2-dsl.md) | Full `cadre::router!` grammar, inheritance (`AND` / `override`), handler contract, 3 outputs, and compile-time checks C1–C8. |
| 3 | [docs/3-auth.md](docs/3-auth.md) | Multi-guard auth, session hygiene, typed RBAC & token narrowing, multi-tenancy, `Policy<R>`, and unforgeable proofs. |
| 4 | [docs/4-forms-data.md](docs/4-forms-data.md) | `garde` + async validation, PRG flash & cookie traps, `ErrorLayer`, Toasty pagination/outbox, and zero-Docker `TestApp`. |
| 5 | [docs/5-system.md](docs/5-system.md) | Cache, rate limiting, storage/media, transactional outbox jobs + cron, live events, config, observability, and CLI. |
| 6 | [docs/6-contracts.md](docs/6-contracts.md) | Non-negotiable contracts K01–K27, tradeoffs T1–T6 with doors down, workspace crate map, locked decisions, and M0–M4 milestones. |
| 7 | [docs/7-boundaries.md](docs/7-boundaries.md) | Complete ~55-item Laravel → Cadre capability & ownership matrix (`Topcoat`, `Toasty`, `Tokio/Rust`, `Cadre wrapper`, `Full Cadre`, `External`). |
| Ref | [docs/seams.md](docs/seams.md) | Ground-truth seams and gotchas verified directly in Topcoat `0.12.1` & Toasty `0.11.0`. |

## Status

Pre-code architecture, boundary audit, and contracts in `/home/canarit/projects/cadre/docs/` (pinned to `topcoat 0.12.1` and `toasty 0.11.0`, single-tree `router!` on Day 1). Currently undergoing full multi-model review and refinement into complete Rust-idiomatic documentation before any coding begins.
