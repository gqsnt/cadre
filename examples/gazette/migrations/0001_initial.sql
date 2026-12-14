-- Gazette initial SQLite schema matching Toasty 0.11 models.

CREATE TABLE IF NOT EXISTS "users" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "email" TEXT NOT NULL,
    "slug" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "bio" TEXT NOT NULL,
    "role" TEXT NOT NULL CHECK ("role" IN ('reader', 'writer', 'editor')),
    "password_hash" TEXT NOT NULL,
    "last_login_at" TEXT,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "stories" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "slug" TEXT NOT NULL,
    "author_id" INTEGER NOT NULL,
    "live_revision_id" INTEGER,
    "latest_revision_id" INTEGER,
    "scheduled_revision_id" INTEGER,
    "scheduled_for" TEXT,
    "scheduled_zone" TEXT,
    "first_published_at" TEXT,
    "live_published_at" TEXT,
    "withdrawn_at" TEXT,
    "is_featured" BOOLEAN NOT NULL,
    "cover_motif" TEXT NOT NULL,
    "version" BIGINT NOT NULL,
    "created_at" TEXT NOT NULL,
    "updated_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "story_revisions" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "story_id" INTEGER NOT NULL,
    "revision_number" BIGINT NOT NULL,
    "author_id" INTEGER NOT NULL,
    "title" TEXT NOT NULL,
    "summary" TEXT NOT NULL,
    "sections_json" TEXT NOT NULL,
    "reading_minutes" BIGINT NOT NULL,
    "status" TEXT NOT NULL CHECK ("status" IN ('draft', 'submitted', 'changes_requested', 'approved', 'published', 'superseded')),
    "parent_revision_id" INTEGER,
    "created_at" TEXT NOT NULL,
    "submitted_at" TEXT,
    "approved_at" TEXT,
    "published_at" TEXT
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "review_events" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "story_id" INTEGER NOT NULL,
    "revision_id" INTEGER NOT NULL,
    "actor_id" INTEGER NOT NULL,
    "action" TEXT NOT NULL CHECK ("action" IN ('created', 'edited', 'submitted', 'changes_requested', 'approved', 'scheduled', 'schedule_superseded', 'published', 'published_by_schedule', 'withdrawn', 'featured', 'unfeatured')),
    "note" TEXT NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "topics" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "slug" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "description" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "revision_topics" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "revision_id" INTEGER NOT NULL,
    "topic_id" INTEGER NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "collections" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "slug" TEXT NOT NULL,
    "title" TEXT NOT NULL,
    "description" TEXT NOT NULL,
    "is_featured" BOOLEAN NOT NULL,
    "created_at" TEXT NOT NULL,
    "updated_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "collection_items" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "collection_id" INTEGER NOT NULL,
    "story_id" INTEGER NOT NULL,
    "position" BIGINT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "bookmarks" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "user_id" INTEGER NOT NULL,
    "story_id" INTEGER NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "comments" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "story_id" INTEGER NOT NULL,
    "author_id" INTEGER NOT NULL,
    "body" TEXT NOT NULL,
    "status" TEXT NOT NULL CHECK ("status" IN ('visible', 'retracted', 'hidden')),
    "reported_count" BIGINT NOT NULL,
    "last_report_reason" TEXT,
    "moderated_by" INTEGER,
    "moderation_note" TEXT,
    "created_at" TEXT NOT NULL,
    "updated_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "preview_links" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "story_id" INTEGER NOT NULL,
    "revision_id" INTEGER NOT NULL,
    "token_hash" TEXT NOT NULL,
    "token_prefix" TEXT NOT NULL,
    "created_by" INTEGER NOT NULL,
    "expires_at" TEXT NOT NULL,
    "revoked_at" TEXT,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "subscribers" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "email" TEXT NOT NULL,
    "status" TEXT NOT NULL CHECK ("status" IN ('pending', 'confirmed', 'unsubscribed')),
    "confirm_token_hash" TEXT NOT NULL,
    "confirmed_at" TEXT,
    "unsubscribed_at" TEXT,
    "created_at" TEXT NOT NULL,
    "updated_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "unsubscribe_tokens" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "subscriber_id" INTEGER NOT NULL,
    "token_hash" TEXT NOT NULL,
    "revoked_at" TEXT,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "mail_outbox" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "operation_id" TEXT NOT NULL,
    "kind" TEXT NOT NULL CHECK ("kind" IN ('confirmation', 'story_issue')),
    "recipient_email" TEXT NOT NULL,
    "subject" TEXT NOT NULL,
    "body_text" TEXT NOT NULL,
    "story_id" INTEGER,
    "revision_id" INTEGER,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_users_by_email" ON "users" ("email");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_users_by_slug" ON "users" ("slug");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_stories_by_slug" ON "stories" ("slug");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_stories_by_author_id" ON "stories" ("author_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_stories_by_scheduled_for" ON "stories" ("scheduled_for");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_story_revisions_by_story_id" ON "story_revisions" ("story_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_story_revisions_by_author_id" ON "story_revisions" ("author_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_story_revisions_story_rev" ON "story_revisions" ("story_id", "revision_number");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_review_events_by_story_id" ON "review_events" ("story_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_review_events_by_revision_id" ON "review_events" ("revision_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_topics_by_slug" ON "topics" ("slug");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_revision_topics_by_revision_id" ON "revision_topics" ("revision_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_revision_topics_by_topic_id" ON "revision_topics" ("topic_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_revision_topics_pair" ON "revision_topics" ("revision_id", "topic_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_collections_by_slug" ON "collections" ("slug");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_collection_items_by_collection_id" ON "collection_items" ("collection_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_collection_items_by_story_id" ON "collection_items" ("story_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_collection_items_pair" ON "collection_items" ("collection_id", "story_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_bookmarks_by_user_id" ON "bookmarks" ("user_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_bookmarks_by_story_id" ON "bookmarks" ("story_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_bookmarks_pair" ON "bookmarks" ("user_id", "story_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_comments_by_story_id" ON "comments" ("story_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_comments_by_author_id" ON "comments" ("author_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_preview_links_by_story_id" ON "preview_links" ("story_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_preview_links_by_revision_id" ON "preview_links" ("revision_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_preview_links_by_token_hash" ON "preview_links" ("token_hash");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_subscribers_by_email" ON "subscribers" ("email");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_subscribers_by_confirm_token_hash" ON "subscribers" ("confirm_token_hash");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_unsubscribe_tokens_by_subscriber_id" ON "unsubscribe_tokens" ("subscriber_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_unsubscribe_tokens_by_token_hash" ON "unsubscribe_tokens" ("token_hash");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_mail_outbox_by_operation_id" ON "mail_outbox" ("operation_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_mail_outbox_by_recipient_email" ON "mail_outbox" ("recipient_email");
