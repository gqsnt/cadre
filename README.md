# Cadre

**The application frame around [Topcoat](https://github.com/tokio-rs/topcoat) and [Toasty](https://github.com/tokio-rs/toasty).**

> **Start here:** Read **[docs/0-north-star.md](docs/0-north-star.md)** first. It defines Cadre's governing qualities, veto questions, engineering budgets, and our **Raw → Modular Refinement → Macros Last** methodology.

## Direction & Methodology

Cadre is being built from real Rust code upward—not frozen from a macro spec downward:

1. **Raw vertical slice first (M0 baseline):** Build Backroom's core end-to-end flow as plain, flat, ~300-line Rust directly on `topcoat = "=0.12.1"` + `toasty = "=0.11.0"` + `tokio` + `garde` with **zero Cadre abstractions**, so every real borrow, transaction, error, and security seam is visible in daylight.
2. **One module, one boundary at a time:** Carve each abstraction directly from real pain in the raw code—defining clearly what complexity it absorbs, what stays raw Topcoat/Toasty, and refining until it is boring, simple, readable, and desirable.
3. **No `router!` / `subrouter!` proc macros for now:** Routing and typed handles start in ordinary, `rustfmt`/`rust-analyzer`-friendly Rust. Macros are deferred until every underlying module has landed and earned whether (and exactly where) codegen belongs.
4. **Stay lean at the seams:** Expose Topcoat and Toasty directly. Prefer plain-Rust recipes over wrapping external engines (`moka`, `fred`, `opendal`, `figment`, `clap`).

Target toolchain: stable Rust 1.99, Edition 2024, `topcoat = "=0.12.1"`, `toasty = "=0.11.0"`.

## Documents

### Active Constitution & Ground Truth

| # | Document | Role |
|---|---|---|
| **0** | [**docs/0-north-star.md**](docs/0-north-star.md) | **Governing North Star, veto questions, behavioral gates, budgets & Raw-First methodology** |
| **Ref** | [**docs/seams.md**](docs/seams.md) | **Verified upstream seams observed directly in Topcoat `0.12.1` and Toasty `0.11.0` sources** |

### V2 Pre-Code Design Exploration (Working Hypotheses — Not Frozen)

The chapters below preserve our deeply audited V2 exploration (`7693440`). Treat every API, contract ID (`K01–K27`), and DSL sketch here as a **hypothesis catalog** to challenge, simplify, or discard against the raw M0 baseline.

| # | Document | Covers | Status |
|---|---|---|---|
| Tour | [docs/tour.md](docs/tour.md) | V2 tour sketch | Hypothesis |
| Rules | [docs/rules.md](docs/rules.md) | Failure-mode ladder (`C / B / T / S`) | Hypothesis |
| 1 | [docs/1-why.md](docs/1-why.md) | Philosophy, boundaries, two-boundary validation | Hypothesis |
| 2 | [docs/2-dsl.md](docs/2-dsl.md) | `router!` / `subrouter!` DSL exploration | **Deferred** (plain Rust first) |
| 2b | [docs/2b-diagnostics.md](docs/2b-diagnostics.md) | DSL diagnostics catalog | **Deferred** (plain Rust first) |
| 3 | [docs/3-auth.md](docs/3-auth.md) | Guards, `rule::*`, `Action::decide`, proofs, CSRF, sessions, CORS | Hypothesis |
| 4 | [docs/4-forms-data.md](docs/4-forms-data.md) | `Validated<T>`, flash, errors, Toasty pagination/tx, `TestApp` | Hypothesis |
| 5 | [docs/5-system.md](docs/5-system.md) | Limits, outbox/jobs, shutdown (`Supervisor`), optional battery sketches | Hypothesis (trim wrappers) |
| 6 | [docs/6-contracts.md](docs/6-contracts.md) | V2 contract register (`K01–K27`), crate map, M0–M4 gates | Hypothesis (unfrozen until M0) |
| 7 | [docs/7-boundaries.md](docs/7-boundaries.md) | Upstream lifecycle/clock facts & Laravel → Cadre ownership matrix | Hypothesis (trim Tier-3 wrappers) |
| 8 | [docs/8-reference-app.md](docs/8-reference-app.md) | Backroom reference domain & acceptance scenarios | Target vertical slice for M0 |

## Status

**Pre-code, entering M0 (Raw Baseline).** This repository currently contains Markdown design documents (`0` `.rs` files, no `Cargo.toml`). Nothing is frozen until M0's raw, zero-abstraction Topcoat + Toasty Backroom slice compiles and runs.
