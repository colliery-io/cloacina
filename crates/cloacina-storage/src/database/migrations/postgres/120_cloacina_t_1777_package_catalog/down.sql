-- Reverse CLOACINA-T-1777 package catalog. The bytes that the catalog stored
-- stay in workflow_registry.
DROP TABLE catalog_versions;
DROP TABLE catalog_packages;
DROP INDEX workflow_registry_digest;
ALTER TABLE workflow_registry DROP COLUMN stored_at;
ALTER TABLE workflow_registry DROP COLUMN size;
ALTER TABLE workflow_registry DROP COLUMN digest;
