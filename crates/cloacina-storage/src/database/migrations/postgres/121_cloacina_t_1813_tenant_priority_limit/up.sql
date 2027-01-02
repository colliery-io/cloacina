-- CLOACINA-T-1813: the best priority that the work of a tenant can have
-- (0 the highest, 10 the lowest). 0 is no limit. A platform admin sets it
-- (`PUT /v1/tenants/{tenant_id}/limits/priority`). Server mode only, as the
-- table is: Postgres.
ALTER TABLE tenant_settings
    ADD COLUMN max_priority SMALLINT NOT NULL DEFAULT 0
    CHECK (max_priority BETWEEN 0 AND 10);
