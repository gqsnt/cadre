# Borrow · a library of things

Members borrow physical equipment (cameras, instruments, camping kit) from two neighborhood
desks. A member reserves a **model** for one to fourteen days, and a transaction assigns one
**physical unit**. Staff check that unit out against the member reference, record the return
condition, open and close repairs, and schedule maintenance. There are no payments, fines,
shipping or public API.

Built on Cadre (SQLite, port 4104), Topcoat SSR, Toasty, Jiff and Tailwind 4.3.2 standalone.

## Prerequisites

- Rust 1.100.1 (workspace toolchain). Everything builds `--offline` from the vendored registry.
- `tailwindcss` 4.3.2 standalone on `PATH`, needed only after you change classes in `src/` or
  `styles.css`. The generated `app.css` is checked in, so Cargo builds do not need it.
- Optional: `sqlite3` to look at the local mailbox and the job outbox.

## Setup, seed, serve

Run these from `examples/borrow`. The config is `cadre.toml`: `borrow.db`, cookie base
`borrow_session`, origin `http://127.0.0.1:4104`.

```sh
cargo run --offline -p borrow -- migrate          # 1 app migration (also auto-applied in development)
cargo run --offline -p borrow --bin borrow-seed   # repeatable; refuses to run in production
cargo run --offline -p borrow -- serve            # HTTP + job workers + the lending sweep routine
```

To run the parts separately, use `-- serve-http`, `-- worker` (delivers notices and reminders)
and `-- cron` (runs `borrow.lending_sweep` every 5 minutes). Use `-- describe --json` to list
routes, jobs and routines. The data lives in `borrow.db`, so it survives a restart.

Rebuild the CSS after changing classes:

```sh
tailwindcss -i styles.css -o app.css --minify
```

### Demo accounts (development only)

The seed sets the password `borrow-demo-pass` for every account. It exists only in
`src/seed.rs`, and `borrow-seed` calls `require_non_production()` before it writes anything.

| Account | Role | Notes |
|---|---|---|
| `alice@borrow.test` | member `M-100001` | tent booked at West Desk next week (`BR-DEM-002`) |
| `bruno@borrow.test` | member `M-100002` | guitar `GTR-E-01` overdue since yesterday (`BR-DEM-001`) |
| `east@borrow.test` | staff, East Desk | |
| `west@borrow.test` | staff, West Desk | |

Seeded content:
- Two desks.
- Six models: a camera with two serials at East and a third at West, two music models and three camping models.
- One broken unit, `CAM-W-01`, with an open repair.
- An overdue loan and a future booking.

Dates are relative to the day of the first seed.

## Calendar rules (Europe/Paris)

- A booking covers local dates as a half-open interval `[pickup, return)` of 1–14 days. It must
  start within 120 days.
- Pickup runs 10:00–18:00 on the start day. A hold that is not collected by 18:00 expires.
  Expiry is enforced at the point of use (on the loans page, at checkout and when booking) even
  if no worker has run. The sweep then records it.
- The return is due **before 10:00** on the return day, and the next pickup opens at 10:00, so
  `[19,21)` and `[21,23)` can share a unit.
- Instants are stored in UTC and shown with the zone abbreviation (CET or CEST). Wall times are
  resolved with `unambiguous()`, so a skipped or repeated local time is rejected rather than
  guessed. 10:00 and 18:00 never fall in a Paris DST transition. Tests cover both the March and
  the October change.

## Role walkthrough (the brief's story)

1. **Find.** As a visitor, open `/catalog?start=…&end=…&category=camera&location=east-desk`. Each
   card says how many units at each desk are free for the chosen dates. `/items/fieldcam-x100`
   shows the specs, the kit list, a 21-day availability strip per desk with a legend, and
   alternatives. Visitors never see borrowers, pickup references or member references.
2. **Reserve.** Log in as Alice and reserve for the weekend at East Desk. You land on `/loans`
   with a pickup reference (`BR-XXX-XXX`). The unit is the first eligible serial in ID order. Once
   the worker runs, a confirmation appears in the **Mailbox** section.
3. **Collect.** On the pickup day, log in as `east@borrow.test`. `/desk?ref=BR-…` shows the
   booking. Enter the member reference from Alice's card (`M-100001`), tick the handover box and
   check out. A wrong member reference is refused and nothing is written.
4. **Return damaged.** In *Active loans*, choose *Damaged*, describe the damage, confirm and
   submit. The unit is marked Damaged, an open-ended repair is created, and a condition record is
   added. Every later booking on that serial is then moved to another free unit at the same desk
   (a "Changed unit" notice) or, if none is free, flagged **Needs attention** (an "Action needed"
   notice), and it shows on the desk page. A second submit of the same return says "Already
   returned" and changes nothing.
