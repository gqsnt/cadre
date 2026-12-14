# Starter Kit

A minimal, complete personal-account foundation built on Cadre, Topcoat SSR, Tailwind CSS 4.3.2, and Toasty over SQLite.

Starter ships with real account registration, email verification, managed multi-browser sessions, password changes, password recovery, persisted theme preferences (`system`, `light`, `dark`), account deletion, and a local development mailbox — with no sample domain, organizations, fake charts, notes, social login, or external mail provider to strip out before building your first feature.

## Prerequisites

- Rust `1.100.1` (edition `2024`) with cached workspace dependencies for `--offline` builds
- Tailwind CSS standalone CLI `v4.3.2` (`tailwindcss`) if you edit [styles.css](styles.css) or Tailwind classes in `src/`
- No external services, database server, or npm toolchain required (SQLite runs embedded)

## Quick start

Run `python3 examples/demo.py starter` from the workspace root with Python 3.11+. Open the URL it prints, register, then use the printed mailbox command in another terminal. Follow the link and confirm your address. The launcher discards its temporary files on exit.

## Persistent local development

Run commands from the workspace root (or pass `--config examples/starter-kit/cadre.toml`). The development binary reads [cadre.toml](cadre.toml) automatically and listens on `http://127.0.0.1:4100`.

### 1. Inspect the application plan (no database required)

```bash
cargo run --offline -p starter-kit -- describe
cargo run --offline -p starter-kit -- describe --json
```

### 2. Apply migrations and verify startup

```bash
cargo run --offline -p starter-kit -- migrate
cargo run --offline -p starter-kit -- check
```

Starter runs cleanly on a completely empty migrated database — no pre-seeded user is required.

### 3. Serve HTTP + background worker

```bash
# All-in-one development server (HTTP + outbox worker + housekeeping routines)
cargo run --offline -p starter-kit -- serve
```

Or run HTTP and workers as separate processes:

```bash
cargo run --offline -p starter-kit -- serve-http
cargo run --offline -p starter-kit -- worker --only limit:mailer
```

### 4. Inspect local development emails (mailbox CLI)

Account verification and password recovery messages are queued atomically in SQLite (`cadre_outbox`) and delivered by `DeliverAccountMail` to a local JSONL file (`starter_kit_mailbox.jsonl`, permissions `0600` on Unix). The mailbox is intentionally **not** exposed as a web page.

```bash
# Show the latest message (including full action link)
cargo run --offline -p starter-kit --bin starter-kit-mailbox -- --latest

# Print only links for a specific recipient
cargo run --offline -p starter-kit --bin starter-kit-mailbox -- --to ari@example.com --links

# Clear the local mailbox file
cargo run --offline -p starter-kit --bin starter-kit-mailbox -- --clear
```

### 5. Optional repeatable development seed

Starter allows direct registration on a blank database. If you want an already-verified demo account for quick local exploration (`ari@starter.local` / `starter-demo-pass`, confined to development/test and rejected in `Profile::Production`), run:

```bash
cargo run --offline -p starter-kit --bin starter-kit-seed
```

### 6. Rebuild CSS after styling changes

Run from `examples/starter-kit`:

```bash
tailwindcss -i styles.css -o app.css --minify
```

[app.css](app.css) is committed and embedded via [src/assets.rs](src/assets.rs) (`GET /assets/app.css`) so offline Cargo builds never require Tailwind at compile time.

### 7. Tests and static checks

```bash
cargo fmt -p starter-kit
CARGO_BUILD_JOBS=3 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 \
  cargo clippy --offline -p starter-kit --all-targets -- -D warnings
CARGO_BUILD_JOBS=3 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 \
  cargo test --offline -p starter-kit
```

## Walkthrough (single-user lifecycle)

1. **Welcome (`GET /`)**: Ari visits `http://127.0.0.1:4100/`, selects **Create account**.
2. **Registration (`GET/POST /register`)**: Ari registers with display name, email (stored case-folded and trimmed), and password (Argon2-hashed). Starter commits the account, a hashed 24-hour verification challenge, a managed session, and a `DeliverAccountMail` outbox job in one transaction before setting the session cookie, then redirects to `/verify-email`.
3. **Verification (`GET/POST /verify/{token}`)**: Ari runs `starter-kit-mailbox --latest` and opens the `/verify/{token}` link. `GET /verify/{token}` safely displays a confirmation card without mutating state; clicking **Confirm email address** (`POST /verify/{token}`) atomically consumes the link and redirects to `/dashboard`.
4. **Empty verified dashboard (`GET /dashboard`)**: Ari sees a verified status badge, an empty canvas ready for the first feature, and a clear link to `/account`. Unverified accounts visiting `/dashboard` are redirected to `/verify-email`.
5. **Second browser & sessions (`/login`, `/account`)**: Ari signs in from a second browser, renames the profile (`POST /account/profile`), sees both sessions in `/account` with **This session** clearly marked, and ends the other browser's session (`POST /account/sessions/{session_id}/revoke`).
6. **Appearance & password**: Ari switches theme (`system` / `light` / `dark`, persisted in `accounts.theme` and rendered without JavaScript), then changes password (`POST /account/password`, requiring current password), which revokes other sessions and atomically issues a fresh current session cookie.
7. **Logout & recovery (`POST /logout`, `/forgot-password`, `/reset-password/{token}`)**: After signing out, Ari requests password recovery (always returning the same generic message regardless of whether the email exists), follows the latest 30-minute link from `starter-kit-mailbox`, sets a new password (invalidating all prior sessions and pending reset links), and signs in again.
8. **Account deletion (`POST /account/delete`)**: Inside the separate Danger area on `/account`, Ari enters the current password and confirmation checkbox. Deletion disables the account (`deleted_at` + tombstoned credentials), revokes all sessions, invalidates all pending links, clears the session cookie, and redirects to `/`.

