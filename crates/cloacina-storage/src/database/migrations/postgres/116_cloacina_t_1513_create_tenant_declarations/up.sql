-- CLOACINA-T-1513: what the tenants file declares, and the state of the file
-- (design CLOACINA-D-0023, section 3.3). There is no tenants table: a tenant
-- is a Postgres schema. Global tables (`cloacina_global`); tenant removal
-- deletes the rows of the tenant. Server mode only: Postgres. A SQLite server
-- has no tenants.

-- One row per declared tenant (`pool` = '') and per declared pool. A row
-- that the file no longer lists is 'undeclared', not deleted.
CREATE TABLE tenant_declarations (
    tenant_id TEXT NOT NULL,
    pool TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL CHECK (status IN ('declared', 'undeclared')),
    -- The digest of the file that last declared it.
    file_digest TEXT NOT NULL,
    declared_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, pool)
);

-- One row: the last applied file, and the errors of the last refused file.
CREATE TABLE tenants_file_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    -- NULL until a file is applied.
    applied_digest TEXT,
    applied_at TIMESTAMPTZ,
    -- A JSON list of strings. NULL: the last file read was applied.
    errors TEXT,
    errors_digest TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
