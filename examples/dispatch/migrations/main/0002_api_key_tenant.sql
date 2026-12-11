ALTER TABLE "dispatch_api_keys" ADD COLUMN "tenant_id" INTEGER;
-- #[toasty::breakpoint]
CREATE INDEX "index_dispatch_api_keys_by_tenant_id_and_label"
    ON "dispatch_api_keys" ("tenant_id", "label");
