# Dispatch · Merchant fulfillment and settlement

Build examples/dispatch-next on port 4108. Follow [the contract](contract.md). Use PostgreSQL 18 for operations and independent reporting. Keep the existing Dispatch intact until integration. Reuse its proven domain code and tests where appropriate. A shipping desk must be usable without test fixtures driving each step. No live provider, tax engine, customs or routing optimizer.

## Walkthrough

A merchant imports an order or creates it on the website. Enter a parcel and destination, compare two quotes, buy a label, print it, book collection and follow tracking to delivery. A second order hits a timeout after the carrier accepted the purchase. Reconcile it without buying twice. Cancel an uncollected label, show its refund on an invoice and inspect settlement in reporting.

## Pages and authority

- / gives a clear sign-in and merchant entry point. /orgs/{org}/orders offers filters, search, pagination, create, detail and quote selection. /shipments shows printable labels, pickup, exceptions, cancellation and carrier timeline. Public /track/{reference} uses an opaque reference and redacts names, address and financial data.
- Operators fulfill orders. Viewers only read their own merchant's permitted data. Finance manages invoices, charges, partial refunds and reconciliation. Admins manage members, API clients and integration settings. /ops presents pending external outcomes, dead work, replay, audit and reporting freshness. Keep every task discoverable from navigation.
- Scoped merchant API under /api/v1/orgs/{org} imports orders, purchases labels, reads status and requests authorized invoice refunds. /hooks/carrier and /hooks/payments consume authenticated events. Use the same domain operations from HTML and API. Risk is assessed server-side. Never ask a user to supply a risk score.

## Decisions and invariants

Keep merchant membership, merchant order reference, parcel dimensions and weight, expiring carrier quote, purchase intent, shipment, pickup, tracking observations, invoice, charge, refund, ledger and provider receipts distinct. Snapshot price in integer cents. Quote belongs to the order revision and expires after 15 minutes. A parcel change invalidates earlier quotes. One purchase intent per order revision. An ambiguous timeout is pending reconciliation. Query the provider by stable key before retrying. The provider may already own the label.

Maintain forward-only tracking through labeled, collected, in transit and delivered. Record late events without regressing state. Cancellation and collection compete. Void only before collection and refund after confirmed void. Sum of pending and settled refunds cannot exceed captured funds. Use transaction-scoped authority for new refunds, live access on receipt replay and scoped idempotency keys. Separate carrier and payment concurrency, enqueue transactionally and reconcile missing callbacks by routine. Idempotently project settled amounts to reporting. Preserve operational commands and existing extension and policy evidence where still relevant.

## Experience and evidence

A practical dispatch desk with clear next action, parcel diagrams, a paper-like shipping label and event rail. Seed two merchants, distinct roles, parcel and invoice examples at multiple stages. Local carrier and payment simulators support duplicates, failure after acceptance and replay. Test cross-merchant IDs, expired quotes, concurrent purchase, duplicate callback, cancellation race, refund replay after role loss, partial over-refund refusal, one provider purchase after timeout, and reporting rebuild. Map any original tests that still need a separate home.
