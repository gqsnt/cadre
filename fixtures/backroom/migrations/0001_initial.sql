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
CREATE UNIQUE INDEX IF NOT EXISTS "index_users_by_email" ON "users" ("email");
