CREATE INDEX IF NOT EXISTS "index_cadre_bearer_tokens_by_tenant_id_and_label"
ON "cadre_bearer_tokens" ("tenant_id", "label");
