# Beacon · Incident response and service status

Build examples/beacon on port 4106. Follow [the contract](contract.md). Use PostgreSQL 18 for operations and a separate reporting database. A monitoring provider already exists. Beacon coordinates humans and communicates impact. No telemetry ingestion engine, paging vendor account or policy language.

## Walkthrough

At 14:32 an email-delay signal opens one incident. Its duplicate creates no second page. The primary on-call engineer misses the page. At 14:37 the secondary receives it and acknowledges. The commander posts a private diagnostic and separately publishes “Delivery is delayed”. A customer subscribes. At 14:48 identify the cause, monitor recovery, then resolve at 15:21. Retry an unavailable outbound integration and catch reporting up. A private note never appears publicly.

## Pages and authority

- /status/{slug} shows components, active impact, planned maintenance and chronological published history. Component-specific subscriptions require confirmation and offer unsubscribe. Internal status pages require workspace membership. Public readers see only deliberately published summaries.
- /workspaces/{id} is a triage queue with owner, severity, age and next escalation. Responders declare, acknowledge, assign a commander, update phase and add internal notes on incident detail. Commander or manager publishes explicit customer text, changes severity and resolves. Display preview and destination. Managers edit teams, component mappings, shifts, overrides, escalation delays, maintenance and outbound destinations. /ops shows delivery attempts, manual replay and report freshness.
- Scoped /api/v1/workspaces/{id}/incidents supports list, create and acknowledge. /hooks/signals authenticates provider events and derives workspace from integration. Same transition logic across surfaces. A signed local outbound receiver can fail, retry and deduplicate. No live network dependency.

## Decisions and invariants

Separate workspace, membership, team, service, public component, shift, override, incident, signal, acknowledgement, timeline entry, public update, maintenance, subscription, delivery and reporting event. Deduplicate (integration, event ID), correlate repeat signals by open incident fingerprint, ignore older sequence numbers. Resolution closes that episode. A later fresh failure can open a new incident. Acknowledgement stops escalation, not service impact. Assignment alone is not acknowledgement. Store timestamps, actor, previous phase and revision.

Use UTC half-open shifts, override before regular assignment, visible manager fallback for gaps. Resolve recipients when work runs. Enqueue first page and a delayed secondary check in the primary transaction. On wake recheck episode, due time, live access and acknowledgement. Serialize delivery claims with acknowledgement. A message already handed to a provider cannot be recalled. Record this distinction. Routines reconcile overdue work and maintenance. Maintenance never hides a real incident. Compute public component status from worst active published impact, then maintenance, else operational. Report unavailable minutes from union of outage intervals clipped to the period. Show planned maintenance separately. Project by event ID, make rebuild repeatable.

## Experience and evidence

Quiet status typography with component history bars and text alternatives. Dense operator timeline with a strong visual boundary between internal and customer updates. Seed two isolated workspaces, two on-call teams, shifts, a gap, override, maintenance and a completed outage. Prove the timeline with injected time, delayed worker restart, acknowledgement before deadline, out-of-order signals, membership removal, overlapping impacts, publication privacy, duplicate outbound events and report replay.
