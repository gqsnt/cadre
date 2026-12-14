# Atelier · A neighborhood workshop studio

Build examples/atelier on SQLite, port 4101. Follow [the contract](contract.md). A single studio runs free small-group classes in Europe/Paris. No payments, tenants, REST API or custom HTTP extensions.

## Walkthrough

Visit the public programme, filter Saturday ceramics, open Mina's profile, choose Wheel basics and sign up without losing the session. Reserve the last seat. A second member opts into automatic promotion. When the first cancels, the second has a confirmed place, sees it under My bookings and gets an email. Mina opens the class roster. Another instructor cannot open it. A manager can cancel the session and inform everyone.

## Pages and authority

- / and /workshops show next dates, level, discipline, duration, instructor and availability. Search and combine category/date filters with pagination and an empty result state. /workshops/{slug} lists real sessions. /instructors/{slug} lists their public work. Show materials, access, location and local times.
- Guest signup and login, POST logout. Members POST reserve, waitlist, leave queue or cancel. /bookings separates upcoming, waiting and past. Require explicit automatic promotion consent and show queue position. Never expose a roster to members.
- /teach shows owned sessions, attendance, roster and cancellation with reason. /manage lets managers create and edit instructors, workshops and scheduled dates, assign instructors and change capacity. Refuse reduction below confirmed count. Reach administration through role-specific navigation.

## State and work

Separate instructor profile, workshop, dated session and booking. One active booking per member/session. Session start precedes end, capacity is positive. Serialize decisions in a write transaction. Confirm while space exists. If full, offer waitlisting separately. Promote by join time then ID on cancellation or capacity increase, before accepting walk-ins. Close changes at start. Cancelling a class cancels confirmed and waiting rows together, never promotes. Record attendance only once the class starts.

Queue confirmations, promotions and class cancellations in the transaction. A routine finds upcoming confirmed bookings for one reminder inside 24 hours. Recheck status before delivery. Provide a local mailbox. Seed instructors Mina and Jules, a manager, members, ceramics, photography, woodworking and cooking, including full, one-seat, past and waitlisted examples dated relative to the clock.

## Experience and evidence

Warm art direction, large tactile original illustrations, readable programme by day and a compact mobile booking summary. Distinguish cancelled, full and available in words. Test simultaneous last-seat submissions, FIFO with ties, repeated cancellation, wrong instructor, class cancellation, stale reminders and start-time boundary.
