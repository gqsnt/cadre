# Cadre

Cadre is a Rust application framework built on Topcoat for HTTP and Toasty for persistence. An application declares its schema, routes, services, queues, and schedules on a single `cadre::App`. The same declaration drives HTTP serving, background processes, migrations, and integration tests.

## Run an example

From the workspace root, use Rust 1.99 or later. Each command prints the application's route and runtime plan without opening a database.

| Example | What to look for | Command |
| --- | --- | --- |
| [Starter](examples/starter) | Create a note through a validated HTML form, display flash feedback, and list notes as JSON. | `cargo run -p starter -- describe` |
| [Backroom](examples/backroom) | Follow an order refund through tenant authorization, an idempotent API, and an outbox mail job. | `cargo run -p backroom -- describe` |
| [Dispatch](examples/dispatch) | Explore a PostgreSQL-only multi-database app with dedicated fulfillment and billing queues and a separate analytics database. | `cargo run -p dispatch -- describe` |

Replace `describe` with `serve` to start the application with its development configuration. Starter and Backroom both default to port 3000. Dispatch uses port 4000. The debug binaries find their example's `cadre.toml` when run from the workspace root. The [raw Backroom baseline](examples/backroom-raw) shows the original Topcoat and Toasty implementation used to derive the framework boundaries.

## Application declarations

Each database has one driver and one set of migrations. Choose the driver with `Schema::sqlite(models, migrations)` or `Schema::postgres(models, migrations)`. Use the same `App::database::<D>(schema)` call for a primary database and a named database such as Dispatch’s `AnalyticsDb`. The corresponding configuration section supplies the connection URL.

Register a work catalog and its housekeeping policy together with `App::work::<Work>(Housekeeping::Enabled)`. Each job declares the services and databases it needs through `Job::Inputs` and any recurring schedules through `Job::schedules`.

Declare `HealthRoutes::under(&root)` alongside the application's typed endpoints. Mount the JSON probes at `/livez` and `/readyz` explicitly with `builder.mount(health)`. Applications using the auth layer can use `health.mount_public(builder)` or supply their own guard and access policy with `health.mount_protected(builder, guard, access)`.

For a form with a string field named `title`, `flash_fields!(NoteForm { title => TITLE });` declares the raw-input allowlist and old-input writer together. Use `NoteForm::TITLE` for the HTML control’s `name`, `flash.old(NoteForm::TITLE)`, and `flash.errors(NoteForm::TITLE)`. Numeric or optional fields can supply a conversion such as `count => COUNT = count.map(|n| n.to_string())`. The macro exhaustively destructures the form, so adding a field requires choosing whether to flash or skip it.

## Runtime modes

The default mode is `serve`. Put global options such as `--config PATH` and `--secrets PATH` before the mode.

| Mode | Work performed | Database effects | Secrets resolved |
| --- | --- | --- | --- |
| `serve` | Serves HTTP and runs configured worker pools and cron. | Opens all declared databases and prepares or verifies their schemas. | Full runtime, including HTTP keys and active services. |
| `serve-http` | Serves HTTP only. | Same database startup as `serve`. | Full runtime. |
| `worker --queues default,mail` | Processes jobs in the named queues. Omit the filter for all queues. | Opens the primary outbox and the databases needed by the selected jobs and their services. | Only configuration needed by the selected workload. |
| `cron` | Enqueues scheduled jobs. | Opens the primary database for scheduling and the outbox. | Primary database and scheduler settings. |
| `migrate` | Applies pending migrations under a migration lock. | Migrates all declared databases, or one with `--database NAME`. Framework migrations belong to the primary database. | Selected database settings. Reads the configured secrets file without booting HTTP or services. |
| `check` | Validates runtime startup and probes database connectivity. | Opens all declared databases and verifies migrations without applying them. | Full runtime. |
| `describe` | Prints the application plan. Use `--json` for machine-readable output. | Opens no databases. | Reads the base configuration and profile overlay without loading secrets. |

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
| `cadre-jobs` | Transactional enqueue, durable workers, cron, and supervised shutdown. |

Routes are ordinary Rust built with `Scope`, `Endpoint`, and `Mountable`. The proposed `router!` and `subrouter!` proc-macro DSL is explicitly deferred to M7. The [north star](docs/0-north-star.md) explains the raw-first design process, and the [upstream seams](docs/seams.md) document how Cadre uses Topcoat and Toasty.
