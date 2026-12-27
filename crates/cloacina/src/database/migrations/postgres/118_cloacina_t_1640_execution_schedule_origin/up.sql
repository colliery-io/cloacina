-- CLOACINA-T-1640: a run keeps the schedule that started it, as it was at the
-- fire. The delete of a schedule also deletes the row that links it to its
-- runs (schedule_executions, ON DELETE CASCADE), so a run lost its origin when
-- a new version of its package removed the trigger or changed its expression.
-- schedule_time is the fire time of a cron schedule. All NULL: no schedule
-- started the run, or a server of the release before wrote the link.
-- No foreign key on schedule_id: the schedule can be gone. ADD COLUMN only.
ALTER TABLE workflow_executions ADD COLUMN schedule_id UUID;
ALTER TABLE workflow_executions ADD COLUMN schedule_type TEXT;
ALTER TABLE workflow_executions ADD COLUMN schedule_workflow_name TEXT;
ALTER TABLE workflow_executions ADD COLUMN schedule_trigger_name TEXT;
ALTER TABLE workflow_executions ADD COLUMN schedule_cron_expression TEXT;
ALTER TABLE workflow_executions ADD COLUMN schedule_time TIMESTAMP;

-- The runs whose link still exists. The newest link of a run counts.
UPDATE workflow_executions
SET schedule_id = link.schedule_id,
    schedule_type = link.schedule_type,
    schedule_workflow_name = link.workflow_name,
    schedule_trigger_name = link.trigger_name,
    schedule_cron_expression = link.cron_expression,
    schedule_time = link.scheduled_time
FROM (
    SELECT se.workflow_execution_id, se.schedule_id, se.scheduled_time,
           s.schedule_type, s.workflow_name, s.trigger_name, s.cron_expression,
           ROW_NUMBER() OVER (
               PARTITION BY se.workflow_execution_id
               ORDER BY se.created_at DESC
           ) AS newest
    FROM schedule_executions se
    JOIN schedules s ON s.id = se.schedule_id
    WHERE se.workflow_execution_id IS NOT NULL
) AS link
WHERE link.workflow_execution_id = workflow_executions.id
  AND link.newest = 1;
