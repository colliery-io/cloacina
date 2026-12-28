-- CLOACINA-T-1665: what the servers know about the load of a package version.
-- loaded_at is the time of the last load that passed. NULL: no server loaded
-- the version since this column exists. load_error is the reason of the last
-- load that failed. NULL: the last load passed, or no server has tried.
-- Both NULL on a version in service: it is built and not loaded yet.
-- ADD COLUMN only, and no fill: a server writes the row at its next load.
ALTER TABLE workflow_packages ADD COLUMN loaded_at TIMESTAMP;
ALTER TABLE workflow_packages ADD COLUMN load_error TEXT;
