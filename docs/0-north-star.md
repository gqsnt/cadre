# 0. Cadre North Star & Methodology

*Cadre constitution · [index](../README.md) · next: [1. Why](1-why.md)*

> **Core Thesis:** A great web framework maximizes **felt power per line** and **predictability** while keeping **fear** and **ceremony** low—not on a 5-minute demo, but on a Friday 5 PM pull request in Year 3 and during a 3 AM production incident. In Rust, the framework absorbs type, lifetime, and lifecycle complexity at the edges so application code reads like plain, boring Rust while carrying guarantees dynamic languages cannot express.

This document governs every design decision, module boundary, and API in Cadre. Earlier V2 design chapters ([1-why.md](1-why.md)–[8-reference-app.md](8-reference-app.md)) are **working hypotheses**, not frozen commitments; every abstraction must earn its place against real running code.

---

## 0.1 How We Build Cadre: Raw → Modular Refinement → Macros Last

Breakthrough APIs do not come from copying familiar framework shapes into a big upfront spec. They come from **staring directly at the raw problem until its real shape is unmistakable**, challenging premises, and carving clean boundaries one problem at a time:

1. **Start raw, flat, and ugly (zero Cadre abstractions).**
   Write the real vertical slice end-to-end as plain, flat, ~300-line Rust directly on `topcoat = "=0.12.1"` + `toasty = "=0.11.0"` + `tokio` + `garde`—minimal factorization, nothing hidden, nothing inferred. See every borrow, every error, every transaction, every security seam, and every line of boilerplate *as it actually is*.
2. **Isolate one problem / one module at a time.**
   Use Rust's modular architecture to focus deeply on a single concern (e.g., routing/links, auth/tenancy, forms/validation/errors, transactions/outbox, sessions/cookies, or testing) without entangling it with everything else.
3. **Carve the boundary, then refine until nothing bothers you.**
   For each candidate abstraction, ask four concrete questions:
   - *What raw complexity does this absorb so the developer can safely forget it?*
   - *Where is the exact boundary (what lives inside vs. stays raw Topcoat/Toasty)?*
   - *What is its most boring, simple, readable, desirable representation?*
   - *What mistakes does it prevent—and what does it honestly not cover?*
   Rewrite the raw vertical slice using that one abstraction, compare before/after side by side, challenge your own premises, and iterate until the API feels effortless, obvious, and inevitable.
4. **Macros come last (or never).**
   `router!` / `subrouter!` proc macros are **explicitly deferred**. First let every core module land in ordinary, `rustfmt`-friendly, `rust-analyzer`-friendly Rust. Only after the plain-Rust pieces feel rock-solid will we decide whether a macro has a natural, earned place—and what minimal shape it should take.

---

## 0.2 How to Judge Any Web App Framework

Never judge a framework by a feature checklist or a Day-1 tutorial. Judge it across **time**, **human psychology**, **failure physics**, and **cost of change**.

### The Desirability Curve

Developers love—and stay with—a framework when three curves hold together as an app grows:
- **Felt power per line:** Expressing intent produces connected, safe behavior without turning the developer into a glue integrator.
- **Lossless compression (predictability):** Any abstraction expands cleanly in your head from what is on screen—zero spooky action in distant callbacks, global scopes, or ambient state.
- **Low fear:** When the 5% hard requirement hits, a dependency upgrades, or production breaks at 3 AM, the framework never hides what happened or forces an all-or-nothing rewrite.

### The Time-Axis & Friday-5-PM Test

Evaluate one production-shaped feature (e.g., a **tenant-scoped refund**: link, tenant check, record rule, validated form, atomic write + outbox, error rendering) at four moments:

| Moment | Exercise | Signal of quality |
|---|---|---|
| **Minute 1** | Add the feature, omit a guard or service, send invalid input. | The shortest code that works is already safe (**Pit of Success**). Mistakes fail early with a message that names the fix. |
| **Month 6** | Mount the feature twice, add an API entry point, change refund roles. | **One authoritative edit** keeps dispatch, links, previews, and tests aligned. Effective policy is visible without running the app. |
| **Year 3** | Rename a capture, upgrade a dependency, migrate a schema/payload during a rolling deploy, then roll back. | Narrow, honest seams survive upgrades without a cliff. Stored formats and wire contracts have explicit compatibility windows. |
| **3 AM** | Disconnect mid-commit, time out a provider, drain with busy workers and idle sockets. | Operators can distinguish *rejected*, *committed*, and *unknown* outcomes and recover within bounded time without leaking secrets. |

