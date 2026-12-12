# Dependency checks

When a dependency is missing, the point of failure tells you where to fix it.

1. **At mount**, rustc checks what the tree declares. In [scope.rs](../crates/cadre-route/src/scope.rs), `route_deps`, `page_deps`, `route_with_deps` and `page_with_deps` carry the dependency argument's `FromCx::Needs`. Tuples combine needs. Both `CheckedRouter::mount` and `mount_sub` require the enclosing list to cover the item's `TypedMountable::Needs`. Add missing keys to `type Needs = RouteNeeds<...>` in the child and each enclosing tree. Mounting never grows that list.
2. **At finalization**, rustc checks what the app provides. [AppBuilder](../crates/cadre/src/blueprint.rs) accumulates inputs from services, jobs (including group members), routines and HTTP extensions. Both `.routes::<R>()` and `.routes_typed_with(...)` add the root tree's needs. [Satisfies](../crates/cadre-core/src/env.rs) checks the combined list against registrations in any order. Diagnostics name the root or input owner and suggest a registration. The factory version accepts boot state instead of requiring `Default`.
3. **At runtime**, Cadre builds or looks up the values. The typed checks cover declared keys only. At request time, `FromCx::from_cx` retrieves handles and services from the request context. Rust does not infer dependencies from function bodies, captured state or policy metadata.

## Which registration satisfies a key?

[Request extractors](../crates/cadre/src/extractors.rs) and [InputNeeds](../crates/cadre/src/env.rs) map these declarations to the same four kinds of keys.

| Request argument | Other declared input | Registration on `cadre::app!()` |
| --- | --- | --- |
| `Svc<S>` | `Shared<S>` | `.service::<S>()` or `.provide(value_of_type_s)` |
| `Conn<D>` (`Conn` defaults to `PrimaryDb`) | `DatabaseInput<D>` | `.database::<D>(schema)` for that marker |
| `AuthCx<ManagedAuth<L>>` | `Delegated<ManagedAuth<L>>` in jobs | `.auth_managed::<L>()` for that loader |
| `Enqueue<J>` | `Enqueue<J>` in jobs and routines | `.job::<J>()` or add that job inside `.concurrency::<L>(...)` |

### Composing Dispatch domains

