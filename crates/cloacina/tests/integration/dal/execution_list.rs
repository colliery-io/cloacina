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

//! The executions list (CLOACINA-T-1575) on each backend: the filters by id
//! prefix, by start time and by a waiting task, the count of the filter, and
//! the failed and waiting task of each row.

use crate::fixtures::get_all_fixtures;
use cloacina::dal::DAL;
use cloacina::dal::unified::workflow_execution::{ExecutionListFilter, IdPrefix};
use cloacina::database::universal_types::{UniversalTimestamp, UniversalUuid};
use cloacina::models::task_execution::NewTaskExecution;
use cloacina::models::workflow_execution::NewWorkflowExecution;
use cloacina_api_types::TaskWaitReason;

async fn execution(dal: &DAL, workflow: &str, status: &str) -> UniversalUuid {
    dal.workflow_execution()
        .create(NewWorkflowExecution {
            workflow_name: workflow.into(),
            workflow_version: "1.0".into(),
            status: status.into(),
            context_id: None,
        })
        .await
        .expect("workflow execution")
        .id
}

async fn task(dal: &DAL, run: UniversalUuid, name: &str) -> UniversalUuid {
    dal.task_execution()
        .create(NewTaskExecution {
            workflow_execution_id: run,
            task_name: name.into(),
            status: "Ready".into(),
            attempt: 1,
            max_attempts: 1,
            trigger_rules: r#"{"type":"Always"}"#.into(),
            task_configuration: "{}".into(),
        })
        .await
        .expect("task execution")
        .id
}

async fn ids(dal: &DAL, filter: ExecutionListFilter) -> (Vec<UniversalUuid>, i64) {
    let page = dal
        .workflow_execution()
        .list_filtered(filter)
        .await
        .expect("list");
    (
        page.executions.iter().map(|e| e.execution.id).collect(),
        page.total,
    )
}

fn page() -> ExecutionListFilter {
    ExecutionListFilter {
        limit: 100,
        ..Default::default()
    }
}

#[tokio::test]
async fn the_executions_list_filters_counts_and_gives_the_failed_and_waiting_task() {
    for (backend, fixture) in get_all_fixtures().await {
        let mut guard = fixture.lock().unwrap_or_else(|e| e.into_inner());
        guard.reset_database().await;
        guard.initialize().await;
        let dal = DAL::new(guard.get_database());

        // Three executions, one after the other: a completed one, a failed
        // one and a running one with a waiting task.
        let completed = execution(&dal, "wf_a", "Completed").await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let between = UniversalTimestamp::now();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let failed = execution(&dal, "wf_a", "Failed").await;
        let broken = task(&dal, failed, "load").await;
        dal.task_execution()
            .mark_failed(broken, "connection refused", None)
            .await
            .expect("mark failed");
        let running = execution(&dal, "wf_b", "Running").await;
        task(&dal, running, "extract").await;
        let waits = task(&dal, running, "report").await;
        let later = UniversalTimestamp(chrono::Utc::now() + chrono::Duration::hours(1));
        let reason = TaskWaitReason::new(TaskWaitReason::NO_AGENT, "no live agent");
        dal.task_execution()
            .defer_dispatch_because(waits, later, Some(&reason))
            .await
            .expect("defer");

        // Newest first; the total counts the filter, not the page.
        assert_eq!(
            ids(&dal, page()).await,
            (vec![running, failed, completed], 3),
            "{backend}"
        );
        let first = ExecutionListFilter { limit: 1, ..page() };
        assert_eq!(ids(&dal, first).await, (vec![running], 3), "{backend}");
        let wf_a = ExecutionListFilter {
            workflow_name: Some("wf_a".into()),
            limit: 1,
            ..page()
        };
        assert_eq!(ids(&dal, wf_a).await, (vec![failed], 2), "{backend}");

        // By id prefix: the first 8 characters, the whole id with dashes, a
        // prefix of no execution.
        let id = failed.0.to_string();
        for prefix in [&id[..8], id.as_str()] {
            let by_prefix = ExecutionListFilter {
                id_prefix: Some(IdPrefix::parse(prefix).unwrap()),
                ..page()
            };
            let (found, total) = ids(&dal, by_prefix).await;
            assert!(found.contains(&failed), "{backend} {prefix}");
            assert_eq!(total as usize, found.len(), "{backend}");
        }
        let simple = failed.0.simple().to_string();
        let upper = ExecutionListFilter {
            id_prefix: Some(IdPrefix::parse(&simple.to_uppercase()).unwrap()),
            ..page()
        };
        assert_eq!(ids(&dal, upper).await, (vec![failed], 1), "{backend}");

        // By start time.
        let since = ExecutionListFilter {
            started_since: Some(between),
            ..page()
        };
        assert_eq!(
            ids(&dal, since).await,
            (vec![running, failed], 2),
            "{backend}"
        );
        let until = ExecutionListFilter {
            started_until: Some(between),
            ..page()
        };
        assert_eq!(ids(&dal, until).await, (vec![completed], 1), "{backend}");

        // With a waiting task.
        let waiting = ExecutionListFilter {
            waiting: true,
            ..page()
        };
        assert_eq!(ids(&dal, waiting).await, (vec![running], 1), "{backend}");

        // The failed task and the waiting task of each row.
        let rows = dal
            .workflow_execution()
            .list_filtered(page())
            .await
            .expect("list")
            .executions;
        let failed_row = rows.iter().find(|r| r.execution.id == failed).unwrap();
        let failed_task = failed_row.failed_task.as_ref().expect("failed task");
        assert_eq!(failed_task.task_id, broken, "{backend}");
        assert_eq!(failed_task.task_name, "load");
        assert_eq!(
            failed_task.last_error.as_deref(),
            Some("connection refused")
        );
        assert!(failed_row.waiting_task.is_none(), "{backend}");
        let running_row = rows.iter().find(|r| r.execution.id == running).unwrap();
        let waiting_task = running_row.waiting_task.as_ref().expect("waiting task");
        assert_eq!(waiting_task.task_id, waits, "{backend}");
        assert_eq!(waiting_task.wait_reason, "no_agent");
        assert_eq!(waiting_task.wait_message.as_deref(), Some("no live agent"));
        assert_eq!(waiting_task.waiting_tasks, 1);
        assert!(running_row.failed_task.is_none(), "{backend}");
        let completed_row = rows.iter().find(|r| r.execution.id == completed).unwrap();
        assert!(completed_row.failed_task.is_none() && completed_row.waiting_task.is_none());
    }
}
