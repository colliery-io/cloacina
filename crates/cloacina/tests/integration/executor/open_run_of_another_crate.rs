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

//! CLOACINA-T-1787: the namespace of an embedded task holds the name of its
//! crate. A program built from a crate with a different name has no task of the
//! runs that the earlier program left open. Each test runs on each backend.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use cloacina::dal::DAL;
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::{Context, Runtime, Task, TaskError, TaskNamespace, Workflow, WorkflowExecutor};
use serde_json::Value;

use crate::fixtures::get_all_fixtures;

const WORKFLOW: &str = "renamed_crate";

/// A task of the workflow. `stop_here` never ends: its program stops first.
#[derive(Clone)]
struct Step {
    id: &'static str,
    dependencies: Vec<TaskNamespace>,
    stop_here: bool,
}

#[async_trait]
impl Task for Step {
    async fn execute(&self, context: Context<Value>) -> Result<Context<Value>, TaskError> {
        if self.stop_here {
            std::future::pending::<()>().await;
        }
        Ok(context)
    }
    fn id(&self) -> &str {
        self.id
    }
    fn dependencies(&self) -> &[TaskNamespace] {
        &self.dependencies
    }
}

/// The program that `krate` builds: `extract`, then `transform`, then `load`.
fn program(krate: &str, stops_in_transform: bool) -> Arc<Runtime> {
    let runtime = Arc::new(Runtime::empty());
    let mut workflow = Workflow::new(WORKFLOW);
    workflow.set_package(krate);
    let ns = |task: &str| TaskNamespace::new("public", krate, WORKFLOW, task);
    for (id, after) in [
        ("extract", None),
        ("transform", Some("extract")),
        ("load", Some("transform")),
    ] {
        let step = Step {
            id,
            dependencies: after.map(ns).into_iter().collect(),
            stop_here: stops_in_transform && id == "transform",
        };
        workflow.add_task(Arc::new(step.clone())).unwrap();
        runtime.register_task(ns(id), move || Arc::new(step.clone()));
    }
    runtime.register_workflow(WORKFLOW.to_string(), move || workflow.clone());
    runtime
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_open_run_of_a_crate_with_a_different_name_says_why_it_waits() {
    for (backend, fixture) in get_all_fixtures().await {
        let mut guard = fixture.lock().unwrap_or_else(|e| e.into_inner());
        guard.reset_database().await;
        guard.initialize().await;
        let start = async |runtime| {
            let config = DefaultRunnerConfig::builder()
                .heartbeat_interval(Duration::from_millis(200))
                .stale_claim_threshold(Duration::from_secs(1))
                .stale_claim_sweep_interval(Duration::from_millis(200))
                .build()
                .expect("config");
            let mut builder = DefaultRunner::builder()
                .database_url(&guard.get_database_url())
                .with_config(config)
                .runtime_arc(runtime);
            if backend == "postgres" {
                builder = builder.schema(&guard.get_schema());
            }
            builder.build().await.expect("runner")
        };

        let first = start(program("crate_one", true)).await;
        let run = first
            .execute_async(WORKFLOW, Context::new())
            .await
            .expect("start")
            .execution_id;
        let task = async |dal: DAL, name: &str| {
            let tasks = dal.task_execution();
            let rows = tasks.get_all_tasks_for_workflow(run.into()).await;
            let id = format!("public::crate_one::{WORKFLOW}::{name}");
            rows.expect("tasks")
                .into_iter()
                .find(|t| t.task_name == id)
                .expect(name)
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        while task(first.dal(), "transform").await.status != "Running"
            || task(first.dal(), "extract").await.status != "Completed"
        {
            assert!(Instant::now() < deadline, "[{backend}] `transform` starts");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        first.shutdown().await.expect("shutdown");

        let second = start(program("crate_two", false)).await;
        let dal = second.dal();
        let deadline = Instant::now() + Duration::from_secs(60);
        let (transform, load) = loop {
            let transform = task(dal.clone(), "transform").await;
            let load = task(dal.clone(), "load").await;
            if transform.status == "Failed" && load.wait_reason.is_some() {
                break (transform, load);
            }
            assert!(
                Instant::now() < deadline,
                "[{backend}] the tasks give no reason: {transform:?} {load:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };

        // The task that ran when the first program stopped.
        let cause = "the loaded workflow `renamed_crate` is of the package or crate \
                     `crate_two`, not of `crate_one`";
        assert_eq!(
            transform.last_error.expect("an error"),
            format!("Task not found: {}: {cause}", transform.task_name),
            "[{backend}]"
        );
        // The task that waits for it.
        assert_eq!(load.status, "NotStarted", "[{backend}]");
        assert_eq!(load.wait_reason.as_deref(), Some("task_not_loaded"));
        assert_eq!(
            load.wait_message.expect("a message"),
            format!(
                "{cause}; to continue the run, start the program or load the package \
                 that has its tasks, or cancel the run"
            ),
            "[{backend}]"
        );

        // The action of the message ends the run, and the reason goes.
        second.cancel_execution(run).await.expect("cancel");
        assert_eq!(task(dal.clone(), "load").await.wait_reason, None);
        let status = dal.workflow_execution().get_by_id(run.into()).await;
        assert_eq!(status.expect("the run").status, "Cancelled", "[{backend}]");
        second.shutdown().await.expect("shutdown");
    }
}
