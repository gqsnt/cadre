# Commons · local discussion groups

Commons is a neighbourhood forum on Cadre and SQLite. Neighbours use one account across independent groups. The demo has a public gardening group, **Riverside Seed Exchange**, and a private building committee, **Elm Court Building Committee**, so you can check the visibility rules directly.

There is no real-time chat, recommendation engine, federation or custom auth backend. Nothing leaves the machine: invitations appear in the invitee's Commons inbox, and no email is sent.

## Prerequisites

- Rust 1.100.1 (edition 2024), working offline against the workspace `Cargo.lock`.
- Tailwind CSS 4.3.2 standalone (`tailwindcss` on `PATH`). You need it only after you change Rust markup or `styles.css`. The generated `app.css` is committed and embedded with `include_str!`, so offline Cargo builds never need it.
- No external accounts, services or network assets.

## Setup, seed, serve, worker, test

Run all commands from `examples/commons`. Port **4103**. Database `commons.db`, next to `cadre.toml`. Session cookie base `commons_session`.

```sh
export CARGO_BUILD_JOBS=3 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0

cargo run --offline -p commons -- migrate          # versioned SQL migration 0001
cargo run --offline -p commons --bin commons-seed  # demo neighbourhood; safe to rerun
cargo run --offline -p commons -- serve            # serve: HTTP + jobs + routines on 127.0.0.1:4103
cargo run --offline -p commons -- serve-http       # HTTP only (jobs wait in the outbox)
cargo run --offline -p commons -- worker           # deliver queued notifications
cargo run --offline -p commons -- cron --only routine:commons.expire_invites
cargo run --offline -p commons -- describe --json  # plan: 37 routes, 1 job, 3 routines

cargo fmt -p commons
cargo clippy --offline -p commons --all-targets -- -D warnings
cargo test --offline -p commons

tailwindcss -i styles.css -o app.css --minify      # after changing markup or styles.css
```

`commons-seed` refuses to run in production (`require_non_production`). On a second run it prints `Commons demo already present; nothing changed.` Every synthetic account uses the password **`commons-demo`**. The password exists only in the seed (`src/seed.rs`) and the tests.

| Account | Role in the demo |
| --- | --- |
| `rosa@commons.test` | Owner of the seed exchange |
| `sam@commons.test` | Moderator of the seed exchange; plain member of the committee |
| `li_wei@commons.test` | Seed exchange member; reported a post |
| `priya@commons.test` | Owner and only moderator of the committee; seed exchange member (author of the reported post) |
| `tom@commons.test` | Committee member |
| `olu@commons.test` | Newcomer: no groups, a **pending** committee invitation (46 h left) |
| `mara@commons.test` | Outsider: no groups, an **expired** committee invitation |

On a blank database, `/signup` creates the first account, and the home page shows an empty state that points to the seed command.

## Role walkthrough

1. **Outsider (signed out).** `/` lists only the seed exchange, with member, topic and activity counts. The committee's name, threads and counts appear nowhere: `/groups/elm-court-committee` and `/threads/5` return 404, `/search?q=boiler` finds nothing, and `/people/tom` shows no committee activity.
2. **Olu joins and replies.** Sign in as Olu, open *Riverside Seed Exchange* and choose **Join this group**. A confirmation page explains what joining means; nothing changes until you press **Join Riverside Seed Exchange**. On *Tomato seed swap*, use **Quote & reply** on Li's post and write `Count me in, @li_wei!`. Li gets one inbox entry, even though Olu both quoted and mentioned them. A self-mention notifies nobody.
3. **Olu accepts the private invitation.** `/inbox` lists the committee invitation. **Review** opens `/invites/{id}`, a deliberate confirmation. **Accept and join** adds Olu to the committee, and the private threads appear in the group, in search and on profiles. Posting the accept form again returns *409 This invitation was already accepted*.
4. **Mute and leave.** On *Bike storage in the courtyard*, choose **Mute thread**. Tom's later `@olu` there sends nothing, while a mention in *Boiler replacement quotes* arrives. **Leave group** returns Olu to `/`. The committee vanishes from the group page (404), search, profiles and the inbox; the private excerpt and its unread count disappear at once. A reply from a tab opened before leaving returns 404.
5. **Moderator (Sam).** `/groups/riverside-seed-exchange/manage` shows Li's open report on *Slugs ate all my lettuce*. Give a reason and choose **Hide post**. The post becomes a tombstone, replies after it keep their place, and the thread list's reply count drops right away. **Lock thread** (with an optional note) closes replies. A reply from a tab opened before the lock returns 409 and writes nothing. Remove a member with a reason. Their open tab then returns *403 A moderator removed you…*, they cannot rejoin by themselves, and pending notifications for them are dropped at delivery.
6. **Wrong group.** Priya moderates the committee, not the seed exchange. Resolving a garden report fails with 403 through the garden URL, and with 404 if she swaps the report ID under her own group. As the committee's only moderator, she cannot leave: *409 Every group needs at least one moderator*.
7. **Expired invitation.** Mara's lapsed invitation returns *410 This invitation has expired*, even before the expiry sweep has run. Opening Olu's invitation returns 403 without naming the group.

