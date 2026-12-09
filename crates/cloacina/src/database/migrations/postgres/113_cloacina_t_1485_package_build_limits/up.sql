-- CLOACINA-T-1485: the build limits a package declares in [metadata.build],
-- as JSON. NULL: the package declares none, or it was uploaded before this
-- column; its build takes the operator's default.
ALTER TABLE workflow_packages ADD COLUMN build_limits TEXT;