5. **Repair.** Open `/inventory`, then the serial, then *Close repair, make bookable*. The unit is
   Good again, and waiting bookings for that model at that desk are placed automatically. Staff
   can also choose *Try to assign a unit* or *Cancel and notify* on the desk.
6. **Expire.** Reserve something and do not collect it. After 18:00 on the pickup day, `/loans`
   shows "Expired uncollected" at once, checkout refuses it, and the sweep marks it expired and
   sends a "Hold expired" notice.
7. **Overdue.** Bruno sees an overdue banner, and new reservations are refused until the guitar
   is back. The sweep queues one reminder per overdue loan per Paris date. A reminder that runs
   after the return is dropped. Bookings on an overdue unit are moved or flagged on their pickup
   day.

## Routes

All forms are typed `Endpoint`s, as are all links and redirects. Every unsafe method checks
Origin and CSRF. Guests are redirected to `/login` on HTML GETs; other refusals render a branded
error page (`src/errors.rs`).

| Group | Route | Caller | Format | Guard / access | Authorization |
|---|---|---|---|---|---|
| Health | `GET /livez`, `GET /readyz` | anyone | JSON | public | — |
| Assets | `GET /assets/app.css` | anyone | CSS | none / public | — |
| Catalog | `GET /`, `GET /catalog`, `GET /items/{slug}` | visitors, members | HTML | session optional / public | counts only, no borrower data |
| Account | `GET /login`, `GET /signup` | guests | HTML | none / public | — |
| Account | `POST /login`, `POST /signup` | guests | HTML | none + guest CSRF + 10/min per IP | password hash, recheck in transaction |
| Account | `POST /logout` | signed in | HTML | session / authenticated | session CSRF |
| Member | `POST /items/{slug}/reserve` | members | HTML | session / authenticated | live user row, overdue check in transaction |
| Member | `GET /loans` | members | HTML | session / authenticated | own rows only |
| Member | `POST /loans/{reservation_id}/cancel` | owner | HTML | session / authenticated | `CancelReservation` proof (other member → 404, collected → 403) |
| Desk | `GET /desk` | staff | HTML | session / authenticated | `ViewDesk` on the assigned desk (member → 403) |
| Desk | `POST /desk/{location_id}/reservations/{id}/checkout`, `…/resolve`, `POST /desk/{location_id}/loans/{id}/return` | staff | HTML | session / authenticated | `OperateDesk` proof minted in the write transaction; nested IDs filtered by location (other desk → 404) |
| Inventory | `GET /inventory`, `GET /inventory/{location_id}/units/{unit_id}` | staff | HTML | session / authenticated | `ViewDesk` (other desk → 404) |
| Inventory | `POST /inventory/{location_id}/units`, `…/details`, `…/units/{unit_id}/maintenance`, `…/maintenance/{id}/complete` | staff | HTML | session / authenticated | `OperateDesk` proof, explicit confirmation |

## Data and concurrency

The tables are separate: `item_models`, `units`, `locations`, `reservations`, `loans`,
`condition_records`, `maintenance`, `reservation_events`, `notifications` and `overdue_marks`.
The migration is `migrations/0001_initial.sql`, verified against the Toasty models by
`tests/schema.rs`.

- **Assignment.** This happens in one primary write transaction (SQLite `BEGIN IMMEDIATE`). It
  scans the model's units at the desk in ID order and skips units that are not Good, units with
  an overlapping live booking or an active loan, and units with an open maintenance window or
  repair. An unreturned overdue loan blocks its unit at least through today. The chosen unit's
  `version` is bumped with a conditional write. Reservation status changes are conditional on
  `(id, version, status)`.
- **Database constraints.** Pickup references, serials, emails, member references, one loan per
  reservation, notification dedupe keys and overdue marks are all unique.
- **Effects in the same transaction.** Every change appends a `reservation_events` row and
  enqueues `SendNotice` in the same transaction. History is never deleted: a reassignment adds
  a `reassigned` event, and `condition_records` is append-only.
- **Checkout.** Checkout refuses a unit that still has an unreturned loan, even if an earlier
  step missed it.

## Local delivery and failure controls

- **Delivery.** The `borrow.send_notice` and `borrow.overdue_reminder` jobs write rows to
  `notifications`, shown in the Mailbox on `/loans`. Duplicate job delivery is harmless because
  the unique `dedupe_key` is `event:{id}` or `overdue:{reservation}:{date}`. Both jobs re-read
  current state: a confirmation for a booking that has moved on is skipped, and a reminder after
  the return is dropped.
