# Dependency checks

[Starter](../examples/starter/src/lib.rs), [Backroom](../examples/backroom/src/lib.rs) and [Dispatch](../examples/dispatch/src/lib.rs) use `.bind_routes(|r: AppRoutes| RouteSet::new(&r.root).mount(...))`. The set owns a clone of the root scope and takes each `TypedMountable` by value. Each mount appends its requirements in order, including those from typed children and modifiers such as `webhook_from`. No root `type Needs` is required. The builder checks every occurrence against registrations and reports missing keys under `AppRoutes`. In `describe --tree`, each distinct route dependency appears once in first-use order.

Cadre constructs the default root and invokes the closure only when opening the routes. The set replays the bindings in mount order, retaining their state and policies. Mounting `HealthRoutes` directly leaves the policy unspecified. Backroom and Dispatch use `.mount(r.health.clone().public())` to set `Guard::None` and `Access::Public` on both JSON probes. The owned mount has `Needs = Nil` and preserves the declared scope.

[Dispatch’s login page](../examples/dispatch/src/routes.rs) uses `page_with(self.clone(), handlers::login_page)` because the handler takes only `&Cx` and `AppRoutes`. Use `page_with_deps` for an additional checked input.

[Dispatch’s shipment handlers](../examples/dispatch/src/shipping/handlers.rs) share the `CreateInputs` tuple for form and JSON creation. The [tenant subtree](../examples/dispatch/src/shipping/routes.rs) uses `RouteNeeds<handlers::CreateInputs>` to check its browser routes. The JSON binding carries the same requirements into the root independently.

When a dependency is missing, the point of failure tells you where to fix it.

1. **At mount**, a fixed `TypedRouteTree` checks what the tree declares. In [scope.rs](../crates/cadre-route/src/scope.rs), `route_deps`, `page_deps`, `route_with_deps` and `page_with_deps` carry the dependency argument's `FromCx::Needs`. Tuples combine needs. Both `CheckedRouter::mount` and `mount_sub` require the enclosing list to cover the item's `TypedMountable::Needs`. Add missing keys to `type Needs = RouteNeeds<...>` in the child and each enclosing tree. Mounting never grows that list.
2. **At finalization**, rustc checks what the app provides. [AppBuilder](../crates/cadre/src/blueprint.rs) accumulates inputs from services, jobs (including group members), routines and HTTP extensions. `.bind_routes(...)` adds the inferred needs. `.routes::<R>()` and `.routes_typed_with(...)` add the root tree's declared needs. [Satisfies](../crates/cadre-core/src/env.rs) checks the combined list against registrations in any order. Diagnostics name the root or input owner and suggest a registration. The factory version accepts boot state instead of requiring `Default`.
3. **At runtime**, Cadre builds or looks up the values. At request time, `FromCx::from_cx` retrieves handles and services from the request context. Typed handlers need only the prelude. Import `cadre::FromCx` explicitly to implement a custom extractor or call `from_cx` directly. Rust does not infer dependencies from function bodies, captured state or policy metadata.

### How the builder checks large applications

The builder stores each provider category and the sequence of requirements in separate pages of up to 16 entries. A provider proof identifies an older page and a slot within it. If lookup reaches the empty tail, rustc reports the missing type and its owner without listing every provider. Each requirement entry holds one declaration’s tagged inputs. The proof follows the same page structure and visits older pages first, preserving declaration order for `describe --tree`. A concurrency group appends its pages to the existing job and requirement stores.

Paging reduces compiler recursion depth but lookup still scans pages and the compiler still has finite limits. Individual input tuples and route coverage continue to use short lists. The generated benchmark measures many registrations with small input lists, so its results do not predict the limit for a single deeply nested input or route declaration.

## Which registration satisfies a key?

[Request extractors](../crates/cadre/src/extractors.rs) and [InputNeeds](../crates/cadre/src/env.rs) map these declarations to the same four kinds of keys.

| Request argument | Other declared input | Registration on `cadre::app!()` |
| --- | --- | --- |
| `Service<S>` | `Service<S>` | `.service::<S>()` or `.provide(value_of_type_s)` |
| `Db<D>` (`Db` defaults to `PrimaryDb`) | `Db<D>` | `.database::<D>(schema)` for that marker |
| `Auth<ManagedAuth<L>>` | `Delegated<ManagedAuth<L>>` in jobs | `.auth_managed::<L>()` for that loader |
| `Job<J>` | `Job<J>` in jobs and routines | `.job::<J>()` or add that job inside `.concurrency::<L>(...)` |

