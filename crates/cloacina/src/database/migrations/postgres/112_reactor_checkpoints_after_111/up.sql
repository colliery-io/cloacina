-- CLOACINA-T-1401: a database that ran migration 111 before CLOACINA-T-1379
-- has no `reactor_checkpoints`, and its `reactor_assignments` has the three
-- checkpoint columns that CLOACINA-T-1379 moved out. Migration 111 was changed after
-- it ran there, so diesel does not run it again. This migration gives such a
-- database the shape that 111 now gives a new one. On a new database it
-- changes nothing.
--
-- compat: the dropped columns exist only on a database that ran an unreleased
-- build of main (between PR #668 and CLOACINA-T-1379); no release reads or
-- writes them. A checkpoint in them is not copied: the reactor starts with no
-- checkpoint, as a reactor that moves to an agent does.

CREATE TABLE IF NOT EXISTS reactor_checkpoints (
    tenant_id TEXT NOT NULL DEFAULT '',
    reactor_name TEXT NOT NULL,
    epoch BIGINT NOT NULL,
    version BIGINT NULL,
    state BYTEA NULL,
    stored_at TIMESTAMP NULL,
    PRIMARY KEY (tenant_id, reactor_name)
);

ALTER TABLE reactor_assignments DROP COLUMN IF EXISTS checkpoint;
ALTER TABLE reactor_assignments DROP COLUMN IF EXISTS checkpoint_version;
ALTER TABLE reactor_assignments DROP COLUMN IF EXISTS checkpoint_at;
