-- CLOACINA-T-1166: the tasks of cancelled runs become 'Skipped', which the old
-- check takes.
UPDATE task_executions SET status = 'Skipped' WHERE status = 'Cancelled';
ALTER TABLE task_executions DROP CONSTRAINT task_executions_status_check;
ALTER TABLE task_executions ADD CONSTRAINT task_executions_status_check
    CHECK (status IN ('NotStarted', 'Ready', 'Running', 'Completed', 'Failed', 'Skipped'));