The UI shows all times in **UTC** and labels them so. Stored instants are UTC.

## Routes

Every route is `Format::Html` except the health probes (JSON). Links, form actions and redirects come from `src/routes.rs`. Signed-in mutations use session CSRF, and sign-up and sign-in use guest CSRF. Caller authority is decided in the write transaction (see *Authority* below).

| Group | Routes | Caller | Guard / access |
| --- | --- | --- | --- |
| Health | `GET /livez`, `GET /readyz` | probes | public JSON |
| Assets | `GET /assets/app.css` | browser | `Guard::None`, public; `text/css` |
| Discover & read | `GET /`, `GET /search?q=`, `GET /people/{handle}`, `GET /groups/{slug}?filter=&page=`, `GET /threads/{thread_id}?reply_to=` | anyone | `Guard::Session`, `Access::Public`; private content needs an active membership, otherwise 404 |
| Accounts | `GET /signup`, `GET /login?next=` | anyone | session optional |
| | `POST /signup`, `POST /login` | guest | guest CSRF, 10/min per IP |
| | `POST /logout` | signed in | session CSRF |
| Membership | `GET /groups/{slug}/join` (confirmation), `POST /groups/{slug}/join`, `POST /groups/{slug}/leave`, `POST /groups/{slug}/preferences` | signed in | `JoinGroup` (public group, not removed), `LeaveGroup` (last-moderator check), `SetPreference` |
| Posting | `POST /groups/{slug}/threads`, `POST /threads/{id}/replies`, `GET`/`POST /posts/{id}/edit`, `POST /posts/{id}/retract`, `POST /posts/{id}/react`, `POST /posts/{id}/report`, `POST /threads/{id}/mute`, `POST /threads/{id}/read` | active member (mute/read: anyone who can see the thread) | `StartThread`, `ReplyToThread` (not locked), `EditPost`/`RetractPost` (author), `ReactToPost`, `ReportPost` (not own post) |
| Moderation | `GET /groups/{slug}/manage`, `POST /groups/{slug}/manage/invites`, `POST …/members/{user_id}/remove`, `POST …/members/{user_id}/role`, `POST …/reports/{report_id}/resolve`, `POST /threads/{id}/lock` | that group's owner or moderators | `ModerateGroup`, `LockThread`; nested IDs are filtered by the group in the URL |
| Inbox & invitations | `GET /inbox`, `POST /inbox/read`, `POST /inbox/{notification_id}/read`, `GET /invites/{invite_id}`, `POST /invites/{invite_id}/accept` | signed in | notifications are scoped to the recipient; `AcceptInvite` needs the matching signed-in email, a pending status and the 48-hour window |

A signed-out request to a signed-in page redirects to `/login`. Refusals use stable problem codes, rendered as a Commons page with a **Go back** link: `not_found`, `not_member`, `removed`, `thread_locked`, `not_author`, `not_moderator`, `last_moderator`, `owner_protected`, `already_member`, `post_unavailable`, `bad_parent`, `own_post`, `already_reported`, `report_closed`, `invite_wrong_email`, `invite_used`, `invite_expired` (410). Invalid sign-up, sign-in, topic, reply, edit and invite forms redirect back with field errors and the typed values. Passwords are never echoed.

Commons has no JSON API. To check a running server:

```sh
curl -s http://127.0.0.1:4103/livez          # {"status":"ok"}
curl -sI http://127.0.0.1:4103/assets/app.css # 200, text/css
```

## Design notes

**Data.** The tables are: account (`users`), `groups`, `members` (role owner/moderator/member, status active/removed, notification preference), `invites`, `threads`, `posts` (one `parent_id` level for quoted replies; visible/retracted/hidden), `reactions`, `reports`, `mutes`, `read_marks`, `notifications` and `mod_actions`. A unique `key` column enforces one membership per group and person, one reaction of each kind, one report per post and reporter, one mute, one read mark, and one notification per recipient and post.

