-- CLOACINA-T-1173: a package version superseded before it was built is never
-- built. It ends with the build status 'skipped' and the reason in
-- build_error, not 'pending' for ever. Rows stored before this release do not
-- name the newer version.
UPDATE workflow_packages
SET build_status = 'skipped',
    build_error = 'superseded by a newer version before it was built'
WHERE superseded = TRUE
  AND build_status = 'pending';
