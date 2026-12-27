/*
 *  Copyright 2025-2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

//! SQLite migration 089 (CLOACINA-T-1166) builds `task_executions` again. The
//! rows of the table and of the tables that point to it stay, with foreign
//! keys on.

use diesel::connection::SimpleConnection;
use diesel::migration::{Migration, MigrationSource};
use diesel::prelude::*;
use diesel::sql_types::BigInt;
use diesel::sqlite::{Sqlite, SqliteConnection};
use diesel_migrations::MigrationHarness;

#[derive(QueryableByName)]
struct Count {
    #[diesel(sql_type = BigInt)]
    n: i64,
}

fn count(conn: &mut SqliteConnection, sql: &str) -> i64 {
    diesel::sql_query(sql)
        .get_result::<Count>(conn)
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .n
}

fn migrations() -> Vec<Box<dyn Migration<Sqlite>>> {
    let mut all = MigrationSource::<Sqlite>::migrations(&super::SQLITE_MIGRATIONS).unwrap();
    all.sort_by_key(|m| m.name().version().to_string());
    all
}

const TASK: &str = "X'00000000000000000000000000000002'";

#[test]
fn migration_089_keeps_the_rows_and_takes_cancelled() {
    let mut conn = SqliteConnection::establish(":memory:").unwrap();
    // The table diesel keeps the applied migrations in, as
    // `run_pending_migrations` makes it.
    conn.batch_execute(
        "PRAGMA foreign_keys = ON; \
         CREATE TABLE IF NOT EXISTS __diesel_schema_migrations ( \
             version VARCHAR(50) PRIMARY KEY NOT NULL, \
             run_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP);",
    )
    .unwrap();
    let all = migrations();
    let (before, from_089): (Vec<_>, Vec<_>) = all
        .into_iter()
        .partition(|m| m.name().version().to_string().as_str() < "089");
    for m in &before {
        conn.run_migration(m.as_ref()).unwrap();
    }

    let run = "X'00000000000000000000000000000001'";
    conn.batch_execute(&format!(
        "INSERT INTO workflow_executions (id, workflow_name, workflow_version, status, \
             started_at, created_at, updated_at) \
         VALUES ({run}, 'w', '1.0', 'Running', '2026-01-01T00:00:00Z', \
             '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'); \
         INSERT INTO task_executions (id, workflow_execution_id, task_name, status, \
             created_at, updated_at, claimed_by) \
         VALUES ({TASK}, {run}, 't::p::w::a', 'Running', '2026-01-01T00:00:00Z', \
             '2026-01-01T00:00:00Z', X'00000000000000000000000000000009'); \
         INSERT INTO task_execution_metadata (id, task_execution_id, workflow_execution_id, \
             task_name, created_at, updated_at) \
         VALUES (X'00000000000000000000000000000003', {TASK}, {run}, 't::p::w::a', \
             '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'); \
         INSERT INTO execution_events (id, workflow_execution_id, task_execution_id, \
             event_type, created_at) \
         VALUES (X'00000000000000000000000000000004', {run}, {TASK}, 'task_started', \
             '2026-01-01T00:00:00Z'); \
         INSERT INTO task_attempt_errors (id, task_execution_id, workflow_execution_id, \
             attempt, message, failed_at) \
         VALUES (X'00000000000000000000000000000005', {TASK}, {run}, 1, 'boom', \
             '2026-01-01T00:00:00Z');"
    ))
    .unwrap();
    // The old check refuses the new status.
    assert!(
        conn.batch_execute(&format!(
            "UPDATE task_executions SET status = 'Cancelled' WHERE id = {TASK};"
        ))
        .is_err()
    );

    assert_eq!(from_089[0].name().version().to_string(), "089");
    conn.run_migration(from_089[0].as_ref()).unwrap();

    assert_eq!(
        count(&mut conn, "SELECT count(*) AS n FROM task_executions"),
        1
    );
    assert_eq!(
        count(
            &mut conn,
            "SELECT count(*) AS n FROM task_executions \
             WHERE claimed_by = X'00000000000000000000000000000009' AND task_priority = 5"
        ),
        1
    );
    for table in [
        "task_execution_metadata",
        "execution_events",
        "task_attempt_errors",
    ] {
        assert_eq!(
            count(&mut conn, &format!("SELECT count(*) AS n FROM {table}")),
            1,
            "{table} lost its row"
        );
    }
    assert_eq!(
        count(
            &mut conn,
            "SELECT count(*) AS n FROM pragma_foreign_key_check"
        ),
        0
    );
    assert_eq!(
        count(
            &mut conn,
            "SELECT count(*) AS n FROM sqlite_master WHERE type = 'index' \
             AND tbl_name = 'task_executions' AND name NOT LIKE 'sqlite_autoindex%'"
        ),
        7
    );
    assert_eq!(
        count(
            &mut conn,
            "SELECT count(*) AS n FROM sqlite_master WHERE name LIKE '%keep_089%'"
        ),
        0
    );
    conn.batch_execute(&format!(
        "UPDATE task_executions SET status = 'Cancelled' WHERE id = {TASK};"
    ))
    .unwrap();
    // A key that points to no task is still refused.
    assert!(
        conn.batch_execute(
            "INSERT INTO task_attempt_errors (id, task_execution_id, workflow_execution_id, \
                 attempt, message, failed_at) \
             VALUES (X'00000000000000000000000000000006', X'000000000000000000000000000000FF', \
                 X'00000000000000000000000000000001', 1, 'x', '2026-01-01T00:00:00Z');"
        )
        .is_err()
    );

    // The rest of the migrations run after it.
    for m in &from_089[1..] {
        conn.run_migration(m.as_ref()).unwrap();
    }

    // Down: the cancelled task becomes 'Skipped'; the rows stay.
    for m in from_089.iter().rev() {
        conn.revert_migration(m.as_ref()).unwrap();
    }
    assert_eq!(
        count(
            &mut conn,
            "SELECT count(*) AS n FROM task_executions WHERE status = 'Skipped'"
        ),
        1
    );
    assert_eq!(
        count(&mut conn, "SELECT count(*) AS n FROM execution_events"),
        1
    );
    assert_eq!(
        count(
            &mut conn,
            "SELECT count(*) AS n FROM pragma_foreign_key_check"
        ),
        0
    );
}