Layer the **Friday 5 PM PR test** on top—*a framework's real security posture is the code written by its least attentive user under deadline*:
- **Omission test:** Delete any single line from a correct handler or route. Does it fail loudly or silently ship a weaker app?
- **Greppable-danger test:** The safe path is the shortest spelling; every weakening has a distinct, searchable name.
- **Copy-paste test:** Every doc snippet is safe if pasted verbatim into production.

### Five Independent Quality Dimensions

Score each dimension **0** (no contract) → **1** (written) → **2** (executable negative/recovery tests) → **3** (proved across production boundary & upgrades). Never average them:
1. **Authority & Isolation** — who can act on which data across every entry path (HTTP, API, live, jobs).
2. **State Transitions & Durability** — atomic writes, honest cancellation/retry boundaries, zero partial commits.
3. **One-Author Coherence** — a single typed artifact travels between subsystems (routing, views, auth, tests) with no string glue.
4. **Domain Un-Entanglement & Escape Hatches** — domain logic reads like the host language; dropping down is a **ramp**, not a **cliff**.
5. **Cognitive & Operational Economy** — low expansion distance, low noun tax, tiny explicit silent-rule count, fast typo-to-fix time.

### Six Pathologies That Kill Frameworks
1. **The Wrapper Tax:** Wrapping mature engines (Redis, S3, SQL, CLI, config) in a lowest-common-denominator facade that blocks the last 20% and lags upstream.
2. **Framework-Shaped Domain Code:** Business logic fused to base classes, ORM callbacks, or request objects so unit testing boots the universe.
3. **Invisible Global State:** Ambient facades, silent global query scopes, hidden observers.
4. **Premature Speculative Abstractions:** Designing Year-4 driver matrices before two real apps feel the pain.
5. **The 5% Fight:** Effortless CRUD paired with misery on the 5% custom endpoint that differentiates the product.
6. **The Upgrade Cliff:** Deep internal coupling or macro magic that breaks apps every major release.

---

## 0.3 Rust-Specific Quality (Libraries, Web Apps, Frameworks)

In Rust, the same principles meet four Rust-specific physics: static type checking, ownership/borrowing, explicit async (`Future` + `Send` + drop-cancellation), and compile time as the inner loop.

- **Rust library craft:** Legible ownership at the call site (consuming moves, borrowing where scopes allow, `'static` only when escaping); concrete structs/enums before generic traits; directional bounds (`DeserializeOwned` on inbound, `Serialize` on outbound); standard ecosystem types (`http`, `tokio`, `serde`, `tracing`, `std::error::Error`) exposed directly; readable compiler errors pointing at the caller's token.
- **Rust web app craft:** Pure synchronous domain functions independently testable without importing a router, starting Tokio, or compiling macros; targeted newtypes where primitive swaps cause real bugs (not wrapper theater); explicit transaction executors and bounded tasks/queues/bodies; fast `cargo check` / `cargo test` loop.
- **Rust framework craft:**
  - **Absorb type complexity at the frame:** Handlers, services, and views stay concrete and clean—zero caller-written boxes, lifetime casts, or turbofish on the 90% path.
  - **The Proc-Macro Compact (when/if macros earn entry):** Macros own *only* declarations that must stay in sync across representations; ordinary Rust type-checks calls and business logic; runtime assembly checks graph-level facts. Every macro token taxes `rustfmt`, `rust-analyzer`, compile time, and span quality.
  - **Three-Tier Ownership Rule:**
    - **Tier 1 (Own):** App-wide invariants no single upstream crate owns that fail silently without coordination.
    - **Tier 2 (Light Seam):** Thin glue wiring a mature crate into request lifecycle/errors while **exposing the real upstream type**.
    - **Tier 3 (Stay Out):** Ergonomic crates or external engines (`moka`, `fred`, `opendal`, `figment`, `clap`, `reqwest`, raw SQL, `tokio` concurrency)—document plain-Rust recipes instead of wrapping them.

---

## 0.4 Cadre's Seven Governing Characteristics

1. **Lossless compression:** Every abstraction expands mentally from the code on screen; zero off-screen magic.
2. **One typed spine:** One representation connects dispatch, links, auth previews, redirects, tests, and introspection—zero string drift.
3. **The Failure-Mode Ladder (`C → B → T → S`):** Push every mistake as far left as it can be *clearly explained*—an explained startup error beats an unexplained 60-line compile error. Keep the Silent (`S`) list complete, ranked, and shrinking.
4. **The lazy path is the safe path:** Omitting a line fails closed; weakening safety requires a longer, greppable name.
5. **Clean, concrete user code:** Plain Rust functions and domain types everywhere; zero leaked framework generics, turbofish, or fake `'static` bounds.
6. **Ramps, not cliffs:** Expose Topcoat and Toasty directly, and allow dropping to raw handlers or SQL for one endpoint without forfeiting unrelated framework protections.
7. **Subtractive taste & writer parity:** Judge every API by the **writer's** first hour and inner loop as strictly as the **reviewer's** security audit.