## Route groups, callers, formats, and policies

| Group | Method | Path | Caller | Guard / Access | CSRF / Rate limit | Format |
| --- | --- | --- | --- | --- | --- | --- |
| Health | `GET` | `/livez`, `/readyz` | Public | `None` / `Public` | Safe | `json` |
| Assets | `GET` | `/assets/app.css` | Public | `None` / `Public` | Safe | `html` (serves `text/css`) |
| Public | `GET` | `/` | Guest or user | `Session` / `Public` | Safe | `html` |
| Guest auth | `GET` | `/register`, `/login`, `/forgot-password`, `/reset-password/{token}` | Guest (signed-in redirects) | `Session` / `Public` | Safe | `html` |
| Guest auth | `POST` | `/register`, `/login`, `/reset-password/{token}` | Guest | `None` / `Public` | `guest_csrf` · 10/min IP | `html` |
| Guest auth | `POST` | `/forgot-password` | Guest | `None` / `Public` | `guest_csrf` · 5/min IP | `html` |
| Guest auth | `POST` | `/session/reset` | Stale cookie recovery | `None` / `Public` | Same-origin `Origin` check | `html` |
| Verification | `GET` | `/verify/{token}` | Guest or user | `Session` / `Public` | Safe (read-only) | `html` |
| Verification | `POST` | `/verify/{token}` | Guest or user | `None` / `Public` | `guest_csrf` · 10/min IP | `html` |
| Unverified shell | `GET` | `/verify-email` | Signed-in unverified | `Session` / `Authenticated` | Safe | `html` |
| Unverified shell | `POST` | `/verify-email/resend`, `/verify-email/email` | Signed-in unverified | `Session` / `Authenticated` | Session CSRF · 5/min user/IP | `html` |
| Session | `POST` | `/logout` | Signed-in | `Session` / `Authenticated` | Session CSRF | `html` |
| Verified app | `GET` | `/dashboard` | Verified account | `Session` / `Authenticated` + `AccessVerifiedDashboard` | Safe | `html` |
| Account | `GET` | `/account` | Signed-in | `Session` / `Authenticated` | Safe | `html` |
| Account | `POST` | `/account/profile`, `/account/appearance`, `/account/sessions/{session_id}/revoke` | Signed-in | `Session` / `Authenticated` | Session CSRF | `html` |
| Account | `POST` | `/account/email`, `/account/password`, `/account/delete` | Signed-in | `Session` / `Authenticated` | Session CSRF · 5/min user/IP | `html` |

## Local delivery, security, and failure controls

- **No raw challenges in general-purpose tables or logs**: `auth_challenges` stores only the SHA-256 `token_hash`. `DeliverAccountMail` carries only `challenge_id` and an AES-256-GCM ciphertext (`sealed_token`) produced by `MailboxService`, so raw challenge tokens never appear in `cadre_outbox` or `Debug` output.
- **Late/replayed job safety**: `DeliverAccountMail` re-reads both `AuthChallenge` and `Account` before unsealing or writing to the mailbox, skips stale/invalidated/expired/deleted entries, enforces `delivery.ensure_before_deadline(cx)?`, and deduplicates writes by `delivery.idempotency_key()`.
- **Rate limits & stale links**: Pre-auth and sensitive mutation routes attach explicit `RateLimit` buckets returning styled `429` HTML responses with `Retry-After`. Expired, reused, invalidated, or wrong-purpose tokens render clear recovery UI without mutating state.
- **Expected test results**: All integration tests run offline against isolated temporary SQLite databases and an injected `TestClock` with zero sleeps.

## Where to find the account flows

The [home and dashboard handlers](src/handlers.rs) share the account and challenge helpers. Each flow keeps its forms with its handlers. See [registration and sessions](src/handlers/sessions.rs), [email verification](src/handlers/verification.rs), [password recovery](src/handlers/recovery.rs) and [account settings](src/handlers/account.rs).

## Where to add your first authenticated page

