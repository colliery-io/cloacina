-- CLOACINA-T-1166: the cancel of a run. Each task of a cancelled run that had
-- not ended gets the status 'Cancelled'. See the Postgres migration of the
-- same number.
--
-- compat: the check takes one more value and refuses none it took before; the
-- table keeps its name, columns, defaults and indexes. A server of the
-- previous minor writes no 'Cancelled' task; it reads one only for a run that
-- is 'Cancelled', and it does not schedule or complete such a run.
--
-- SQLite cannot change a CHECK in place, so this migration builds the table
-- again: the columns and indexes of migrations 002, 010, 012, 017, 057, 062,
-- 063, 065, 066, 069, 073 and 079, and the new check.
--
-- Foreign keys can be on in the bundled SQLite. DROP TABLE then deletes the
-- rows of the table first:
-- - `execution_events` (ON DELETE CASCADE) would lose the events of tasks.
--   They are kept in a copy and written back once the table is there again.
-- - `task_execution_metadata`, `recovery_events`, `task_attempt_errors` and
--   `task_attempt_outputs` point to the table with no action. The check of
--   their keys waits for the end of the migration's transaction, when the new
--   table holds every row again.
PRAGMA defer_foreign_keys = ON;

CREATE TABLE execution_events_keep_089 AS
    SELECT * FROM execution_events WHERE task_execution_id IS NOT NULL;
CREATE TABLE task_executions_keep_089 AS SELECT * FROM task_executions;

DROP TABLE task_executions;

CREATE TABLE task_executions (
    id BLOB PRIMARY KEY NOT NULL,
    workflow_execution_id BLOB NOT NULL REFERENCES workflow_executions(id),
    task_name TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('NotStarted', 'Ready', 'Running', 'Completed', 'Failed', 'Skipped', 'Cancelled')),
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

-- Write back the events that the cascade removed. With foreign keys off the
-- rows are still there and the copy adds nothing.
INSERT INTO execution_events
SELECT * FROM execution_events_keep_089
WHERE id NOT IN (SELECT id FROM execution_events);
DROP TABLE execution_events_keep_089;