**Authority.** Commons is a single site, so the Cadre tenant slot is an inert `SiteId` and `load_membership` returns `None` (`src/auth.rs`). Every write opens a transaction, then loads the group, the caller's membership, the thread and the post into a context *inside* that transaction. Joining a group and locking a thread use `auth.write` to pass a proof to a command. Other local checks use `auth.authorize_in_tx`. Both reload the live session and evaluate the policy once on success. On denial Commons reuses `Rule::check` to explain the refusal. Rejoining an active group returns a conflict from the command. Writes use conditional updates:

- A reply first runs `UPDATE threads … WHERE locked = false`, so a lock that commits first wins.
- Accepting an invitation runs `… WHERE status = 'pending'`.
- Resolving a report runs `… WHERE status = 'open'`.
- Membership changes run `… WHERE status = 'active'`.
- Retracting a post runs `… WHERE state = 'visible'`.

**Work.** A topic, reply or edit enqueues `commons.deliver_notifications { post_id }` in the same transaction (`src/actions.rs`). The job (`src/jobs.rs`) re-reads the post, thread and group and builds the recipients:

- the quoted post's author, or the thread starter for a plain reply;
- everyone mentioned with `@handle`.

It then deduplicates the list and drops the author. Each recipient is rechecked at delivery: removed members, people who can no longer see the group, `Off` and `Mentions` preferences, and muted threads get nothing. Outsiders reading a public group get mentions only. A redelivery, including the re-enqueue an edit triggers, finds the existing `recipient:post` row and writes nothing. The inbox (`src/data.rs::inbox`) rechecks access *again* at display time, so leaving a group or a later hide removes items and unread counts immediately.

`commons.expire_invites` runs hourly from the root (`src/lib.rs`). It marks lapsed invitations so moderators see accurate statuses. Acceptance enforces `expires_at` itself, so a late sweep is harmless.

**Visibility before pagination.** Group lists are filtered (all, unread, mine, locked) before the page is sliced, 15 per page. Search loads candidates only from visible groups. Profiles drop invisible posts before taking the latest 20. Counts on `/` are computed only for public groups.

## Local delivery and failure controls

- **Delay delivery:** run `serve-http` instead of `serve`, post a mention, and confirm that the recipient's inbox is unchanged. Then run `worker`: the notification appears. A recipient removed in the meantime gets nothing.
- **Retries:** the delivery job allows 5 attempts and a maximum age of 48 hours. Failed rows stay in the Cadre outbox for inspection.
- **Expiry:** run `cron --only routine:commons.expire_invites` to sweep immediately. Without the sweep, acceptance still refuses with 410.
- **Recovery:** every action is a single transaction, so an interrupted request leaves nothing partial. Restart `serve`, and queued work continues from the outbox.

## Tests (what they cover)

`cargo test --offline -p commons` runs 1 unit test (mention parsing) and 10 integration tests (`tests/commons.rs`). The integration tests use the in-process HTTP harness, a cookie-jar browser and `TestClock`:

- **Fresh install:** CLI `migrate`, `check` and `describe --json` on a fresh file database; model schema matches migrations; migration files are embedded; the stylesheet route and its `<link>`; health probes.
- **Restart:** a topic posted through HTTP survives a runtime restart on the same SQLite file; the seed is idempotent.
- **Blank install:** sign-up works; duplicate email, invalid handle and short password redirect back with errors and preserved values; a wrong password keeps the email.
- **Neighbour journey:** private titles and counts hidden from outsiders on discovery, group, thread, search and profile pages; GET never joins; join; quoted reply with mention; reply and mention collapse to one notification; self-mention suppressed; invitation confirmation, acceptance and replay (409); mute suppresses delivery; leaving removes search hits, profile entries, inbox items and unread counts; a stale tab after leaving gets 404.
- **Moderation:** member refused on the manage page; wrong-group moderator gets 403 and 404 for a swapped ID; last moderator cannot leave; hide post; report closes once (409 on replay); reply counter updates immediately; a stale-tab reply after a lock returns 409 with no row written; double lock is a no-op; unlock reopens replies; a removed recipient's pending mention is dropped; a removed member cannot reply or rejoin.
- **Lock race:** `tokio::join!` sends a lock and a reply concurrently, four rounds. A reply is either committed (303) or refused with nothing written (409); the thread always ends locked.
- **Reactions and invitations:** five toggles of the same reaction alternate 1/0 rows; an outsider cannot react; an expired invitation returns 410 before any sweep; someone else's invitation returns 403 without naming the group; an invitation created by a moderator expires after 49 injected hours; the sweep is idempotent.
- **Preferences and delivery:** the mentions-only preference suppresses replies but not mentions; a re-enqueued delivery writes nothing; mark all read; another person's notification ID returns 404; an empty reply redirects back with a field error; a retracted post becomes a tombstone and later replies keep it as context; a non-author cannot edit.

