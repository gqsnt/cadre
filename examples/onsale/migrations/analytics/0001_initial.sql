CREATE TABLE "entries" (
    "id" BIGINT PRIMARY KEY,
    "org_id" BIGINT NOT NULL,
    "event_id" BIGINT NOT NULL,
    "operation" TEXT NOT NULL,
    "amount" BIGINT NOT NULL,
    "recorded" TIMESTAMPTZ NOT NULL
);
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX "index_entries_by_operation" ON "entries" ("operation");