- **Inspect.**

  ```sh
  sqlite3 borrow.db "select created_at, subject from notifications order by id desc limit 10"
  sqlite3 borrow.db "select job_name, state, attempt, last_error from cadre_outbox order by id desc limit 10"
  ```

- **Failure.** Stop the worker (`serve-http` only) and make changes: jobs wait in
  `cadre_outbox`, and the pages still enforce expiry. Start `-- worker` to catch up. Jobs that
  fail on a missing row are dead-lettered (`event_not_found`, `reservation_not_found`). They give
  up after 5 attempts, or after 72 h for notices and 24 h for reminders.

## Tests

```sh
cargo test --offline -p borrow
```

`tests/borrow.rs` drives the in-process HTTP harness with cookie jars, CSRF and a `TestClock`. It
covers:
- CLI `migrate`, `check` and `describe --json`.
- Restart persistence and seed repeatability.
- The stylesheet response and link, health checks and pagination.
- The full camera walkthrough: signup, adjacent booking, wrong member reference, checkout,
  damaged return with replacement, duplicate return, repair close and on-access expiry.
- Last-unit contention: two concurrent POSTs, one wins, the loser's form values are kept.
- DST boundaries, both in unit tests and over HTTP across 28 March 2027.
- Desk isolation and refusals: other desk → 404, member → 403, other member → 404, missing
  CSRF → 403.
- Overdue blocking, one reminder per local day, displacement, and a stale reminder after the
  return.
- Maintenance moving and flagging bookings, refusal of a window during an active loan, early
  close re-placing a booking, and a duplicate serial.

There are no sleeps.

## Limitations

- **No retirement.** Staff cannot retire units or create desks from the UI. Units are added and
  desk details edited in `/inventory`; desks come from the seed.
- **No reminder before the due date.** Only overdue reminders are sent.
- **Assignment does not repack.** A booking is moved only when its own unit stops fitting.
- **SQLite only.** The `BEGIN IMMEDIATE` writer lock serializes contention. Version-conditional
  writes are the portable guard, but the app was not run on PostgreSQL.
- **Session expiry.** Sessions last 24 h (the Cadre default), so desk staff log in each day.

## Cadre friction (observed while building)

- **Statements in `view!`.** The `view!` macro accepts only `let` statements and view nodes:
  expression statements (`vec.push(..)`, `x.retain(..)`), `continue` and early `return` fail with
  "expected view node". It also needs a `cx` binding in scope and moves captured values into its
  future. Every page is therefore a thin `view! { let page = x_page(..).await?; (page) }` wrapper
  around a plain `async fn -> Result<ViewHandle>` (`src/handlers/catalog.rs`, `desk.rs`,
  `inventory.rs`, `member.rs`). Shared views return `ViewHandle` via `.first().await`
  (`src/ui.rs`). An `impl View` cannot be interpolated as `(child)`; the compiler reported the
  missing `NodeViewParts` impl, but nothing pointed at the `.first().await` fix.
- **Duplicate `class` attributes.** Repeated `class=` attributes are not merged, so combined
  classes are built with `format!` (`src/ui.rs`).
- **No CSS format.** `Format` has only `Html` and `Json`, so the CSS route declares `Html` for its
  error format (`src/lib.rs`). The response itself is `text/css` from `Css<…>`.
- **No clock on `Cx`.** There is no `cx.now_utc()`. The request clock is `cadre::data::now_utc(cx)`
  (wrapped in `handlers::now`), while transactions have `tx.now_utc()`.
- **`flash_fields!` field lists.** Every form field must be listed or skipped. The compiler caught
  a missing `skip { confirm }` as "pattern requires `..`", which is not obviously a flash
  allowlist error.
- **Bare 401 by default.** Guests get a plain 401 on HTML GETs until
  `html_unauthorized_redirect` is installed through an `HttpExtension` (`src/errors.rs`). That
  took a search through other examples to find.
- **What the compiler caught.** Typed captures (`url((LocationId, ReservationId))` and
  single-parameter `url(slug)`), handler dependency tuples, an `Option<String>` field in
  `flash_fields!`, a missing `CxExt` import for `cx.flash()`, `RouteUrl<Post>` having no
  `Display` (so forms must use `form_attrs()`), and the `HtmlErrorRenderer` and `Resource`
  signatures. **What it missed.** Session TTL across test clock jumps (a runtime 401), whether
  the hand-written migration matched the models (checked at test time by
  `verify_schema_matches_migrations`), and the 401-versus-redirect behavior.