The suite uses no sleeps. Without a browser, the HTTP journey stops at the HTML: the tests assert markup markers such as `data-inbox-unread` and `data-replies`.

## Limitations

- In-memory pagination and N small queries: `id_types!` newtypes do not get Toasty's `in_list`, so lookups by ID sets loop (`src/data.rs::users_by_id`, `visible_post_counts`, `src/pages.rs::search_visible`). This is fine at neighbourhood scale and would need SQL `IN` or a join beyond a few thousand topics.
- Search is substring `LIKE` over titles and visible bodies; `%` and `_` in queries are treated as spaces.
- Read markers change only on explicit actions (**Mark as read**, posting a reply or topic), because GET handlers never write.
- Moderators hide posts through reports only; there is no direct "hide" button on the thread page.
- There is no email: invitations are delivered to the Commons inbox of the matching address. Invitation links are not bearer tokens. They work only for the signed-in account with that email.
- Display zone is fixed to UTC; there are no per-user time zones.
- The lock race is exercised on SQLite, which serializes writers. The guarded update is what makes it correct, and the same statement shape would hold on PostgreSQL, but that was not run.

## Cadre friction (observed while building this app)

- **Component children syntax (Topcoat 0.12.1).** Children go *inside* the call: `shell(title: …, routes: …, nav: …, <div>…</div>)`. I first wrote the trailing-block form `shell(...) { … }`, the shape used in `examples/starter-kit/src/ui.rs`. It parses as a component with no children followed by a sibling block. The compiler reported `missing required property __shell_props::child` at every call site rather than pointing at the syntax. Fixed throughout `src/pages.rs` and `src/views.rs`.
- **`view!` bodies accept only `let` statements.** `cards.push(..)`, `retain(..)` and `ensure_visible(..)?;` failed with `expected view node`. I moved loading into helper functions (`group_cards`, `my_groups`, `person_activity`, `open_reports` in `src/pages.rs`) and wrote checks as `let () = …?;`. The compiler caught all of these.
- **Single- vs multi-parameter endpoints.** `Endpoint<Get, (String,)>` takes `url(slug)` and handlers receive `slug: String`. Two parameters use a tuple (`url((slug, id))`, `(slug, id): (String, UserId)`). The compiler caught the 1-tuple mistakes with clear `expected String, found (String,)` errors.
- **No `Cx::now_utc`.** Pages read the injected clock with `cadre::data::now_utc(cx)?` (`src/pages.rs`). I found this by grepping, not through the prelude.
- **Validation UX.** `ValidatedForm` failures render a 422 page and lose typed input. Preserving values needs `cadre::forms::FlashForm` plus `Flash::redirect_invalid`, and domain field errors need `Flash::redirect_field_error` (`src/actions.rs`, `valid_or_back!`). The rule that a transaction must be dropped before `Flash::redirect_field_error` (`drop(tx)` in `signup`) is enforced at runtime, not by the compiler.
- **Per-group roles without a route-bound tenant.** `IdentityLoader` membership is tied to a `TenantScope` on the route. Commons groups are readable by non-members, so group routes cannot be tenant routes. Group membership is therefore loaded into the action's resource inside the transaction (`src/auth.rs`, `GroupCtx`/`ThreadCtx`/`PostCtx`/`InviteCtx`). `authorize_in_tx` rechecks the session; the application is responsible for loading the membership in the same transaction. Small app-local `macro_rules!` (`write_actions!`, `global_resource!` in `src/auth.rs`, `valid_or_back!` in `src/actions.rs`) remove the repetition. They are not framework macros.
- **Composite uniqueness.** Toasty 0.11 `#[unique]` is per column, so pair constraints use a synthetic `key` column (`src/models.rs`, `member_key`, `pair_key`, `reaction_key`). `verify_schema_matches_migrations` checks columns and enums but not these indexes; they are written by hand in `migrations/0001_initial.sql`.
- **What the compiler could not catch:** private data leaking through counts, search, profiles or inbox excerpts. Only the HTTP tests guard that.
