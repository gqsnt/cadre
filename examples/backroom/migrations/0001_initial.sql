-- Existing Backroom databases created with push_schema already have these tables and indexes.

CREATE TABLE IF NOT EXISTS "audit_events" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "user_id" INTEGER NOT NULL,
    "org_id" INTEGER,
    "action" TEXT NOT NULL,
    "detail" TEXT NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "bearer_tokens" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "token_hash" TEXT NOT NULL,
    "user_id" INTEGER NOT NULL,
    "can_refund" BOOLEAN NOT NULL,
    "revoked_at" TEXT
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "cadre_bearer_tokens" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "token_hash" TEXT NOT NULL,
    "user_id" TEXT NOT NULL,
    "grant_json" TEXT NOT NULL,
    "expires_at" TEXT,
    "revoked_at" TEXT,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "cadre_cron_cursors" (
    "schedule_id" TEXT NOT NULL,
    "last_scheduled_for_utc" TEXT,
    "lease_owner" TEXT,
    "lease_until" TEXT,
    "updated_at" TEXT NOT NULL,
    PRIMARY KEY ("schedule_id")
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "cadre_cron_ticks" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "tick_key" TEXT NOT NULL,
    "schedule_id" TEXT NOT NULL,
    "scheduled_for_utc" TEXT NOT NULL,
    "outbox_id" INTEGER NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "cadre_flash" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "nonce_hash" TEXT NOT NULL,
    "recipient_hash" TEXT NOT NULL,
    "destination" TEXT NOT NULL,
    "payload_json" TEXT NOT NULL,
    "expires_at" TEXT NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "cadre_outbox" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "queue" TEXT NOT NULL,
    "state" TEXT NOT NULL CHECK ("state" IN ('ready', 'running', 'done', 'dead')),
    "job_name" TEXT NOT NULL,
    "job_version" BIGINT NOT NULL,
    "payload_json" TEXT NOT NULL,
    "auth_kind" TEXT NOT NULL,
    "delegated_actor_json" TEXT,
    "generation" BIGINT NOT NULL,
    "attempt" BIGINT NOT NULL,
    "max_attempts" BIGINT NOT NULL,
    "run_at" TEXT NOT NULL,
    "lease_until" TEXT,
    "deadline_utc" TEXT,
    "last_error" TEXT,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "cadre_sessions" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "token_hash" TEXT NOT NULL,
    "user_id" TEXT NOT NULL,
    "csrf_token" TEXT NOT NULL,
    "auth_hash" TEXT NOT NULL,
    "replaced_by" TEXT,
    "reauth_at" TEXT,
    "meta_json" TEXT NOT NULL,
    "expires_at" TEXT NOT NULL,
    "revoked_at" TEXT,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "memberships" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "org_id" INTEGER NOT NULL,
    "user_id" INTEGER NOT NULL,
    "role" TEXT NOT NULL CHECK ("role" IN ('admin', 'staff'))
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "orders" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "org_id" INTEGER NOT NULL,
    "reference" TEXT NOT NULL,
    "status" TEXT NOT NULL CHECK ("status" IN ('paid', 'refunded', 'archived')),
    "total_cents" BIGINT NOT NULL,
    "version" BIGINT NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "orgs" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "name" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "refunds" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "org_id" INTEGER NOT NULL,
    "order_id" INTEGER NOT NULL,
    "actor_id" INTEGER NOT NULL,
    "amount_cents" BIGINT NOT NULL,
    "reason" TEXT NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "sessions" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "token_hash" TEXT NOT NULL,
    "user_id" INTEGER NOT NULL,
    "csrf_token" TEXT NOT NULL,
    "user_agent" TEXT NOT NULL,
    "expires_at" TEXT NOT NULL,
    "revoked_at" TEXT
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "users" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "email" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "password_hash" TEXT NOT NULL,
    "last_login_at" TEXT
);
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_audit_events_by_user_id" ON "audit_events" ("user_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_bearer_tokens_by_token_hash" ON "bearer_tokens" ("token_hash");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_bearer_tokens_by_user_id" ON "bearer_tokens" ("user_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_cadre_bearer_tokens_by_token_hash" ON "cadre_bearer_tokens" ("token_hash");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_cadre_bearer_tokens_by_user_id" ON "cadre_bearer_tokens" ("user_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_cadre_cron_ticks_by_schedule_id" ON "cadre_cron_ticks" ("schedule_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_cadre_cron_ticks_by_tick_key" ON "cadre_cron_ticks" ("tick_key");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_cadre_flash_by_expires_at" ON "cadre_flash" ("expires_at");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_cadre_flash_by_nonce_hash" ON "cadre_flash" ("nonce_hash");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_cadre_outbox_by_queue" ON "cadre_outbox" ("queue");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_cadre_outbox_by_run_at" ON "cadre_outbox" ("run_at");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_cadre_outbox_by_state" ON "cadre_outbox" ("state");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_cadre_sessions_by_expires_at" ON "cadre_sessions" ("expires_at");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_cadre_sessions_by_token_hash" ON "cadre_sessions" ("token_hash");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_cadre_sessions_by_user_id" ON "cadre_sessions" ("user_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_memberships_by_org_id" ON "memberships" ("org_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_memberships_by_user_id" ON "memberships" ("user_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_orders_by_org_id" ON "orders" ("org_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_refunds_by_order_id" ON "refunds" ("order_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_refunds_by_org_id" ON "refunds" ("org_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_sessions_by_token_hash" ON "sessions" ("token_hash");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_sessions_by_user_id" ON "sessions" ("user_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_users_by_email" ON "users" ("email");
