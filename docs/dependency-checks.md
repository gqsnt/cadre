# Dependency checks

[Starter](../fixtures/starter/src/lib.rs), [Backroom](../fixtures/backroom/src/lib.rs) and [Dispatch](../fixtures/dispatch/src/lib.rs) use `.bind_routes(|r: AppRoutes| RouteSet::new(&r.root).mount(...))`. The set owns a clone of the root scope and takes each `TypedMountable` by value. Each mount appends its requirements in order, including those from typed children and modifiers such as `webhook_from`. No root `type Needs` is required. The builder checks every occurrence against registrations and reports missing keys under `AppRoutes`. In `describe --tree`, each distinct route dependency appears once in first-use order.

Cadre constructs the default root and invokes the closure only when opening the routes. The set replays the bindings in mount order, retaining their state and policies. Mounting `HealthRoutes` directly leaves the policy unspecified. Backroom and Dispatch use `.mount(r.health.clone().public())` to set `Guard::None` and `Access::Public` on both JSON probes. The owned mount has `Needs = Nil` and preserves the declared scope.

[Dispatch’s login page](../fixtures/dispatch/src/routes.rs) uses `page_with(self.clone(), handlers::login_page)` because the handler takes only `&Cx` and `AppRoutes`. Use `page_with_deps` for an additional checked input.

[Dispatch’s shipment handlers](../fixtures/dispatch/src/shipping/handlers.rs) share the `CreateInputs` tuple for form and JSON creation. The [tenant subtree](../fixtures/dispatch/src/shipping/routes.rs) uses `RouteNeeds<handlers::CreateInputs>` to check its browser routes. The JSON binding carries the same requirements into the root independently.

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
| `Service<S>` | `Service<S>` | `Service<S>` in `.register`, `.service::<S>()` or `.provide(value_of_type_s)` |
| `Db<D>` (`Db` defaults to `PrimaryDb`) | `Db<D>` | `.database::<D>(schema)` for that marker |
| `Auth<ManagedAuth<L>>` | `Delegated<ManagedAuth<L>>` in jobs | `.auth_managed::<L>()` for that loader |
| `Job<J>` | `Job<J>` in jobs and routines | `Job<J>`, `.job::<J>()` or membership in `Concurrency` or `.concurrency::<L>(...)` |

A `Service<S>` input resolves to the wrapper itself. It holds one clone of the registered `S`, supports dereferencing and yields the owned value through `.into_inner()`. For example, `SyncShipment` declares `type Inputs = (Service<CarrierClient>, Service<AuditSink>)` and receives `(carrier, audit): Self::Inputs`. Dispatch’s `RollupDayMetrics` also receives `Self::Inputs` for `(Service<AuditSink>, Db<AnalyticsDb>)`.

### Find a repeated service

If rustc reports E0283 at route finalization and lists multiple ways to satisfy the same service key, look for two providers of the type inside `Service<S>`. Search registration tuples and their aliases for `Service<S>`, and inspect direct `.service::<S>()` and `.provide(value)` calls. Multiple consumers can share one provider. Remove the extra registration. To substitute a test value for an existing provider, use `.test().replace(value)`.

An unused service has no lookup for rustc to check. Startup still rejects a duplicate and reports the first and repeated providers. Count service registrations from one in installation order, including provided values and services inside tuples. Skip databases, jobs and other registrations. Each position includes the explicit domain label or `root` by default.

### Query and transact by database marker

| Operation | Handle | Guarantee |
|---|---|---|
| Look up a model | `Db<D>` | No explicit transaction required |
| Run related model reads | `db.begin_read().await?` → `ReadTx<'_, D>` | Read-only access at the configured isolation level |
| Commit changes together | `db.begin().await?` → `Tx<'_, D>` | One commit or rollback for work using that transaction |

Pass the same `&mut tx` to each helper. Both transaction types support `.exec(&mut tx).await?`, `now_utc()`, `savepoint().await?`, `commit().await?` and `rollback().await?`. A savepoint retains its parent’s access mode.

**Migrating reads.** Change explicit `Tx<'_, D>` annotations on `begin_read()` results to `ReadTx<'_, D>`, or let Rust infer them. APIs such as `Job::enqueue` require a writable transaction. Toasty accepts a general executor, so `ReadTx` rejects model mutations at execution time, including mutations inside batches. It also rejects raw SQL, even a raw SELECT, and raw nested transactions. Use a typed model query, or use `Db` or `db.begin()` when raw SQL is required.

**Isolation.** PostgreSQL’s default READ COMMITTED isolation allows successive reads to see different commits. When a report must describe a single instant, prefer a single aggregate query or explicitly arrange a stable snapshot at the database level. A transaction writing Analytics cannot freeze the source data in Primary.

**Scope.** Cadre shares one guard per database marker within each HTTP request, job delivery attempt or routine instance. Routine boot inputs and `Tick::atomic` share that instance’s guard across serialized ticks. Each independent routine and each new job attempt gets its own guards. `Db` and `Db<PrimaryDb>` refer to the same marker.

