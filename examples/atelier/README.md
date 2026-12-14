# Atelier · a neighbourhood workshop studio

Atelier is a single studio in Paris (Europe/Paris) that runs free small-group classes in
ceramics, photography, woodworking and cooking. Members reserve seats, join waiting lists with
explicit automatic-promotion consent, cancel, and get notices in a local mailbox. Instructors
open their own rosters, take attendance and cancel classes. Managers edit instructors, workshops
and dated classes, assign instructors and change capacity.

There are no payments, tenants, REST API or custom HTTP extensions. Email is never sent: the
"provider" is the `mailbox_messages` table, read at `/mailbox`.

## Prerequisites

- Rust 1.100.1 (edition 2024) and the workspace's vendored/offline crates
- `tailwindcss` 4.3.2 standalone binary on `PATH` (only to rebuild `app.css`; the generated
  file is committed, so Cargo builds work offline without it)
- A system time-zone database (`/usr/share/zoneinfo`) for Europe/Paris. Without it, times fall
  back to a fixed UTC+1 offset (`src/time.rs`).

## Setup, seed, serve, worker, test

All commands run from `examples/atelier` (the config file `cadre.toml` lives here).

```sh
export CARGO_BUILD_JOBS=3 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0

# Optional, after changing classes in src/**/*.rs or styles.css:
tailwindcss -i styles.css -o app.css --minify

cargo run --offline -p atelier -- migrate          # creates ./atelier.db (1 app migration)
cargo run --offline -p atelier --bin atelier-seed  # demo content dated relative to "now"
cargo run --offline -p atelier -- serve            # HTTP on http://127.0.0.1:4101 + worker + routines
```

`serve` runs HTTP, the job worker and the routine scheduler in one process. To split them:

```sh
cargo run --offline -p atelier -- serve-http   # pages only; notices stay queued
cargo run --offline -p atelier -- worker       # delivers queued notices to the mailbox
cargo run --offline -p atelier -- cron         # runs atelier.reminder_sweep every 15 minutes
```

The seed is repeatable: a second run prints `Atelier demo already present; nothing changed.`
It refuses to run in production. To start over, stop the server, delete `atelier.db*` and seed
again (dates are relative to the moment you seed).

Verification:

```sh
cargo fmt -p atelier
cargo clippy --offline -p atelier --all-targets -- -D warnings
cargo test --offline -p atelier
cargo run --offline -p atelier -- describe --json
```

### Demo accounts (development only)

Every seeded account uses the development password `atelier-demo-2026`
(`src/seed.rs`, `DEMO_PASSWORD`). It exists only in the seed command and tests.

| Account | Role |
| --- | --- |
| `claire@atelier.test` | Studio manager |
| `mina@atelier.test` | Instructor (ceramics: Wheel basics, Hand-building) |
| `jules@atelier.test` | Instructor (Street portraits, Spoon carving) |
| `ana@`, `ben@`, `chloe@`, `dev@atelier.test` | Members |

Inès Laurent (Sourdough at home) is an instructor profile without an account.

Seeded situations, relative to the seed time: Saturday 10:00 Wheel basics with **one seat
left**; Saturday 14:30 Wheel basics **full with Dev waiting**; a Street portraits class
**tomorrow at 18:00** (inside the 24-hour reminder window, Ana booked); a Spoon carving date
**cancelled** by the studio; two **past** classes with attendance recorded; and two further
weeks of dates for pagination.

## Role walkthrough

1. **Guest.** Open `/`. The programme reads by day in Paris time. In *Programme*, pick
   *Ceramics* and Saturday's date chip. Open *Mina Okafor*, then *Wheel basics*. Each date
   says *Last seat available*, *Full · 1 waiting*, *Cancelled* or *N of M seats available* in
   words. Click *Join free to book* on the 10:00 date. The signup form carries the workshop and
   date, and after signup you return to that date (highlighted) and are signed in.
2. **Reserve the last seat.** Click *Reserve a seat*. You land on *My bookings* (upcoming,
   waiting, past and closed, with a sticky summary bar on phones). The class is now full.
3. **Second member queues.** Sign in as `ana@atelier.test`. The 10:00 date now offers *Join the
   waiting list* with a required consent checkbox. Without the tick you get a field error. With
   it you see *You are number 1 on the waiting list*.
4. **First member cancels.** As the first member, choose *Cancel my seat*. In the same
   transaction Ana is promoted, which shows under her *Upcoming*. Once the worker runs, her
   *Mailbox* contains *A seat opened: you are booked for Wheel basics*.
5. **Rosters.** Sign in as `mina@atelier.test` and open *Teaching*, then the class. You see the
   confirmed list, the queue in promotion order, attendance controls once the class starts, and
   the cancel form. As `jules@atelier.test`, the same URL returns **403** with an explanation.
   Members get the same 403, and `/manage` refuses non-managers.
6. **Manager.** Sign in as `claire@atelier.test`. *Studio admin* schedules dates (Paris date +
   time; DST-skipped/repeated times are refused), edits workshops and instructors (linking an
   account turns it into an instructor), and edits a class's instructor, time (only while
   nobody is booked) or capacity (refused below confirmed; increases promote the queue first).
   From a roster, *Cancel class and inform everyone* closes confirmed and waiting rows together,
   promotes nobody, and queues one cancellation notice each.

