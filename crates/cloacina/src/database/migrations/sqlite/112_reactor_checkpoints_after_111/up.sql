-- CLOACINA-T-1401: a database that ran migration 111 before CLOACINA-T-1379
-- has no `reactor_checkpoints`. Migration 111 was changed after it ran there,
-- so diesel does not run it again. On a new database this changes nothing.
-- The three nullable checkpoint columns that such a database still has on
-- `reactor_assignments` stay: SQLite has no DROP COLUMN IF EXISTS, and no
-- code reads them.

CREATE TABLE IF NOT EXISTS reactor_checkpoints (
    tenant_id TEXT NOT NULL DEFAULT '',
    reactor_name TEXT NOT NULL,
    epoch BIGINT NOT NULL,
    version BIGINT NULL,
    state BLOB NULL,
    stored_at TEXT NULL,
    PRIMARY KEY (tenant_id, reactor_name)
);
