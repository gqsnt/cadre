# Gazette · An independent magazine

Build examples/gazette on SQLite, port 4102. Follow [the contract](contract.md). This is an editorial product. Reading should work without an account. No CMS plugin system, arbitrary HTML, third-party newsletter or public JSON mirror.

## Walkthrough

Read a cover story and its collection. Bookmark it and comment as a reader. A writer prepares a correction, shares a limited preview and submits it. An editor requests changes and schedules a revised version. The old story remains public until the new edition appears in search and RSS. Moderate a comment and unsubscribe from the issue email.

## Pages and authority

- /, /stories/{slug}, /topics/{slug}, /authors/{slug}, /collections/{slug}, /search and /feed.xml all project the same published revision. Include byline, date, summary, ordered sections, reading links, stable canonical URL and real RSS with escaped XML. Support tags and paginated search.
- Signup, login, POST logout. Readers manage /saved and comments. Only authors of comments can retract them. Editors moderate reported comments. Provide newsletter opt-in with confirmation and a revocable unsubscribe link with a confirm form.
- /desk shows own drafts for writers and a review queue for editors. Allow create, edit, submit, request changes with feedback, approve a specific revision, schedule, publish immediately, withdraw and view history. Editors manage featured stories and collections. Private preview links are revocable, expire after one day and name a single revision. Avoid indexing previews.

## State and work

Story identity and slug persist across immutable revisions. Store author, structured plain-text sections, topics, revision number and review events. Edits after submission need new review. Guard conflicting edits. A scheduled version is pinned and superseded only by explicit editor action. A due routine atomically sets the live pointer and queues delivery. Publish immediately uses the same transition. Until committed no draft text may enter search snippets, feeds, profile counts or email. Send each confirmed subscriber one message per new story, skip corrections and recheck unsubscribe. Local outbox must be inspectable.

## Experience and evidence

Strong serif masthead, editorial grid, original cover art, pull quotes and a narrow, quiet article column. Desk favors revision history and clear dates. Seed two authors, editor, reader, several linked stories, draft, collection and scheduled piece. Test revision visibility everywhere before and after the clock boundary, expired preview, competing editors, XML escaping, writer refusal, retract/moderate and duplicate delivery.