## Routes

From `describe`. Every form is CSRF-protected: guest CSRF on `/login` and `/signup`, session
CSRF on all authenticated POSTs. All pages are HTML.

| Group | Routes | Caller | Guard / access | Authority |
| --- | --- | --- | --- | --- |
| Health | `GET /livez`, `GET /readyz` | probes | none / public | – |
| Asset | `GET /assets/app.css` | browsers | none / public | – (served as `text/css`) |
| Programme | `GET /`, `/workshops`, `/workshops/{slug}`, `/instructors/{slug}` | anyone | session / public | session optional, used to personalise actions |
| Account | `GET /login`, `GET /signup`, `POST /login`, `POST /signup` | guests | none / public + guest CSRF + 10/min/IP | – |
| | `POST /logout` | signed in | session / authenticated | – |
| Member | `POST /classes/{id}/reserve`, `/classes/{id}/waitlist` | any account | session / authenticated | `BookSeat` (not the class's own instructor) |
| | `POST /bookings/{id}/cancel`, `/bookings/{id}/leave` | owner | session / authenticated | `ChangeOwnBooking` (others' bookings → 404) |
| | `GET /bookings`, `GET /mailbox` | signed in | session / authenticated | own rows only |
| Teaching | `GET /teach` | instructors, managers | session / authenticated | `ViewTeaching` |
| | `GET /teach/classes/{id}` | class instructor, managers | session / authenticated | `ViewRoster` (403 otherwise) |
| | `POST /teach/classes/{id}/attendance/{booking}`, `POST /teach/classes/{id}/cancel` | same | session / authenticated | `RecordAttendance`, `CancelClass` (rechecked in the write tx) |
| Admin | `GET /manage`, `GET\|POST /manage/{instructors,workshops,classes}/{id}`, `POST /manage/{instructors,workshops,classes}` | managers | session / authenticated | `ViewStudio` / `ManageStudio` (rechecked in the write tx) |

Guests who open a member page are redirected to `/login`. Refusals render a branded page that
explains the rule (`src/views.rs`, `AtelierErrorPage`).

## How state changes stay correct

- **Model.** `instructors`, `workshops`, `class_sessions` (dated class: `starts_at`/`ends_at`
  UTC, `capacity`, `status`, `version`) and `bookings` are separate tables.
  `bookings.active_slot` is `s{session}:u{user}` while a booking is confirmed or waiting and
  NULL otherwise. A unique index on it enforces one active booking per member and class. SQL
  `CHECK`s enforce `capacity > 0`, `ends_at > starts_at` and the enum values.
- **Seat decisions** (`src/booking.rs`) run in one primary write transaction. They re-read
  the class, count seats and claim the class row with a version compare-and-set
  (`claim_session`). A conflicting writer gets *Busy, try again*, never an overbooking.
  Reservations only succeed while a seat is free **and nobody is queued** (queue before
  walk-ins). When full, the page offers the waiting list separately.
- **Promotion** happens on cancellation and on capacity increase. It goes in order of
  `joined_at`, then booking ID, and each move is a conditional `Waiting → Confirmed` update.
  Cancelling a class closes confirmed and waiting rows together and never promotes.
- **Start-time boundary.** At `now >= starts_at`, reserve, queue, cancel, leave and capacity
  changes are refused, and attendance opens. This is checked on the operation itself, not by a
  job.
- **Notices** (`atelier.send_notice`) are enqueued in the same transaction as the change
  (confirmation, promotion, class cancellation). The worker re-reads current state before
  delivery. A confirmation for a booking that has since been cancelled, or a reminder for a
  class that was cancelled or has already started, is skipped as *stale*. Delivery inserts into
  `mailbox_messages` with the unique key `{notice}:{booking}`, so duplicate delivery is a no-op.
- **Reminders.** The root routine `atelier.reminder_sweep` (every 15 min, exclusive lease,
  durable cursor) finds confirmed bookings in scheduled classes starting within 24 hours. In
  one transaction it marks `reminder_queued_at` (conditionally) and enqueues exactly one reminder
  each.
- **Time.** UTC instants are stored. Everything is shown as "Paris time (CET/CEST)". Manager
  inputs are a Paris calendar date and wall time, and times skipped or repeated by DST are
  rejected rather than guessed. The clock is the injected one (`tx.now_utc()`,
  `now_utc(cx)`, `cx.now_utc()` in jobs).

## Local delivery and failure controls

- **Where mail goes:** `/mailbox` for the signed-in account. Nothing leaves the machine.
- **See work waiting:** run `serve-http` alone, then book a seat. The booking is confirmed, but
  the mailbox stays empty until you start `worker`. Jobs live in the `cadre_outbox` table of
  `atelier.db` (inspect with any SQLite client).
- **Stale and duplicate work:** cancel a booking before the worker runs. Its queued confirmation
  is acknowledged without delivering anything. Re-running delivery for an already delivered
  notice changes nothing.
- **Dead letters:** a notice whose booking, class, user or workshop row has disappeared
  dead-letters with a stable reason (`booking_not_found`, …). `MAX_AGE` is 48 h and
  `MAX_ATTEMPTS` 5.
- **Reminders without a worker:** the sweep only queues reminders. If no worker runs before the
  class starts, the late reminder is dropped as stale instead of being sent after the start.

## Expected test results

`cargo test --offline -p atelier` runs 1 unit test and 13 integration tests (`tests/atelier.rs`),
all through the in-process HTTP router with per-client cookie jars and a `TestClock`. Last run:
**14 passed, 0 failed** (1 unit + 13 integration; 3 button doc examples ignored). They cover:

- fresh migrations via the CLI, migration/model parity and embedded migration files
- `describe --json`, and the stylesheet response and link
- blank-install registration
- the full walkthrough above, including 401→login redirect, 403 roster and admin refusals,
  and 404 for another member's booking
- **simultaneous last-seat submissions** (`tokio::join!`, exactly one confirmed)
- **FIFO with exact ties** broken by ID, and capacity-increase promotion
- capacity below confirmed refused with old input preserved; DST-ambiguous input refused
- **repeated cancellation** (second request changes nothing, one promotion, one mail)
- **class cancellation** (no promotion, everyone informed, repeat explained)
- **stale reminders** (cancelled class and post-start wake-up) and once-only reminder queueing
- the **start-time boundary** (one second before vs. exactly at start, plus attendance)
- manager create flows, slug conflicts and account linking
- SQL `CHECK` / unique constraints rejecting invalid rows

## Limitations

- Programme filtering and pagination happen in memory over upcoming classes (page size 8).
  That is fine for one studio, but not for thousands of classes.
- Waiting requires consent to automatic promotion. There is no "notify me only" queue.
- Moving a class's time is refused while anyone is booked or waiting. Cancel with a reason and
  schedule a new date instead.
- No password reset, profile editing or account deletion. Instructor profiles are not deleted
  (only edited).
- The phone/desktop check was a manual headless-Chrome look at home, a workshop page and
  bookings (390 px and 1280 px). No automated visual or accessibility audit was run.

## Cadre friction (observed while building this app)

- **`view!` accepts only `let` statements.** A plain statement such as
  `identity.authorize_read(ViewRoster, &taught)?;` fails with "expected view node". It had to be
  written `let _proof = …?;` (`src/handlers/teach.rs`, `src/handlers/manage.rs`). Loops that push
  into a `Vec` needed a `let rows = { … };` block (`src/handlers/public.rs`, `workshop`).
- **Every `view!` needs a `cx` binding**, even in pure helpers, so `listing_row`, `programme`,
  `empty_state` and `field_errors` take an otherwise unused `cx` (`src/views.rs`). The error was
  a confusing `cannot find value cx`.
- **`Format` has only `Html` and `Json`.** The CSS route is declared `.format(Format::Html)`, and
  `describe` lists `/assets/app.css` as `html` even though it serves `text/css` (`src/lib.rs`).
- **Scattered paths:** `FlashForm` lives at `cadre::forms::FlashForm`, `FormAttrs` at
  `cadre::route::FormAttrs` and `HtmlErrorRenderer` at `cadre::forms`. The error renderer and
  unauthorized redirect are not on the app builder but need an `HttpExtension` plus
  `.extend::<AtelierHttp>()` (`src/lib.rs`).
- **`RouteUrl<Post>` is not `Display`** (only `RouteUrl<Get>` is), so tests use `.as_str()`.
- **Single-site identity:** `IdentityLoader` requires a `TenantId` and `Membership` even without
  tenants. `StudioId` is inert, `Membership = ()` and `load_membership` returns `None`
  (`src/auth.rs`). Because `TenantAction` needs a membership, manager actions use a unit
  `Studio` resource with ordinary `Action`s.
- **Toasty gaps:** there is no partial unique index (hence the nullable unique `active_slot`)
  and no column-to-column filter (so no `confirmed < capacity` conditional update). The seat
  guard is a version CAS on the class row inside the serialized write transaction. Extra SQL
  `CHECK`s in the migration were accepted by `verify_schema_matches_migrations`.
- **What the compiler caught:** `ok_or_else(not_found)` returning `NotFoundError` where
  `cadre::Error` was needed; `flash_fields!` forcing every field to be listed or `skip`ped
  (password included); passing `FormAttrs` where `Attributes` was expected; `Auth` being `Copy`
  (clippy).
- **What it missed:** a GET handler on an `Access::Authenticated` route that forgets
  `authorize_read` would show admin pages to members. Only the tests guard this. A test that
  read through a second `Db` handle while a write `Tx` was open deadlocked silently on SQLite
  instead of erroring.

## Assets

The illustrations in `src/art.rs` (hero, the four crafts, empty state) are original inline SVG
drawn for this example. `src/button.rs` is adapted from topcoat-ui-registry 0.12.1 (MIT).
There are no fonts, images or network assets. The serif face is the system's
(Iowan/Palatino/Georgia).
