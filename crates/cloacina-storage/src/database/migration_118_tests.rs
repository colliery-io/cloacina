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

//! SQLite migration 118 (CLOACINA-T-1640) gives each run that has a link to a
//! schedule the schedule in its own row.

use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use diesel::sql_types::{Nullable, Text};
use diesel::sqlite::SqliteConnection;
use diesel_migrations::MigrationHarness;

#[derive(QueryableByName, Debug, PartialEq)]
struct Origin {
    #[diesel(sql_type = Nullable<Text>)]
    schedule: Option<String>,
    #[diesel(sql_type = Nullable<Text>)]
    name: Option<String>,
    #[diesel(sql_type = Nullable<Text>)]
    expression: Option<String>,
    #[diesel(sql_type = Nullable<Text>)]
    time: Option<String>,
}

#[test]
fn migration_118_fills_in_the_schedule_of_the_runs() {
    let mut conn = SqliteConnection::establish(":memory:").unwrap();
    conn.run_pending_migrations(super::SQLITE_MIGRATIONS)
        .unwrap();
    conn.batch_execute(include_str!(
        "migrations/sqlite/118_cloacina_t_1640_execution_schedule_origin/down.sql"
    ))
    .unwrap();
    let (first, second, third) = ("X'01'", "X'02'", "X'03'");
    let run = |id: &str| {
        format!(
            "INSERT INTO workflow_executions (id, workflow_name, workflow_version, status, \
                 started_at, created_at, updated_at) \
             VALUES ({id}, 'w', '1.0', 'Completed', 't', 't', 't');"
        )
    };
    let link = |id: &str, schedule: &str, run: &str, time: &str, created: &str| {
        format!(
            "INSERT INTO schedule_executions (id, schedule_id, workflow_execution_id, \
                 scheduled_time, started_at, created_at, updated_at) \
             VALUES ({id}, {schedule}, {run}, {time}, 't', '{created}', 't');"
        )
    };
    conn.batch_execute(&format!(
        "{}{}{} \
         INSERT INTO schedules (id, schedule_type, workflow_name, enabled, cron_expression, \
             trigger_name, created_at, updated_at) \
         VALUES (X'0A', 'cron', 'w', 1, '0 * * * *', 'hourly', 't', 't'), \
             (X'0B', 'trigger', 'w', 1, NULL, 'watch', 't', 't'); \
         {}{}{}",
        run(first),
        run(second),
        run(third),
        link("X'11'", "X'0A'", first, "'01:00'", "1"),
        link("X'12'", "X'0A'", second, "'02:00'", "2"),
        link("X'13'", "X'0B'", second, "NULL", "3"),
    ))
    .unwrap();

    conn.batch_execute(include_str!(
        "migrations/sqlite/118_cloacina_t_1640_execution_schedule_origin/up.sql"
    ))
    .unwrap();

    let origins: Vec<Origin> = diesel::sql_query(
        "SELECT hex(schedule_id) AS schedule, schedule_trigger_name AS name, \
             schedule_cron_expression AS expression, schedule_time AS time \
         FROM workflow_executions ORDER BY id",
    )
    .load(&mut conn)
    .unwrap();
    let origin =
        |schedule: &str, name: &str, expression: Option<&str>, time: Option<&str>| Origin {
            schedule: Some(schedule.to_string()),
            name: Some(name.to_string()),
            expression: expression.map(str::to_string),
            time: time.map(str::to_string),
        };
    assert_eq!(
        origins[0],
        origin("0A", "hourly", Some("0 * * * *"), Some("01:00"))
    );
    assert_eq!(
        origins[1],
        origin("0B", "watch", None, None),
        "the newest link"
    );
    assert_eq!(
        (&origins[2].name, &origins[2].expression, &origins[2].time),
        (&None, &None, &None),
        "a run with no link"
    );
}
