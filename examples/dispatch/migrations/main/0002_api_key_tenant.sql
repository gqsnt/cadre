-- Preserve the recorded migration ID and name for existing databases.
CREATE INDEX IF NOT EXISTS "index_memberships_by_account_id" ON "memberships" ("account_id");
