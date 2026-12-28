-- Reverse CLOACINA-T-1665 package load state.
ALTER TABLE workflow_packages DROP COLUMN load_error;
ALTER TABLE workflow_packages DROP COLUMN loaded_at;
