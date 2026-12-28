-- CLOACINA-T-1166: the cancel of a run. Each task of a cancelled run that had
-- not ended gets the status 'Cancelled'.
--
-- compat: the check takes one more value and refuses none it took before. A
-- server of the previous minor writes no 'Cancelled' task; it reads one only
-- for a run that is 'Cancelled', and it does not schedule or complete such a
-- run.
ALTER TABLE task_executions DROP CONSTRAINT task_executions_status_check;
ALTER TABLE task_executions ADD CONSTRAINT task_executions_status_check
    CHECK (status IN ('NotStarted', 'Ready', 'Running', 'Completed', 'Failed', 'Skipped', 'Cancelled'));
