CREATE TABLE IF NOT EXISTS "bookings" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "session_id" INTEGER NOT NULL,
    "user_id" INTEGER NOT NULL,
    "status" TEXT NOT NULL CHECK ("status" IN ('confirmed', 'waiting', 'cancelled', 'left', 'class_cancelled')),
    "active_slot" TEXT,
    "auto_promote" BOOLEAN NOT NULL,
    "joined_at" TEXT NOT NULL,
    "confirmed_at" TEXT,
    "closed_at" TEXT,
    "attended" BOOLEAN,
    "reminder_queued_at" TEXT
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "class_sessions" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "workshop_id" INTEGER NOT NULL,
    "instructor_id" INTEGER NOT NULL,
    "starts_at" TEXT NOT NULL,
    "ends_at" TEXT NOT NULL,
    "capacity" BIGINT NOT NULL CHECK ("capacity" > 0),
    "status" TEXT NOT NULL CHECK ("status" IN ('scheduled', 'cancelled')),
    "cancel_reason" TEXT,
    "version" BIGINT NOT NULL,
    CHECK ("ends_at" > "starts_at")
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "instructors" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "slug" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "craft" TEXT NOT NULL,
    "bio" TEXT NOT NULL,
    "user_id" INTEGER
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "mailbox_messages" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "user_id" INTEGER NOT NULL,
    "delivery_key" TEXT NOT NULL,
    "recipient" TEXT NOT NULL,
    "subject" TEXT NOT NULL,
    "body" TEXT NOT NULL,
    "sent_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "users" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "email" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "password_hash" TEXT NOT NULL,
    "role" TEXT NOT NULL CHECK ("role" IN ('member', 'instructor', 'manager')),
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "workshops" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "slug" TEXT NOT NULL,
    "title" TEXT NOT NULL,
    "discipline" TEXT NOT NULL CHECK ("discipline" IN ('ceramics', 'photography', 'woodworking', 'cooking')),
    "level" TEXT NOT NULL CHECK ("level" IN ('beginner', 'intermediate', 'advanced')),
    "summary" TEXT NOT NULL,
    "materials" TEXT NOT NULL,
    "access" TEXT NOT NULL,
    "location" TEXT NOT NULL,
    "duration_minutes" BIGINT NOT NULL
);
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_bookings_by_session_id" ON "bookings" ("session_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_bookings_by_active_slot" ON "bookings" ("active_slot");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_bookings_by_user_id" ON "bookings" ("user_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_class_sessions_by_instructor_id" ON "class_sessions" ("instructor_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_class_sessions_by_starts_at" ON "class_sessions" ("starts_at");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_class_sessions_by_workshop_id" ON "class_sessions" ("workshop_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_instructors_by_slug" ON "instructors" ("slug");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_instructors_by_user_id" ON "instructors" ("user_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_mailbox_messages_by_delivery_key" ON "mailbox_messages" ("delivery_key");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_mailbox_messages_by_user_id" ON "mailbox_messages" ("user_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_users_by_email" ON "users" ("email");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_workshops_by_slug" ON "workshops" ("slug");
