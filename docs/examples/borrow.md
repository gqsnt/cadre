# Borrow · A library of things

Build examples/borrow on SQLite, port 4104. Follow [the contract](contract.md). Members borrow physical equipment at two neighborhood desks. No payments, fines, shipping or API.

## Walkthrough

Find a camera at East Desk for a weekend. Reserve it, collect with a member reference and return it damaged. A later borrower sees a replacement or a clear needs-attention state. Staff repairs the camera and makes it bookable. A second hold expires uncollected.

## Pages and authority

- /catalog and /items/{slug} expose models, specs, included kit, desk, available dates and alternatives. Filter by dates, category and location, with pagination. Visitors never see borrower details or personal history.
- Signup, login, POST logout. /loans shows reservations, pickup reference, due date, cancellation, active loan and history for the current member. A member can reserve an available model and cancel before collection.
- /desk is staff-only, scoped to the assigned location. Look up a pickup, check out the assigned serial, return with condition, report damage and see overdue or displaced loans. /inventory manages units, locations, maintenance windows and repair completion. These operations need explicit confirmation and a history.

## State and work

Separate model, unit, location, reservation, loan, condition record and maintenance. Use local calendar dates in Europe/Paris, half-open intervals [pickup, return), one to fourteen days. Pickups by 18:00 local on the start day. Returns due before 10:00 on the return day, new pickup from 10:00. A transaction assigns an eligible physical unit in stable order. Block overlap with reservations and maintenance. Never check out a unit still on loan. Expire uncollected bookings on access and by routine. Late returns and damage trigger reassignment at the same desk when possible, else surface a conflict for staff to resolve or cancel. Never erase the original history. Staff close repair explicitly.

Queue confirmations, changes and one reminder per overdue local date. Recheck current loan state. Local delivery can be inspected. Seed a camera model with two serials, music and camping gear, two locations, two members, staff, a broken unit, an overdue loan and a future booking.

## Experience and evidence

Practical field-guide design, equipment drawings, legible availability strip, clear date legend, touch-friendly desk actions. Test last-unit contention, adjacent intervals, location isolation, daylight-saving boundary, overdue blocking, maintenance conflicts, duplicate return and a stale reminder after return.
