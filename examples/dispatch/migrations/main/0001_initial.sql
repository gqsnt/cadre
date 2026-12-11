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
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "tenants" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "name" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "accounts" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "email" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "password_hash" TEXT NOT NULL,
    "disabled_at" TEXT
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "memberships" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "tenant_id" INTEGER NOT NULL,
    "account_id" INTEGER NOT NULL,
    "role" TEXT NOT NULL CHECK ("role" IN ('owner', 'ops', 'viewer'))
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "shipments" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "tenant_id" INTEGER NOT NULL,
    "reference" TEXT NOT NULL,
    "status" TEXT NOT NULL CHECK ("status" IN ('pending', 'labeled', 'cancelled')),
    "tracking_number" TEXT,
    "version" BIGINT NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "invoices" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "tenant_id" INTEGER NOT NULL,
    "reference" TEXT NOT NULL,
    "status" TEXT NOT NULL CHECK ("status" IN ('open', 'paid', 'refunded')),
    "total_cents" BIGINT NOT NULL,
    "version" BIGINT NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "dispatch_sessions" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "token_hash" TEXT NOT NULL,
    "account_id" INTEGER NOT NULL,
    "csrf_token" TEXT NOT NULL,
    "auth_hash" TEXT NOT NULL,
    "device_fingerprint" TEXT NOT NULL,
    "user_agent" TEXT NOT NULL,
    "replaced_by" TEXT,
    "reauth_at" TEXT,
    "expires_at" TEXT NOT NULL,
    "revoked_at" TEXT,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "dispatch_api_keys" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "account_id" INTEGER NOT NULL,
    "label" TEXT NOT NULL,
    "token_hash" TEXT NOT NULL,
    "scopes_json" TEXT NOT NULL,
    "expires_at" TEXT,
    "revoked_at" TEXT,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_accounts_by_email" ON "accounts" ("email");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_memberships_by_tenant_id_and_account_id" ON "memberships" ("tenant_id", "account_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_memberships_by_account_id" ON "memberships" ("account_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_shipments_by_tenant_id_and_reference" ON "shipments" ("tenant_id", "reference");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_invoices_by_tenant_id_and_reference" ON "invoices" ("tenant_id", "reference");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_dispatch_sessions_by_token_hash" ON "dispatch_sessions" ("token_hash");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_dispatch_sessions_by_account_id" ON "dispatch_sessions" ("account_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_dispatch_sessions_by_expires_at" ON "dispatch_sessions" ("expires_at");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_dispatch_api_keys_by_token_hash" ON "dispatch_api_keys" ("token_hash");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_dispatch_api_keys_by_account_id" ON "dispatch_api_keys" ("account_id");
