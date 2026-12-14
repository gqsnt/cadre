# Commons · Local discussion groups

Build examples/commons on SQLite, port 4103. Follow [the contract](contract.md). Neighbours use one account across independent groups. One public gardening group and one private building committee make the visibility rules easy to inspect. No real-time chat, recommendation engine, federation or custom auth backend.

## Walkthrough

Find a seed exchange, join, post a reply and mention a neighbour. Accept a private committee invitation, see a private discussion, mute it and leave. Search, profile, inbox, links and counts must immediately respect membership. A moderator handles a report and locks the thread. The former member cannot reply from a stale tab.

## Pages and authority

- / discovers public communities. /groups/{slug} lists visible threads with filters, pagination and membership actions. /threads/{id} shows the discussion and quoted reply context. Search and /people/{name} show only visible activity. Hide private groups from outsiders, including titles and aggregate counts.
- Public signup, login and POST logout. Members start topics, reply, edit their posts, retract, react, mention, report and mute. Use one level of replies with a parent reference, preserve descendants of tombstones. /inbox supports mark read and per-group notification preferences. Provide a mobile reading flow.
- /groups/{slug}/manage is for that group's moderators. Invite by address, remove members, review reports, hide a post and lock/unlock. Protect the last moderator. A private invitation accepts once within 48 hours for the matching signed-in email. Show a deliberate confirmation before joining. No automatic membership from following links.

## State and work

Separate account, group, membership with role, invite, thread, post, reaction, report, mute and notification. One membership, reaction of each kind and notification per recipient/event. Enforce parent and thread membership consistency. A blocked or removed actor cannot mutate. A lock blocks new replies. Moderation records actor and reason. Apply visibility before pagination. Mention and reply work deduplicates recipients, suppresses self, respects mute/settings and rechecks access at delivery and display. Include a local digest or inbox job, never leak private excerpts through a public response.

## Experience and evidence

Inviting type, distinctive group emblems, dense but calm thread lists with unread markers and visible reply context. Seed owner, moderator, members, outsider, expired invite and reported thread. Test wrong group moderation, removed recipient while work is pending, stale counters, invitation replay, lock races and repeated reaction toggles.