A `Service<S>` input resolves to the wrapper itself. It holds one clone of the registered `S`, supports dereferencing and yields the owned value through `.into_inner()`. For example, `SyncShipment` declares `type Inputs = (Service<CarrierClient>, Service<AuditSink>)` and receives `(carrier, audit): Self::Inputs`. Dispatch’s `RollupDayMetrics` also receives `Self::Inputs` for `(Service<AuditSink>, Db<AnalyticsDb>)`.

### Find a repeated service

If rustc reports E0283 at route finalization and lists multiple ways to satisfy the same service key, look for two providers of the type inside `Service<S>`. Search module `Registrations` tuples for `Service<S>`, check whether a module was installed twice, and inspect direct `.service::<S>()` and `.provide(value)` calls. Multiple consumers can share one provider. Remove the extra registration. To substitute a test value for an existing provider, use `.test().replace(value)`.

An unused service has no lookup for rustc to check. Startup still rejects a duplicate and reports the first and repeated providers. Count service registrations from one in installation order, including provided values and services inside module tuples. Skip databases, jobs and other registrations. Each position includes the full module path, the explicit domain label or `root` for an ungrouped call.

### Query and transact by database marker

In an HTTP request, all handles for the same database marker share a guard. This includes primary `Db` and `Db<PrimaryDb>`. Queries can overlap, but finish or drop them before starting a transaction. While a transaction is active, a fresh lookup, a query on another handle or a second transaction for that marker fails. Other markers remain available. A transaction on `Db<AnalyticsDb>` has type `Tx<'_, AnalyticsDb>` and commits independently of primary work. Cadre provides no cross-database atomicity.

Run model queries and SQL directly with `.exec(&mut db).await?`. Start a transaction with `db.begin().await?` or `db.begin_read().await?`, pass `&mut tx` to helpers and use `.exec(&mut tx).await?`. Use `tx.savepoint().await?` for nested work and `tx.commit().await?` or `tx.rollback().await?` to finish. Both handles implement Toasty’s `Executor` without dereferencing to raw handles.

For APIs that require an owned `toasty::Db`, untracked runtime, worker, script and test handles offer the explicit escape `db.raw()?`. This clones the pool handle. Request-scoped handles always return an error, even before `begin()`, because a retained clone could bypass a later guard. The guard cannot control unrelated pools owned by the application.

### Find definition traits

With `use cadre::prelude::*;`, type `impl define::` in an application source file and request completion after rust-analyzer finishes indexing. Expect `Service`, `Job`, `Routine`, `Config`, `Database`, `Module` and `Limit`. Use Go to Definition to inspect the existing trait, then Find Implementations to locate examples. For a narrower import, use `use cadre::define;`. When a trait method needs to be brought into scope, import the trait itself, for example `use cadre::define::Service as _;` for `boot` calls through a concrete service type.

Dispatch and Backroom use `define::` at implementation sites. Use `define::Job` and `define::Routine` for implementations and bounds. These traits also live under `cadre::jobs`. For associated constants such as `SyncShipment::NAME`, import `use cadre::define::Job as _;`. The root and prelude export `Job<J>` for producers and standalone module registrations, and `Routine<R>` for module registrations. Move service trait bounds and implementations to `define::Service` or its original path `cadre::service::Service`. The root and prelude export `Service<S>` as the dependency wrapper. `define::Config` reexports `cadre::config::ConfigSection`. The facade and prelude export `Config<C>` for typed startup inputs. Use `cadre::ResolvedConfig` for the fully loaded configuration, `AppConfig` for application settings and `ConfigDocument` for lazy resolution. Use `define::Database` for markers, `cadre::Db` for the typed handle and `cadre::toasty::Db` for raw Toasty access.

Use `cadre::Auth<B>` from the prelude in handler signatures and `RouteNeeds`. Alias the backend once, for example `type BackroomAuth = ManagedAuth<BackroomIdentity>`, then pass `Auth<BackroomAuth>` to helpers and call `auth.identity(cx)?` where a user is required. The plan records `Auth<ManagedAuth<L>>` as a type when you call `.auth_managed::<L>()`. Extraction happens on the request. The static API requires an explicit path such as `cadre::auth::Auth` in low-level integrations.

### Composing Dispatch

