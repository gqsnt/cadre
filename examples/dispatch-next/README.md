# Dispatch · local fulfillment desk

Open [Dispatch on port 4108](http://127.0.0.1:4108/) after setup. **Sign in as `admin@aster.example` with `dispatch-demo`** for the whole walkthrough. This development-only password works for the following synthetic accounts. The seed stores hashes and never prints bearer secrets.

| Aster Supply | Pine Studio | Access |
| --- | --- | --- |
| admin@aster.example | admin@pine.example | Owner, including member roles, API clients and integration settings |
| operator@aster.example | operator@pine.example | Create orders, choose rates, buy, collect and void labels |
| finance@aster.example | finance@pine.example | Charge invoices, refund and reconcile, inspect settlement |
| viewer@aster.example | viewer@pine.example | Read that merchant's orders, shipments and labels |

## Run

Use Rust 1.100.1, the workspace's cached Cargo dependencies and PostgreSQL 18. Commands run from the workspace root. The default development URLs in [cadre.toml](cadre.toml) assume that the current PostgreSQL role can connect over localhost to the two new databases. Use dedicated local databases. If your installation needs different connection details, adapt both URLs locally before running the commands.

```sh
createdb -h localhost dispatch_next_main
createdb -h localhost dispatch_next_analytics
cargo run --offline -p dispatch-next -- migrate
cargo run --offline -p dispatch-next --bin dispatch-next-seed
cargo run --offline -p dispatch-next -- check
cargo run --offline -p dispatch-next -- serve
```

The repeatable seed skips existing merchants and projects any unacknowledged ledger events. A fresh seed has seven orders and five labels per merchant, with one open and four captured invoices per merchant. For isolated processes use the following in separate terminals in place of `serve`.

```sh
cargo run --offline -p dispatch-next -- serve-http
cargo run --offline -p dispatch-next -- worker
cargo run --offline -p dispatch-next -- cron
```

Both databases must be reachable for HTTP startup. At runtime the primary remains authoritative. If reporting becomes unavailable, Operations shows a warning. A confirmed settlement commits in the primary with an immutable ledger event and outbox job. The projector inserts once by event ID, commits reporting, then acknowledges the primary separately. The five-minute routine retries missing acknowledgements. **Rebuild from ledger** also restores missing reporting rows whose acknowledgements survived. There is no cross-database atomic commit.

## Walkthrough

1. On **Orders**, enter a unique reference, destination and parcel. Use grams and centimetres. Compare Road and Air in EUR. The server assesses size and calculates two quotes valid for 15 minutes. Saving again increments the revision and invalidates the previous quotes. The order list accepts a case-sensitive reference search and status filter and uses a signed cursor.
2. **Buy label** queues one purchase for this revision. Refresh the detail when the worker finishes. Open **Label, collection & tracking**, print from the browser and **Book pickup**. Use **Simulate** to progress from Collected to In transit and Delivered. Open **Public tracking** in a private window. The random reference reveals the status rail without names, address, merchant order reference or prices.
3. In **Settings**, choose **Timeout after acceptance** for Carrier. Buy a label for another order. The worker persists a provider receipt, then loses the callback. In **Operations**, find the accepted request and select **Reconcile**. The worker or routine may already have confirmed it. The original key yields one label and one invoice. Switch back to normal delivery. Payments have their own timeout switch.
4. Void a labeled shipment before collection. Cancellation and collection serialize on the same merchant row. An accepted void refunds the remaining captured balance, including when a charge completes later. Check **Invoices** for the credit and **Operations** for the negative settlement. Use a different paid invoice to try a partial refund. The available amount excludes pending and settled refunds.
5. The seed includes a label awaiting its first charge. Finance can charge it manually. New labels queue their charges automatically. To exercise a dead letter, run HTTP alone, request a refund as Finance, demote that account to Viewer from a separate admin session, then start the worker. Operations shows the denied job. A current finance actor can replay the reservation. An unaccepted label requires an owner to resubmit from Operations. Restoring a role alone does not issue a second refund.

All displayed times use UTC. Local providers persist acceptance in the primary in a separate transaction before applying callbacks. A stable key identifies each effect. Duplicates consult the receipt and late tracking events remain on the rail without regressing state. Collection booking and void confirmation are synchronous simulator actions. No real money, email, tax, customs, route planning or postage is involved. The label bars are illustrative. Admin manages roles for existing seeded accounts. This example does not provision new people. The merchant lock favors simple contention handling on small datasets. The shipment, invoice and reporting lists are designed for demo volumes.

## HTTP surfaces

Web paths below use `/orgs/{org}` for W and API paths use `/api/v1/orgs/{org}` for A. Browser POSTs use session CSRF except guest-CSRF sign-in. API writes require a tenant-bound bearer key and `Idempotency-Key`. JSON bodies are capped at 16 KiB, callbacks at 8 KiB.

| Routes | Caller and permission | Format |
| --- | --- | --- |
| GET /, /login and POST /login | Guest | HTML form |
| POST /logout | Session | HTML redirect |
| GET /app.css, /livez, /readyz | Public | CSS or JSON health |
| GET /track/{reference} | Public opaque reference | Redacted HTML |
| GET W/orders, W/orders/{id}, W/shipments, W/shipments/{id}/label | Merchant member | HTML |
| POST W/orders, W/orders/{id}/parcel/{revision}, W/orders/{id}/buy | Operator or owner | Form |
| POST W/shipments/{id}/pickup, /advance, /cancel under the same shipment | Operator or owner | Form |
| GET W/invoices and W/ops, POST W/invoices/{id}/charge or /refund and W/ops/replay or /rebuild | Finance or owner | HTML and forms |
| GET W/admin, POST W/admin/member, /client or /settings | Owner | HTML and forms |
| POST A/orders and A/orders/{id}/buy | Shipping grant and fulfillment role | JSON |
| GET A/orders/{id} | Read grant and membership | JSON |
| POST A/invoices/{id}/refunds, GET A/analytics | Finance grant and finance role | JSON |
| POST /hooks/carrier and /hooks/payments | Provider-specific signed body | JSON |

In Settings issue a **Shipping** key and a **Finance** key under distinct labels. Save each one-time secret in the corresponding shell variable. New Shipping and Finance keys include read access. Replace IDs with returned values. The following example uses `jq` for JSON extraction.

```sh
api=http://127.0.0.1:4108/api/v1/orgs/1
offer=$(curl -fsS "$api/orders" -H "Authorization: Bearer $SHIPPING" \
  -H 'Idempotency-Key: demo-import' -H 'Content-Type: application/json' \
  -d '{"reference":"API-112","destination":"22 Rue Verte, Lyon","grams":950,"length_cm":45,"width_cm":15,"height_cm":30}')
echo "$offer" | jq .
order=$(echo "$offer" | jq -r .order_id)
quote=$(echo "$offer" | jq -r '.quotes[0].quote_id')
curl -fsS "$api/orders/$order/buy" -H "Authorization: Bearer $SHIPPING" \
  -H 'Idempotency-Key: demo-label' -H 'Content-Type: application/json' \
  -d "{\"quote_id\":$quote}"
curl -fsS "$api/orders/$order" -H "Authorization: Bearer $SHIPPING"
curl -fsS "$api/invoices/1/refunds" -H "Authorization: Bearer $FINANCE" \
  -H 'Idempotency-Key: demo-credit' -H 'Content-Type: application/json' \
  -d '{"amount_cents":100,"reason":"Service adjustment"}'
curl -fsS "$api/analytics" -H "Authorization: Bearer $FINANCE"
```

Import returns 201 and two rates. Purchase and refund return 202 and an operation key. Poll status for tracking and invoice ID. For an expired offer refresh the parcel in the browser. Within 24 hours replay the same key with the same credential, merchant, operation and payload. Changed payloads conflict with 409. Authorization is checked before receipt lookup. Wrong scopes return 403 and foreign resources are hidden. Errors use Cadre Problem Details.

To replay a carrier observation locally, use the development secret in the supplied config and the exact raw body. Change the event ID for each distinct observation. Repeat this command unchanged to exercise deduplication. Use an existing shipment ID for your merchant.

```sh
payload='{"tenant":1,"shipment":1,"stage":"Collected","event":"late-scan-1"}'
ts=$(date +%s)
sig=$(printf '%s.%s' "$ts" "$payload" | openssl dgst -sha256 -hmac dev-carrier-webhook-secret-32-bytes -hex | awk '{print $NF}')
curl -fsS http://127.0.0.1:4108/hooks/carrier -H "x-webhook-timestamp: $ts" \
  -H "x-webhook-signature: sha256=$sig" -H 'Content-Type: application/json' -d "$payload"
```

An accepted operation also supports `{"tenant":1,"operation":"charge-1-1"}` at `/hooks/payments`, signed with its separate payments secret. For a carrier purchase use its label operation key and the carrier endpoint. The web simulator and verified callbacks share the confirmation and observation functions in [jobs.rs](src/jobs.rs) and [domain.rs](src/domain.rs).

## Refunds and recovery

Every refund attempt needs live `RefundAccess`. The same key and payload can retrieve a receipt after the invoice changes. A new request also needs `ApproveRefund` and sufficient unreserved balance. [The command](src/domain.rs) reserves the amount and enqueues a delegated job in one transaction.

The [worker](src/jobs.rs) rechecks the actor, membership and invoice before first acceptance. Revoking the initiating API key blocks HTTP retries. Pending work follows the actor, so a still-authorized actor can complete it. Disabling the account or removing finance access blocks a new submission. Once a receipt exists, recovery reconciles that operation without resubmitting it. The provider here is a local simulation.

For an existing Dispatch database, stop old HTTP and worker processes before applying [migration 0002](migrations/main/0002_operation_state.sql) through the normal migration command. Restart them together. The old boolean becomes `pending` or `applied`. Cancelling before charge acceptance sets `suppressed` and prevents replay. A charge accepted before cancellation needs a compensating credit. This migration belongs only to Dispatch.

## Operations and verification

The standalone maintenance commands use privileged database access. Rotation prints a one-time token for the selected label and preserves its current grants. A new label defaults to Shipping. Backfill projects the requested rolling window. Tracking sync records the local carrier observation in audit. Dead requeue is a service-wide maintenance operation, unlike the merchant-specific browser replay.

```sh
cargo run --offline -p dispatch-next --bin dispatch-next-audit-summary -- --limit 10
cargo run --offline -p dispatch-next --bin dispatch-next-backfill-metrics -- --tenant-id 1 --days 7
cargo run --offline -p dispatch-next --bin dispatch-next-enqueue-sync -- --shipment-id 1
cargo run --offline -p dispatch-next --bin dispatch-next-rotate-api-key -- --tenant-id 1 --label packing
cargo run --offline -p dispatch-next --bin dispatch-next-reconcile-dead -- --job dispatch.issue_refund --limit 5

cargo fmt -p dispatch-next
(cd examples/dispatch-next && tailwindcss -i styles.css -o app.css --minify)
cargo clippy --offline -p dispatch-next --all-targets -- -D warnings
CADRE_REQUIRE_POSTGRES=1 cargo test --offline -p dispatch-next
cargo run --offline -p dispatch-next -- describe --json
```

The committed stylesheet uses Tailwind standalone 4.3.2 and the supplied Topcoat UI button (MIT). The inline parcel drawing is original. Tests start an isolated Unix-socket cluster using `/usr/lib/postgresql/18/bin` under a non-root account. Leave `CADRE_TEST_POSTGRES_URL` unset for temporary PG18. [desk.rs](tests/desk.rs) exercises migrations, repeatable seed, actual HTTP and CSS, concurrent purchase, timeout, callbacks, race, delegated refusal and recovery, role loss on replay, over-refund and rebuilding a cleared reporting projection. The package checks above and a local development startup were exercised. The full workspace and frozen baseline are separate integration checks.

### Cadre friction and original evidence

- [routes.rs](src/routes.rs) declares checked dependency types for both databases, managed auth, verifier and producers. Rust checks handler parameters and requires explicit delegation for `IssueRefund`. It cannot verify that a query includes both IDs or that a scope grants the right business operation. [auth.rs](src/auth.rs) and the cross-merchant HTTP tests cover those choices.
- Topcoat view loops could not hold repeated mutable database borrows. [pages.rs](src/pages.rs) loads related rows before rendering. [handlers.rs](src/handlers.rs) uses `FlashForm` for a parcel to retain allowlisted field values on invalid submissions. The risk policy receives server-computed data only.
- [domain.rs](src/domain.rs) uses bound PostgreSQL for the merchant row lock and [jobs.rs](src/jobs.rs) for atomic insert-on-conflict projection. Cadre transaction guards separate database markers. The compiler cannot guarantee the reporting acknowledgement sequence. A single-thread test ending immediately after a rejected write could block schema cleanup while an async rollback waited. Tests use multithreaded Tokio and check committed state after denial.
- The original Dispatch HTTP extension probe, limiter denial, error correlation, CSRF, cursor and scoped refund cases are carried into [desk.rs](tests/desk.rs). Original signed-label URL, legacy payload compatibility, mail delivery, daily rollup, pruning and reusable mount tests stay with [the Dispatch fixture](../../fixtures/dispatch). This app restricts printable labels to logged-in members and uses public opaque tracking links. Original `wave_one.rs`, `postgres_18.rs` and catalog tests remain framework compatibility evidence in the original app. No migration of its databases or queue payloads is assumed.
