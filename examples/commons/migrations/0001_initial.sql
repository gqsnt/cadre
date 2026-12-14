CREATE TABLE IF NOT EXISTS "groups" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "slug" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "about" TEXT NOT NULL,
    "visibility" TEXT NOT NULL CHECK ("visibility" IN ('public', 'private')),
    "emblem" TEXT NOT NULL CHECK ("emblem" IN ('sprout', 'keystone', 'lantern', 'kettle')),
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "invites" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "group_id" INTEGER NOT NULL,
    "email" TEXT NOT NULL,
    "invited_by" INTEGER NOT NULL,
    "status" TEXT NOT NULL CHECK ("status" IN ('pending', 'accepted', 'expired')),
    "created_at" TEXT NOT NULL,
    "expires_at" TEXT NOT NULL,
    "accepted_at" TEXT
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "members" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "key" TEXT NOT NULL,
    "group_id" INTEGER NOT NULL,
    "user_id" INTEGER NOT NULL,
    "role" TEXT NOT NULL CHECK ("role" IN ('owner', 'moderator', 'member')),
    "status" TEXT NOT NULL CHECK ("status" IN ('active', 'removed')),
    "notify" TEXT NOT NULL CHECK ("notify" IN ('all', 'mentions', 'off')),
    "joined_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "mod_actions" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "group_id" INTEGER NOT NULL,
    "actor_id" INTEGER NOT NULL,
    "action" TEXT NOT NULL,
    "target" TEXT NOT NULL,
    "reason" TEXT NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "mutes" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "key" TEXT NOT NULL,
    "user_id" INTEGER NOT NULL,
    "thread_id" INTEGER NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "notifications" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "key" TEXT NOT NULL,
    "recipient_id" INTEGER NOT NULL,
    "group_id" INTEGER NOT NULL,
    "thread_id" INTEGER NOT NULL,
    "post_id" INTEGER NOT NULL,
    "actor_id" INTEGER NOT NULL,
    "kind" TEXT NOT NULL CHECK ("kind" IN ('mention', 'reply')),
    "created_at" TEXT NOT NULL,
    "read_at" TEXT
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "posts" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "thread_id" INTEGER NOT NULL,
    "group_id" INTEGER NOT NULL,
    "author_id" INTEGER NOT NULL,
    "parent_id" INTEGER,
    "body" TEXT NOT NULL,
    "state" TEXT NOT NULL CHECK ("state" IN ('visible', 'retracted', 'hidden')),
    "created_at" TEXT NOT NULL,
    "edited_at" TEXT
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "reactions" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "key" TEXT NOT NULL,
    "post_id" INTEGER NOT NULL,
    "user_id" INTEGER NOT NULL,
    "kind" TEXT NOT NULL CHECK ("kind" IN ('thanks', 'agree', 'helpful')),
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "read_marks" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "key" TEXT NOT NULL,
    "user_id" INTEGER NOT NULL,
    "thread_id" INTEGER NOT NULL,
    "read_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "reports" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "key" TEXT NOT NULL,
    "group_id" INTEGER NOT NULL,
    "thread_id" INTEGER NOT NULL,
    "post_id" INTEGER NOT NULL,
    "reporter_id" INTEGER NOT NULL,
    "reason" TEXT NOT NULL,
    "status" TEXT NOT NULL CHECK ("status" IN ('open', 'actioned', 'dismissed')),
    "created_at" TEXT NOT NULL,
    "resolved_by" INTEGER,
    "resolution" TEXT,
    "resolved_at" TEXT
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "threads" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "group_id" INTEGER NOT NULL,
    "author_id" INTEGER NOT NULL,
    "title" TEXT NOT NULL,
    "locked" BOOLEAN NOT NULL,
    "lock_note" TEXT,
    "created_at" TEXT NOT NULL,
    "last_activity_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "users" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "email" TEXT NOT NULL,
    "handle" TEXT NOT NULL,
    "display_name" TEXT NOT NULL,
    "password_hash" TEXT NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_groups_by_slug" ON "groups" ("slug");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_invites_by_group_id" ON "invites" ("group_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_invites_by_email" ON "invites" ("email");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_members_by_key" ON "members" ("key");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_members_by_group_id" ON "members" ("group_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_members_by_user_id" ON "members" ("user_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_mod_actions_by_group_id" ON "mod_actions" ("group_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_mutes_by_key" ON "mutes" ("key");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_mutes_by_user_id" ON "mutes" ("user_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_notifications_by_key" ON "notifications" ("key");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_notifications_by_recipient_id" ON "notifications" ("recipient_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_posts_by_thread_id" ON "posts" ("thread_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_posts_by_group_id" ON "posts" ("group_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_posts_by_author_id" ON "posts" ("author_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_reactions_by_key" ON "reactions" ("key");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_reactions_by_post_id" ON "reactions" ("post_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_read_marks_by_user_id" ON "read_marks" ("user_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_read_marks_by_key" ON "read_marks" ("key");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_reports_by_key" ON "reports" ("key");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_reports_by_group_id" ON "reports" ("group_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_threads_by_group_id" ON "threads" ("group_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_threads_by_author_id" ON "threads" ("author_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_users_by_email" ON "users" ("email");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_users_by_handle" ON "users" ("handle");
