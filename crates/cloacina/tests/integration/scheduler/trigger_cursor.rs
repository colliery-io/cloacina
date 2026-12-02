/*
 *  Copyright 2026 Colliery Software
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

//! The trigger cursor on Postgres (CLOACINA-T-1307): a fire saves the cursor
//! in the transaction that creates the run, and a run that is not created
//! keeps the old cursor. The test runs on its own schema.

use async_trait::async_trait;
use cloacina::dal::DAL;
use cloacina::execution_planner::{RunPriority, TaskScheduler};
use cloacina::models::schedule::NewSchedule;
use cloacina::trigger::CursorSave;
use cloacina::*;
use diesel::RunQueryDsl;
use serial_test::serial;
use std::sync::Arc;
use std::time::Duration;

struct Noop;

#[async_trait]
impl Task for Noop {
    async fn execute(
        &self,
        context: Context<serde_json::Value>,
    ) -> Result<Context<serde_json::Value>, TaskError> {
        Ok(context)
    }

    fn id(&self) -> &str {
        "work"
    }

    fn dependencies(&self) -> &[TaskNamespace] {
        &[]
    }
}

/// Run `sql` on the test's schema.
async fn execute_sql(database: &Database, sql: String) {
    let conn = database
        .get_postgres_connection()
        .await
        .expect("connection");
    conn.interact(move |conn| diesel::sql_query(sql).execute(conn))
        .await
        .expect("interact")
        .expect("sql");
}

#[tokio::test]
#[serial]
async fn postgres_saves_the_trigger_cursor_with_the_run_or_not_at_all() {
    let schema = format!("t1307_cursor_{}", uuid::Uuid::new_v4().simple());
    let database = Database::new_with_schema(
        "postgres://cloacina:cloacina@localhost:15432",
        "cloacina",
        5,
        Some(&schema),
    );
    database
        .setup_schema(&schema)
        .await
        .expect("set up the test schema");

    let runtime = Arc::new(cloacina::Runtime::empty());
    let task: Arc<dyn Task> = Arc::new(Noop);
    let workflow = Workflow::builder("cursor_wf")
        .add_task(task)
        .expect("add task")
        .build()
        .expect("build");
    runtime.register_workflow("cursor_wf".to_string(), move || workflow.clone());
    let scheduler = TaskScheduler::new(database.clone())
        .await
        .expect("scheduler")
        .with_runtime(runtime);

    let dal = DAL::new(database.clone());
    let schedule = dal
        .schedule()
        .upsert_trigger(NewSchedule::trigger(
            "watch_rows",
            "cursor_wf",
            Duration::from_secs(60),
        ))
        .await
        .expect("trigger schedule");
    let cursor_of = || async {
        dal.schedule()
            .get_by_id(schedule.id)
            .await
            .expect("row")
            .trigger_cursor_value()
            .expect("cursor")
    };
    let save = |n: i64| CursorSave {
        schedule_id: schedule.id,
        cursor: Some(serde_json::json!({ "n": n }).to_string()),
    };
    assert_eq!(cursor_of().await, None, "a new trigger has no cursor");

    // A fire: the run and the cursor.
    scheduler
        .schedule_workflow_execution_saving_cursor(
            "cursor_wf",
            Context::new(),
            RunPriority::fired_by(schedule.id.0),
            Some(save(1)),
        )
        .await
        .expect("the fire");
    assert_eq!(cursor_of().await, Some(serde_json::json!({"n": 1})));
    let runs = dal
        .workflow_execution()
        .list_recent(10)
        .await
        .unwrap()
        .len();
    assert_eq!(runs, 1);

    // A fire whose task rows are refused: no run, the old cursor.
    execute_sql(
        &database,
        "CREATE FUNCTION refuse_task_rows() RETURNS trigger AS $$ \
         BEGIN RAISE EXCEPTION 'refused by the test'; END $$ LANGUAGE plpgsql"
            .to_string(),
    )
    .await;
    execute_sql(
        &database,
        "CREATE TRIGGER refuse_task_rows BEFORE INSERT ON task_executions \
         FOR EACH ROW EXECUTE FUNCTION refuse_task_rows()"
            .to_string(),
    )
    .await;
    let failed = scheduler
        .schedule_workflow_execution_saving_cursor(
            "cursor_wf",
            Context::new(),
            RunPriority::fired_by(schedule.id.0),
            Some(save(2)),
        )
        .await;
    let cursor = cursor_of().await;
    let runs = dal
        .workflow_execution()
        .list_recent(10)
        .await
        .unwrap()
        .len();
    execute_sql(
        &database,
        format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"),
    )
    .await;

    assert!(failed.is_err(), "the fire fails");
    assert_eq!(cursor, Some(serde_json::json!({"n": 1})));
    assert_eq!(runs, 1, "the second run was rolled back");
}
