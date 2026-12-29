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

//! CRUD operations for task executions.
//!
//! Task creation is transactional: one transaction writes the task record and
//! its execution event.

use super::TaskExecutionDAL;
use crate::dal::unified::models::{
    NewUnifiedExecutionEvent, NewUnifiedTaskExecution, UnifiedTaskExecution,
};
use crate::database::schema::unified::{execution_events, task_executions};
use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use crate::error::ValidationError;
use crate::models::execution_event::ExecutionEventType;
use crate::models::task_execution::{NewTaskExecution, TaskExecution};
use diesel::prelude::*;

impl<'a> TaskExecutionDAL<'a> {
    /// Creates a new task execution record in the database.
    ///
    /// This operation is transactional: one transaction writes the task record
    /// and its execution event.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection.
    /// Also returns an error when the insert of the task or of its event fails.
    pub async fn create(
        &self,
        new_task: NewTaskExecution,
    ) -> Result<TaskExecution, ValidationError> {
        use crate::database::WriteTransaction;

        let task: UnifiedTaskExecution = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                let id = UniversalUuid::new_v4();
                let now = UniversalTimestamp::now();

                let new_unified_task = NewUnifiedTaskExecution {
                    id,
                    workflow_execution_id: new_task.workflow_execution_id,
                    task_name: new_task.task_name,
                    status: new_task.status,
                    attempt: new_task.attempt,
                    max_attempts: new_task.max_attempts,
                    trigger_rules: new_task.trigger_rules,
                    task_configuration: new_task.task_configuration,
                    // A row made here is not made by the planner, which is
                    // the one that knows the task's placement.
                    pool: None,
                    cpu_request_millis: None,
                    memory_request_bytes: None,
                    created_at: now,
                    updated_at: now,
                    // CLOACINA-T-1045: the column default, 5.
                    workflow_priority: None,
                    task_priority: None,
                    task_priority_asked: None,
                };

                // A task created `Ready` waits for capacity from now
                // (CLOACINA-T-1036).
                let waiting_since = (new_unified_task.status == "Ready").then_some(now);

                // Insert task record
                let task: UnifiedTaskExecution = diesel::insert_into(task_executions::table)
                    .values((
                        &new_unified_task,
                        task_executions::waiting_since.eq(waiting_since),
                    ))
                    .get_result(conn)?;

                // Insert execution event for task creation
                let event = NewUnifiedExecutionEvent {
                    id: UniversalUuid::new_v4(),
                    workflow_execution_id: task.workflow_execution_id,
                    task_execution_id: Some(task.id),
                    event_type: ExecutionEventType::TaskCreated.as_str().to_string(),
                    event_data: None,
                    worker_id: None,
                    created_at: now,
                    request_id: None,
                    runner_id: None,
                    tenant_id: None,
                };
                diesel::insert_into(execution_events::table)
                    .values(&event)
                    .execute(conn)?;

                Ok(task)
            })
        })?;

        Ok(task.into())
    }

    /// Gets a specific task execution by its ID.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when no task execution has this id.
    pub async fn get_by_id(
        &self,
        task_id: UniversalUuid,
    ) -> Result<TaskExecution, ValidationError> {
        let task: UnifiedTaskExecution = crate::interact_on_backend!(self.dal, |conn| {
            task_executions::table.find(task_id).first(conn)
        })?;

        Ok(task.into())
    }

    /// Gets all tasks of a workflow execution, ordered by task name.
    ///
    /// The order is the byte order of the full task name (CLOACINA-T-1579).
    /// It is the same on Postgres and SQLite, whatever the collation of the
    /// database. A task name is unique within an execution.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn get_all_tasks_for_workflow(
        &self,
        workflow_execution_id: UniversalUuid,
    ) -> Result<Vec<TaskExecution>, ValidationError> {
        let mut tasks: Vec<UnifiedTaskExecution> = crate::interact_on_backend!(self.dal, |conn| {
            task_executions::table
                .filter(task_executions::workflow_execution_id.eq(workflow_execution_id))
                .load(conn)
        })?;
        tasks.sort_by(|a, b| a.task_name.cmp(&b.task_name));

        Ok(tasks.into_iter().map(Into::into).collect())
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use crate::dal::DAL;
    use crate::database::Database;
    use crate::models::task_execution::NewTaskExecution;
    use crate::models::workflow_execution::NewWorkflowExecution;

    #[tokio::test]
    async fn the_tasks_of_an_execution_come_back_in_task_name_order() {
        let url = format!(
            "file:task_order_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");
        let dal = DAL::new(db);
        let wf = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "orders".into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap()
            .id;
        // Made out of order, with a capital that a case-blind collation
        // would sort after "a".
        for name in ["load", "Zip", "extract", "a_first"] {
            dal.task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: wf,
                    task_name: format!("public::embedded::orders::{name}"),
                    status: "NotStarted".into(),
                    attempt: 1,
                    max_attempts: 1,
                    trigger_rules: r#"{"type":"Always"}"#.into(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap();
        }

        let names: Vec<String> = dal
            .task_execution()
            .get_all_tasks_for_workflow(wf)
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.task_name.rsplit("::").next().unwrap().to_string())
            .collect();
        assert_eq!(names, ["Zip", "a_first", "extract", "load"]);
    }
}
