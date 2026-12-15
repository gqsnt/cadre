# Beacon

Local incident response for two independent workspaces. [Fjord Mail](http://127.0.0.1:4106/status/fjord) has a public service page. Lumen Studio has a members-only page. The operator console, simulated monitor, pager, email inbox, and signed outbound receiver all run locally. No remote accounts or live messages are involved.

## Run locally

Use Rust 1.100.1 with the workspace dependencies cached, PostgreSQL 18, and an unprivileged user. The generated Tailwind 4.3.2 stylesheet is committed for offline builds. Run the following from the repository root in Bash. This creates a private PostgreSQL server with a Unix socket, two databases and a development config in a fresh directory.

```sh
export PATH="/usr/lib/postgresql/18/bin:$PATH"
export BEACON_DIR="$(mktemp -d /tmp/beacon.XXXXXXXX)"
export PGHOST="$BEACON_DIR" PGUSER=postgres
initdb -D "$BEACON_DIR/data" -U postgres --auth=trust
pg_ctl -D "$BEACON_DIR/data" -l "$BEACON_DIR/pg.log" -o "-h '' -k $BEACON_DIR" -w start
createdb beacon_main
createdb beacon_analytics
export CADRE_CONFIG="$BEACON_DIR/cadre.toml"
sed "s|postgresql://localhost/beacon_main|postgresql:///beacon_main?host=$BEACON_DIR\&user=postgres|;s|postgresql://localhost/beacon_analytics|postgresql:///beacon_analytics?host=$BEACON_DIR\&user=postgres|" examples/beacon/cadre.toml > "$CADRE_CONFIG"
echo "$CADRE_CONFIG"
cargo run --offline -p beacon -- migrate
cargo run --offline -p beacon --bin beacon-demo -- seed
cargo run --offline -p beacon -- check
cargo run --offline -p beacon -- serve
```

Open [Beacon](http://127.0.0.1:4106/). In other terminals export `CADRE_CONFIG` to the printed absolute path. The seed can run again and leaves existing workspaces alone. Restarting Beacon with that config retains sessions and data. Stop PostgreSQL with `pg_ctl -D "$BEACON_DIR/data" -w stop` after stopping the application. The same start command reopens that cluster. A preconfigured local server can instead use the two named databases in [cadre.toml](cadre.toml).

The development master key and provider secrets are local fixtures. Never deploy this configuration. The demo CLI refuses production profiles. Use disposable addresses and keep demo tokens private.

### Run processes separately

`serve` includes HTTP, workers, and routines. For separate processes use three terminals with the same config.

```sh
cargo run --offline -p beacon -- serve-http
cargo run --offline -p beacon -- worker
cargo run --offline -p beacon -- cron
```

With only HTTP running, pages and updates remain queued. Start the worker later to observe overdue checks. For reporting lag, run `worker --only beacon.deliver` in place of `worker`. Watch pending events in Operations, then run `cargo run --offline -p beacon -- worker --only beacon.project`. The minute sweep queues overdue work, reconciles maintenance state and finds unacknowledged reporting events. It uses the latest missed tick after downtime.

## Walk through an incident

All demo users have password `beacon-demo`. Use separate browser profiles for different responders.

| Workspace | Manager | Responders | Status |
| --- | --- | --- | --- |
| Fjord Mail · 1 | ada@beacon.example | lou@beacon.example, kim@beacon.example | [Public](http://127.0.0.1:4106/status/fjord) |
| Lumen Studio · 2 | sol@beacon.example | ivo@beacon.example, pia@beacon.example | [Members](http://127.0.0.1:4106/status/lumen) |

1. Sign in as Ada. Triage shows an 18-minute past outage, the Messaging rotation and a Platform gap covered by a manager. The seed installs a secondary override for 24 hours and regular shifts for seven days. In Settings, inspect the service mappings and choose **Unavailable** for the local receiver.
2. Run the monitor snippet below twice. One incident opens. Lou gets the first page. Leave it unacknowledged for five minutes and check Operations for Kim's override. Assigning a commander leaves the escalation timer running.
3. Sign in as Kim. Acknowledge and assign yourself as commander. Add a private diagnostic, then enter “Delivery is delayed” under Customer updates. Preview and publish. The private title and diagnostic never appear on the status page. Public impact reflects the last publication until a newer message is issued.
4. Subscribe to Email delivery on the status page with `reader@example.com`. Run `cargo run --offline -p beacon --bin beacon-demo -- inbox reader@example.com` and open the printed path on the Beacon origin. Confirm with the button. The link expires for confirmation after 24 hours. Once confirmed it also offers unsubscribe. Reopen the inbox after further publications to see deliveries.
5. Mark the incident identified, publish a cause summary, monitor recovery, then resolve with a final customer message. Unpublished incidents can close privately. The injected-clock test reproduces 14:32, 14:37, 14:48 and 15:21 UTC without waiting.
6. As Ada, restore the receiver to **Online**. The first failed attempt is retried up to twice, each eligible a minute after the previous attempt. A sweep can add delay. Use **Replay signed update** for a failed or sent webhook. The attempt log shows a duplicate acceptance on subsequent successful replay. Use **Rebuild report** to reapply immutable events in analytics.

### Send a signed signal

This Python 3 snippet signs the exact bytes with the development monitor secret. The integration ID selects the service and workspace. Reuse an event ID to retry. Increment both event ID and sequence to send a new failure. A new failure on an open fingerprint joins the incident. After resolution only a newer sequence can open another episode.

```sh
python3 - <<'PY'
import hashlib, hmac, json, time, urllib.request
body = json.dumps(dict(integration="fjord-mail", event="demo-1", sequence=1,
                       fingerprint="mail-delay", title="Email queue delay", severity=1)).encode()
stamp = str(int(time.time()))
signature = hmac.new(b"beacon-dev-monitor-inbound-secret-0001",
                     stamp.encode() + b"." + body, hashlib.sha256).hexdigest()
req = urllib.request.Request("http://127.0.0.1:4106/hooks/signals", body,
    {"Content-Type":"application/json", "X-Webhook-Timestamp":stamp,
     "X-Webhook-Signature":signature})
print(urllib.request.urlopen(req).read().decode())
PY
```

### Bearer API

Issue a key for Lou in Fjord Mail. `observer` in place of `key` issues a list-only credential. Reissuing rotates that label. Set the incident ID from the create response and use the latest revision from the list if it has changed.

```sh
TOKEN="$(cargo run --offline -p beacon --bin beacon-demo -- key)"
API=http://127.0.0.1:4106/api/v1/workspaces/1/incidents
curl -sS -H "Authorization: Bearer $TOKEN" "$API"
RESULT="$(curl -sS -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -H 'Idempotency-Key: api-create-1' -d '{"service":1,"title":"Delivery retries","fingerprint":"api-retry","severity":2}' "$API")"
ID="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["incident"])' <<<"$RESULT")"
curl -sS -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -H 'Idempotency-Key: api-ack-1' -d '{"revision":1}' "$API/$ID/acknowledge"
```

Commands return an incident ID and acknowledgement also returns the new revision. Repeat a command with the same key and payload for its original response. Cadre retains receipts for 24 hours. The operation, workspace, user, path arguments and validated input bind the receipt. A changed payload or stale revision returns 409. Credential and membership checks precede replay. List returns the latest 100 incidents. JSON bodies are limited to 8 KiB for create and signals, 4 KiB for acknowledgement.

## HTTP surfaces

| Route | Caller and permission | Format |
| --- | --- | --- |
| GET `/`, POST `/login` | Public directory and guest CSRF sign-in | HTML |
| POST `/logout` | Session holder with CSRF | HTML |
| GET `/status/{slug}` | Public or a live member for an internal site | HTML |
| POST `/status/{slug}/subscribe` | Public components only, guest CSRF | HTML |
| GET `/subscriptions/{token}`, POST suffixes `/confirm`, `/unsubscribe` | Mailbox capability and guest CSRF on writes | HTML |
| GET `/workspaces/{id}`, POST suffix `/incidents` | Session member, declare and page | HTML |
| GET/POST `/workspaces/{id}/incidents/{incident}` | Member for notes, assignment, acknowledgement and phases. Commander or manager for severity, publishing and resolution | HTML |
| GET/POST `/workspaces/{id}/settings` | Manager for teams, mappings, shifts, overrides, delays, maintenance and local channel | HTML |
| GET `/ops`, GET `/workspaces/{id}/ops` | Member. Short route redirects to first membership | HTML |
| POST `/workspaces/{id}/ops/replay/{delivery}`, `/workspaces/{id}/ops/rebuild` | Manager only | HTML |
| GET/POST `/api/v1/workspaces/{id}/incidents`, POST suffix `/{incident}/acknowledge` | Tenant bearer with list, declare or acknowledge scope and current membership | JSON |
| POST `/hooks/signals` | HMAC-SHA256 signed monitor body, five-minute tolerance | JSON |
| GET `/livez`, `/readyz`, `/app.css` | Public probes and stylesheet | JSON, CSS |

All session writes require session CSRF. Guest forms confer no workspace privilege. The local mailbox is a development CLI, separate from the public site.

## Decisions and limits

- All times use UTC. Shifts and maintenance include the start and exclude the end. Newest active override wins, then newest shift, then the first manager. Replace a shift or override by removing it and adding its replacement. Cancel future maintenance and add a new window to reschedule. New incidents capture their team, component and escalation delay.
- Workspace row locks serialize writes, including delivery claims against acknowledgement. Workers recheck active membership and episode state. A page already handed off stays in the attempt log. The local receiver signs and verifies bytes in process and persists a single acceptance per operation. This demo has one outbound channel per workspace. There is no remote network send, pager or real mailbox.
- Availability counts SEV 1 intervals from declaration or severity change to downgrade or resolution. The rolling 30-day workspace report clips intervals, unions overlaps and truncates to whole minutes. Planned work is calculated separately. History bars use 24-hour windows and only published impact plus maintenance.
- The primary transaction writes an immutable event and queues projection work. Analytics serializes rebuilds by workspace and uses the primary event ID as its key. A second primary transaction acknowledges only copied events. An interruption between commits is replayable. Runtime reporting failures leave operations available, with pending event counts and an unavailable message. Full server startup requires both databases.
- Seeded accounts and workspaces are fixed. User provisioning and membership administration are outside the console. The example uses small workspace lists and a single trusted monitoring provider. Confirmation links are bearer capabilities stored in the simulated inbox. Use synthetic data only.

## Verification and Cadre friction

```sh
(cd examples/beacon && tailwindcss -i styles.css -o app.css --minify)
export CADRE_REQUIRE_POSTGRES=1
cargo fmt -p beacon
cargo clippy --offline -p beacon --all-targets -- -D warnings
cargo test --offline -p beacon
cargo run --offline -p beacon -- describe --json
```

[Integration tests](tests/journey.rs) use a disposable PostgreSQL 18 server or isolated schemas on a dedicated `CADRE_TEST_POSTGRES_URL` test server. They cover schema parity, HTTP and CSS, session and guest CSRF, tenant isolation, duplicate signals, delayed workers, removed membership, early acknowledgement, overlap and maintenance, customer privacy, confirmation expiry, idempotent API and outbound retries, analytics interruption, lost acknowledgement and rebuild. The launcher smoke test and Chrome checks covered the directory, declaration, queue, incident, status, operations and settings at 390 and 1440 pixels. No remote provider was exercised.

- [Routes](src/lib.rs) bind typed dependencies and webhook verification. [Pages](src/pages.rs) use typed form targets. Rust caught a mutable database borrow held across deferred Topcoat loop rendering, so coverage is loaded before the view loop. The compiler cannot tell whether an application forgot to mount a routine or call the verifier. HTTP and worker tests exercise both.
- [Customer updates](src/incidents.rs) split the event from its details once. `Publish` and `Resolve` require distinct proofs of the same action. Preview stays internal. Resolving a private incident sends no public message. Resolving a published incident produces a final message. Tests check the actual form values and stored publications.
- [Authority checks](src/auth.rs) use managed identities and transaction proofs. Proofs do not serialize changes by themselves. PostgreSQL row locks, scoped queries and incident revisions cover races and nested IDs.
- [Work](src/work.rs) uses a durable latest-tick sweep. A restart test caught missed work with the skip policy. Distinct database handles are checked, but the boundary between commits and replay safety remain application responsibilities.

The button is adapted from Topcoat UI registry 0.12.1 under MIT. The coastal illustration, status bars and theme are local CSS.
