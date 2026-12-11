CREATE TABLE IF NOT EXISTS "telemetry_events" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "tenant_id" INTEGER NOT NULL,
    "name" TEXT NOT NULL,
    "payload_json" TEXT NOT NULL,
    "occurred_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "daily_metrics" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "tenant_id" INTEGER NOT NULL,
    "day" TEXT NOT NULL,
    "shipment_count" BIGINT NOT NULL,
    "revenue_cents" BIGINT NOT NULL
);
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_telemetry_events_by_tenant_id_and_occurred_at" ON "telemetry_events" ("tenant_id", "occurred_at");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_daily_metrics_by_tenant_id_and_day" ON "daily_metrics" ("tenant_id", "day");
