# Gazette — An Independent Magazine

Gazette is a complete editorial publishing application built on **Cadre**, **Topcoat SSR**, **Toasty SQLite**, and **Tailwind CSS 4.3.2 standalone**. Reading works without an account, while writers, editors, and readers collaborate across immutable story revisions, time-limited private previews, scheduled publication, comment moderation, and a local idempotent newsletter outbox.

## Prerequisites

- Rust `1.100.1` (edition 2024) with workspace dependencies cached offline
- Tailwind CSS standalone CLI (`tailwindcss` 4.3.2) when modifying `styles.css` or view classes
- SQLite (bundled via Toasty; no external database server, external email service, or CDN required)

## Setup, Seed, Serve, Worker, and Test Commands

Run commands from the workspace root, or pass `--config examples/gazette/cadre.toml`:

```bash
# 1. Inspect the application plan without opening a database
cargo run --offline -p gazette -- describe
cargo run --offline -p gazette -- describe --json
cargo run --offline -p gazette -- describe --tree

# 2. Apply versioned SQLite migrations and verify database health
cargo run --offline -p gazette -- --config examples/gazette/cadre.toml migrate
cargo run --offline -p gazette -- --config examples/gazette/cadre.toml check

# 3. Seed repeatable non-production demo data (safe to run multiple times; refused in Production)
CADRE_CONFIG=examples/gazette/cadre.toml cargo run --offline -p gazette --bin gazette-seed

# 4. Serve HTTP + workers + scheduled publishing routine on http://127.0.0.1:4102
cargo run --offline -p gazette -- --config examples/gazette/cadre.toml serve

# Optional: run HTTP, workers, or routines in separate processes
cargo run --offline -p gazette -- --config examples/gazette/cadre.toml serve-http
cargo run --offline -p gazette -- --config examples/gazette/cadre.toml worker --only limit:mailer
cargo run --offline -p gazette -- --config examples/gazette/cadre.toml cron --only routine:gazette.publish_scheduled_stories

# 5. Rebuild Tailwind stylesheet after editing styles.css or src/**/*.rs
(cd examples/gazette && tailwindcss -i styles.css -o app.css --minify)

# 6. Format, lint, and run all offline integration tests
cargo fmt -p gazette
cargo clippy --offline -p gazette --all-targets -- -D warnings
cargo test --offline -p gazette
```

## Demo Accounts (Development/Test Seed Only)

`gazette-seed` installs synthetic development accounts (password `gazette-demo`, disabled in `Profile::Production`):

| Role | Name | Email | Capabilities |
| --- | --- | --- | --- |
| Editor | Maren Okafor | `editor@gazette.test` | Full Editorial Desk, review queue, approve, schedule, publish immediately, withdraw, cover story toggle, collections curation, comment moderation, local mail outbox inspector |
| Writer | Clara Vance | `clara@gazette.test` | Own drafts & revisions, 24h private preview links, submit for review (`night-ferries`, `vanishing-observatories`, draft `municipal-bell-towers`) |
| Writer | Tomas Lind | `tomas@gazette.test` | Own drafts & revisions, 24h private preview links, submit for review (`small-foundries`, `slow-archiving`, scheduled `tidal-footpaths`) |
| Reader | Samira Chen | `reader@gazette.test` | Public reading, `/saved` bookmarks, posting/retracting own comments, reporting comments |

Demo fixtures also seed five topics (`cities`, `craft`, `climate`, `technology`, `culture`), the featured collection `public-works` (*Field Notes on Public Works*), one unpublished draft (`municipal-bell-towers`), one approved scheduled piece (`tidal-footpaths`, pinned for `+2h` UTC), and one confirmed newsletter subscriber (`dispatch@gazette.test`).

## Role Walkthrough

