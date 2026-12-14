CREATE TABLE "projections" (
    "id" BIGINT PRIMARY KEY,
    "workspace" BIGINT NOT NULL,
    "component" BIGINT NOT NULL,
    "incident" BIGINT NOT NULL,
    "starts" TIMESTAMPTZ NOT NULL,
    "ends" TIMESTAMPTZ,
    "revision" BIGINT NOT NULL
);
