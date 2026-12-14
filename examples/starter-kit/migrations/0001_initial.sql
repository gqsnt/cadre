CREATE TABLE IF NOT EXISTS "accounts" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "email" TEXT NOT NULL,
    "display_name" TEXT NOT NULL,
    "password_hash" TEXT NOT NULL,
    "verified_at" TEXT,
    "theme" TEXT NOT NULL CHECK ("theme" IN ('system', 'light', 'dark')),
    "deleted_at" TEXT,
    "created_at" TEXT NOT NULL,
    "updated_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "auth_challenges" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "account_id" INTEGER NOT NULL,
    "email" TEXT NOT NULL,
    "purpose" TEXT NOT NULL CHECK ("purpose" IN ('verify_email', 'password_reset')),
    "token_hash" TEXT NOT NULL,
    "expires_at" TEXT NOT NULL,
    "consumed_at" TEXT,
    "invalidated_at" TEXT,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_accounts_by_email" ON "accounts" ("email");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_auth_challenges_by_account_id" ON "auth_challenges" ("account_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_auth_challenges_by_token_hash" ON "auth_challenges" ("token_hash");
