# 6. Contracts, Tradeoffs, Crate Map & Milestones

*Cadre design · chapter 6 · [index](../README.md) · prev: [5. System Services](5-system.md) · next: [7. Boundaries](7-boundaries.md)*

This chapter holds the frozen contract register, the tradeoffs, the workspace and document maps, the locked decisions and the release gates. Every K contract is a **normative acceptance condition**. None has an executable gate yet: the repository contains Markdown only. Use future or contractual language for Cadre behavior until the named milestone passes.

Supported target: stable Rust **1.99**, Edition **2024**, `topcoat = "=0.12.1"`, `toasty = "=0.11.0"`.

---

## 6.1 Frozen contract register (K01–K27)

| ID | Normative acceptance condition |
|---|---|
| **K01** | Every managed leaf has an explicit or inherited access expression. Absence fails expansion. A missing private admission frame for the matched leaf fails closed before managed user code, including layouts, executes. |
| **K02** | C2 and the single inheritance table govern every declaration, replacement and disable. |
| **K03** | Expanded parameters and wire bindings form a one-to-one mapping. Scope captures bind once; aliases and parts cannot claim the same scalar input twice. |
| **K04** | Duplicate methods at one stripped endpoint and conflicting matcher patterns fail at the earliest observable phase in C5. Native identities are checked at startup. |
| **K05** | Parent layers wrap child layers. Same-node DSL layers execute top-to-bottom. Matching is independent of layout selection. |
| **K06** | A native POST preserves its baked URL, method, ID and native context while enforcing effective managed admission and scoped layers. Shared sensitive shard operations authorize on inline and POST paths. |
| **K07** | Handle `.can(cx)` evaluates the target leaf's registered rule, target tenant and selected guard. Request-only evidence is unknown in preview. Only a definitely allowed branch yields `true`; store failures propagate. Dispatch independently verifies actual evidence, CSRF, quota, input and resource policy. A refund control requiring record eligibility checks both the route and `auth::can`. |
| **K08** | `is_current` uses `try_route(cx)` and shared `RouteId` equality in O(1). Different parameter values of one leaf compare current. A missing matched route returns `false`. |
| **K09** | Managed application routes come from the single tree, without discovery. Health/readiness endpoints require declarations. Document HEAD aliasing and runtime transport separately. Manual raw-builder additions are the integrator's policy boundary. |
| **K10** | Persist only SHA‑256 hashes of high-entropy session, bearer, reset and magic-link tokens. Passwords use a password hash. Redact secrets from formatting, URLs in logs, traces, flash and job diagnostics. Single-use tokens redeem transactionally. |
| **K11** | Argon2id hashing, verification and rehashing use bounded admission and `tokio::task::spawn_blocking`. Saturation fails predictably. |
| **K12** | Unknown-account login runs a dummy verification with comparable configured cost and returns the same public failure as a wrong password. The guarantee concerns work and response shape. End-to-end timing equality is unproved. |
| **K13** | Effective bearer permission is the intersection of authoritative actor grants for the target, credential scopes and tenant restriction. Missing, stale beyond the declared freshness boundary, or failed authority checks deny. Security-sensitive writes recheck authoritative state. |
| **K14** | Login and form redirects use a parsed, validated same-application local target. Reject external authorities, scheme-relative paths, backslashes, controls and ambiguous encoded forms. Validate a Referer before deriving a local path. Invalid targets use the typed fallback. |
| **K15** | Only `cadre-auth` mints `Auth<U>` or `Authorized<'r,R,A>`. The latter requires the action's configured policy to allow that record. Mutations consume the action-specific proof and take target identity from it. |
| **K16** | Resolve the active credential and principal at most once per dispatch. Repeated same-target previews reuse the request frame. Cross-tenant grants may require one additional lookup per distinct actor/target. Rewrites and later socket dispatches are fresh decisions. |
| **K17** | Only successfully decoded validated form/JSON inputs reach a validated handler. Return the validator's collected errors for a decoded DTO. Malformed, oversized or wrong-media input may fail earlier. Explicit raw modes have their declared weaker contract. Persistent models preserve their own invariants. |
| **K18** | Flash only explicitly allowlisted old input. `#[cadre(sensitive)]` and sensitive field names exclude values even if allowlisted. Bound encoded size, bind flash to recipient and intended destination, and consume once. Use private authenticated encryption or an opaque reference to recipient-bound server state. |
| **K19** | Stage flash consumption, writes and session refresh on matched requests while the jar is writable. Preserve cookie changes on early errors. Background tasks and later stream frames cannot mutate the committed response. |
| **K20** | Cadre-controlled production 500 bodies disclose only a safe message and correlation ID, in HTML or RFC 9457 JSON. Preserve protocol headers, redact logs, and generate or validate request IDs at a trusted boundary. Origin, early runtime, panic and post-commit failures retain the upstream boundary described in [7-boundaries.md](7-boundaries.md#71-request-lifecycle-facts). |
| **K21** | Frame cache keys by environment, namespace, version, tenant where applicable and encoded key. Decode corruption yields a warned miss. Eviction must be conditional on the observed entry; an eviction failure cannot turn corruption into a 500. Backend unavailability remains distinguishable. Cached `None` is a hit. |
| **K22** | Within one process and shared cache instance, overlapping misses for the same key and generation share one active loader. Failure/cancellation releases waiters and permits retry. Invalidation fences stale fills. Tiered L1 invalidation has a bounded stale window; distributed singleflight requires a separately qualified protocol. |
| **K23** | Enforce total and per-object limits, inspect leading bytes, validate allowed formats and bound decoding before publication. Stream to private staging, clean up incomplete writes and publish the verified object/version only. Direct provider uploads require the same finalization step. |
| **K24** | `enqueue_in` inserts through the supplied business transaction. Outer rollback leaves no deliverable job. Workers claim only committed rows. Claims, renewals, retries, acknowledgement and dead-letter transitions check job ID, generation, state and lease validity; claims, renewals, retries and pre-send provider dispatch additionally enforce any persisted `deadline_utc` (strictly inside a finite provider idempotency retention window with safety margin), transitioning `now >= deadline_utc` directly to `dead` at claim or via a fenced terminal dead-letter transition at the provider-call boundary (without requiring a retry timestamp or attempt exhaustion) for explicit reconciliation with zero external calls. `ack` does not re-check `deadline_utc`, so a confirmed send started before the cutoff still commits `done` while its lease remains valid. Delivery is at least once. External effects use a stable idempotency key or transactional inbox. |
| **K25** | Persist a unique `(schedule_id, scheduled_for_utc)` tick and enqueue in the same transaction. Lease expiry or process restart cannot create a second committed tick. A tick may have multiple delivery attempts under K24. |
| **K26** | Determinism applies only to the owners and adapters in the clock table ([7.3](7-boundaries.md#73-clock-ownership)). `TestClock` advances wall and monotonic fixture time. Native TTLs, provider clocks, distributed leases and transport behavior have separate integration gates. |
| **K27** | `SignedUrl` verifies a full HMAC‑SHA256 tag in constant time over a versioned, length-framed audience, stable leaf name, actual method, canonical concrete path and application query, key ID and expiry. Require unique decoded query names, deterministic order and encoding, exactly one `kid`, `exp`, `sig`, valid key ID, bounded positive TTL, checked arithmetic and `now < exp` in Unix seconds. Remove reserved fields before DTO decoding. Reject noncanonical paths and encodings. GET does not sign HEAD. Replay is possible until expiry; one-use operations require transactional redemption. Day‑1 signing is restricted to safe read links; sensitive state changes require separately authorized submission. |

The compile-, startup- and request-time checks C1–C8 that K01–K04 refer to are defined in [2-dsl.md](2-dsl.md), with their diagnostics in [2b-diagnostics.md](2b-diagnostics.md).

---

## 6.2 Tradeoffs (T1–T6)

| ID | Decision | Cost and supported escape hatch |
|---|---|---|
| **T1** | Positional ordinary handlers use scope captures followed by expanded leaf declaration order. | Large filters use `query(filter);` and one DTO. |
| **T2** | One Day‑1 root tree owns all managed endpoints. | Split handlers, policies and views across normal Rust modules. `subrouter!` and `mount` are deferred beyond Day 1. |
| **T3** | Effective layouts lower to page-specific virtual prefixes after lexical scope groups. | More private registrations buy deterministic resets without dropping ancestor layers. `App::router_builder()` is the explicit upstream integration boundary. |
| **T4** | Validated form/JSON modes require synchronous Garde validation. | Use the explicit raw modes or an explicit fallible domain check. No specialization, overlapping blanket implementations or automatic optional async validation. |
| **T5** | The default queue is a transactional Toasty outbox with a qualified SQLite adapter. | A different delivery backend may consume committed outbox records. PostgreSQL, Redis and other claim protocols require independent qualification. |
| **T6** | Modular packages expose one `cadre` facade. Proposed default features are `router`, `auth`, `forms`, `data`, `app`. | Optional batteries opt in independently. The executable graph and lockfile must pass stable 1.99 before compatibility is advertised. |

---

## 6.3 Workspace crate map and document map

### Crates

The crate split is a design decision. Application code uses only the facade paths.

| Cargo package | Facade path | Owns | Depends on (Cadre) |
|---|---|---|---|
| `cadre-core` | `cadre::core` | `Clock`, `Secret<T>`, `RequestId`, `Format` | — |
| `cadre-router` | `cadre::router` | `RouteHandle`, `RouteUrl`, `SignedHref`, `RouteDescriptor`, `TypedRequest`, native marker adapters | core |
| `cadre-router-macros` | `cadre::router!` | Parsing, normalization, diagnostics, generated route family | — (proc-macro; emits paths into `cadre`) |
| `cadre-auth` | `cadre::auth` | `Principal`, `Guard`, `AccessRule`, authentication, grants, policies, proofs | core, router |
| `cadre-forms` | `cadre::forms` | `Validated<T>`, wire validation, flash and error presentation | core, router |
| `cadre-data` | `cadre::data` | DB registration, cursor transport, fixtures and data conventions | core |
| `cadre-cache` | `cadre::cache` | `CacheKey`, typed cache over backend storage | core |
| `cadre-limit` | `cadre::limit` | `RateLimit`, `LimitKey`, quota enforcement | core, auth |
| `cadre-storage` | `cadre::storage` | Named disks, staging, validation and publication | core |
| `cadre-jobs` | `cadre::jobs` | `Job`, transactional enqueue, delivery, retries and scheduling | core, data |
| `cadre-events` | `cadre::events` | Ephemeral notifications and live-update integration | core |
| `cadre-app` | `cadre::app`, `cadre::App` | `App<U>`, `AppServices<U>`, startup and shutdown | core, router, auth, forms, data (+ enabled batteries) |
| `cadre-testkit` | `cadre::testkit` | `TestApp<U>`, `TestClient<U>`, `TestClock` | app (+ everything it builds) |
| `cadre` | `cadre` | Feature-gated facade, `Result`, `router!`, `App` | all of the above, feature-gated |

**The graph is acyclic.** `cadre-core` is the *runtime* dependency sink. The proc-macro (`cadre-router-macros`) has no Cadre dependency at all and emits `::cadre::…` paths. `cadre-app` is the only crate that knows every enabled battery. `cadre-testkit` sits above `cadre-app` so tests take the production build path. The facade sits on top and is the only crate applications import. All of this still has to be proven by an executable `cargo` graph and lockfile on stable 1.99 (T6).

```text
cadre (facade)
 ├─ cadre-testkit ─► cadre-app ─► { cadre-auth, cadre-forms, cadre-data, cadre-limit?, cadre-jobs?, cadre-cache?, cadre-storage?, cadre-events? }
 ├─ cadre-router-macros            (proc-macro, no Cadre dependency)
 └─ cadre-auth ─► cadre-router ─► cadre-core ◄─ every other runtime package (not cadre-router-macros)
```

### Documents

| Document | Role |
|---|---|
| [README.md](../README.md) | Index and status |
| [tour.md](tour.md) | Ten-minute, code-first tour |
| [1-why.md](1-why.md) | Philosophy, boundaries, two-boundary validation, R1–R10 |
| [2-dsl.md](2-dsl.md) | `router!` grammar, inheritance table, C1–C8 |
| [2b-diagnostics.md](2b-diagnostics.md) | Compile/startup diagnostics catalog for C1–C8 |
| [3-auth.md](3-auth.md) | `Principal`, `Guard`, `AccessRule`, `Policy<R>`, proofs, `AuthStore` |
| [4-forms-data.md](4-forms-data.md) | `Validated<T>`, flash, errors, pagination, transactions, `TestApp` |
| [5-system.md](5-system.md) | Cache, limits, storage, jobs, events, config, CLI |
| [6-contracts.md](6-contracts.md) | This chapter |
| [7-boundaries.md](7-boundaries.md) | Laravel → Cadre ownership matrix and upstream facts |
| [8-reference-app.md](8-reference-app.md) | Backroom: the M2 acceptance app |
| [seams.md](seams.md) | Upstream seams verified in Topcoat 0.12.1 and Toasty 0.11.0 |

---

## 6.4 Milestones (M0–M4)

Each milestone has a gate that runs. A later milestone cannot start until the earlier one passes. No benchmark, CLI flag, cross-driver guarantee or OpenAPI output is accepted solely from a documentation example.

| Milestone | Scope | Named acceptance cases |
|---|---|---|
| **M0 — Seam spike** (hand-written, no macro) | Real Topcoat dispatch through managed layers | `m0_real_dispatch` (managed registration order and request order from [7.1](7-boundaries.md#71-request-lifecycle-facts)); `m0_shard_inline_and_post` (both shard paths, K06); `m0_layout_reset_keeps_scope_guard` (`[shell, admin]`, `[]`, `[bare]` → 2/0/1 layouts with every ancestor layer, T3); `m0_raw_builder_fail_closed` (K01: a *hand-written* managed leaf under the reserved `/(cadre_managed)` group, wrapped by a hand-written `ManagedAdmissionLayer` outside every user scope layer and layout, is built through the raw upstream `build()` with no Cadre request frame; instrumented scope-layer, leaf-layer, layout and handler counters all stay at zero and the request fails closed. Ordinary raw routes added beside the tree stay under K09); `m0_cookie_sealing` (flash/session staged while writable, K19); `m0_error_boundaries` (origin, early runtime and panic keep the upstream boundary, K20) |
| **M1 — `router!`** | Parser, normalization, lowering, three outputs, signing | per-case phase from [2b-diagnostics.md](2b-diagnostics.md): **`trybuild`** UI cases for expansion and rustc failures (C1–C4, C6, C7 expansion checks, and C8 argument, output, lifetime and `Send` failures); **builder tests** for `App::router_builder()` and `cadre::App::build()` errors (C2 materialized values, C5, C7 evaluated native markers); **dispatch tests** for request-time extraction outcomes (C3); `c3_17_whole_query_signed_outbound_collision` and `c3_17_whole_query_signed_inbound_duplicate` (signed-path whole-query reservation); `m1_generated_raw_builder_fail_closed` (generated `ManagedAdmissionLayer` K01 regression); `c5_matchit_conflicts_all_methods`; `c5_native_identity_preflight` (`App::router_builder()` returns `Err`); `c8_adapter_send_bound` (`trybuild`); `k27_canonical_vectors` (signing vectors for canonical path/query, `kid`/`exp`/`sig`, HEAD not signed by GET, `now >= exp` rejects) |
| **M2 — Auth, forms, data, testkit** | K01–K20 on [Backroom](8-reference-app.md) | `refund_happy_path_redirects_and_enqueues`; `refund_control_visible_and_csrf_enforced` (K07 eligible-admin button + missing/forged CSRF 403); `native_json_origin_and_tenant_enforced` (Topcoat shard + procedure browser JSON POST paths: canonical `Origin` + `application/json`; missing `Origin` even with `Sec-Fetch-Site: same-origin`, wrong-scheme, wrong-port, foreign origin reaching `AuthLayer`, and non-JSON all 403; cross-tenant 404 — zero mutations); `guest_gets_401_on_api`; `session_cookie_is_not_bearer_fallback`; `staff_gets_403_on_refund`; `policy_denial_after_admission_is_403`; `cross_tenant_order_is_hidden_404`; `invalid_json_refund_is_422`; `sixth_login_attempt_is_429`; `outbox_rollback_leaves_no_job`; `over_refund_is_409_without_side_effects`; `wrong_action_proof_fails_compile` (`trybuild`, K15); `bearer_scope_narrowing` (K13); `refund_rechecks_authority_and_version_in_tx` (transactional freshness); `next_redirect_rejects_external` (K14 + explicit HTTPS `__Host-` guest CSRF round-trip with parsed cookie attributes and form-encoded `_csrf`); `sensitive_field_never_flashed_and_consume_once` (K18 explicit HTTPS invalid POST pinned to the captured guest recipient, replaying the exact captured guest + flash cookies across two concurrent reads → at most one disclosure); `prod_500_redacted_and_503_preserved` (K20 redacted 500 + Topcoat `ServiceUnavailableError` 503 preserving `Retry-After`); plus unit/integration batteries for `k08_is_current_route_id`, `k11_k12_argon2_blocking_and_dummy_verify`, `k16_memoized_single_lookup_across_can_calls`, and `k19_cookie_staged_before_stream`. M2 pins and verifies the minimal SQLite `enqueue_in` / rollback outbox path (no workers) and the deterministic local `governor` limiter driven by `TestClock` |
| **M3 — Batteries** | K21–K26 (workers, claims, retry, recovery, scheduler; M2's minimal outbox and local limiter are prerequisites, not M3 scope) | `cache_corrupt_entry_is_warned_miss`; `cache_singleflight_cancel_releases_waiters`; `upload_magic_bytes_and_staging_cleanup`; `outbox_claim_checks_generation_and_lease` (including `now < deadline_utc` replay deduplication, `now >= deadline_utc` direct `dead` transition at claim and via fenced terminal dead-letter at the provider-call boundary without `next_run_at`, and `ack -> done` for a confirmed send started before `deadline_utc` whose `ack` runs after `deadline_utc` while `lease_until > now`); `schedule_tick_unique_across_restart`; `testclock_drives_only_listed_adapters` — each with failure, cancellation, retry and recovery cases |
| **M4 — Qualification** | Each advertised production backend and distributed adapter | PostgreSQL and any other driver per backend; migrations through Toasty's `migration` feature; Redis/`fred` limiter and cache TTL; live socket/SSE transport; native Windows CI (cross-compiling does not count) |

---

## 6.5 Locked decisions

1. **One tree on Day 1 (T2).** No `subrouter!` or `mount` in Day‑1 syntax, docs examples or the reference app. They are a Phase 2+ deferral only.
2. **Hand-off point.** The one production construction expression is `cadre::App::builder(App::router_builder()?, services).build()?`. `App::router_builder()` is the upstream boundary; direct hosting uses the resulting router's `handle`.
3. **Explicit guards.** `guard none | session | bearer`, implicit `none` at the root. A format never selects a guard, and a credential never falls back to another transport.
4. **Proof per action.** Actions are application ZST markers implementing `Action<R>` with exactly one `Policy` type. Mutations take `Authorized<'_, R, A>` and accept no second record or target ID.
5. **Synchronous decisions.** `Policy::decide` is synchronous over loaded facts and returns `Decision::{Allow, Deny, Hide}`. `Deny` → 403, `Hide` → 404.
6. **Wire validation only in the router.** `Validated<T>` over `garde::Validate<Context = ()>`; no async validation trait (T4).
7. **Path-only handles.** Handles carry path data, query setters and nothing else; bodies attach via `.with_body(dto)` or `.request()` into `TypedRequest<O>`.
8. **No second page type.** Cursor pages are `toasty::stmt::Page`; public JSON maps them to application DTOs.
9. **Upstream pins.** `topcoat = "=0.12.1"`, `toasty = "=0.11.0"`, stable Rust 1.99, Edition 2024; `jiff` on the 0.2 line.
10. **Handlers read identity from `Cx`.** `cadre::auth::user::<U>(cx)` / `cadre::auth::auth::<U>(cx)` keep handler signatures independent of scope `access`.
