# Forge · Reviewed software releases

Build examples/forge on port 4107. Follow [the contract](contract.md). Use a single PostgreSQL 18 database. Release metadata and release publication only. Do not execute builds, run user code or deploy anything. A local repository simulator supplies events.

## Walkthrough

A maintainer drafts 2.4.0 with release notes, commit and target. Two colleagues approve. The author changes the commit, clearing approvals. A late build success arrives for the old commit. A fresh build succeeds and two reviewers approve again. Schedule production, then revoke one reviewer's access before it runs. The release blocks with an explanation. A replacement approves, a manager reschedules, and the public changelog updates once.

## Pages and authority

- / and /changelog/{project} expose released public versions and notes only. Private projects and internal environments stay private. Login and POST logout. /orgs/{org}/projects lists visible repositories and release trains. Project settings manage environments, integration and membership for admins.
- /releases/{id} displays revision diff, build state, review requests, approvals, schedule and ordered audit history. Authors edit drafts and request review. Reviewers approve or request changes with reasons. Managers schedule, publish immediately, cancel and retry a blocked release. /reviews is a personal queue. /operations lists stalled attempts and notification delivery.
- Scoped clients list releases and create drafts under /api/v1/orgs/{org}/projects/{project}. Signed /hooks/builds delivers external run ID, attempt, sequence, commit, project and result. Simulate repeated and out-of-order events. Build credentials cannot grant approval.

## Decisions and invariants

Organization, role assignments, project, environment, release, immutable revision, review, build observation, publication intent, published version, delivery and audit entry are separate. A revision pins notes, commit digest, target and version. Protect against stale edits. A change creates a fresh revision and supersedes pending intents. Two different currently authorized non-author reviewers must approve the exact production revision. Staging requires one. A change request blocks that revision until revised. A green build must match the commit and latest run attempt. Older sequence numbers cannot overwrite newer observations.

Queued publication must recheck the initiating manager, current reviewer grants, pinned revision, build and target policy at execution. Use delegated work where applicable and persist a visible block on loss of authority. Immediate publication runs the same checks. A due routine handles long horizons. At most one published result per project, environment and version. Atomically write immutable output, audit and queued local notifications. Replays never duplicate publication. Failed delivery can be retried independently.

## Experience and evidence

A compact engineer's workbench with version rail, monospace digests, readable change comparison and explicit reasons beside each unmet gate. Public changelog reads like release notes. Seed two organizations, two projects, public/private history, staging and production, author, three reviewers and manager. Test self-review refusal, duplicated votes, lost permissions, revise versus publish, stale callbacks, simultaneous manual and scheduled publication, private history isolation and retry.
