-- CLOACINA-T-1499: as Postgres 115.
ALTER TABLE workflow_packages ADD COLUMN fetch_failures INTEGER NOT NULL DEFAULT 0;
ALTER TABLE workflow_packages ADD COLUMN fetch_retry_at TEXT;