[Dispatch's root](../examples/dispatch/src/lib.rs) opts into two crate-private expression macros. Each takes a builder expression once and expands to ordinary `AppBuilder` calls. Rust infers the resulting builder type and checks all accumulated inputs at `routes` or `routes_typed_with`. Neither fragment finalizes the app or maintains a separate list of requirements.

[Shipping](../examples/dispatch/src/shipping.rs) keeps the carrier client, the whole Carrier group, standalone cancellation and tracking together. Keep each explicit `max_concurrent` immediately after its job, inside the group for `SyncShipment`. The root owns the shared Mailer group, both schemas, managed auth for cancellation, routes, HTTP extensions and the remaining work and providers.

[Audit](../examples/dispatch/src/audit.rs) registers only `AuditSink` and `PruneAuditTrail`. Either installation order works. A smaller app can use `.provide(sink)` in place of Audit if it does not need pruning. Without a sink, `SyncShipment` lacks a shared service. Without that job, `TrackingSweep` lacks its enqueue target. These checks apply to the complete builder even when a worker will run only the sweep.

This is a local organization choice. Starter and Backroom keep their flat registration chains. The private fragments label their registrations for inspection. The label ends with the fragment, and a pending job cap cannot cross either boundary. These labels carry no scheduling or visibility rules.

### Reading the dependency tree

Run `cargo run --offline -p dispatch -- describe --tree`. Under Shipping, `SyncShipment` needs the service `Audit::AuditSink`. The routine `TrackingSweep` enqueues `SyncShipment`. An enqueue edge identifies a producer, so following it does not imply booting the job's dependencies. Mailer remains under `root`. The plan applies configuration overrides before displaying job caps and shared limit maxima.

`describe --tree --json` emits registration-ordered `nodes` and declaration-ordered `edges` with full Rust type names. These names are display labels and may change between builds. An ambiguous owner or target has a null domain. A provided value satisfies a service edge without adding the service's boot inputs. Plain `describe`, `describe --json` and `Runtime::describe()` retain the flat inventory.

Edges come from the same tagged needs checked at finalization. Typed routes describe the root tree as a whole, including when a factory requires a runtime service. The graph cannot see arbitrary lookups inside factories or handlers. Raw routes, legacy catalogs and other registrations without checked inputs are marked opaque. With `AppBuilder::routes_with`, checked non-route inputs still appear. Both tree formats validate the plan without loading secrets, opening databases or booting services.

### Webhook routes

[Dispatch’s payment handler](../examples/dispatch/src/handlers.rs) takes `Conn` and `Enqueue<ProcessPaymentWebhook>`. The [route](../examples/dispatch/src/routes.rs) adds `.webhook_from(PaymentGateway::webhook_verifier)`, which requires `Svc<PaymentGateway>` alongside both handler inputs. The explicit form `.webhook_from::<PaymentGateway>(...)` works too. A checked mount requires the tree to declare the service even when the handler never extracts it. Finalization checks the registration via `.service::<PaymentGateway>()` or `.provide(gateway)`. Passing a verifier directly with `.webhook(verifier)` adds no key.

[HTTP startup](../crates/cadre/src/app.rs) still checks the resolver’s service on raw routes and rejects routes configured with both verifier forms. At request time, the handler must call [`verify_webhook_body`](../crates/cadre-http/src/webhook.rs) with the current time to resolve the verifier and authenticate the raw payload.

### Full application startup

- **Services and providers.** [ServiceGraph and ServiceResolver](../crates/cadre/src/service.rs) validate declarations for duplicates, missing dependencies and cycles, then resolve and cache values. A service adds its own `Service::Inputs` and runs `boot`. A provided value supplies the exact type with no boot inputs. Registering both for one type is a duplicate. [TestLoader::replace](../crates/cadre/src/runtime.rs) applies a runtime override after finalization. It can skip the replaced service's construction and sections used only by it, but cannot satisfy a missing builder key.
- **Configuration and HTTP extensions.** `Section<C>`, `OptionalSection<C>`, `AppClock` and `()` add no keys. [Config](../crates/cadre/src/config.rs) checks required sections and decodes present values, including optional ones. The runtime supplies the clock. [App::extend and validate_inputs](../crates/cadre/src/blueprint.rs) record and check extension dependencies. HTTP startup resolves `ServiceInputs` and calls `HttpExtension::install`. For example, [DispatchHttp](../examples/dispatch/src/extensions.rs) needs a registered `AuditSink` and the runtime clock.
- **Databases.** Explicit inputs require their marker even for primary. Full startup also requires `PrimaryDb` (`main`) without a `Conn` declaration. Managed auth and the outbox use it implicitly. [app.rs](../crates/cadre/src/app.rs) checks declarations and configuration, opens databases and adds framework models to primary. [database.rs](../crates/cadre/src/database.rs) handles targets and migration policy. A [typed handle](../crates/cadre-data/src/database.rs) identifies the database. Its marker does not prove a Toasty model belongs to the selected schema. Check the model set and exercise queries against the intended database.
- **Managed auth.** [Auth setup](../crates/cadre/src/blueprint.rs) rejects duplicate auth declarations and wires HTTP and delegated backends. At request time `AuthCx` checks backend availability. Guests can extract it. Identity, access policies and authorization still require runtime checks.

### Background work

[JobInputs](../crates/cadre-jobs/src/job.rs) describe worker needs and resolve values at delivery before `Job::run`. [RoutineInputs](../crates/cadre-jobs/src/routine.rs) resolve for `Routine::boot` before ticks. Both support shared services, database inputs, typed producers, unit and tuples. Only jobs support delegated auth. Backend registration cannot guarantee a valid actor or permission at execution.

A job declaring `Delegated<B>` receives `DelegatedFor<B>`. Both `authorize_action` and `authorize_action_in` require `DelegatedAction<B, R>` for the exact backend and resource, as does [the direct helper](../crates/cadre-auth/src/delegated.rs). The marker extends `Action<B, R>` and requires matching tenant ID types. It permits a runtime check. Only an allow decision after reloading the actor and any tenant membership grants access.

[App::background](../crates/cadre/src/blueprint.rs) plans selected work at startup. A narrow worker (`--only`) still comes from the fully checked builder. It checks selectors and work settings, collects selected job and routine needs, checks delegated backend compatibility and follows transitive service dependencies. It opens primary plus needed databases and resolves requested services without booting the HTTP tree. Success here does not validate unrelated service configuration.

Declare [`Enqueue<J>`](../crates/cadre-jobs/src/enqueue.rs) alone or in a tuple such as `(Shared<Client>, Enqueue<J>)`. The value is an `Enqueue<J>` handle. At finalization a missing target names the producing job or routine and the missing job. Registering the target also checks its own inputs. Selecting only the producer at runtime does not load services used solely by the target.

[Dispatch’s TrackingSweep and DailyRollupTrigger](../examples/dispatch/src/jobs.rs) store producers for `SyncShipment` and `RollupDayMetrics` at boot. Calling `in_tx` inside `Tick::atomic` ties the outbox writes to the durable tick and cursor. In a job, follow-ups inherit the originating request ID. Authority defaults to service even for a delegated caller. Use `delegated(actor)` for explicit delegation and `in_tx_with` for enqueue options. Both methods that enqueue require a primary transaction.

Typed producers in jobs and routines retain the existing worker polling behavior. Enqueuing a follow-up does not guarantee an immediate worker wakeup. HTTP producers retain their local admission wakeups where configured. Scripts can explicitly import `cadre::JobProducer` outside the prelude.

Both contexts expose `db()` without an explicit primary input. In [Dispatch jobs](../examples/dispatch/src/jobs.rs), `RollupDayMetrics` reads primary through `JobCx::db()` and declares `DatabaseInput<AnalyticsDb>` for its writes.

## Where the typed checks stop

- **Raw mounting.** [Dispatch's TenantsRoutes](../examples/dispatch/src/routes.rs) checks its own children with a fresh `CheckedRouter`. A handwritten `TypedMountable` is responsible for that internal check. `mount_public`, `into_inner()` and raw `RouterBuilderExt::mount` bypass coverage. `AppBuilder::routes_with` checks accumulated inputs alone, even for a typed tree. Direct `App` and runtime builders lack that typestate proof.
- **Direct lookups.** `Boot::service`, [RuntimeScope](../crates/cadre/src/runtime.rs) and explicit [CxUntypedExt](../crates/cadre/src/cx_ext.rs) lookups such as `cx.service::<S>()`, `cx.db_for::<D>()`, `cx.identity::<L>()` and `cx.jobs()` can fail when called. The resulting raw `JobProducer` adds no `Enqueue<J>` requirement. Custom extractors and inputs are checked only as declared.
- **Low-level producers.** To migrate `cx.enqueue_in(tx, job, options)` in a job, add `Enqueue<J>` to its inputs and call `jobs.in_tx_with(tx, job, options)` on the supplied handle. In a routine, replace `cx.jobs().enqueue_in(...)` with the handle stored at boot. For unchecked access, explicitly import `cadre::JobCxUntypedExt` or `cadre::RoutineCxUntypedExt` outside the prelude. These calls and direct registry access add no builder keys. The registry checks name, version and Rust type at enqueue. [Jobs<C>](../crates/cadre-jobs/src/catalog.rs) checks catalog membership at compile time and validates the registry when obtaining the handle.
