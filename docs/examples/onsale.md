# Onsale · Independent event ticketing

Build examples/onsale on port 4105. Follow [the contract](contract.md). Use PostgreSQL 18 for operations and a separate reporting database. General admission in EUR. No seating maps, escrow, resale or live card processor.

## Walkthrough

An organizer opens a sale for Harbor Nights. A buyer selects two floor tickets and pays through the local simulator. Transfer one to a friend. Two scanners race to admit the friend. Refund the unused ticket. Compare the organizer's statement to the provider and rebuild the report. Repeat with a payment that arrives after the hold expired.

## Pages and authority

- /events and /events/{slug} show venue, date, sale window, terms and available categories. Buyer signup, login and POST logout. /checkout/{hold} displays a server deadline, quantities, total and a local payment action. /tickets shows receipts, admission tokens and transfer by email with recipient acceptance. Show the previous owner's access ending.
- /orgs/{org}/events lets that organizer create, price, publish and close events, inspect inventory, orders and sales, request ticket-level refunds and notify buyers. /gate/{event} is an assigned staff interface for token entry and explicit accepted, already used, wrong event or void results. Never expose a list of working tokens.
- /api/v1/orgs/{org} offers scoped partner event availability, hold creation and order status. Same allocation rules as browser. Signed payment events enter /hooks/payments. /ops shows unmatched captures, refund status, callback history, reporting lag and replay/reconciliation for authorized operators.

## Decisions and invariants

Keep organizer, membership, event, category with inventory, hold lines, order, provider event, payment, ticket, transfer, admission, refund and ledger distinct. Store integer cents and snapshot price. Sales use [open, close). A hold lasts at most ten minutes, clipped to close. Lock categories in stable order. No overselling and no partial multi-line allocation. Expiry is authoritative even if cleanup is late. Confirm only a matching amount, currency and unexpired hold once. A late capture requires compensating refund and must never resurrect inventory. Record provider IDs uniquely. Retried requests with changed bodies conflict.

One current owner per ticket. Transfer invalidates the old token. Used or refund-pending tickets cannot transfer. A scan and refund compete on a single state transition. Only an unused ticket can enter refund pending, then refunded on provider confirmation. Release saleable inventory once if still open. Keep original payer and current holder separate. Queue issuance, refunds and notices transactionally. Provider commands use stable keys. Expiry and reconciliation sweep missed events. Reports project immutable ledger events into the second DB. Keep door checks authoritative on primary.

## Experience and evidence

Bold event poster typography and original gig artwork, restrained checkout, high-contrast one-handed scanner, precise settlement table. Seed two unrelated organizers, staff, buyers, future/live/sold-out events and two ticket types. Include a deterministic local payment simulator with success, duplicate, delay, failure and replay. Prove last-ticket contention, boundary expiry, double capture delivery, transfer invalidation, competing scans, partial refund arithmetic, cross-org refusal, and reporting catch-up after a repeated event.
