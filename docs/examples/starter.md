# Starter · A foundation for a personal account

Build examples/starter-kit on SQLite, port 4100. Follow [the contract](contract.md). Success means a developer can add a first feature without deleting a sample domain. No org, API, fake charts, notes, social login or external mail provider.

## Walkthrough

Ari arrives at a quiet welcome page, registers, opens a local verification message, confirms and lands on an empty dashboard with a clear account link. On another browser Ari signs in, renames the profile and sees both sessions. Ari ends the other session, switches theme and changes password. After logout Ari requests recovery, follows the latest link, sets a new password and signs in again. Account deletion ends the journey. No pre-seeded user required.

## Pages and authority

- Guests can reach /, /register, /login, /forgot-password and /reset-password/{token}. Forms POST. Offer a link back to login and a generic recovery response. Authenticated visitors should never be stranded on guest forms.
- Unverified accounts can view confirmation instructions, resend, correct their address and sign out. GET /verify/{token} displays a confirmation. POST consumes the link. Restrict /dashboard to verified accounts.
- /account contains profile, email change, password, sessions, appearance and a separate danger area. Require current password for email, password and deletion. POST logout. Identify this session clearly. Keep an accessible public layout, compact authentication panel and signed-in shell. System, light and dark themes persist. No decorative navigation.

## State and work

Account has a unique normalized email, display name, hash, verified timestamp and theme. Use managed sessions with enough metadata to list and end only one's own sessions. Reuse Cadre session APIs where available. Hash opaque single-use challenges tied to account, address and purpose. Verification lasts 24 hours, recovery 30 minutes. New requests invalidate older ones of the same kind. Changing address resets verification. Reset invalidates earlier sessions and pending recovery. A password change rotates the current session or requires fresh login. Deletion disables access, invalidates links and clears the cookie.

Queue email alongside account changes. Provide an actual readable development mailbox with a documented CLI or local file for opening links, unavailable as a public web page. Avoid exposing challenges in ordinary logs or persisting raw challenges in general-purpose tables. Handle duplicate submissions, rate limits and stale links visibly.

## Evidence

Run the journey on an empty migrated file. Cover duplicate case-folded email, wrong password, missing CSRF, safe redirect, stale/reused/wrong-purpose verification and reset, old session after reset, cross-account session revocation and deletion. Verify no mail on rollback. Explain where to add the first authenticated page and how to replace local delivery.
