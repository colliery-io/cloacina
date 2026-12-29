-- CLOACINA-T-1640: a run keeps the schedule that started it, as it was at the
-- fire. The delete of a schedule also deletes the row that links it to its
-- runs (schedule_executions, ON DELETE CASCADE), so a run lost its origin when
-- a new version of its package removed the trigger or changed its expression.
-- schedule_time is the fire time of a cron schedule. All NULL: no schedule
-- started the run, or a server of the release before wrote the link.
-- No foreign key on schedule_id: the schedule can be gone.
-- ADD COLUMN only, and no fill (CLOACINA-T-1722): all pending migrations run
-- in one transaction, so a fill holds the lock of ADD COLUMN and blocks each
-- read and write of the runs. A run from before has its schedule in the link.
-- The delete of a schedule copies it to the run first.
ALTER TABLE workflow_executions ADD COLUMN schedule_id UUID;
ALTER TABLE workflow_executions ADD COLUMN schedule_type TEXT;
ALTER TABLE workflow_executions ADD COLUMN schedule_workflow_name TEXT;
ALTER TABLE workflow_executions ADD COLUMN schedule_trigger_name TEXT;
ALTER TABLE workflow_executions ADD COLUMN schedule_cron_expression TEXT;
ALTER TABLE workflow_executions ADD COLUMN schedule_time TIMESTAMP;
