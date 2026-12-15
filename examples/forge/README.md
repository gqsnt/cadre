# Forge

Forge is a release desk for reviewed software metadata. The public changelog reads immutable production snapshots from public repositories. A repository simulator reports build outcomes. Forge never executes code, performs builds, deploys artifacts or sends external messages.

## Run locally

Use Rust 1.100.1, the workspace's cached Cargo dependencies, PostgreSQL 18 and Python 3.11+ for the optional simulator. The app binds to [127.0.0.1:4107](http://127.0.0.1:4107) and uses the cookie base `forge_session`. Run the following in `examples/forge`. The default database URL is `postgresql://localhost/forge_main`. Use a dedicated local database with schema creation privileges.

```sh
createdb -h localhost forge_main
cargo run --offline -p forge -- migrate
cargo run --offline -p forge --bin forge-seed
cargo run --offline -p forge -- check
cargo run --offline -p forge -- serve
```

For a private Unix-socket cluster instead, use this setup **in place of** `createdb`. Keep the shell environment for all Forge commands. The new directory is private to your account.

```sh
export PATH="/usr/lib/postgresql/18/bin:$PATH"
export FORGE_ROOT=$(mktemp -d /tmp/forge.XXXXXXXX)
initdb -D "$FORGE_ROOT/db" -U postgres --auth=trust
pg_ctl -D "$FORGE_ROOT/db" -l "$FORGE_ROOT/log" -o "-h '' -k $FORGE_ROOT" -w start
export CADRE_CONFIG="$FORGE_ROOT/cadre.toml"
sed "s|postgresql://localhost/forge_main|postgresql:///postgres?host=$FORGE_ROOT\\&user=postgres|" cadre.toml > "$CADRE_CONFIG"
```

Stop a temporary server after stopping Forge with `pg_ctl -D "$FORGE_ROOT/db" -m fast -w stop`. Keep that directory to restart with the same data. The seed transaction is a no-op once organizations exist. It refuses production. The development credentials belong only in this isolated demo.

`serve` runs HTTP, workers and scheduled routines together. For separate processes use `cargo run --offline -p forge -- serve-http` and `cargo run --offline -p forge -- worker` in two shells with the same configuration. To isolate one task use `worker --only job:forge.notify`, `worker --only job:forge.publish` or `cron --only routine:forge.due`. The due sweep and both job consumers are required for automatic publication and delivery. A past-due schedule shows up in Operations when workers stop.

## Walk through a production release

The fixtures include Northline / Switchyard (org 1, project 1, public production), Halftone / Inkwell (org 2, project 2, private), production history and an internal staging release. Use the same development password `forge-demo` for the following addresses. Prefix each address with `print.` for the separate Halftone team. Sign out between roles or use separate browser profiles.

| Account | Role | What to try |
| --- | --- | --- |
| mina@forge.test | Author | Create and revise drafts, request review |
| theo@forge.test, iris@forge.test, kai@forge.test | Reviewers | Open Reviews and approve or request changes |
| luca@forge.test | Manager | Schedule, publish now, cancel or retry |
| ada@forge.test | Admin | Manage membership, environments, integration and failure simulation |

1. Sign in as Mina. Open **New release**, enter `2.4.0`, production, commit `11ccf04` and release notes. The existing 2.4.0 belongs to staging. Create the draft and request review.
2. Approve as Theo and Iris in **Reviews**. As Mina, edit the commit to `22ccf04` and save. Compare the two revisions. Only votes on the current revision count. Request review again.
3. Simulate an old success, then a failed retry followed by two older events. The release page should still show attempt 2 failed. Finish with a fresh success and its exact replay.

```sh
python3 repository.py 1 11ccf04 301 1 1 success
python3 repository.py 1 22ccf04 302 2 2 failure
python3 repository.py 1 22ccf04 302 2 1 success
python3 repository.py 1 22ccf04 302 1 9 success
python3 repository.py 1 22ccf04 302 2 3 success
python3 repository.py 1 22ccf04 302 2 3 success
```

4. Theo and Iris approve again. As Luca, schedule a few minutes ahead in **UTC**. In Ada's project settings, set Theo's role to **revoked** before the deadline. After the next minute sweep, refresh Operations. The attempt should show **blocked** with only one current approval.
5. Kai approves the same revision. As Luca, reschedule for a future UTC minute. After the worker runs, the release appears once on the public changelog. Revoking the initiating manager, disabling the environment or reporting a newer failed build also blocks queued work. A requested change needs a new revision. Cancelling closes the entire release.
6. To test delivery failure, enable **Simulate notification failure** as Ada before publishing. The local notice in Operations fails while the publication stays visible. Disable the switch, then use **Retry notice** as Luca. The notice keeps its ID, increments its attempt count and becomes delivered. Its persisted message and status are the local delivery record.

The simulator sends only to loopback. Its arguments are project, commit, numeric run ID, attempt, sequence and result (`running`, `success`, `failure`). Use increasing run IDs per project and sequence numbers within each attempt. A run stays bound to its first commit. Each signed event is stored once by project/run/attempt/sequence. Contradictory duplicates return 409. The latest tuple for the exact digest wins. HMAC-SHA256 covers Unix seconds, a dot and the raw JSON body. Cadre checks `X-Webhook-Timestamp` and `X-Webhook-Signature` with a five-minute tolerance. The demo models one repository provider across projects. An admin can disable reception for their project.

## API

Generate a development key for Mina's project. The command replaces that label's previous key and writes the new 24-hour credential once to standard output. Use `read` instead of `drafts` for read-only access. Keep the key local.

