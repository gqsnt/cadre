CREATE TABLE IF NOT EXISTS "condition_records" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "unit_id" INTEGER NOT NULL,
    "loan_id" INTEGER,
    "event" TEXT NOT NULL,
    "condition" TEXT NOT NULL CHECK ("condition" IN ('good', 'damaged', 'retired')),
    "note" TEXT NOT NULL,
    "staff_id" INTEGER NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "item_models" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "slug" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "category" TEXT NOT NULL CHECK ("category" IN ('camera', 'music', 'camping')),
    "summary" TEXT NOT NULL,
    "specs" TEXT NOT NULL,
    "kit" TEXT NOT NULL,
    "drawing" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "loans" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "reservation_id" INTEGER NOT NULL,
    "unit_id" INTEGER NOT NULL,
    "member_id" INTEGER NOT NULL,
    "location_id" INTEGER NOT NULL,
    "due_at" TEXT NOT NULL,
    "checked_out_at" TEXT NOT NULL,
    "checked_out_by" INTEGER NOT NULL,
    "returned_at" TEXT,
    "returned_by" INTEGER,
    "return_condition" TEXT CHECK ("return_condition" IN ('good', 'damaged', 'retired'))
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "locations" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "slug" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "address" TEXT NOT NULL,
    "hours" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "maintenance" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "unit_id" INTEGER NOT NULL,
    "location_id" INTEGER NOT NULL,
    "kind" TEXT NOT NULL CHECK ("kind" IN ('planned', 'repair')),
    "status" TEXT NOT NULL CHECK ("status" IN ('open', 'closed')),
    "start_date" TEXT NOT NULL,
    "end_date" TEXT,
    "reason" TEXT NOT NULL,
    "opened_by" INTEGER NOT NULL,
    "closed_by" INTEGER,
    "closed_at" TEXT,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "notifications" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "user_id" INTEGER NOT NULL,
    "reservation_id" INTEGER,
    "dedupe_key" TEXT NOT NULL,
    "subject" TEXT NOT NULL,
    "body" TEXT NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "overdue_marks" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "mark" TEXT NOT NULL,
    "reservation_id" INTEGER NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "reservation_events" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "reservation_id" INTEGER NOT NULL,
    "actor_id" INTEGER,
    "kind" TEXT NOT NULL,
    "detail" TEXT NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "reservations" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "member_id" INTEGER NOT NULL,
    "model_id" INTEGER NOT NULL,
    "location_id" INTEGER NOT NULL,
    "unit_id" INTEGER,
    "start_date" TEXT NOT NULL,
    "end_date" TEXT NOT NULL,
    "pickup_deadline" TEXT NOT NULL,
    "due_at" TEXT NOT NULL,
    "pickup_ref" TEXT NOT NULL,
    "status" TEXT NOT NULL CHECK ("status" IN ('booked', 'attention', 'collected', 'returned', 'cancelled', 'expired')),
    "note" TEXT NOT NULL,
    "version" BIGINT NOT NULL,
    "created_at" TEXT NOT NULL,
    "updated_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "units" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "model_id" INTEGER NOT NULL,
    "location_id" INTEGER NOT NULL,
    "serial" TEXT NOT NULL,
    "condition" TEXT NOT NULL CHECK ("condition" IN ('good', 'damaged', 'retired')),
    "version" BIGINT NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE TABLE IF NOT EXISTS "users" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "email" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "password_hash" TEXT NOT NULL,
    "role" TEXT NOT NULL CHECK ("role" IN ('member', 'staff')),
    "desk_id" INTEGER,
    "member_ref" TEXT NOT NULL,
    "created_at" TEXT NOT NULL
);
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_condition_records_by_unit_id" ON "condition_records" ("unit_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_item_models_by_slug" ON "item_models" ("slug");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_loans_by_reservation_id" ON "loans" ("reservation_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_loans_by_unit_id" ON "loans" ("unit_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_loans_by_member_id" ON "loans" ("member_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_loans_by_location_id" ON "loans" ("location_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_locations_by_slug" ON "locations" ("slug");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_maintenance_by_unit_id" ON "maintenance" ("unit_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_maintenance_by_location_id" ON "maintenance" ("location_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_notifications_by_user_id" ON "notifications" ("user_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_notifications_by_dedupe_key" ON "notifications" ("dedupe_key");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_overdue_marks_by_mark" ON "overdue_marks" ("mark");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_reservation_events_by_reservation_id" ON "reservation_events" ("reservation_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_reservations_by_member_id" ON "reservations" ("member_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_reservations_by_model_id" ON "reservations" ("model_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_reservations_by_location_id" ON "reservations" ("location_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_reservations_by_unit_id" ON "reservations" ("unit_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_reservations_by_pickup_ref" ON "reservations" ("pickup_ref");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_units_by_model_id" ON "units" ("model_id");
-- #[toasty::breakpoint]
CREATE INDEX IF NOT EXISTS "index_units_by_location_id" ON "units" ("location_id");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_units_by_serial" ON "units" ("serial");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_users_by_email" ON "users" ("email");
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX IF NOT EXISTS "index_users_by_member_ref" ON "users" ("member_ref");