[Dispatch's root](../examples/dispatch/src/lib.rs), Backroom and Starter all begin with `cadre::app!()`, which returns a compact [AppPlan](../crates/cadre/src/blueprint/modules.rs). Call `.bind_routes(...)` or `.routes_typed_with(...)` directly. With `use cadre::prelude::*;`, Rust infers the proof for `.routes::<AppRoutes>()` and the member types for `.concurrency::<Mailer>(2, |group| …)`.

Each binding's type records the steps installed so far. The first two steps are `.database::<cadre::PrimaryDb>(primary)` and `.database::<AnalyticsDb>(analytics)`. Their markers are distinct keys. The plan carries the caller's actual `Schema` values at runtime, so tests can substitute schemas without changing the type. The proof checks marker registration only. It cannot verify model ownership or database configuration.

Private Rust types implement the `define::Module` trait with a concrete `Registrations` type. Import the registration types with `use cadre::{Capped, Concurrency, High, Low, Normal};` or the prelude. Existing `cadre::blueprint::modules` imports remain compatible. In fluent calls, qualify priority values as `Priority::High`, `Priority::Normal` or `Priority::Low`. Dispatch installs the following fragments in order.

- `.module::<Billing>()` owns `Service<PaymentGateway>` and the Payments group.
- `.module::<Shipping>()` owns the fraud scorer used by both shipment creation handlers, the carrier client and shipment work.
- `.module::<Notifications>()` owns `Service<MailerService>` and the Mailer group.
- `.module::<Reporting>()` owns `RollupDayMetrics` and `DailyRollupTrigger`.
- `.module::<Audit>()` owns the audit sink and its retention routine.

Rust checks the shape of `Registrations` at the module declaration. Wrap services in `Service<S>` and use `High<J>`, `Normal<J>` or `Low<J>` inside `Concurrency`. Each tuple holds up to ten entries. For eleven registrations or group members, nest them as `((A, B, C, D, E, F, G, H, I, J), K)`. Nesting preserves order. Provider checks wait until route finalization.

Rustc may print `Enqueue<J>` for `Job<J>`. Both names refer to the same producer. If a bad module declaration also causes a `Replay` error, fix the first error on `type Registrations` and check again.

Each module labels its registrations in `describe --tree` through the same named domain on the ordinary builder. Labels impose no scheduling or visibility rules. Both databases, managed auth, the HTTP extension and routes belong to the root. The error type is set between auth and the extension.

After Shipping the inferred type is `AppPlan<(Db<PrimaryDb>, Db<AnalyticsDb>, Billing, Shipping)>`. A module contributes only its type. Even an empty enum works without a constructor or `Default`. The plan stores actual schemas and provided values alongside zero-sized markers. After ten steps it nests the completed tuple as the next tuple's first element.

At route finalization the plan replays the steps in order through the ordinary builder. The same registrations supply both the runtime graph and the paged dependency proof. No separate list of module requirements is needed. A later `.provide(value)` can satisfy an earlier input. A direct `.service::<Client>()` contributes a zero-sized `Service<Client>` step and can precede or follow a module that uses it. Use `.job::<J>()` and `.routine::<R>()` directly before or after a module. Only the immediately preceding job accepts `.max_concurrent(n)`, once. Any intervening registration, including an empty module, closes that opportunity. Direct groups can appear between modules. For example, a group with two jobs contributes `InlineGroup<Mailer, (Job<NotifyRefund>, Job<SendWelcomeEmail>)>` to the plan. The closure records priorities and caps alongside the job types. Cap a member inside the closure immediately after its registration. The group closes any pending standalone cap and keeps its members in declaration order.

Legacy catalogs use `.work::<C>(setting)`. The advanced `.domain(...)` and `.housekeeping(...)` calls continue on the ordinary builder. Use `.routes_unchecked_with(...)` for raw route trees. For low-level compatibility and benchmark controls, `cadre::app!().into_builder()` returns the original `AppBuilder`. Compact intermediate types still require the full proof at finalization and remain subject to compiler limits.

The route finalizers `.bind_routes(...)`, `.routes::<R>()`, `.routes_typed_with(...)` and `.routes_unchecked_with(...)` return a finished `App`. Both `AppPlan` and `AppBuilder` require `.database::<PrimaryDb>(schema)` before any of these calls, even for an empty root. You can register primary after its consumers. A named database cannot satisfy this requirement. If no input declares primary, the diagnostic names `App`. The implicit check adds no edge to `describe --tree` and opens no database. For test-specific registrations, compose a test plan and finalize it before calling `.test()`.

For custom authentication or dynamic wiring, explicitly import `cadre::advanced::UncheckedAppBuilder`. Use `UncheckedAppBuilder::new().database::<PrimaryDb>(schema).auth(AuthSpec::custom(make_backend)).routes_with(make_routes).finish()` to produce an `App`. This path relies on runtime validation. For delegated jobs, configure `.delegated()` or `.delegated_with(...)` on the auth specification.

[Shipping](../examples/dispatch/src/shipping.rs) registers `Service<FraudScorer>`, `Service<CarrierClient>`, the whole Carrier group, `Job<CancelShipment>` and `Routine<TrackingSweep>`. The group shares four slots between `High<CreateShippingLabel>` and `Capped<Low<SyncShipment>, 2>`. Standalone jobs default to one slot. Use `Capped<Job<J>, N>` to override one standalone job, with zero pausing it.

Shipping exposes the payloads `CreateShippingLabel`, `CancelShipment` and `SyncShipment` through both `dispatch` and `dispatch::jobs`. Handlers can enqueue labels with `Job<CreateShippingLabel>`. The [carrier adapter](../examples/dispatch/src/shipping/carrier.rs) and [worker definitions](../examples/dispatch/src/shipping/jobs.rs) live in private Rust modules. The client type is declared `pub` because it appears in a public job’s associated `Inputs` type. Its methods are scoped to Shipping with `pub(super)`, so Billing cannot call them even through that associated type. Run `cargo test --offline -p dispatch --doc` to check both producer access and these restrictions.

[Audit](../examples/dispatch/src/audit.rs) registers only `AuditSink` and `PruneAuditTrail`. Either installation order works. A smaller app can use `.provide(sink)` in place of Audit if it does not need pruning. Without a sink, `SyncShipment` lacks a shared service. Without that job, `TrackingSweep` lacks its enqueue target. These checks apply to the complete builder even when a worker will run only the sweep.

Read the compiler headline for the owner and missing type. For a missing service, add `Service<AuditSink>` to a module's `Registrations` or use `.service::<AuditSink>()` or `.provide(sink)` on the builder. For a missing enqueue target, `Job<SyncShipment>` or `.job::<SyncShipment>()` registers a standalone job. To preserve Dispatch's scheduling, restore `Capped<Low<SyncShipment>, 2>` in Carrier or the equivalent fluent group member inside `.concurrency::<Carrier>(...)`. Choose one registration per provider.

The concrete `Registrations` type lets rustc compute which providers and needs a module adds to the builder. An opaque return such as `impl define::Module` hides that associated type unless the signature exposes it. Downstream code then lacks the information to apply the tuple and prove the final route requirements.

Group membership and priority come from the typed declaration. TOML can change the shared maximum (`[limits.budget]` with `max`) and override even an explicit member cap (`[jobs.policy.trace]` with `concurrency`). These settings leave membership and dependency proofs unchanged. Duplicate unused jobs still fail runtime validation as they do inline.

### Reading the dependency tree

Both tree formats use short module names such as `Shipping` when unique. If `shipping::Module` and `billing::Module` would both display as `Module`, their headings, JSON domains and dependency references use full Rust paths. Explicit `.domain(...)` labels stay as written.

Run `cargo run --offline -p dispatch -- describe --tree`. Under Shipping, `SyncShipment` needs the service `Audit::AuditSink`. The routine `TrackingSweep` enqueues `SyncShipment`. An enqueue edge identifies a producer, so following it does not imply booting the job's dependencies. Root routes target `Billing::PaymentGateway` and `Shipping::FraudScorer`. Billing's webhook job and Reporting's rollup also depend on `Audit::AuditSink`. Look under Notifications for Mailer. The plan applies configuration overrides before displaying job caps and shared limit maxima.

`describe --tree --json` emits registration-ordered `nodes` and declaration-ordered `edges` with full Rust type names. These names are display labels and may change between builds. An ambiguous owner or target has a null domain. A provided value satisfies a service edge without adding the service's boot inputs. Plain `describe`, `describe --json` and `Runtime::describe()` retain the flat inventory.

Edges come from the same tagged needs checked at finalization. Typed routes describe the root tree as a whole, including when a factory requires a runtime service. The graph cannot see arbitrary lookups inside factories or handlers. Raw routes, legacy catalogs and other registrations without checked inputs are marked opaque. With `AppBuilder::routes_unchecked_with`, checked non-route inputs still appear. Both tree formats validate the plan without loading secrets, opening databases or booting services.

### Review model ownership

Run `cargo run --offline -p dispatch -- describe --models --json` or omit `--json` for text. This uses the same validated, secret-free plan as plain `describe`. Only this view calls the declared `Schema::models()` factories for inspection. Keep those factories free of side effects. Cadre opens no databases, runs no migrations, boots no services and makes no registration changes. The legacy direct `Runtime` runner supports flat text and JSON only. Use the application runner for either `--models` or `--tree`.

Each row in `models` gives the Toasty `name`, `table` and sorted database `owners`. Explicit schemas include roots from dependencies. Embedded types and framework models automatically added at startup are outside this report. Cadre matches Toasty identities across sets, so two models using the same table stay separate. Toasty 0.11.0 provides a model name without a Rust module path. Rows with identical labels and ownership can look alike even when they represent distinct types.

The `package` is the Cargo package containing the `app!()` invocation. A true `candidate` means the root appears in Toasty's linked inventory for that package, including transitively reached roots. Toasty normalizes hyphens to underscores, so package names can collide. Features and linking also affect which models appear. This is no completeness guarantee. Without a caller package (for example, `cadre::advanced::UncheckedAppBuilder::new()`), `discovery` is `unavailable` and `candidate` is null. Explicit memberships remain visible.

An `unassigned` advisory means a candidate has no declared owner. A `multiple_owners` advisory means the same root appears in more than one schema, which may be intentional. Both return success. Review the schema factories to decide where each model belongs. Cadre never infers a database.

### Webhook routes

[Dispatch’s payment handler](../examples/dispatch/src/handlers.rs) takes `Db` and `Job<ProcessPaymentWebhook>`. The [root](../examples/dispatch/src/lib.rs) adds `.webhook_from(PaymentGateway::webhook_verifier)`, which requires `Service<PaymentGateway>` alongside both handler inputs. The explicit form `.webhook_from::<PaymentGateway>(...)` works too. Mounting the final binding includes the service even though the handler never extracts it. Finalization checks the registration via Billing’s `Service<PaymentGateway>`, `.service::<PaymentGateway>()` or `.provide(gateway)`. Passing a verifier directly with `.webhook(verifier)` adds no key.

[HTTP startup](../crates/cadre/src/app.rs) still checks the resolver’s service on raw routes and rejects routes configured with both verifier forms. At request time, the handler must call [`verify_webhook_body`](../crates/cadre-http/src/webhook.rs) with the current time to resolve the verifier and authenticate the raw payload.

### Full application startup

- **Services and providers.** [ServiceGraph and ServiceResolver](../crates/cadre/src/service.rs) validate declarations for duplicates, missing dependencies and cycles, then resolve and cache values. A service adds its own `define::Service::Inputs` and runs `boot`. A provided value supplies the exact type with no boot inputs. Registering both for one type is a duplicate. [TestLoader::replace](../crates/cadre/src/runtime.rs) applies a runtime override after finalization. It can skip the replaced service's construction and sections used only by it, but cannot satisfy a missing builder key.
- **Configuration and HTTP extensions.** `Config<C>`, `Option<Config<C>>`, `AppClock` and `()` add no keys. Both config inputs record `C::PATH` and resolve to their declared types. [Configuration loading](../crates/cadre/src/config.rs) returns `None` only for an absent optional section. Malformed values and unresolved secrets fail at their configuration paths. Service, database and job dependencies remain required. The runtime supplies the clock. [AppBuilder::extend and validate_inputs](../crates/cadre/src/blueprint.rs) record and check extension dependencies. HTTP startup resolves `ServiceInputs` and calls `HttpExtension::install`. For example, [DispatchHttp](../examples/dispatch/src/extensions.rs) needs a registered `AuditSink` and the runtime clock.
- **Databases.** Explicit inputs require their marker even for primary. Full startup uses the primary database (`main`) even without a `Db` input. Managed auth and the outbox use it implicitly. [app.rs](../crates/cadre/src/app.rs) checks declarations and configuration, opens databases and adds framework models to primary. [database.rs](../crates/cadre/src/database.rs) handles targets and migration policy. A [typed handle](../crates/cadre-data/src/database.rs) identifies the database. Its marker does not prove a Toasty model belongs to the selected schema. Check the model set and exercise queries against the intended database.
- **Managed auth.** [Auth setup](../crates/cadre/src/blueprint.rs) rejects duplicate auth declarations and wires HTTP and delegated backends. At request time `Auth` checks backend availability. Guests can extract it. Identity, access policies and authorization still require runtime checks.

### Background work

[JobInputs](../crates/cadre-jobs/src/job.rs) describe worker needs and resolve values at delivery before `define::Job::run`. [RoutineInputs](../crates/cadre-jobs/src/routine.rs) resolve for `define::Routine::boot` before ticks. Both support shared services, database inputs, typed producers, unit and tuples. Only jobs support delegated auth. Backend registration cannot guarantee a valid actor or permission at execution.

A job declaring `Delegated<B>` receives that same type. For example, Dispatch’s `IssueRefund` declares `type Inputs = (Service<PaymentGateway>, Delegated<DispatchAuth>)` and takes `(payments, auth): Self::Inputs`. The worker constructs the capability for the delivery. HTTP handlers and routines cannot request it. Generic code and inputs that resolve to different types still use the associated `Values` projection.

For a checked `Job<IssueRefund>` in a handler, job or routine, use `refunds.delegated(actor).enqueue(tx, payload).await?` or `refunds.delegated(actor).enqueue_with(tx, payload, opts).await?`. The returned `cadre::jobs::DelegatedJob<IssueRefund>` binds the actor and overrides any actor in `opts`. Discarding it leaves the original handle unchanged. Supplying an actor through options alone cannot satisfy this check.

Generic helpers that enqueue directly can require `J: cadre::jobs::PlainJob`. Cadre infers this bound for `()`, `Service<S>`, `Shared<S>`, `Db<D>`, `Job<T>` and tuples composed of these inputs at any nesting depth. A producer for a delegated target does not make the enclosing job delegated. The target still requires its own actor when called. Helpers that always call `.delegated(actor)` need only `J: define::Job`.

This check proves that the typed caller supplied an actor ID when the input tree requires one. It cannot verify the ID's source, current membership or permission. Low-level `RequestJobProducer`, `JobProducer` and registry calls remain dynamic, including in scripts. Workers still enforce authority at execution.

The four `JobSchedules` factories and `CronSchedule::new` require `PlainJob`. For scheduled work with even a nested `Delegated<B>`, use `CronSchedule::new_with_options` and return `(job, JobEnqueueOptions::default().delegated(actor))` on each tick. Dynamic schedules and raw enqueue calls reject service authority before inserting an outbox row. Workers dead-letter legacy service rows for these jobs before calling `run`.

Both `authorize_action` and `authorize_action_in` require `DelegatedAction<B, R>` for the exact backend and resource, as does [the direct helper](../crates/cadre-auth/src/delegated.rs). The marker extends `Action<B, R>` and requires matching tenant ID types. It permits a runtime check. Only an allow decision after reloading the actor and any tenant membership grants access.

[App::background](../crates/cadre/src/blueprint.rs) plans selected work at startup. A narrow worker (`--only`) still comes from the fully checked builder. It checks selectors and work settings, collects selected job and routine needs, checks delegated backend compatibility and follows transitive service dependencies. It opens primary plus needed databases and resolves requested services without booting the HTTP tree. Success here does not validate unrelated service configuration.

Declare [`Job<J>`](../crates/cadre-jobs/src/enqueue.rs) alone or in a tuple such as `(Service<Client>, Job<J>)`. The value is a `Job<J>` handle. At finalization a missing target names the producing job or routine and the missing job. Registering the target also checks its own inputs. Selecting only the producer at runtime does not load services used solely by the target.

Dispatch’s [TrackingSweep](../examples/dispatch/src/shipping/jobs.rs) and [DailyRollupTrigger](../examples/dispatch/src/jobs.rs) store producers for `SyncShipment` and `RollupDayMetrics` at boot. Calling `enqueue` inside `Tick::atomic` ties the outbox writes to the durable tick and cursor. In a job, follow-ups inherit the originating request ID. Authority defaults to service even for a delegated caller. Use `delegated(actor)` for explicit delegation and `enqueue_with` for enqueue options. Both methods that enqueue require a primary transaction.

Typed producers in jobs and routines retain the existing worker polling behavior. Enqueuing a follow-up does not guarantee an immediate worker wakeup. HTTP producers retain their local admission wakeups where configured. Scripts can explicitly import `cadre::JobProducer` outside the prelude.

Both contexts expose `db()` without an explicit primary input. In [Dispatch jobs](../examples/dispatch/src/jobs.rs), `RollupDayMetrics` reads primary through `JobCx::db()` and declares `Db<AnalyticsDb>` for its writes.

## Where the typed checks stop

- **Raw mounting.** [Dispatch's TenantsRoutes](../examples/dispatch/src/shipping/routes.rs) checks its own children with a fresh `CheckedRouter`. A handwritten `TypedMountable` is responsible for that internal check. `mount_public`, `into_inner()` and raw `RouterBuilderExt::mount` bypass coverage. `AppBuilder::routes_unchecked_with` checks primary registration and accumulated application inputs, skipping route requirements even for a typed tree. `UncheckedAppBuilder` and runtime builders lack that typestate proof.
- **Direct lookups.** `Boot::service`, [RuntimeScope](../crates/cadre/src/runtime.rs) and explicit [CxUntypedExt](../crates/cadre/src/cx_ext.rs) lookups such as `cx.service::<S>()`, `cx.db_for::<D>()`, `cx.identity::<L>()` and `cx.jobs()` can fail when called. The resulting raw `JobProducer` adds no `Job<J>` requirement. Custom extractors and inputs are checked only as declared.
- **Low-level producers.** To migrate `cx.enqueue_in(tx, job, options)` in a job, add `Job<J>` to its inputs and call `jobs.enqueue_with(tx, job, options)` for a plain job or `jobs.delegated(actor).enqueue_with(tx, job, options)` for a delegated job. In a routine, replace `cx.jobs().enqueue_in(...)` with the handle stored at boot. For unchecked access, explicitly import `cadre::JobCxUntypedExt` or `cadre::RoutineCxUntypedExt` outside the prelude. These calls and direct registry access add no builder keys. The registry checks name, version and Rust type at enqueue. [Jobs<C>](../crates/cadre-jobs/src/catalog.rs) checks catalog membership at compile time and validates the registry when obtaining the handle.

## Measure builder checks

Run these optional developer tools from the repository root with Python 3.10+ on Unix, the local Rust 1.100.1 toolchain and a populated offline Cargo cache. Neither runs during normal builds or tests.

```sh
python3 -B examples/measure_modules.py --sizes 20 --repeats 2 --json
python3 -B examples/measure_modules.py --sizes 20 100 300 --repeats 3 --timeout 300 --json
```

The second command uses the default sizes, repeats and seconds per Cargo command. The tool creates a temporary downstream workspace under ignored `target/measure-modules`, copies the repository lockfile for offline resolution and computes the Cadre path from the checkout. It removes the workspace on exit and keeps a dedicated build directory for reuse. Run one benchmark at a time on an otherwise idle machine.

The domain library defines distinct services. Each service in the second half takes a different first-half provider via `Service<S>`. Four clients register the same services in order and finalize with typed routes. The flat, grouped and named controls start with `cadre::app!().into_builder()`. The flat control uses direct calls. The grouped control invokes declarative macros that wrap those calls in `.domain("Group…", |app| …)`. Named mode calls `.module::<domains::Group0>()`, then `.module::<domains::Group10>()` and so on. Plan mode imports the prelude, starts with `cadre::app!()` and installs the same named modules. All three grouped modes use ten services per group with a shorter final group when needed. The synthetic clients exercise shared services only. They do not measure Dispatch's databases or mixed job groups. The compiler uses its normal recursion limit and diagnostics.

Every client registers the same empty SQLite schema once as `PrimaryDb` before registering services. The benchmark only compiles the clients, so no database starts.

For each size the tool warms the domain library and its dependencies. Each repeat cleans only the client package. JSON includes individual wall seconds and medians for three offline `cargo check` samples, including Cargo startup.

- `fresh` builds the client against the warm library.
- `incremental` adds a provided `u32` to the client before finalization.
- `domain_edit` starts after restoring and checking the original client. It adds a `Debug` derive to `S0` in the domain library and measures the library and downstream client together. The client source stays untouched.

Cargo must report a rebuilt client for every sample and a rebuilt domain library only for the domain edit. The tool restores and rechecks the original library before the next repeat or diagnostic probe. Warmup, cleaning, source generation, reset checks and diagnostic probes are outside the samples. These timings exclude cold dependency builds, linking and runtime work.

Each mode also omits only `S0` from the original registrations. At size 20 expect a single E0277 naming provider `S0` and owner `S10`. JSON records the first error message, primary location, codes and total rendered error lines and UTF-8 bytes. If rustc emits no error record the size covers Cargo stderr. A timeout, overflow, other compile failure, unexpected diagnostic or diagnostic exceeding 32 lines or 1,900 bytes marks the size failed. Inspect each mode even when another fails. The tool continues through the sizes and exits nonzero for failures.

### Probe IDE navigation

Open the repository root with rust-analyzer 1.100.1, enable test code and wait for indexing. Record each destination, any manual steps and the hover text. Compiler checks alone cannot establish navigation quality.

1. In [app_with_schemas](../examples/dispatch/src/lib.rs), use Go to Definition on `Shipping` in `.module::<Shipping>()`. In [Shipping::Registrations](../examples/dispatch/src/shipping.rs), follow `SyncShipment` in `Capped<Low<SyncShipment>, 2>` and `TrackingSweep` in `Routine<TrackingSweep>` to [shipping/jobs.rs](../examples/dispatch/src/shipping/jobs.rs). Compare with navigation from `Job<SyncShipment>` in the routine's inputs.
2. Follow `FraudScorer` to [services.rs](../examples/dispatch/src/services.rs) and `CarrierClient` to [shipping/carrier.rs](../examples/dispatch/src/shipping/carrier.rs). Repeat from `.module::<Audit>()` through [Audit::Registrations](../examples/dispatch/src/audit.rs) to `AuditSink`. Locate all three `impl define::Service` blocks.
3. In [inline_shipping](../examples/dispatch/tests/support/composition.rs), repeat the Shipping lookups from the inline `.domain("Shipping", …)` closure. For `CarrierClient`, `CreateShippingLabel`, `SyncShipment`, `CancelShipment` and `TrackingSweep`, compare definition, references, rename preview, completion and implementation in both declarations.
4. Request completion after `cadre::app!().`. Follow `Billing` and `Notifications` from their `.module` calls to the private declarations, services and group members. Check completion for `bind_routes` and, with the prelude imported, `routes` and `concurrency`.
5. Hover each of the three `let app` bindings in `app_with_schemas`. Expect `AppPlan<(Db<PrimaryDb>, Db<AnalyticsDb>, Billing)>` first. The next binding should append only `Shipping`. The third should append `Notifications`, `Reporting` and `Audit` as bare types in order. Record truncation, missing information or leaked job names and proof types such as `Env` or `Page`.
6. Compare the before- and after-Shipping hovers with `inline_shipping`. For inlay hints, record default `textDocument/inlayHint` labels containing `AppPlan`, `AppBuilder` or `JobGroup` separately in each function and in the module declarations. Production and the inline control both use `.bind_routes(...)` with the same typed bindings. The control registers the services and work independently on the fluent builder. Run `cargo test --offline -p dispatch --lib composition::` for the flat and tree JSON comparison and the reverse-order plan with a route factory. Run `cargo test --offline -p dispatch --test jobs_and_cli describe_tree` to verify ownership, cross-domain targets and policy overrides.

### Historical D11 observations and earlier control

For the earlier comparison on `c8380a4`, the director's rust-analyzer 1.100.1 protocol probe with test cfg enabled found all five operations worked for all five symbols in both declarations. Both used `routes`, and both post-Shipping `app` hovers measured 1,575 characters.

#### Historical D11 decision on `3f80ff7`

Keep experimental named modules in Dispatch for domain composition and existing fluent calls for small apps. Registrations remain the single source of truth. Rust checks dependencies at compile time when the app is finalized. Defer public stabilization until builder hovers and inlay hints are easier to read.

Manual tests confirmed Go to Definition, references, rename preview and completion. The named syntax was readable, but the builder hover was still too large. Screenshots also showed repeated inline type hints throughout the chains.

The external rust-analyzer 1.100.1 protocol probe with test cfg enabled measured the following on `3f80ff7`. Only the inline control switched to `routes_typed_with`, so the shorter post-Shipping `app` hover came from the finalizer. The hint counts cover only default `textDocument/inlayHint` labels containing `AppBuilder` or `JobGroup`. No editor changes are required.

| Scope | Hover characters | Inlay hints |
| --- | ---: | ---: |
| Dispatch `app_with_schemas` | 1,575 | 22 |
| Inline control `inline_shipping` | 1,152 | 30 |
| Named `Shipping` declaration | — | 0 |

### D8 decision on `ae9ea2b`

Keep module fragments private and defer a public module API until the proof scales and IDE navigation improves. On the host with Rust 1.100.1, the synthetic half-provider workload above gave these medians over three repeats at 20 services with warm dependencies.

| Registration | Fresh client | Edit | Missing provider |
| --- | ---: | ---: | --- |
| Flat | 178 ms | 180 ms | E0277, S10 missing S0 |
| Grouped | 173 ms | 180 ms | E0277, S10 missing S0 |

At 100 and 300 services both valid clients overflowed with E0275 in both modes, so there are no timings. In extra single-sample probes both modes passed at 83. At 84 the fresh client passed but the edit adding a `u32` provider overflowed. At 85 the fresh client overflowed. The rendered missing-key diagnostic from rustc JSON measured 1,896 bytes at 27 keys and 1,915 bytes at 28, exceeding the usual 1,900-byte benchmark target at 28. These observations apply to this workload and toolchain only.

With rust-analyzer 1.100.1, Go to Definition reached the fragment from the Shipping install call. It failed to reach `SyncShipment` from the macro body but succeeded from the typed input of `TrackingSweep`.

## Review possible omissions

```sh
cargo run --offline -p dispatch -- describe --tree --json | python3 -B examples/discover.py --app examples/dispatch
python3 -B examples/discover.py --app examples/dispatch --tree dispatch-tree.json --json
python3 -B -m unittest discover -s examples
```

For the file form, save the same tree JSON as `dispatch-tree.json` first. Repeat `--app` to include additional workspace packages relevant to that one inventory. Only implementation locations under their `src` directories are considered. Paths are workspace-relative and lines start at one. The unit tests use in-memory data without starting rust-analyzer.

The tool starts the local analyzer offline at the workspace root with build scripts, procedural macros, test cfg and checks on save disabled. It waits for indexing, locates framework traits using document symbols, requests implementations and reads type names from plaintext hovers. It compares full Rust paths and registration kinds for Service (including `provided`), Job, Routine, Limit, Database, HttpExtension and the loader in managed auth. Route trees are excluded because a nested tree may be mounted under another root.

Treat all matches and absences as hints. Review `possibly_absent` against the intended activation before editing anything. An inactive implementation can be deliberate. Duplicate implementation paths, generic declarations and unclear hovers stay `unresolved`. Features, cfg, tests, generated code, reexports and differences between the analyzer workspace and the described build can hide or misidentify candidates. A zero count cannot prove completeness. No code is activated or rewritten. Hints exit successfully. Invalid input, analyzer failures and timeouts (default 90 seconds, adjustable with `--timeout`) exit nonzero.
