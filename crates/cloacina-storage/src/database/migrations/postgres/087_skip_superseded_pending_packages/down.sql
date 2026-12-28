-- CLOACINA-T-1173: an older release knows no 'skipped' build status.
UPDATE workflow_packages
SET build_status = 'pending',
    build_error = NULL
WHERE build_status = 'skipped';