1. **Public Reader (no account)**: Visit `http://127.0.0.1:4102/`. Read the cover story (*The Quiet Infrastructure of Night Ferries*) and follow its collection link to `/collections/public-works`, its author profile `/authors/clara-vance`, `/topics/cities`, `/search`, and `/feed.xml`. Notice neither the draft (`municipal-bell-towers`) nor the scheduled piece (`tidal-footpaths`) appears anywhere publicly.
2. **Signed-in Reader**: Register at `/signup` or sign in as `reader@gazette.test` at `/login`. Click **Save story** on `/stories/night-ferries`, verify it appears under `/saved`, post a plain-text comment, retract your own comment, or report another reader's comment.
3. **Writer preparing a correction**: Sign in as `clara@gazette.test` and open `/desk`. Open `night-ferries`, save a new immutable revision (Rev #2), create a 24-hour private preview link (`/preview/{token}` with `X-Robots-Tag: noindex, nofollow, noarchive`), and submit Rev #2 for review. Notice that editing after submission automatically supersedes the prior submission so fresh review is required, and Rev #1 remains public everywhere.
4. **Editor reviewing & scheduling**: Sign in as `editor@gazette.test` and open `/desk`. Request changes with feedback on Clara's submission; after Clara submits a revised draft, approve that specific revision and schedule it with an explicit IANA time zone (ambiguous/nonexistent DST wall-clock times are rejected). Until the scheduled UTC instant passes and `gazette.publish_scheduled_stories` runs, Rev #1 stays public everywhere. Once due, the routine atomically promotes the pinned revision across `/`, `/stories/{slug}`, `/topics/{slug}`, `/authors/{slug}`, `/collections/{slug}`, `/search`, and `/feed.xml`.
5. **Comment moderation & newsletter unsubscribe**: On `/desk`, moderate reported comments (hide with note or dismiss report) — writers and readers receive `403 Forbidden` if they post directly. Subscribe at `/newsletter`, inspect the confirmation email in `/desk/outbox`, confirm via `GET` + `POST /newsletter/confirm/{token}`, publish a brand-new story (confirming corrections skip mail while new stories send once per confirmed subscriber), and follow the revocable unsubscribe confirmation form from `/desk/outbox`.

## Route Groups, Caller, Format, and Permission

| Route Group | Routes | Caller | Wire Format | Guard & Access / Action |
| --- | --- | --- | --- | --- |
| Health & Assets | `GET /livez`, `GET /readyz`, `GET /assets/app.css` | Anyone | JSON (health), HTML error / `text/css` | Public (`Guard::None`, `Access::Public`) |
| Public Magazine | `GET /`, `/stories/{slug}`, `/topics/{slug}`, `/authors/{slug}`, `/collections/{slug}`, `/search` | Guest or signed-in user | HTML | `Guard::Session`, `Access::Public` (projects live revisions only) |
| Syndication & Previews | `GET /feed.xml`, `GET /preview/{token}` | Anyone (token-gated for preview) | `application/rss+xml` / HTML (`noindex`) | `Guard::None`, `Access::Public`; preview enforces 24h expiry & revocation per read |
| Newsletter | `GET /newsletter`, `POST /newsletter/subscribe`, `GET/POST /newsletter/confirm/{token}`, `GET/POST /newsletter/unsubscribe/{token}` | Guest or reader | HTML | `Guard::None`, `Access::Public` + guest CSRF on POSTs; rate-limited subscribe |
| Authentication | `GET/POST /login`, `GET/POST /signup`, `POST /session/reset`, `POST /logout` | Guest (login/signup/reset) / Signed-in (logout) | HTML | Guest CSRF + IP rate limit on login/signup; `Guard::Session`, `Access::Authenticated` on POST logout |
| Reader Interactions | `GET /saved`, `POST /stories/{slug}/save`, `/unsave`, `/comments`, `POST /comments/{id}/retract`, `/report`, `/moderate` | Authenticated user | HTML | `Guard::Session`, `Access::Authenticated` + `SaveStory`, `PostComment`, `RetractComment` (author-only), `ReportComment`, `ModerateComment` (editor-only) |
| Editorial Desk | `GET /desk`, `GET/POST /desk/stories/new`, `/desk/stories/{slug}/edit`, `/history`, `/submit`, `/request-changes`, `/approve`, `/schedule`, `/unschedule`, `/publish`, `/withdraw`, `/feature`, `/previews`, `POST /desk/previews/{id}/revoke` | Writer (own stories) / Editor (all) | HTML | `Guard::Session`, `Access::Authenticated` + `AccessDesk`, `CreateStory`, `ViewStoryDesk`, `AuthorStory`, `ReviewStory` (editor-only), `RevokePreview` |
| Editorial Admin | `GET/POST /desk/collections`, `POST /desk/collections/{slug}/items`, `/items/{story_id}/remove`, `GET /desk/outbox` | Editor only | HTML | `Guard::Session`, `Access::Authenticated` + `ViewEditorialAdmin` / `ManageEditorial` |

## Local Delivery and Failure Controls

- **Local inspectable outbox (`mail_outbox` table + `/desk/outbox`)**: Every confirmation email and new-story issue email is persisted locally in SQLite with a `UNIQUE(operation_id)` constraint (`confirm:{sub_id}:{prefix}` and `issue:{story_id}:sub:{sub_id}`). No external mail service is invoked.
- **Duplicate delivery & late workers**: `DeliverStoryEmail` re-reads live `Story` (skipping withdrawn stories) and live `Subscriber` status (rechecking unsubscribe right before writing) inside the write transaction. Replaying the same job absorbs the unique `operation_id` cleanly with zero duplicate rows.
- **Scheduled authority.** An editor pins an approved revision and records a scheduling event in one transaction. That decision survives a later role change. Clear the schedule to cancel it. The routine checks the due time, pinned revision and latest scheduling event, then records `PublishedBySchedule` with the scheduling editor as actor. Missing or inconsistent evidence fails the atomic tick. Immediate publication requires a live editor proof.
- **Skip corrections**: `publish_revision_in_tx` enqueues `FanoutStoryIssue` only when `story.first_published_at` was `None`. Subsequent revised editions update the live pointer without re-emailing subscribers.
- **Optimistic conflict protection**: Every story edit, submission, approval, schedule, publish, withdraw, and feature toggle verifies `expected_version` with `cadre::update_one` inside the write transaction, returning `409 Conflict` when competing editors or writers race.
- **Shared concurrency & cadence**: `SendConfirmationEmail`, `FanoutStoryIssue`, and `DeliverStoryEmail` share the `mailer` limit (`Concurrency<Mailer, 2, ...>`). `PublishScheduledStories` runs with `Lease::Exclusive` on a 30-second cadence (with startup tick).

## Limitations & Non-Goals

- Single-site SQLite deployment (`gazette.db`); no multi-tenant organizations, external SMTP provider, third-party newsletter integration, CMS plugin system, arbitrary HTML body input, or public JSON mirror (by design per brief).
- Full-text archive search scans live published revisions in memory after loading live rows from SQLite; suitable for independent magazine scale, whereas very large archives would add SQLite FTS5.
- Original editorial cover art consists of six locally authored inline SVG printmaking motifs (`src/artwork.rs`) with zero external assets.

## Cadre Friction & Compiler Notes

- **What the compiler caught well**:
  - Compile-time handler dependency checking (`Db`, `Auth<GazetteAuth>`, `Service<EditorialService>`, `Job<FanoutStoryIssue>`, `Job<SendConfirmationEmail>`) prevented mounting any handler whose service, auth backend, or job was omitted in `src/lib.rs`.
  - Typed `RouteUrl<Get>` vs `RouteUrl<Post>` prevented ever accidentally redirecting (`SeeOther`) or linking (`<a href=...>`) to a `POST` mutation endpoint (`src/routes.rs`).
  - `Action` `Read` vs `Write` separation (`src/auth.rs`) made calling `authorize_in_tx` with a `Read` action or outside a write transaction a compile error.
- **Concrete Cadre / Topcoat friction encountered**:
  - **Topcoat `view!` statements & `cx` capture** (`src/views.rs`, `src/handlers/public.rs`, `src/handlers/desk.rs`): `view!` only accepts `let` bindings and view nodes (not bare statements like `vec.sort_by(...)`), requiring block expressions `let list = { ... };`, and requires `cx: &Cx` in scope for every helper function returning a `View`. Also, nested `let content = view! { ... }` inside an outer `view!` moves non-`Copy` locals (`routes`, `viewer`) unless explicitly re-bound as `&routes` / `&viewer` beforehand.
  - **Custom headers on SSR pages (`src/handlers/public.rs`, `preview_show`)**: `PageBinding` (`page_with_deps`) does not expose a direct way to attach custom response headers such as `X-Robots-Tag: noindex, nofollow, noarchive` on a single route, so `preview_show` switches to `route_with_deps`, renders `view.first().await?.render(cx)`, and builds an `http::Response` manually.
  - **HTML attribute escaping in Topcoat 0.12.1** (`topcoat-view`'s `ATTRIBUTE_VALUE_ESCAPES` escapes `&` and `"` but leaves `<`/`>` inside quoted attributes as valid HTML5, whereas text nodes escape `&`, `<`, `>`). Worth noting when writing XSS regression assertions on full response bodies (`tests/gazette.rs`).
  - **`flash_fields!` skip syntax & `Enqueue<J>` non-`Clone`** (`src/handlers/mod.rs`, `src/jobs.rs`): `flash_fields!` uses a trailing `skip { ... }` block rather than per-field markers, and `Job<J>` (`Enqueue<J>`) in `Routine::tick` is borrowed (`&self.fanout`) rather than cloned when entering `tick.atomic`.
  - **`verify_schema_matches_migrations` catches schema drift early** (`tests/gazette.rs`): Toasty's `Model` DDL matched our hand-written `migrations/0001_initial.sql` (including `BOOLEAN` columns and lowercase snake_case `CHECK` enum discriminants) on the first run.

Login, registration, newsletter and comment validation use an allowlist to restore safe fields after a redirect. Long editorial forms return a validation response directly. Keep a copy of a draft until it saves. Search scans the published revisions in memory, so the seed is sized for a local demo.