Queries may overlap. Finish or drop them before starting a transaction. While it is live, another scoped handle for that marker cannot query or begin a transaction. HTTP lookups for the marker also fail. Other markers remain available and commit independently. Two separate commits can leave partial results, even if they never overlap.

**Migrating workers.** Scoped handles reject `db.raw()?` even before a transaction starts. Execute model queries or SQL on `&mut db` or `&mut tx` directly. Runtime and script handles, service dependencies resolved at application boot and independent pools remain outside the guard. If a service must participate in the caller’s transaction, give its method `&mut Tx<'_, D>`.

### Find definition traits

With `use cadre::prelude::*;`, type `impl define::` in an application source file and request completion after rust-analyzer finishes indexing. Expect `Service`, `Job`, `Routine`, `Config`, `Database` and `Limit`. Use Go to Definition to inspect the existing trait, then Find Implementations to locate examples. For a narrower import, use `use cadre::define;`. When a trait method needs to be brought into scope, import the trait itself, for example `use cadre::define::Service as _;` for `boot` calls through a concrete service type.

Dispatch and Backroom use `define::` at implementation sites. Use `define::Job` and `define::Routine` for implementations and bounds. These traits also live under `cadre::jobs`. For associated constants such as `SyncShipment::NAME`, import `use cadre::define::Job as _;`. The root and prelude export `Job<J>` for producers and standalone job registrations. `Routine<T>` is only a plan marker for `.routine::<T>(cadence)`. Move service trait bounds and implementations to `define::Service` or its original path `cadre::service::Service`. The root and prelude export `Service<S>` as the dependency wrapper. `define::Config` reexports `cadre::config::ConfigSection`. The facade and prelude export `Config<C>` for typed startup inputs. Use `cadre::ResolvedConfig` for the fully loaded configuration, `AppConfig` for application settings and `ConfigDocument` for lazy resolution. Use `define::Database` for markers, `cadre::Db` for the typed handle and `cadre::toasty::Db` for raw Toasty access.

Use `cadre::Auth<B>` from the prelude in handler signatures and `RouteNeeds`. Alias the backend once, for example `type BackroomAuth = ManagedAuth<BackroomIdentity>`, then pass `Auth<BackroomAuth>` to helpers and call `auth.identity(cx)?` where a user is required. The plan records `Auth<ManagedAuth<L>>` as a type when you call `.auth_managed::<L>()`. Extraction happens on the request. The static API requires an explicit path such as `cadre::auth::Auth` in low-level integrations.

### Composing Dispatch