1. **Declare the typed endpoint** in [src/routes.rs](src/routes.rs) inside `AppRoutes::new()` (for example `pub projects: Endpoint<Get>` at `root.lit("projects").get()`).
2. **Add a handler** in [src/handlers.rs](src/handlers.rs) (or a new domain module) taking `(cx: &Cx, routes: AppRoutes, (mut db, auth): (Db, Auth<StarterAuth>))`, verify the account with `require_verified_dashboard(cx, &routes, &identity, &account).await?` (or a domain `Action` + `Proof`), and render inside `ui::app_shell(...)`.
3. **Mount the route** in [src/lib.rs](src/lib.rs) inside `.bind_routes(...)` with `.protected(Guard::Session, Access::Authenticated).format(Format::Html)`.
4. **Link it** from `/dashboard` or `app_shell` navigation using `routes.<your_route>.url_static()`, then rebuild CSS with `tailwindcss -i styles.css -o app.css --minify`.

## How to replace local mail delivery

All mail rendering and dispatch is isolated behind [src/mail.rs](src/mail.rs) (`MailConfig`, `MailboxService`, and `DeliverAccountMail`):

1. Extend `MailConfig` (`[services.mail]`) with your provider settings (for example `smtp_url` or `api_key: Secret<String>` and a required production `seal_key: Secret<String>`).
2. Replace `MailboxService::deliver_idempotent` with an async HTTP/SMTP dispatch passing `delivery.idempotency_key()` as the provider's idempotency header after `delivery.ensure_before_deadline(cx)?`.
3. Keep `DeliverAccountMail` under the `Mailer` concurrency limit (`Concurrency<Mailer, 2, ...>`) and run dedicated workers (`starter-kit worker --only limit:mailer`) in production.

## Limitations

- Single-site personal account scope by design (no multi-tenant organizations, bearer API keys, or social OAuth).
- The file mailbox generates a random key in `starter_kit_mailbox.jsonl.key` on first use (0600 on Unix). All workers must use the same key across restarts. Losing it makes queued links unreadable. The mailbox itself contains the delivered links in plain text. Keep both files private. A deployment replacing the local mailbox should set `services.mail.seal_key` from a shared high-entropy secret of at least 32 bytes.
- Rate limiting uses Cadre's in-process `LocalRateLimiter`; multi-replica deployments should substitute a shared `RateLimiter` via `HttpPolicies::rate_limiter`.

## Cadre friction notes

- **Password change vs. `Auth::rotate_in_tx` (`crates/cadre-data/src/auth_store.rs:576-600`, `examples/starter-kit/src/handlers.rs`)**: `ManagedAuth::rotate_session_in_tx` compares the pre-request `Identity::user().session_auth_hash()` against the freshly reloaded DB row (`loader.load_user(tx, id)`). When `session_auth_hash()` returns `password_hash.as_bytes()`, updating `password_hash` before calling `rotate_in_tx` fails with `RotateOutcome::StaleOrRevoked`. Starter Kit instead revokes other sessions and calls `auth.login_in_tx_with(cx, &mut tx, &updated_account, ...)` inside the same transaction, which atomically revokes the prior session cookie and creates a fresh session bound to the new password hash. The compiler could not catch this semantic coupling; reading `auth_store.rs` caught it before runtime.
- **No built-in session listing/bulk-revocation helper on `ManagedAuth` (`crates/cadre-data/src/auth_store.rs:33`, `examples/starter-kit/src/handlers.rs`)**: `ManagedAuth` exposes `load_session_meta` and single-token `revoke_session`, so listing a user's active sessions and revoking all sessions on password reset/deletion required querying `CadreSession` and running capability-aware `exec_sql_with_placeholders` directly against `cadre_sessions` (and wrapping `SessionEntryId(u64)` in a route-parseable `SessionParam` because `SessionEntryId` does not implement `Display`/`FromStr`).
- **Conditional redirects inside Topcoat `page_with_deps` (`examples/starter-kit/src/handlers.rs`)**: Topcoat's `view!` macro only permits `let` bindings before the root HTML node, so conditional `SeeOther` redirects inside `page_with_deps` had to be wrapped in helper functions called as `let () = redirect_if_authenticated(...)?;`. The compiler caught bare `if`/`return` statements immediately with `expected view node`.
- **Route `Format` vs. static CSS (`crates/cadre-core/src/format.rs:5`, `examples/starter-kit/src/lib.rs`)**: `Format` only has `Html` and `Json`, so the CSS stylesheet route (`GET /assets/app.css`) must declare `.format(Format::Html)` (governing error formatting) while returning `topcoat::router::content::Css` for `200 OK`.
- **What the compiler caught reliably**: Missing `use toasty::Executor` for `tx.capability()`, `Secret::expose()` vs. guessed method names, `LimitKey::UserOrIp` vs. `LimitKey::User`, exhaustive `flash_fields!` field allowlisting (forcing every password field into `skip { ... }`), typed route parameter arity and `Get`-only links/redirects, and compile-time `AppPlan` registration checks for `Service<MailboxService>`, `Job<DeliverAccountMail>`, `Db`, and `Auth<StarterAuth>`.
