# Cadre

Cadre is a Rust application framework built on Topcoat for HTTP and Toasty for persistence. In v2, one pure-Rust declaration defines the databases, services, routes, and background work for a `cadre::App`. The same declaration drives HTTP serving, workers, migrations, and integration tests.

## Why Cadre?

A web application's HTTP handlers, background workers, persistence and tests often need the same services, rules and configuration. Cadre aims to make that application structure explicit in Rust, without replacing the HTTP server and ORM it builds on.

- **One application plan:** define services, persistence and scheduled work once, then use the same plan in different runtime modes.
- **Typed boundaries:** compile-checked HTTP handlers, declared capabilities, dependency validation and explicit authorization.
- **Concrete examples:** nine runnable applications cover accounts, reservations, publishing, moderation, tickets, incident response and operational workflows rather than just a hello-world route.

[Run an example](#run-a-site) · [Application declarations](#application-declarations) · [Runtime modes](#runtime-modes) · [Design approach](docs/0-north-star.md)

## Run a site

For the Linux launcher, run from the repository root with Rust 1.100.1, Python 3.11+ and a populated Cargo cache (`cargo fetch --locked` once). Start with an empty account database or explore a seeded product.

```sh
python3 examples/demo.py starter
python3 examples/demo.py atelier
python3 examples/demo.py beacon
```

Choose one name per command. The launcher prints a local URL and starts HTTP and workers together. Ctrl+C discards that run's data. For Starter, follow the mailbox command in your terminal after registering. For another site, open its README below for the demo users and walkthrough. Each app includes its compiled Tailwind stylesheet and editable Topcoat UI source.

| Site | Try this | Port |
|---|---|---|
| [Starter](examples/starter-kit/README.md) | Create an account, verify email, sign in on a second device and end that session. | 4100 |
| [Atelier](examples/atelier/README.md) | Reserve the last pottery seat, then let the next student off the waitlist. | 4101 |
| [Gazette](examples/gazette/README.md) | Revise a published story and compare the editor’s desk with what a reader sees. | 4102 |
| [Commons](examples/commons/README.md) | Join a conversation and moderate a report in a private group. | 4103 |
| [Borrow](examples/borrow/README.md) | Reserve a camera, then deal with a damaged return. | 4104 |
| [Onsale](examples/onsale/README.md) | Buy two tickets and scan one at the door. | 4105 |
| [Beacon](examples/beacon/README.md) | Acknowledge a page and publish a customer update. | 4106 |
| [Forge](examples/forge/README.md) | Review a build, approve its release and follow a deployment. | 4107 |
| [Dispatch](examples/dispatch-next/README.md) | Compare shipping quotes and reconcile a missing carrier response. | 4108 |

Starter and the four standard sites through Borrow use SQLite. The last four use PostgreSQL 18. Install its server tools in `/usr/lib/postgresql/18/bin` or set `PG18_BIN`. Run as a regular user. The launcher starts a private cluster for the selected site. External services such as email, payments, carriers and deployment targets run as local simulations.

Run `python3 examples/demo.py all --check` to smoke-test every site, or `cargo run --offline -p atelier -- describe --json` to inspect one application plan without a database. See the [product briefs and evaluation guide](docs/examples/README.md) for what each app is designed to test.

The framework examples in the sections below use the original [regression fixtures](fixtures/README.md). Their Cargo packages remain `starter`, `backroom` and `dispatch`. For the new account and shipping sites use `starter-kit` and `dispatch-next`. The [raw Backroom baseline](examples/backroom-raw) remains frozen.

## Application declarations

`cadre::app!()` returns an `AppPlan`. In [Backroom](fixtures/backroom/src/lib.rs) and [Dispatch](fixtures/dispatch/src/lib.rs), declare the databases first, then list services, jobs and concurrency groups in one inline `.register::<(...)>()`. The prelude brings `.concurrency::<Mailer>(2, |group| …)` and `.routes::<AppRoutes>()` into scope. The plan checks dependencies when you finalize routes, so a provider can come after its consumer. Every full application requires `.database::<PrimaryDb>(schema)` before finalization, even with an empty HTTP root or `.routes_unchecked_with(...)`.

[Starter](fixtures/starter/src/lib.rs) shows a small declaration for the notes fixture.

```rust
cadre::app!()
    .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
    .bind_routes(|r: AppRoutes| {
        RouteSet::new(&r.root)
            .mount(r.home.page_with_deps(r.clone(), handlers::home).format(Format::Html))
            .mount(r.create_note.route_with_deps(r.clone(), handlers::create_note).format(Format::Html))
            .mount(r.api_notes.route_deps(handlers::api_notes).format(Format::Json))
            .mount(r.health)
    })
```

With `use cadre::prelude::*;`, start a `RouteSet` from the root scope and mount typed bindings or children in order. Rust infers their requirements, including keys added by modifiers. The builder checks them together with application inputs at compile time. Cadre calls `AppRoutes::default()` and runs the closure when it needs the routes. Existing `TypedRouteTree` roots can still use `.routes::<AppRoutes>()`.

Choose a driver and migrations in Rust with `Schema::sqlite(models, migrations)` or `Schema::postgres(models, migrations)`. Use `.database::<D>(schema)` for both the primary database and named databases such as Dispatch’s `AnalyticsDb`. The corresponding configuration section supplies the path or connection URL.

### Register capabilities and schedule routines

[Backroom](fixtures/backroom/src/lib.rs) keeps its whole list at the root.

```rust
cadre::app!()
    .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
    .register::<(
        Service<MailProvider>,
        Service<BrandService>,
        Job<ArchiveOrder>,
        Concurrency<Mailer, 2, (High<NotifyRefund>, Normal<SendWelcomeEmail>)>,
    )>()
    .auth_managed::<BackroomIdentity>()
```

Use a Rust type alias only when it encapsulates a unit like [shipping::Registrations](fixtures/dispatch/src/shipping.rs), which keeps the carrier client and its limit group together. Nest tuples beyond ten entries. You can also mix in `.service::<S>()`, `.provide(value)`, `.job::<J>()` and `.concurrency::<L>(...)`.

**Breaking change.** Replace `define::Module` implementations and `.module()` calls with ordinary tuple registrations. Move each routine’s cadence to a root `.routine::<T>(cadence)` call after the tuple and before managed auth. Keep `LEASE` and `CURSOR` on `define::Routine`. `Routine<T>` only records a plan step. Cadre does not discover application work. An omitted routine leaves no inputs to check, so verify the intended schedules with `describe` and tests. See [Dispatch composition](docs/dependency-checks.md#composing-dispatch).

### Definition traits

Use `define::` for new application implementations. The prelude brings the namespace into scope.

```rust
use cadre::prelude::*;

struct Mailer;

impl define::Limit for Mailer {
    const NAME: &'static str = "mailer";
}
```

In an indexed rust-analyzer workspace, request completion after `define::` to find `Service`, `Job`, `Routine`, `Config`, `Database` and `Limit`. Use Go to Definition on a trait to inspect its requirements.

Use `define::Service` or `cadre::service::Service` for implementations and trait bounds. The root and prelude now export `Service<S>` for dependencies. For jobs and routines, implement `define::Job` and `define::Routine`. The same traits are available under `cadre::jobs`. Importing the namespace alone leaves trait methods out of scope. For a call such as `MailerService::boot(...)`, use `use cadre::define::Service as _;` if the trait is outside scope.

Implement `define::Database` for each named database marker. Register its schema once with `.database::<D>(schema)`. Use `Db` for primary and `Db<D>` for a named database in HTTP handlers, jobs, routines and service boot inputs. Each resolves to the same typed handle, so a job with `type Inputs = (Service<AuditSink>, Db<AnalyticsDb>)` can accept `(audit, mut analytics): Self::Inputs`.

Use `.exec(&mut db).await?` for a single query. For changes that must commit together, call `db.begin().await?`, pass the same `&mut tx` to each helper and finish with `tx.commit().await?`. For read-only model queries, `db.begin_read().await?` returns `ReadTx`. It rejects writes and raw SQL. Read-only access alone does not guarantee a stable snapshot.

HTTP requests, job attempts and routine instances guard each database marker separately. Scoped handles reject `db.raw()?`. Independent databases remain usable and commit separately. See [transaction boundaries and migration](docs/dependency-checks.md#query-and-transact-by-database-marker).

The facade and prelude export the checked HTTP extractor `Auth<B>`. Low-level integrations can import the static API explicitly from `cadre::auth::Auth`.

Implement `define::Config` on a deserializable settings type and set `PATH` to its exact TOML path, such as `"services.mail"`. In a service or HTTP extension, use `Config<MailConfig>` for required settings or `Option<Config<BrandConfig>>` for optional settings. Only an absent section yields `None`. Invalid fields and missing secrets still fail startup.

For example, [Backroom’s mail provider](fixtures/backroom/src/jobs.rs) takes `config: Self::Inputs` in `boot`. Read fields through dereferencing or move them with `config.into_inner().from`. For the complete runtime configuration, migrate `cadre::Config` to `cadre::ResolvedConfig`. Its `app()` method returns the application settings, `AppConfig`. Use `ConfigDocument` for scoped loading.

### Compile-checked HTTP handlers

In Starter, Backroom and Dispatch, all HTTP handler database, service, job and auth backend dependencies are checked end to end at compile time. Declare them as handler parameters with extractors from `cadre::prelude::*`. Typed handlers infer their dependencies without importing `FromCx`. Custom extractor authors can import `cadre::FromCx` explicitly.

| Extractor | Required registration |
| --- | --- |
| `Db` or `Db<D>` | The primary database or the named database `D` via `.database::<D>(schema)` |
| `Service<S>` | `Service<S>` in the tuple, `.service::<S>()` or a supplied value via `.provide(value)` |
| `Job<J>` | `Job<J>` in the tuple, `.job::<J>()` or a shared limit group |
| `Auth<B>` | Auth backend `B`, such as `ManagedAuth<L>` registered via `.auth_managed::<L>()` |

For example, [Backroom’s orders subtree](fixtures/backroom/src/routes.rs) declares `type Needs = RouteNeeds<(Auth<BackroomAuth>, Db, Job<NotifyRefund>)>;` in its `TypedMountable` implementation. Its `CheckedRouter` checks each child against that list. [Backroom’s root](fixtures/backroom/src/lib.rs) mounts both orders subtrees by value in `.bind_routes(...)`. Rust infers the root requirements from the mounts. Removing the refund job registration breaks the build even if no request ever reaches that handler.

[Dispatch’s payment route](fixtures/dispatch/src/lib.rs) uses `.webhook_from(PaymentGateway::webhook_verifier)`. Mounting the resulting binding adds `Service<PaymentGateway>` to the handler’s existing requirements. Dispatch registers the service at the root. A supplied verifier via `.webhook(verifier)` adds no service requirement. Both handlers must call `verify_webhook_body` before processing the payload.

See [Dependency checks](docs/dependency-checks.md) for what Rust checks at each step, what Cadre validates at startup, and which lookups can fail during execution.

For a missing database, service, job or auth backend, the compiler names both the missing type and the owner that requires it. Cadre uses the dependency key as `Self` in the registration trait so the diagnostic identifies the exact type.

The prelude keeps HTTP request helpers and `cx.background()` available through `CxExt`. Low-level code can explicitly import `cadre::CxUntypedExt` for direct database, service, job and identity lookups (`cx.identity::<L>()` and `cx.try_identity::<L>()`) that bypass these compile-time checks.

### Choosing background work

- Implement `define::Job` for durable work. Register it with `.job::<J>()` and declare dependencies in `define::Job::Inputs`. In a handler with `jobs: Job<J>`, `jobs.enqueue(&mut tx, job).await?` writes to the outbox in the same transaction as the business change. Both commit or roll back together.
- Implement `define::Routine` for recurring work. Dispatch schedules [TrackingSweep](fixtures/dispatch/src/shipping/jobs.rs) with `.routine::<shipping::TrackingSweep>(Cadence::every_minutes(5))`. Each tick enqueues a `SyncShipment` job for each labeled shipment atomically.
- Use `cx.background()?.spawn("refresh", async move { refresh().await })?` for supervised, process-local work that can be lost on restart. The runtime can reject a spawn when capacity is full or shutdown has begun.

Use `Service<S>` in handlers, jobs, routines, service boot inputs and HTTP extensions. It dereferences to `S` and `.into_inner()` moves out the value. Jobs and routines can receive `Self::Inputs` directly when every input resolves to itself. Register a service with `.service::<S>()` on the plan, or list `Service<S>` in `.register::<(...)>()`. A supplied value needs no service implementation.

For example, Dispatch defines `type DispatchAuth = ManagedAuth<DispatchIdentity>` and registers it with `.auth_managed::<DispatchIdentity>()`. Handlers take `auth: Auth<DispatchAuth>`. Guests can extract this handle and call `auth.try_identity(cx)?`. The [refund job](fixtures/dispatch/src/jobs.rs) declares `type Inputs = (Service<PaymentGateway>, Delegated<DispatchAuth>)` and receives `(payments, auth): Self::Inputs`. To enqueue it, use `refunds.delegated(actor).enqueue(&mut tx, payload).await?` or `refunds.delegated(actor).enqueue_with(&mut tx, payload, opts).await?`. A `Delegated<B>` input anywhere in a tuple requires this step even when the options contain an actor. For jobs such as `SendWelcomeEmail` without that input, delegation stays optional. Authorization still reloads the actor and checks access at execution.

The same `Job<J>` works in HTTP handlers, `define::Job::Inputs` and `define::Routine::Inputs`, including tuples. Receive it in `run` or store it at routine boot and call `enqueue` inside `Tick::atomic`. Finalizing the builder checks that each declared target is registered, including jobs in shared limit groups. Follow-ups carry the request ID when available. Delegation is explicit. Typed job and routine producers keep the existing worker polling behavior. Scripts can import the raw `cadre::JobProducer` explicitly. See [dependency checks](docs/dependency-checks.md) for migration from unchecked context methods and the limits of these checks.

By default, the hourly flash and idempotency purges use exclusive leases and in-memory cursors. `describe --json` marks them with `housekeeping: true`. Use `.housekeeping(Housekeeping::Disabled)` to opt out.

### Authorizing an operation

An `Action` names the operation. A command takes a `Proof` of that action. In [Forge](examples/forge/src/handlers.rs), the command signature selects the policy and the path identifies the release. `cx.execute` runs the lookup, authorization and command in a single transaction.

```rust
cx.execute(revise, auth, &mut db, path, edit).await?;
```

The [command](examples/forge/src/domain.rs) gets the transaction, checked release and live actor together.

```rust
pub async fn revise(draft: Proof<'_, '_, EditDraft>, edit: Validated<Edit>) -> Result<()> {
    let (tx, target, author) = draft.into_parts();
    let release = target.release();
    current(release, edit.revision)?;
    // Advance the head, save a revision and record the author in the audit log.
    // ...
}
```

[Atelier](examples/atelier/src/auth.rs) uses the same command pattern for a single studio. It names the target `type Class = Global<AtelierAuth, TaughtSession>`. Booking, attendance and cancellation share a `Write<Class, ByKey<SessionId>>` lookup. Each command receives the class checked for that operation.

Choose the call by what the next step needs.

| Next step | Call |
| --- | --- |
| Query with the admitted identity | `auth.read(cx, Browse.on(&record))?` |
| Run a command from a key in a fresh transaction | `cx.execute(revise, auth, &mut db, path, edit).await?` |
| Run a command in the caller's transaction | `let proof = auth.write(cx, &mut tx, CastReview.on(path)).await?` |
| Check access locally and keep using the transaction | `let access = auth.authorize_in_tx(cx, &mut tx, RefundAccess, &invoice).await?` |

[Gazette](examples/gazette/src/handlers/desk/commands.rs) passes the checked story and live editor to the approval command. [Dispatch](examples/dispatch-next/src/handlers.rs) checks access on every refund attempt, including receipt replays. Only a new refund needs a proof for the mutation.

See [authorization proofs and migration](docs/dependency-checks.md#authorization-proofs) for the guarantees, database requirements and lower-level checks.

### Job concurrency

Each standalone job type defaults to one running job per process. Two different types can run at the same time. Each worker process has its own limits, so adding replicas increases total capacity. Use `.max_concurrent(n)` once, immediately after the job it caps. Zero pauses the job.

```rust
cadre::app!()
    .job::<CancelShipment>()
    .job::<RollupDayMetrics>().max_concurrent(1)
```

Use a named `Limit` when jobs compete for the same resource. In [Dispatch Shipping](fixtures/dispatch/src/shipping.rs), shipping labels and shipment syncs share four slots per process. Handlers enqueue work through `Job<dispatch::CreateShippingLabel>`. Only Shipping can call the carrier adapter.

```rust
use cadre::prelude::*;

pub struct Carrier;
impl define::Limit for Carrier { const NAME: &'static str = "carrier"; }

cadre::app!()
    .concurrency::<Carrier>(4, |c| {
        c.job::<CreateShippingLabel>(Priority::High)
            .job::<SyncShipment>(Priority::Low)
            .max_concurrent(2)
    })
```

In a registration tuple, the same group is `Concurrency<Carrier, 4, (High<CreateShippingLabel>, Capped<Low<SyncShipment>, 2>)>`. Import `Concurrency`, `Capped`, `High`, `Normal` and `Low` from `cadre` or its prelude. Use `Priority::High`, `Priority::Normal` and `Priority::Low` as values in fluent calls. [Nest tuples](docs/dependency-checks.md#composing-dispatch) for more than ten entries.

An uncapped member inherits the group limit. Labels can use all four slots when syncs are idle. Syncs can use at most two, so two slots can sit idle when only syncs are waiting. Priority applies only within a group. When jobs compete, High, Normal and Low have weights of 3, 2 and 1 respectively. These weights guide selection without reserving slots.

In TOML, `concurrency` under `[jobs.policy.<job>]` overrides the individual cap. `max` under `[limits.carrier]` overrides the shared total and the cap inherited by uncapped members. Individual overrides still respect the shared total. Zero pauses the job or group.

### Routes and forms

Declare `HealthRoutes::under(&root)` alongside the application's typed endpoints. Starter mounts `.mount(r.health)`, leaving the access policy unspecified. Backroom and Dispatch explicitly opt into public JSON probes at `/livez` and `/readyz` with `.mount(r.health.clone().public())`. On a raw router builder, use `health.mount_public(builder)` or supply a policy with `health.mount_protected(builder, guard, access)`.

For pages that only need route state and the request context, use `page_with` as in [Dispatch’s login page](fixtures/dispatch/src/routes.rs). Use `page_with_deps` when the handler also needs a checked extractor.

For a form with a string field named `title`, `flash_fields!(NoteForm { title => TITLE });` declares the raw-input allowlist and old-input writer together. Use `NoteForm::TITLE` for the HTML control’s `name`, `flash.old(NoteForm::TITLE)`, and `flash.errors(NoteForm::TITLE)`. Numeric or optional fields can supply a conversion such as `count => COUNT = count.map(|n| n.to_string())`. The macro exhaustively destructures the form, so adding a field requires choosing whether to flash or skip it.

## Runtime modes

The default mode is `serve`. Put global options such as `--config PATH` and `--secrets PATH` before the mode.

| Mode | Work performed | Database effects | Secrets resolved |
| --- | --- | --- | --- |
| `serve` | Serves HTTP and runs jobs and routines. | Opens all declared databases and prepares or verifies their schemas. | Full runtime, including HTTP keys and active services. |
| `serve-http` | Serves HTTP only. | Same database startup as `serve`. | Full runtime. |
| `worker --only limit:mailer` | Runs selected work by job, limit or routine name. Omit the filter to process all jobs. | Opens the primary outbox and the databases needed by the selected tasks and their services. | Only configuration needed by the selected workload. |
| `cron` | Runs routines. Use `--only routine:dispatch.tracking_sweep` to select one. | Opens the primary database and databases required by the routines. | Settings for the selected work. |
| `migrate` | Applies pending migrations under a migration lock. | Migrates all declared databases, or one with `--database NAME`. Framework migrations belong to the primary database. | Selected database settings. Reads the configured secrets file without booting HTTP or services. |
| `check` | Validates runtime startup and probes database connectivity. | Opens all declared databases and verifies migrations without applying them. | Full runtime. |
| `describe` | Prints the application plan. Use `--json` for machine-readable output. | Opens no databases. | Reads the base configuration and profile overlay without loading secrets. |

Run `cargo run --offline -p dispatch -- describe --models` to see each Toasty root, table and owning database. Add `--json` for machine-readable output. Dispatch declares five roots in `main` and two in `analytics`. [Model discovery](docs/dependency-checks.md#review-model-ownership) flags unassigned candidates and shared roots for review without changing registration, reading secrets or opening databases. Choose either `--models` or `--tree`.

Run `cargo run --offline -p dispatch -- describe --tree` to see services, enqueue edges, job caps, priorities and shared limits under `root`. Tuple aliases add no graph labels. Private Rust paths in JSON grant no access to the carrier’s restricted operations. Add `--json` for the [dependency graph](docs/dependency-checks.md#reading-the-dependency-tree). Both forms use the same secret-free plan validation as `describe`.

Try the [IDE checklist](docs/dependency-checks.md#ide-checklist) to trace a registration to its implementation and callers. See [measuring builder checks](docs/dependency-checks.md#measure-builder-checks) for the separate downstream compile benchmark.

## Production deployment

Set `CADRE_PROFILE=production` and supply a `cadre.toml` with a sibling `cadre.production.toml` overlay for deployment-specific settings. Set the public HTTPS origin, configure persistent databases, and set `auto_schema = false` for each database. Supply a stable `secrets.master_key` of at least 32 bytes and the credentials your services require. A reference such as `${secret:backroom_master}` reads from the secrets file or the corresponding `CADRE_SECRET_BACKROOM_MASTER` environment variable. Keep secret values outside version control.

Run the deployed application binary with `migrate` under the production profile before rolling out servers or workers. Use `check` with the same configuration to verify the schema and runtime dependencies. Production startup requires applied migrations. Development and test profiles can opt into automatic schema setup.

## Workspace crates

| Crate | Responsibility |
| --- | --- |
| `cadre` | Public facade, app declaration, configuration, service graph, runtime modes, and test loader. Start handlers with `use cadre::prelude::*;`. |
| `cadre-core` | Shared types including clocks, profiles, secrets, and request identifiers. |
| `cadre-route` | Typed endpoints, URL generation, scopes, and route mounting. |
| `cadre-auth` | Authentication contracts, authorization policies, signed links, and CSRF protection. |
| `cadre-data` | Database handles, transactions, managed identity storage, tenant access, and idempotency records. |
| `cadre-forms` | Validated extractors, flash feedback, and HTML or JSON problem responses. |
| `cadre-http` | HTTP policies including body limits, CORS, rate limits, tracing, and webhook verification. |
| `cadre-jobs` | Transactional outbox, durable workers, shared limits, routines, and supervised background tasks. |

Routes are ordinary Rust built with `Scope`, `Endpoint`, and `Mountable`. The proposed `router!` and `subrouter!` proc-macro DSL is explicitly deferred to M7. The [north star](docs/0-north-star.md) explains the raw-first design process, and the [upstream seams](docs/seams.md) document how Cadre uses Topcoat and Toasty.