```sh
KEY=$(cargo run --offline -p forge --bin forge-key -- drafts)
URL=http://127.0.0.1:4107/api/v1/orgs/1/projects/1/releases
curl -sS -H "Authorization: Bearer $KEY" "$URL"
curl -sS -H "Authorization: Bearer $KEY" -H 'Idempotency-Key: map-250' \
  -H 'Content-Type: application/json' \
  -d '{"version":"2.5.0","target":"production","commit":"3f120aa","notes":"New station entrances."}' "$URL"
```

GET returns at most 50 releases by descending ID. Pass `?before=ID` to continue. POST returns 201 with `id`, `revision` and `status`. Retrying the same payload and key returns the same receipt for 24 hours. Scope includes operation, org, project and user, with live authorization before lookup. Different input under the same key returns 409. Invalid credentials give 401, a read-only key on POST gives 403 and an unavailable project gives 404. The JSON body limit is 16 KiB. Versions are three numeric components, commits 7–64 lowercase hex characters, notes 1–4000 characters and target either staging or production.

## Routes and authorization

[Edit, review and scheduling](src/handlers.rs) use a shared [transactional lookup](src/auth.rs) for the project and release. A command receives the checked aggregate through `Proof`. The client supplies a revision separately. An outdated edit or a concurrent insert at that revision returns 409. A failed insert rolls back the release head and audit changes. Publication workers still verify the manager assignment generation and release state.

`P` stands for `/orgs/{org}/projects/{project}`. All session mutations require session CSRF. Login uses guest CSRF. The public and session pages use Topcoat HTML. Browser forms post URL-encoded fields and redirect after success.

| Method and path | Caller and permission | Format |
| --- | --- | --- |
| GET / and /changelog/{project} | Public production history | HTML |
| GET /app.css | Public | CSS |
| GET /livez and /readyz | Public probes | JSON |
| GET and POST /login, POST /logout | Guest sign-in, session sign-out | HTML and forms |
| GET /orgs/{org}/projects, /releases/{id}, /reviews, /operations | Current members, restricted to live project assignments | HTML |
| GET and POST P/settings, POST P/members/{user} | Project admin, other members only for role changes | HTML and forms |
| POST P/releases, P/releases/{id}/edit and /request | Author, own revisions only | Forms |
| POST P/releases/{id}/review | Non-author reviewer | Form |
| POST P/releases/{id}/manage, P/notices/{notice}/retry | Manager | Forms |
| GET and POST /api/v1/orgs/{org}/projects/{project}/releases | Project-scoped bearer, draft creation additionally requires current author role and write grant | JSON |
| POST /hooks/builds | Signed provider, connected project, 2 KiB limit | JSON |

## Consistency and Cadre friction

- [src/domain.rs](src/domain.rs) serializes mutations on the project row using PostgreSQL `FOR UPDATE`. Nested IDs are checked under the lock. Narrow [action proofs](src/auth.rs) distinguish creation, editing and management. Each role change advances the grant generation, so restoring a grant cannot resurrect earlier votes. [Migration 2](migrations/0002_integrity.sql) adds foreign keys, one pending schedule per release and append-only revision, audit and publication records.
- [src/jobs.rs](src/jobs.rs) sweeps up to 100 due rows per minute. A durable cursor runs the latest missed tick. Overdue rows stay eligible. Claim and delegated enqueue commit together, with another wake after five minutes for stalled work. Both manual and scheduled paths call the same publication checks. A successful transaction writes one snapshot per project, target and version, an audit entry and one queued notice. An old notice attempt cannot consume a new retry.
- The compiler caught a mutable database borrow retained across Topcoat loop iterations. [src/views.rs](src/views.rs) loads collections before rendering. Typed route bindings check handler dependencies, but Rust cannot prove that a bare release ID belongs to an active member's project. The unscoped detail page explicitly checks both layers. The delegated write API returns an error on lost authority. The worker distinguishes terminal authorization refusals from retryable database errors to persist an actionable block.
- The fixture uses fixed accounts, two environment names and one role per project member. Admins can revoke, restore and reassign existing people. Imported history has an import audit entry. The UI lists complete project histories and uses project-wide locks suitable for a small team. The local simulator, fixed fixture directory and notification log are development tools. There is no live integration.

## Verification

Run from this directory. The checked-in stylesheet permits offline builds. Rebuild with Tailwind standalone 4.3.2 when editing sources. The button and theme derive from the supplied Topcoat UI 0.12.1 starter (MIT). The branch graphic, wordmark and page styling are local.

```sh
export CADRE_REQUIRE_POSTGRES=1
cargo fmt -p forge
tailwindcss -i styles.css -o app.css --minify
cargo clippy --offline -p forge --all-targets -- -D warnings
cargo test --offline -p forge
cargo run --offline -p forge -- describe --json
```

[tests/forge.rs](tests/forge.rs) uses an injected clock, isolated Cadre schemas, actual cookies and HTTP requests, the job runner and a temporary PostgreSQL 18 cluster. The server helper follows Dispatch's pattern and looks in `/usr/lib/postgresql/18/bin`. An alternative `CADRE_TEST_POSTGRES_URL` must point to a dedicated scratch server that permits schema creation. Checks cover schema parity, repeated seeding, CSS, tenant isolation, duplicate votes, stale builds and edits, lost grants, publication races, independent delivery retry, scoped API replay and refusal. Local smoke verification also exercised both migrations, the seed binary, check, serve, signed simulator replay, API key issuance, process restart and retrieval of persisted data. Workspace-wide integration is separate.
