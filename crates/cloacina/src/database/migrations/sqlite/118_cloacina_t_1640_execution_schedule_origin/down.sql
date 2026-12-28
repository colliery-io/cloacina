-- Reverse CLOACINA-T-1640 schedule origin of a run.
ALTER TABLE workflow_executions DROP COLUMN schedule_time;
ALTER TABLE workflow_executions DROP COLUMN schedule_cron_expression;
ALTER TABLE workflow_executions DROP COLUMN schedule_trigger_name;
ALTER TABLE workflow_executions DROP COLUMN schedule_workflow_name;
ALTER TABLE workflow_executions DROP COLUMN schedule_type;
ALTER TABLE workflow_executions DROP COLUMN schedule_id;
