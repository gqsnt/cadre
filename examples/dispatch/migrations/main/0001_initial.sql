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
CREATE UNIQUE INDEX IF NOT EXISTS "index_accounts_by_email" ON "accounts" ("email");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_memberships_by_tenant_id_and_account_id" ON "memberships" ("tenant_id", "account_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_shipments_by_tenant_id_and_reference" ON "shipments" ("tenant_id", "reference");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_invoices_by_tenant_id_and_reference" ON "invoices" ("tenant_id", "reference");
