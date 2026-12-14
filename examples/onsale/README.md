# Onsale

Onsale runs a small general-admission box office at [127.0.0.1:4105](http://127.0.0.1:4105/events). It uses Cadre, Toasty, Topcoat SSR and two PostgreSQL 18 databases. All amounts use integer EUR cents. Calendar inputs and displayed times use UTC.

## Local setup

Use Rust 1.100.1, the workspace's cached Cargo dependencies and PostgreSQL 18. Commands run from the workspace root. The checked-in CSS works offline. Rebuilding it requires Tailwind standalone 4.3.2. The posters are original CSS artwork. The supplied editable Topcoat UI button in `src/button.rs` credits the MIT-licensed registry.

If your local PostgreSQL role already connects to localhost over TCP, create fresh databases once with `createdb -h localhost onsale_main` and `createdb -h localhost onsale_analytics`. Otherwise the following Linux shell setup uses an isolated private socket and a new development cluster. Run it as a non-root user. Keep the printed directory path and reuse the generated config to restart with the same data.

```sh
export PATH="/usr/lib/postgresql/18/bin:$PATH"
dir=$(mktemp -d /tmp/onsale.XXXXXXXX)
echo "$dir"
initdb -D "$dir/data" -U postgres --auth=trust
pg_ctl -D "$dir/data" -o "-h '' -k $dir" -l "$dir/pg.log" -w start
createdb -h "$dir" -U postgres onsale_main
createdb -h "$dir" -U postgres onsale_analytics
sed -E "s|postgresql://localhost/(onsale_[a-z]+)|postgresql:///\1?host=$dir\&user=postgres|g" examples/onsale/cadre.toml > "$dir/cadre.toml"
export CADRE_CONFIG="$dir/cadre.toml"
```

With either setup, run the following commands. The seed is a single nonproduction transaction. Running it again preserves existing orders and show dates.

```sh
cargo run --offline -p onsale -- migrate
cargo run --offline -p onsale --bin onsale-seed
cargo run --offline -p onsale -- check
cargo run --offline -p onsale -- serve
```

`serve` runs HTTP, workers and scheduled tasks. To pause delivery, stop it and start `cargo run --offline -p onsale -- serve-http`. In another shell with the same configuration, run `cargo run --offline -p onsale -- worker` to process queued work. The root routine runs every minute. Use `cargo run --offline -p onsale -- cron` for routine-only operation. Stop the private cluster after the application exits with `pg_ctl -D "$dir/data" -m fast -w stop`.

## Walkthrough

Every synthetic address ends in `@onsale.test`. Use the development password `afterhours`. Sign out between roles or use separate browser profiles. The calendar exposes the links available to the current account.

1. Sign in as `host`. Enter **Box office** for Jetty Club and publish the Harbor Nights draft. You can also create a draft with a venue, UTC window, terms and separate Floor and Balcony prices and capacities. A blank gate email assigns the organizer's current gate crew. A specified email restricts the assignment to that crew member. Closing a sale ends outstanding holds.
2. As `buyer`, choose two Floor tickets for Harbor Nights. The total is €48.00. Pay with **Duplicate delivery**. There is one order. Open **My tickets** and refresh after the worker issues the tickets. Offer one to `friend@onsale.test`. Only the current owner sees a working token.
3. As `friend`, accept the offer in **My tickets**. The old token is void. The buyer retains the receipt and sees the transfer history. Messages appear in the local wallet inbox. No email leaves the application.
4. Sign in as `door` and `door2` in different profiles. Open the Harbor Nights gate. Enter the friend's new token on both. One admission succeeds and the other shows **Already used**. Try the old token for **Void**, or a valid token on the Low Tide gate for **Wrong event**. Staff see no token list. Only `door` is assigned Last Light.
5. As `host`, refund the unused ticket. The provider confirmation changes it from pending to refunded, returning €24.00 to the original payer and releasing one place if sales are open. Check the €48.00 sales, −€24.00 refunds and €24.00 net against the provider column. Send a buyer announcement to exercise delegated delivery.
6. As `ops`, inspect callback history, unmatched payments, refunds and projection lag. **Replay** records another attempt without duplicating a charge. **Reconcile & catch up** processes due captures, expires overdue holds, requeues outstanding work and requests a projection. **Rebuild report** replaces the reporting rows from the primary ledger. Refresh once the worker has run.
7. For late settlement choose **Delayed until expiry** on a fresh checkout. The simulator records a scheduled callback at the displayed deadline. The first due sweep or manual reconciliation records an unmatched capture and queues compensation. The expired hold cannot issue tickets. A declined attempt can be retried before expiry. The test clock exercises this without waiting.
8. Low Tide is live, Last Light has one place, Signal Perdu opens later and Palm Echo starts with no saleable allocation. The independent Radio Est accounts are `other` and `eastdoor`. They cannot operate Jetty Club shows. The sign-in page also accepts new buyer registrations.

## HTTP surfaces

| Route group | Caller and permission | Format |
| --- | --- | --- |
| GET `/`, `/events`, `/events/{slug}` | Public, optional managed session | HTML |
| GET `/app.css`, `/livez`, `/readyz` | Public | CSS, JSON probes |
| GET and POST `/login`, POST `/signup`, POST `/logout` | Guest CSRF on sign-in and signup, session CSRF on logout | HTML and forms |
| POST `/events/{slug}/holds`, GET `/checkout/{hold}`, POST `/checkout/{hold}/pay` | Signed-in buyer, checkout restricted to original payer | HTML and forms |
| GET `/tickets`, POST `/tickets/{ticket}/transfer`, POST `/transfers/{transfer}/accept` | Wallet owner, current holder or named recipient respectively | HTML and forms |
| GET and POST `/orgs/{org}/events`, POST `/{event}/publish`, `/close`, `/notify`, `/tickets/{ticket}/refund` below the event | Organizer manager with matching membership and nested event and ticket | HTML and forms |
| GET and POST `/gate/{event}` | Assigned gate user with live organizer membership | HTML and form |
| GET `/ops`, POST `/ops/replay/{callback}`, `/ops/reconcile`, `/ops/rebuild` | Operator | HTML and forms |
| GET `/api/v1/orgs/{org}/events/{event}`, POST `/events/{event}/holds` and GET `/orders/{hold}` under the same API prefix | Tenant-bound managed bearer, read or reserve grant and live manager membership. Status is scoped to the issuing partner. | JSON |
| POST `/hooks/payments` | Timestamped signed provider body | JSON |

All authenticated browser POSTs require session CSRF. API failures use HTTP status and problem JSON. A partner books against its managed account. The hold ID is the stable order lookup key before and after payment.

## Partner and signed callback example

Run in a second shell using the same `CADRE_CONFIG`. Start with a fresh seed. Low Tide is show 2 of organizer 1. The development key command returns a new credential. Keep the value private and reuse it for retries.

```sh
base=http://127.0.0.1:4105
api=$base/api/v1/orgs/1
key=$(cargo run --quiet --offline -p onsale --bin onsale-key)
auth="Authorization: Bearer $key"
curl -sS -H "$auth" "$api/events/2"
receipt=$(curl -sS -H "$auth" -H 'Idempotency-Key: demo-cart-1' \
  -H 'Content-Type: application/json' -d '{"floor":1,"balcony":1}' "$api/events/2/holds")
echo "$receipt"
hold=$(printf '%s' "$receipt" | python3 -c 'import json,sys; print(json.load(sys.stdin)["hold"])')
payload=$(printf '{"reference":"demo-%s","hold":%s,"amount":6000,"currency":"EUR","success":true}' "$hold" "$hold")
stamp=$(date +%s)
signature=$(printf '%s.%s' "$stamp" "$payload" | openssl dgst -sha256 -hmac 'onsale-development-payments-only-4105' -hex | awk '{print $NF}')
curl -sS -H "x-webhook-timestamp: $stamp" -H "x-webhook-signature: $signature" \
  -H 'Content-Type: application/json' --data-binary "$payload" "$base/hooks/payments"
curl -sS -H "$auth" "$api/orders/$hold"
```

Expect a €60.00 hold, a confirmed callback, then paid status and eventual issuance. Repeating the cart with the same key returns the saved receipt. Changing quantities with that key or changing a provider payload under the same reference returns 409. Signatures cover the exact timestamp, a dot and the raw bytes. The verifier accepts a five-minute clock tolerance.

## Boundaries and limitations

- `src/sales.rs` locks each event and its categories in ID order, checks all lines and snapshots prices. A cart contains one to eight tickets. Sales include opening and exclude closing. Holds expire at the earlier of ten minutes and sale close. Allocation and capture check time independently of cleanup.
- `src/payments.rs` handles local and signed captures through the same function. The local refund provider stores a unique operation confirmation in the primary transaction. This exercises durable retries and duplicate delivery with no live processor. The app has no seating, resale or escrow. Synthetic transfers trust the registered email and do not perform external mailbox verification.
- `src/work.rs` keeps issuance, refund confirmation and local notices idempotent. Broadcasts recheck the delegated organizer. Reporting replays immutable ledger IDs into a separate database, commits there and acknowledges on primary separately. A failure between commits is safe to retry. Both databases must be reachable at full startup. After startup, missing reporting storage shows as offline and leaves primary admission working. Restore reporting and request reconciliation. The projector scans the whole ledger and the pages target small local datasets.
- Seed credentials and the sample callback key are for development only. No external delivery, production secret setup or independent provider service is included.

## Cadre friction and checks

In `src/pages.rs`, the compiler caught an overlapping mutable borrow when the Topcoat loop retained each asynchronous database operation. The calendar, wallet and statement loaders now gather related records before rendering. Typed route bindings in `src/lib.rs` check dependencies and POST targets, but a validly typed ticket ID can still belong to another event. `src/forms.rs` checks that relation under the ticket lock. SQL row locks and reporting conflict clauses in `src/sales.rs` and `src/work.rs` need PostgreSQL execution to verify column and bind types. The compiler also cannot tell whether the embedded CSS was rebuilt.

```sh
(cd examples/onsale && tailwindcss -i styles.css -o app.css --minify)
cargo fmt -p onsale
cargo clippy --offline -p onsale --all-targets -- -D warnings
CADRE_REQUIRE_POSTGRES=1 cargo test --offline -p onsale
cargo run --offline -p onsale -- describe --json
```

Ran these checks, migration, seed twice, key creation, startup check and local HTTP serving. Three PostgreSQL tests passed. They cover schema parity, cookies and CSRF, live browser and bearer flows, provider signatures and replays, mixed-cart rollback, the last place race, transfer invalidation, competing scans and refunds, partial settlement, delayed compensation, assignment refusal, the scheduled sweep and repeated projection. The reporting outage test temporarily renames a table in an isolated test schema. The tests use the Dispatch-style PostgreSQL 18 helper in [shared test helper](../support/postgres.rs), Cadre's in-process router and an injected clock. The calendar was checked in Chrome at 390 and 1200 pixels. The three inherited Topcoat component usage snippets are ignored doctests. Workspace-wide integration and the frozen comparison are separate checks.
