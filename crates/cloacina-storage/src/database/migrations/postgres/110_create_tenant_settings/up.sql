-- CLOACINA-T-1372: the settings of each tenant, set by a tenant admin or a
-- platform admin (`PATCH /v1/tenants/{tenant_id}/settings`).
-- `refuse_dirty_packages`: refuse at upload a package whose
-- `[metadata] source` has `dirty = true`. A tenant with no row has the
-- defaults. A global table (`cloacina_global`); tenant removal deletes the
-- row. Server mode only — Postgres. Migration 110: the next free number
-- after 109.
CREATE TABLE tenant_settings (
    tenant_id TEXT PRIMARY KEY,
    refuse_dirty_packages BOOLEAN NOT NULL DEFAULT false,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