[Dispatch's root](../fixtures/dispatch/src/lib.rs), Backroom and Starter all begin with `cadre::app!()`, which returns a compact [AppPlan](../crates/cadre/src/blueprint/modules.rs). Call `.bind_routes(...)` or `.routes_typed_with(...)` directly. With `use cadre::prelude::*;`, Rust infers the proof for `.routes::<AppRoutes>()` and the member types for `.concurrency::<Mailer>(2, |group| …)`.

Each binding's type records the steps installed so far. The first two steps are `.database::<cadre::PrimaryDb>(primary)` and `.database::<AnalyticsDb>(analytics)`. Their markers are distinct keys. The plan carries the caller's actual `Schema` values at runtime, so tests can substitute schemas without changing the type. The proof checks marker registration only. It cannot verify model ownership or database configuration.

After the databases, make one inline `.register::<(...)>()` call for capabilities. [Backroom](../fixtures/backroom/src/lib.rs) lists all of them directly. Dispatch uses one ordinary Rust type alias, [shipping::Registrations](../fixtures/dispatch/src/shipping.rs), to encapsulate the carrier adapter and its jobs. Keep schedules visible at the root before managed auth.

```rust
cadre::app!()
    .database::<cadre::PrimaryDb>(primary)
    .database::<AnalyticsDb>(analytics)
    .register::<(
        Service<PaymentGateway>,
        Concurrency<Payments, 2, (High<ProcessPaymentWebhook>, High<IssueRefund>, Normal<ChargeInvoice>)>,
        Service<FraudScorer>,
        shipping::Registrations,
        Service<MailerService>,
        Concurrency<Mailer, 2, (High<SendShipmentAlert>, Normal<SendInvoiceEmail>)>,
        Capped<Job<RollupDayMetrics>, 1>,
        Service<AuditSink>,
    )>()
    .routine::<shipping::TrackingSweep>(Cadence::every_minutes(5))
    .routine::<DailyRollupTrigger>(Cadence::daily_at(2, 0, "America/New_York"))
    .routine::<PruneAuditTrail>(Cadence::daily_at(3, 0, "Europe/Paris"))
    .auth_managed::<DispatchIdentity>()
```

Use `Service<S>`, `Job<J>`, `Capped<Job<J>, N>` and `Concurrency<L, N, Members>` from the prelude. Each registration or member tuple accepts ten entries. For eleven, nest `((A, B, C, D, E, F, G, H, I, J), K)`. Replay preserves order. Rust checks the tuple shape at `.register()` and checks providers at route finalization. Rustc may display `Job<J>` as `Enqueue<J>`.

Fluent calls work alongside tuples. Use `.service::<S>()`, `.provide(value)`, `.job::<J>()` or `.concurrency::<L>(n, |group| group.job::<J>(Priority::High))`. Standalone jobs default to one slot. Apply `.max_concurrent(n)` once immediately after a job, inside the closure for a member. Zero pauses it. Even an empty `.register::<()>()` closes the previous job’s cap. A later provider can satisfy an earlier input.

**Breaking migration.** Remove `define::Module` implementations and replace `.module()` calls with the tuple entries above. Move each routine out of the tuple and pass its former cadence explicitly to `.routine::<T>(cadence)` on `AppPlan` or `AppBuilder`. Pass it to low-level `RoutineRegistry::register` and `register_default` calls too. Keep `NAME`, `Inputs`, `LEASE` and `CURSOR` on `define::Routine`. A missing `Cadence` argument fails compilation. Finalization checks the inputs of every registered routine. Cadre cannot infer that an entire omitted routine was intended. There is no implementation discovery or automatic activation of application work.

[Dispatch’s inventory test](../fixtures/dispatch/tests/jobs_and_cli.rs) checks exclusive leases of 45 seconds and durable cursor policies for tracking (skip), rollup (catch up to three) and pruning (run latest). The two automatic hourly purges, `PurgeExpiredFlash` and `PurgeExpiredIdempotency`, keep exclusive leases, memory cursors and `housekeeping: true` in the flat inventory. The tree marks both automatic purges `[opaque]`. Application routines have `housekeeping: false`. Use `.housekeeping(Housekeeping::Disabled)` to opt out.

Legacy catalogs use `.work::<C>(setting)`. The advanced `.domain(...)` and `.housekeeping(...)` calls continue on the ordinary builder. Use `.routes_unchecked_with(...)` for raw route trees. For low-level compatibility and benchmark controls, `cadre::app!().into_builder()` returns the original `AppBuilder`. Compact intermediate types still require the full proof at finalization and remain subject to compiler limits.

The route finalizers `.bind_routes(...)`, `.routes::<R>()`, `.routes_typed_with(...)` and `.routes_unchecked_with(...)` return a finished `App`. Both `AppPlan` and `AppBuilder` require `.database::<PrimaryDb>(schema)` before any of these calls, even for an empty root. You can register primary after its consumers. A named database cannot satisfy this requirement. If no input declares primary, the diagnostic names `App`. The implicit check adds no edge to `describe --tree` and opens no database. For test-specific registrations, compose a test plan and finalize it before calling `.test()`.

For custom authentication or dynamic wiring, explicitly import `cadre::advanced::UncheckedAppBuilder`. Use `UncheckedAppBuilder::new().database::<PrimaryDb>(schema).auth(AuthSpec::custom(make_backend)).routes_with(make_routes).finish()` to produce an `App`. This path relies on runtime validation. For delegated jobs, configure `.delegated()` or `.delegated_with(...)` on the auth specification.

The shipping tuple contains `Service<CarrierClient>`, `Concurrency<Carrier, 4, (High<CreateShippingLabel>, Capped<Low<SyncShipment>, 2>)>` and `Job<CancelShipment>`. The root supplies `FraudScorer` and `AuditSink` separately.

Shipping exposes the payloads `CreateShippingLabel`, `CancelShipment` and `SyncShipment` through both `dispatch` and `dispatch::jobs`. Handlers can enqueue labels with `Job<CreateShippingLabel>`. The [carrier adapter](../fixtures/dispatch/src/shipping/carrier.rs) and [worker definitions](../fixtures/dispatch/src/shipping/jobs.rs) live in private Rust modules. The client type is declared `pub` because it appears in a public job’s associated `Inputs` type. Its methods are scoped to Shipping with `pub(super)`, so callers outside shipping cannot invoke them even through that associated type. Run `cargo test --offline -p dispatch --doc` to check both producer access and these restrictions.

Without `AuditSink`, `SyncShipment` lacks a service. Restore `Service<AuditSink>`, use `.service::<AuditSink>()` or supply `.provide(sink)`. Without `SyncShipment`, `TrackingSweep` lacks an enqueue target. Restore the capped low-priority member to preserve carrier scheduling. These checks cover the full app even for a worker running only the sweep.

Group membership and priority come from the typed declaration. TOML can change the shared maximum (`[limits.carrier]` with `max`) and override even an explicit member cap (`[jobs.policy."dispatch.sync_shipment"]` with `concurrency`). These settings leave membership and dependency proofs unchanged. Duplicate unused jobs still fail runtime validation as they do inline.

### Reading the dependency tree

Run `cargo run --offline -p dispatch -- describe --tree`. Dispatch and Backroom use the `root` domain. Tuples, aliases and Rust module paths create no domains. Only an explicit `.domain(...)` changes the label. Dispatch shows `needs service AuditSink` under `SyncShipment` and `enqueues SyncShipment` under `TrackingSweep`. An enqueue edge does not boot the target’s dependencies. Limits and caps include configuration overrides.

JSON uses `root` for these nodes’ `domain` and their edges’ `owner_domain` and `target_domain`. A `rust_type` string can include a private path such as `dispatch::shipping::carrier::CarrierClient`. Displaying it grants no import or method access.

`describe --tree --json` emits registration-ordered `nodes` and declaration-ordered `edges` with full Rust type names. These names are display labels and may change between builds. An ambiguous owner or target has a null domain. A provided value satisfies a service edge without adding the service's boot inputs. Plain `describe`, `describe --json` and `Runtime::describe()` retain the flat inventory.

Edges come from the same tagged needs checked at finalization. Typed routes describe the root tree as a whole, including when a factory requires a runtime service. The graph cannot see arbitrary lookups inside factories or handlers. Raw routes, legacy catalogs and other registrations without checked inputs are marked opaque. With `AppBuilder::routes_unchecked_with`, checked non-route inputs still appear. Both tree formats validate the plan without loading secrets, opening databases or booting services.

### Review model ownership

Run `cargo run --offline -p dispatch -- describe --models --json` or omit `--json` for text. This uses the same validated, secret-free plan as plain `describe`. Only this view calls the declared `Schema::models()` factories for inspection. Keep those factories free of side effects. Cadre opens no databases, runs no migrations, boots no services and makes no registration changes. The legacy direct `Runtime` runner supports flat text and JSON only. Use the application runner for either `--models` or `--tree`.

Each row in `models` gives the Toasty `name`, `table` and sorted database `owners`. Explicit schemas include roots from dependencies. Embedded types and framework models automatically added at startup are outside this report. Cadre matches Toasty identities across sets, so two models using the same table stay separate. Toasty 0.11.0 provides a model name without a Rust module path. Rows with identical labels and ownership can look alike even when they represent distinct types.

The `package` is the Cargo package containing the `app!()` invocation. A true `candidate` means the root appears in Toasty's linked inventory for that package, including transitively reached roots. Toasty normalizes hyphens to underscores, so package names can collide. Features and linking also affect which models appear. This is no completeness guarantee. Without a caller package (for example, `cadre::advanced::UncheckedAppBuilder::new()`), `discovery` is `unavailable` and `candidate` is null. Explicit memberships remain visible.

An `unassigned` advisory means a candidate has no declared owner. A `multiple_owners` advisory means the same root appears in more than one schema, which may be intentional. Both return success. Review the schema factories to decide where each model belongs. Cadre never infers a database.

### Webhook routes

[Dispatch’s payment handler](../fixtures/dispatch/src/handlers.rs) takes `Db` and `Job<ProcessPaymentWebhook>`. The [root](../fixtures/dispatch/src/lib.rs) adds `.webhook_from(PaymentGateway::webhook_verifier)`, which requires `Service<PaymentGateway>` alongside both handler inputs. The explicit form `.webhook_from::<PaymentGateway>(...)` works too. Mounting the final binding includes the service even though the handler never extracts it. Finalization checks the registration via the root tuple’s `Service<PaymentGateway>`, `.service::<PaymentGateway>()` or `.provide(gateway)`. Passing a verifier directly with `.webhook(verifier)` adds no key.

[HTTP startup](../crates/cadre/src/app.rs) still checks the resolver’s service on raw routes and rejects routes configured with both verifier forms. At request time, the handler must call [`verify_webhook_body`](../crates/cadre-http/src/webhook.rs) with the current time to resolve the verifier and authenticate the raw payload.

### Full application startup

- **Services and providers.** [ServiceGraph and ServiceResolver](../crates/cadre/src/service.rs) validate declarations for duplicates, missing dependencies and cycles, then resolve and cache values. A service adds its own `define::Service::Inputs` and runs `boot`. A provided value supplies the exact type with no boot inputs. Registering both for one type is a duplicate. [TestLoader::replace](../crates/cadre/src/runtime.rs) applies a runtime override after finalization. It can skip the replaced service's construction and sections used only by it, but cannot satisfy a missing builder key.
- **Configuration and HTTP extensions.** `Config<C>`, `Option<Config<C>>`, `AppClock` and `()` add no keys. Both config inputs record `C::PATH` and resolve to their declared types. [Configuration loading](../crates/cadre/src/config.rs) returns `None` only for an absent optional section. Malformed values and unresolved secrets fail at their configuration paths. Service, database and job dependencies remain required. The runtime supplies the clock. [AppBuilder::extend and validate_inputs](../crates/cadre/src/blueprint.rs) record and check extension dependencies. HTTP startup resolves `ServiceInputs` and calls `HttpExtension::install`. For example, [DispatchHttp](../fixtures/dispatch/src/extensions.rs) needs a registered `AuditSink` and the runtime clock.
- **Databases.** Explicit inputs require their marker even for primary. Full startup uses the primary database (`main`) even without a `Db` input. Managed auth and the outbox use it implicitly. [app.rs](../crates/cadre/src/app.rs) checks declarations and configuration, opens databases and adds framework models to primary. [database.rs](../crates/cadre/src/database.rs) handles targets and migration policy. A [typed handle](../crates/cadre-data/src/database.rs) identifies the database. Its marker does not prove a Toasty model belongs to the selected schema. Check the model set and exercise queries against the intended database.
- **Managed auth.** [Auth setup](../crates/cadre/src/blueprint.rs) rejects duplicate auth declarations and wires HTTP and delegated backends. At request time `Auth` checks backend availability. Guests can extract it. Identity, access policies and authorization still require runtime checks.

### Authorization proofs

Import `cadre::prelude::*`. Implement [Action](../crates/cadre-auth/src/rules.rs) with `type On` and `fn decide(self, cx: &Check<Self>) -> Decision`. The target selects the backend. The check exposes the live user on writes and the admitted user on reads.

| Intent | Declaration | Example |
| --- | --- | --- |
| Read a tenant collection | `Read<Within<B>>` | `auth.read(cx, Browse)?.tenant_id()` |
| Create before a record exists | `Write<Within<B>>` | `auth.write(cx, &mut tx, CreateShipment).await?` |
| Check a supplied record | `Write<Incident>` | `auth.write(cx, &mut tx, action.on(incident)).await?` |
| Require transactional lookup | `Write<DraftTarget, ByKey<ReleasePath>>` | `cx.execute(revise, auth, &mut db, path, edit).await?` |
| Look up a global record | `Write<Class, ByKey<SessionId>>` | `cx.execute(booking::reserve, auth, &mut db, session_id, &notices).await?` |
| Recheck in a worker | `Write<Invoice, AllowJobs>` | `auth.authorize_action_in(&mut tx, ApproveRefund, &invoice).await?` |
| Check an owner without a tenant | `Write<Global<StarterAuth, Account>>` | [Starter Kit](../examples/starter-kit/src/auth.rs) |

Implement `ScopedResource` once for a tenant record. Its backend and tenant must agree with the route. Implement `MemberOf` on the membership row so `tenant_for(user)` returns a tenant only for the matching user. Managed auth validates this relationship on lookup, recheck and key issuance. A scoped policy receives a checked member. A missing or mismatched membership cannot satisfy the policy. Global records implement `Resource` and return `None` from `tenant_id`. Global checks reject scoped rows and have no member. [Onsale](../examples/onsale/src/auth.rs) shares a tenant rule with its event rule through `cx.check_tenant(Manage)`.

#### Local check or command?

Look at the function that changes state. If it needs a specific authorization decision, give it a `Proof` of that action. The caller passes the proof with the input. The command gets the actor, target and transaction from the proof.

- **The handler has a key.** Use `cx.execute` to open a transaction, load, authorize, run and commit. [Gazette](../examples/gazette/src/handlers/desk.rs) passes a slug and a validated form to [approve](../examples/gazette/src/handlers/desk/commands.rs). The loader is shared by the story actions. Approval still requires `ReviewStory` and checks that the revision belongs to that story.
- **The handler owns the transaction.** Use `auth.write` to lend it to a command. [Onsale](../examples/onsale/src/api.rs) supplies the locked event to `ManageEvent`. The [partner reservation](../examples/onsale/src/sales.rs) gets the event and live payer from the same proof. A buyer uses a personal account and public inventory instead.
- **The check ends here.** Use `authorize_in_tx` for local checks on a supplied record. It releases the transaction borrow immediately. A check can guard access to a receipt, establish the caller's role, or precede a different permission. It cannot provide the owned proof a command requires.

Rust warns when a statement drops the result of `auth.write(...).await?` or `auth.read(...)?`. Both return the same `Proof` type. An intentional read gate can use `let _ = auth.read(cx, Inspect)?;`. Keep the `?` so a refusal still propagates. The warning catches accidental discards. Explicit drops remain possible.

#### Passing authority to a command

[Forge](../examples/forge/src/auth.rs) uses one `Load<A>` implementation for commands on the same release aggregate. Its loader locks the project and finds the requested release. The command accepts `Proof<'_, '_, EditDraft>`. With `cx.execute`, Rust infers the action from that proof before checking the auth handle, database, key and payload. Cadre opens the transaction, loads the target, rechecks live authority and commits only on success.

For existing handlers, move the call to `cx` and pass the command first. The `Execute` trait is in `cadre::prelude::*`. Handlers pass `auth` by value because `Auth<B>` is `Copy`. A helper with a borrowed handle can pass `*auth`.

```rust
cx.execute(revise, auth, &mut db, path, edit).await?;
```

If the handler already owns a transaction, use `auth.write` with the explicit action and its key. The caller owns commit and rollback. In [Forge's review handler](../examples/forge/src/handlers.rs), the loader must lock and fetch the draft inside that transaction. Passing a borrowed draft to `authorize_in_tx` would skip the lookup, so the compiler rejects it.

```rust
let proof = auth.write(cx, &mut tx, CastReview.on(path)).await?;
```

Use `ByKey<Key>` when the command must run its own lookup. Rust checks the loader at the action declaration even before the first handler uses it. To migrate, move the key type from `Load::Input` to `ByKey<Key>`, remove the associated type and use the key type in the loader signature. Import `ByKey` from the Cadre prelude.

```rust
type Class = Global<AtelierAuth, TaughtSession>;
type ClassWrite = Write<Class, ByKey<SessionId>>;

impl<A: Action<On = ClassWrite>> Load<A> for TaughtSession {
    async fn load(tx: &mut Tx<'_>, _: &User, _: A, id: SessionId) -> Result<Self> {
        crate::catalog::taught_session(tx, id)
            .await?
            .ok_or_else(|| topcoat::router::error::not_found().into())
    }
}
```

Use distinct ID types from the route through the model. [Forge](../examples/forge/src/lib.rs) uses `type ReleasePath = (OrgId, ProjectId, ReleaseId)`. [Onsale](../examples/onsale/src/models.rs) uses `cadre::id_types!` for event, ticket and transfer IDs. Its refund key is `(EventId, TicketId)`. Reversing the arguments fails at compile time. Another ticket ID still has the right type, so the loader checks the relationship in the database. The ID parser accepts canonical positive decimal values. Keep raw integers at boundaries such as SQL parameters.

A keyed write preserves the target's backend and scope. The loader receives the transaction and admitted user before the live authorization check. Keep it to lookup, relationship checks and locks. Perform mutations in the command after authorization.

- [Atelier](../examples/atelier/src/auth.rs) shares one loader between booking, cancellation and attendance. Booking and joining the queue share `BookSeat`. [The commands](../examples/atelier/src/booking.rs) enforce capacity and order.
- [Onsale](../examples/onsale/src/forms.rs) locks the ticket first and checks that it belongs to the event. The manager policy runs on the pair. Even a manager of both events cannot refund the ticket through the other event.
- [Starter Kit](../examples/starter-kit/src/handlers/account.rs) already has the session row in its transaction. Its revoke command consumes the supplied target and live account and checks the current browser session separately.

A write proof owns the checked target and actor. Calling `into_parts()` consumes it and returns the exclusive transaction borrow, the target (or tenant ID) and the actor. A read proof borrows its inputs and cannot yield a writer. The database defaults to `PrimaryDb`. A keyed action selects one database. For a secondary database, use `ByKey<Key, D>` and implement `Load<A>` with `&mut Tx<'_, D>`. The command's `Proof<'_, '_, A>` infers `D`. For a supplied target on a secondary database, specify `Proof<'_, '_, A, D>` explicitly. Both require a backend implementing `AuthRecheck<Tx<'_, D>>`. Managed auth supports this check on `PrimaryDb` only. Cadre checks that the transaction belongs to this request and database. Each database commits independently.

Rust checks action, database, target type, lifetime and at-most-once consumption. A supplied row may be stale. The application still owns lookup correctness, resource privacy, conditional updates, transaction isolation and which SQL runs after unpacking a proof. Forge keeps its revision comparison and uniqueness constraint. A proof cannot validate a message body or make an external service transactionally atomic.

#### Selecting one operation

[Beacon](../examples/beacon/src/incidents.rs) leaves seven internal events in an ordinary enum. For fieldless write variants that lead to distinct side effects, declare the enum with `cadre::action_cases!` and import `cadre::{case, match_case}`.

```rust
match_case! { grant as checked;
    CustomerUpdate::Publish => publish_update(checked, u, jobs).await,
    CustomerUpdate::Resolve => resolve(checked, u, jobs, reports).await,
}
```

A command accepting `case!(CustomerUpdate::Publish)` cannot take a Resolve proof or the unsplit grant. The match checks the operation on the grant. Adding a variant requires an arm. Use `case!(CustomerUpdate::Publish, D)` for a named database. The macro supports up to 256 fieldless variants and leaves the policy and payload in ordinary Rust.

#### Replay and workers

Use `proof.idempotent(key, &binding, async move |grant| { ... })` when retries require the same policy. Cadre scopes the key by method and route and lends the proof to the savepoint callback on a miss. Bind the relevant actor, tenant, target and payload explicitly. An error rolls back the callback and its receipt. [Dispatch](../examples/dispatch-next/src/handlers.rs) needs two policies. A borrowed `RefundAccess` check gates every attempt. Only a miss in `idempotent_scoped` requires a paid invoice and consumes an `ApproveRefund` proof. The command checks the remaining balance and enqueues once.

Use `AllowJobs` with a supplied record. A worker reloads its own row. A borrowed check or a delegated job cannot use a `ByKey` action. To share the underlying rule, call it from separate actions with the appropriate inputs.

[Gazette](../examples/gazette/src/editorial.rs) treats a schedule as a durable decision. An immediate publication requires a live editor proof. A routine instead verifies the pending schedule, approved revision and recorded decision. The scheduling editor remains the actor and `PublishedBySchedule` identifies the routine.

`AllowJobs` makes a record write eligible for delegated rechecks. `cx.is_session()` identifies a browser session. `cx.is_bearer()` identifies an incoming bearer, even when a delegated grant has identical scopes. `cx.is_delegated_user()` identifies delegation without a scope restriction. `cx.allows(predicate)` applies the predicate to a bearer or restricted delegation. Check role or ownership separately. Managed jobs follow the actor ID. They reload active user and membership independently of the original bearer. If revoking a key must cancel pending work, the application needs to persist and recheck that relationship.

#### Migrating older code

Replace the old associated backend, resource and kind on application actions with `type On`. Replace a separate `impl DelegatedAction` with `AllowJobs` only for writes workers actually need. Use `auth.read` for queries and `auth.write` for commands. Keep `authorize_in_tx` and `authorize_tenant_in_tx` for local checks that release the transaction immediately, including multi-step handlers and [proof-bound SQL](../crates/cadre-data/src/sql.rs). These borrowed checks cannot satisfy a consuming command. The low-level contracts live under `cadre::auth::{Action, TenantAction, Proof, TenantProof}`. The [Commons helper](../examples/commons/src/auth.rs) checks the policy once on success. On refusal the app can explain its membership rule. Joining twice is a state conflict handled by the command. [Borrow](../examples/borrow/src/domain.rs) passes a desk proof to checkout, return and reservation resolution. The permission covers the desk, so checkout still scopes the reservation query to that desk and compares the serial assignment and version displayed to staff. The [Dispatch fixture](../fixtures/dispatch/src/auth.rs) deliberately exercises a dual-target adapter. Application examples use the public policy vocabulary.

### Background work

[JobInputs](../crates/cadre-jobs/src/job.rs) describe worker needs and resolve values at delivery before `define::Job::run`. [RoutineInputs](../crates/cadre-jobs/src/routine.rs) resolve for `define::Routine::boot` before ticks. Both support shared services, database inputs, typed producers, unit and tuples. Only jobs support delegated auth. Backend registration cannot guarantee a valid actor or permission at execution.

A job declaring `Delegated<B>` receives that same type. For example, Dispatch’s `IssueRefund` declares `type Inputs = (Service<PaymentGateway>, Delegated<DispatchAuth>)` and takes `(payments, auth): Self::Inputs`. The worker constructs the capability for the delivery. HTTP handlers and routines cannot request it. Generic code and inputs that resolve to different types still use the associated `Values` projection.

For a checked `Job<IssueRefund>` in a handler, job or routine, use `refunds.delegated(actor).enqueue(tx, payload).await?` or `refunds.delegated(actor).enqueue_with(tx, payload, opts).await?`. The returned `cadre::jobs::DelegatedJob<IssueRefund>` binds the actor and overrides any actor in `opts`. Discarding it leaves the original handle unchanged. Supplying an actor through options alone cannot satisfy this check.

Generic helpers that enqueue directly can require `J: cadre::jobs::PlainJob`. Cadre infers this bound for `()`, `Service<S>`, `Shared<S>`, `Db<D>`, `Job<T>` and tuples composed of these inputs at any nesting depth. A producer for a delegated target does not make the enclosing job delegated. The target still requires its own actor when called. Helpers that always call `.delegated(actor)` need only `J: define::Job`.

This check proves that the typed caller supplied an actor ID when the input tree requires one. It cannot verify the ID's source, current membership or permission. Low-level `RequestJobProducer`, `JobProducer` and registry calls remain dynamic, including in scripts. Workers still enforce authority at execution.

The four `JobSchedules` factories and `CronSchedule::new` require `PlainJob`. For scheduled work with even a nested `Delegated<B>`, use `CronSchedule::new_with_options` and return `(job, JobEnqueueOptions::default().delegated(actor))` on each tick. Dynamic schedules and raw enqueue calls reject service authority before inserting an outbox row. Workers dead-letter legacy service rows for these jobs before calling `run`.

Both `authorize_action` and `authorize_action_in` require `DelegatedAction<Backend = B>`, as does [the direct helper](../crates/cadre-auth/src/delegated.rs). Cadre derives this sealed bound from the action's record write and explicit `AllowJobs` flag. It permits a runtime check. Only an allow decision after reloading the actor and any tenant membership grants access.

[App::background](../crates/cadre/src/blueprint.rs) plans selected work at startup. A narrow worker (`--only`) still comes from the fully checked builder. It checks selectors and work settings, collects selected job and routine needs, checks delegated backend compatibility and follows transitive service dependencies. It opens primary plus needed databases and resolves requested services without booting the HTTP tree. Success here does not validate unrelated service configuration.

Declare [`Job<J>`](../crates/cadre-jobs/src/enqueue.rs) alone or in a tuple such as `(Service<Client>, Job<J>)`. The value is a `Job<J>` handle. At finalization a missing target names the producing job or routine and the missing job. Registering the target also checks its own inputs. Selecting only the producer at runtime does not load services used solely by the target.

Dispatch’s [TrackingSweep](../fixtures/dispatch/src/shipping/jobs.rs) and [DailyRollupTrigger](../fixtures/dispatch/src/jobs.rs) store producers for `SyncShipment` and `RollupDayMetrics` at boot. Calling `enqueue` inside `Tick::atomic` ties the outbox writes to the durable tick and cursor. In a job, follow-ups inherit the originating request ID. Authority defaults to service even for a delegated caller. Use `delegated(actor)` for explicit delegation and `enqueue_with` for enqueue options. Both methods that enqueue require a primary transaction.

Typed producers in jobs and routines retain the existing worker polling behavior. Enqueuing a follow-up does not guarantee an immediate worker wakeup. HTTP producers retain their local admission wakeups where configured. Scripts can explicitly import `cadre::JobProducer` outside the prelude.

Both contexts expose `db()` without an explicit primary input. In [Dispatch jobs](../fixtures/dispatch/src/jobs.rs), `RollupDayMetrics` reads primary through `JobCx::db()` and declares `Db<AnalyticsDb>` for its writes.

## Where the typed checks stop

- **Raw mounting.** [Dispatch's TenantsRoutes](../fixtures/dispatch/src/shipping/routes.rs) checks its own children with a fresh `CheckedRouter`. A handwritten `TypedMountable` is responsible for that internal check. `mount_public`, `into_inner()` and raw `RouterBuilderExt::mount` bypass coverage. `AppBuilder::routes_unchecked_with` checks primary registration and accumulated application inputs, skipping route requirements even for a typed tree. `UncheckedAppBuilder` and runtime builders lack that typestate proof.
- **Direct lookups.** `Boot::service`, [RuntimeScope](../crates/cadre/src/runtime.rs) and explicit [CxUntypedExt](../crates/cadre/src/cx_ext.rs) lookups such as `cx.service::<S>()`, `cx.db_for::<D>()`, `cx.identity::<L>()` and `cx.jobs()` can fail when called. The resulting raw `JobProducer` adds no `Job<J>` requirement. Custom extractors and inputs are checked only as declared.
- **Low-level producers.** To migrate `cx.enqueue_in(tx, job, options)` in a job, add `Job<J>` to its inputs and call `jobs.enqueue_with(tx, job, options)` for a plain job or `jobs.delegated(actor).enqueue_with(tx, job, options)` for a delegated job. In a routine, replace `cx.jobs().enqueue_in(...)` with the handle stored at boot. For unchecked access, explicitly import `cadre::JobCxUntypedExt` or `cadre::RoutineCxUntypedExt` outside the prelude. These calls and direct registry access add no builder keys. The registry checks name, version and Rust type at enqueue. [Jobs<C>](../crates/cadre-jobs/src/catalog.rs) checks catalog membership at compile time and validates the registry when obtaining the handle.

## Measure builder checks

Run this optional benchmark from the repository root with Python 3.10+ on Unix, the local Rust 1.100.1 toolchain and a populated offline Cargo cache. It does not run during normal builds or tests.

```sh
python3 -B examples/measure_modules.py --sizes 20 --repeats 2 --json
python3 -B examples/measure_modules.py --sizes 20 100 300 --repeats 3 --timeout 300 --json
```

The second command uses the default sizes, repeats and seconds per Cargo command. The tool creates a temporary downstream workspace under ignored `target/measure-modules`, copies the repository lockfile for offline resolution and computes the Cadre path from the checkout. It removes the workspace on exit and keeps a dedicated build directory for reuse. Run one benchmark at a time on an otherwise idle machine.

The domain library defines distinct services. Each service in the second half takes a different first-half provider via `Service<S>`. Four clients register the same services in order and finalize with typed routes. The first three modes start with `cadre::app!().into_builder()`. Groups contain up to ten services.

- `flat` calls `.service::<S>()` for each service.
- `grouped` uses declarative macros to wrap the calls in explicit `.domain("Group…", ...)` closures.
- `builder_register` calls `.register::<domains::Group0>()` and so on with tuple aliases on the builder.
- `plan_register` imports the prelude and applies the same aliases directly to the `cadre::app!()` plan.

Every client registers the same empty SQLite schema once as `PrimaryDb` before registering services. The benchmark only compiles the clients, so no database starts. It measures service registration and dependency checks, excluding mixed job groups and routines.

For each size the tool warms the domain library and its dependencies. Each repeat cleans only the client package. JSON includes individual wall seconds and medians for three offline `cargo check` samples, including Cargo startup.

- `fresh` builds the client against the warm library.
- `incremental` adds a provided `u32` to the client before finalization.
- `domain_edit` starts after restoring and checking the original client. It adds a `Debug` derive to `S0` in the domain library and measures the library and downstream client together. The client source stays untouched.

Cargo must report a rebuilt client for every sample and a rebuilt domain library only for the domain edit. The tool restores and rechecks the original library before the next repeat or diagnostic probe. Warmup, cleaning, source generation, reset checks and diagnostic probes are outside the samples. These timings exclude cold dependency builds, linking and runtime work.

Each mode also omits only `S0` from the original registrations. At size 20 expect a single E0277 naming provider `S0` and owner `S10`. JSON records the first error message, primary location, codes and total rendered error lines and UTF-8 bytes. If rustc emits no error record the size covers Cargo stderr. A timeout, overflow, other compile failure, unexpected diagnostic or diagnostic exceeding 32 lines or 1,900 bytes marks the size failed. Inspect each mode even when another fails. The tool continues through the sizes and exits nonzero for failures.

### IDE checklist

After rust-analyzer indexes the workspace, try these checks without applying a rename.

1. In [Dispatch](../fixtures/dispatch/src/lib.rs), follow `shipping::Registrations` to its alias, then `SyncShipment` to its job. Use Find References to locate `TrackingSweep`’s `Job<SyncShipment>` input and follow the root routine call to its implementation. Check signature help for the cadence argument.
2. In [Backroom](../fixtures/backroom/src/lib.rs), hover `High<NotifyRefund>`, jump to the job, and preview a rename across the tuple and handler inputs. Check completion after `define::` and inspect the inferred plan at `.bind_routes(...)`.
