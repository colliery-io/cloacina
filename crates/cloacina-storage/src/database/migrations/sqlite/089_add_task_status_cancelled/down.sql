-- CLOACINA-T-1166: the table with the old check, built again as up.sql does.
-- The tasks of cancelled runs become 'Skipped', which the old check takes.
PRAGMA defer_foreign_keys = ON;

CREATE TABLE execution_events_keep_089 AS
    SELECT * FROM execution_events WHERE task_execution_id IS NOT NULL;
CREATE TABLE task_executions_keep_089 AS SELECT * FROM task_executions;
UPDATE task_executions_keep_089 SET status = 'Skipped' WHERE status = 'Cancelled';

DROP TABLE task_executions;

CREATE TABLE task_executions (
    id BLOB PRIMARY KEY NOT NULL,
    workflow_execution_id BLOB NOT NULL REFERENCES workflow_executions(id),
    task_name TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('NotStarted', 'Ready', 'Running', 'Completed', 'Failed', 'Skipped')),
    started_at TEXT,
    completed_at TEXT,
    attempt INTEGER DEFAULT 1,
    max_attempts INTEGER DEFAULT 1,
    error_details TEXT,
    trigger_rules TEXT DEFAULT '{"type": "Always"}' CHECK (trigger_rules IS NULL OR json_valid(trigger_rules)),
    task_configuration TEXT DEFAULT '{}' CHECK (task_configuration IS NULL OR json_valid(task_configuration)),
    retry_at TEXT,
    last_error TEXT,
    recovery_attempts INTEGER DEFAULT 0 NOT NULL,
    last_recovery_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    sub_status TEXT,
    claimed_by BLOB,
    heartbeat_at TEXT,
    waiting_since TEXT,
    pool TEXT,
    cpu_request_millis INTEGER,
    memory_request_bytes INTEGER,
    fleet_agent_id TEXT,
    artifact_fetch_wait_since TEXT,
    fleet_dispatch_id TEXT,
    fleet_packet_row_id BIGINT,
    workflow_priority INTEGER NOT NULL DEFAULT 5,
    task_priority INTEGER NOT NULL DEFAULT 5,
    fleet_dispatch_claimed_by BLOB,
    task_priority_asked INTEGER,
    wait_reason TEXT,
    wait_message TEXT
);

INSERT INTO task_executions (
    id, workflow_execution_id, task_name, status, started_at, completed_at,
    attempt, max_attempts, error_details, trigger_rules, task_configuration,
    retry_at, last_error, recovery_attempts, last_recovery_at, created_at,
    updated_at, sub_status, claimed_by, heartbeat_at, waiting_since, pool,
    cpu_request_millis, memory_request_bytes, fleet_agent_id,
    artifact_fetch_wait_since, fleet_dispatch_id, fleet_packet_row_id,
    workflow_priority, task_priority, fleet_dispatch_claimed_by,
    task_priority_asked, wait_reason, wait_message
)
SELECT
    id, workflow_execution_id, task_name, status, started_at, completed_at,
    attempt, max_attempts, error_details, trigger_rules, task_configuration,
    retry_at, last_error, recovery_attempts, last_recovery_at, created_at,
    updated_at, sub_status, claimed_by, heartbeat_at, waiting_since, pool,
    cpu_request_millis, memory_request_bytes, fleet_agent_id,
    artifact_fetch_wait_since, fleet_dispatch_id, fleet_packet_row_id,
    workflow_priority, task_priority, fleet_dispatch_claimed_by,
    task_priority_asked, wait_reason, wait_message
FROM task_executions_keep_089;

DROP TABLE task_executions_keep_089;

CREATE INDEX task_executions_status_idx ON task_executions(status);
CREATE INDEX task_executions_pipeline_idx ON task_executions(workflow_execution_id);
CREATE INDEX task_executions_task_name_idx ON task_executions(task_name);
CREATE INDEX task_executions_running_idx ON task_executions(status) WHERE status = 'Running';
CREATE INDEX idx_task_executions_claimed ON task_executions(claimed_by) WHERE claimed_by IS NOT NULL;
CREATE INDEX idx_task_executions_fleet_agent_id
    ON task_executions (fleet_agent_id)
    WHERE fleet_agent_id IS NOT NULL;
CREATE INDEX idx_task_executions_waiting_order
    ON task_executions (workflow_priority, task_priority, waiting_since)
    WHERE status = 'Ready';

INSERT INTO execution_events
SELECT * FROM execution_events_keep_089
WHERE id NOT IN (SELECT id FROM execution_events);
DROP TABLE execution_events_keep_089;
