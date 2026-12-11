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
