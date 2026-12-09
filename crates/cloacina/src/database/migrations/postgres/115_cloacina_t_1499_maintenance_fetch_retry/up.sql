-- CLOACINA-T-1499: the failed fetches of a maintenance build for a package,
-- and when the next fetch may try. A package waits for its next try and is
-- not due for its interface check until then.
ALTER TABLE workflow_packages ADD COLUMN fetch_failures INTEGER NOT NULL DEFAULT 0;
ALTER TABLE workflow_packages ADD COLUMN fetch_retry_at TIMESTAMP;
