CREATE TABLE IF NOT EXISTS "notes" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "title" TEXT NOT NULL,
    "body" TEXT NOT NULL,
    "created_at" TEXT NOT NULL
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
CREATE TABLE IF NOT EXISTS "cadre_idempotency" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "scope_key" TEXT NOT NULL,
    "request_hash" TEXT NOT NULL,
    "response_json" TEXT NOT NULL,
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
    "caused_by_request_id" TEXT,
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
CREATE INDEX IF NOT EXISTS "index_cadre_idempotency_by_expires_at" ON "cadre_idempotency" ("expires_at");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_cadre_idempotency_by_scope_key" ON "cadre_idempotency" ("scope_key");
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