---

## 0.5 Mandatory Veto Questions (Every Abstraction & PR)

Any proposed module, trait, helper, or macro that fails these questions is cut or redesigned:

1. **Plain-Rust Baseline Veto:** Side by side with the raw 300-line Rust version, does this eliminate a *recurring bug class* or cognitive burden—or just hide 4 lines of obvious Rust?
2. **Boundary Clarity Veto:** Can you state in one sentence what raw complexity this abstraction absorbs (so the caller can forget it) and what it intentionally leaves outside?
3. **Rule-Budget Veto:** Does this add a new framework noun, a runtime tripwire (`T`), or a silent caveat (`S`)? If a safety abstraction needs guardrails for its own guardrails, simplify the model.
4. **Signature-Leak Veto:** Does any ordinary handler, service, or view gain a generic parameter, lifetime annotation, trait bound, or turbofish?
5. **`rustc` Error Veto:** Break this API in 5 naive ways. Does `rustc` point at the user's line and tell them what to type—not a multi-screen `E0277` dump?
6. **Two-Real-Codebases / 30% Cut Veto:** Has this pain occurred in real running code (not only a spec)? If we cut 30% of the API, does this still earn its seat?
7. **Failure & Cancellation Veto:** If this future drops mid-flight or a commit reply is lost, can the caller distinguish *unsent*, *committed*, and *unknown*?

---

## 0.6 Behavioral Gates & Measurable Budgets

Every abstraction is validated against the **raw hand-written Topcoat + Toasty baseline** on a pinned Linux runner:

### Behavioral Gates
- **Deletion audit:** Remove each security-relevant line from the reference app one at a time; every removal triggers `C`, `B`, `T`, or a listed `S` row (zero unlisted silent downgrades).
- **First-hour mistakes:** Plant 10 likely newcomer mistakes; every one is fixable from the diagnostic alone in `< 1 min`.
- **Lazy handler test:** Write each handler in the shortest code that compiles and passes a happy-path test; target zero exploitable paths.
- **Red-test readability:** Trigger every denial and tripwire in tests; failure output names the rule/cause immediately without log archaeology.
- **Cold Writer Bar:** A Rust developer reading only the short guide adds a tenant-scoped mutation + denial test from a blank module cleanly without fighting compiler diagnostics.
- **3 AM Seam Drill:** Disconnect mid-commit, race revocation across two connections, cancel a blocking login, and drain with an active worker + idle socket.

### Engineering Budgets (Target Baselines)
- **Inner loop (raw & core modules):** Warm domain edit → `cargo check` p95 `≤ 2 s`; warm focused domain test p95 `≤ 3 s`; pure domain tests compile with zero proc-macro crate dependency.
- **Scale & IDE (100+ routes):** Warm handler edit p95 `≤ 2 s`; clean check `≤ 1.25×` equivalent hand-written Topcoat/Toasty app; `rust-analyzer` jump-to-definition, completion, and hover work cleanly (`≤ 300 ms` warm), including on half-typed files.
- **Diagnostics:** `20/20` representative single-error fixtures identify the authored declaration with `≥ 18/20` primary spans on the offending user token (including non-`Send` futures and renamed dependencies).
- **Signature hygiene:** `0` caller-written boxes, lifetime casts, framework-only clones, or turbofish on ordinary handlers; `≤ 1` visible transaction lifetime where a helper takes `tx`.

### Backroom DX Budget

| Hard structural invariant | Required |
|---|---:|
| Direct Cadre crate dependencies | 1 (`cadre`) |
| `authorize_delegated` turbofish | 0 |
| Generic `Clock` builders | 0 |
| `env::var` reads or hex key plumbing in `main.rs` | 0 |
| Hand-rolled session or bearer tables | 0 |

| Directional Rust LOC metric | R0 baseline | R8 reference |
|---|---:|---:|
| Total source | 2091 | ~1220 |
| Source excluding `routes.rs` | 1870 | ~1000 |
| `main.rs` | 96 | ~20 |
| `lib.rs` | 202 | ~45 |
| `auth.rs` | 371 | ~110 |

LOC is a health indicator. A growing count prompts a review for duplicated framework plumbing. Prioritize readable code and compiler-enforced guarantees over hitting a line count.

The [budget test](../examples/backroom/tests/dx_budget.rs) checks the direct Cadre dependency count, delegated authorization type inference, concrete clock handles, and environment reads in `main.rs`. It reports physical lines in `examples/backroom/src/*.rs`, including comments and blank lines, and retains broad regression bounds. The [raw Backroom](../examples/backroom-raw) is the behavioral comparison baseline.
