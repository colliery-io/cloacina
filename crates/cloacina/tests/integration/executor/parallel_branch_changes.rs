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

//! CLOACINA-T-1723: a task changes a context key, and a parallel branch only
//! passes the key on. The task that joins the branches reads the change,
//! whatever order it lists its dependencies in. Each test runs on each backend.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use cloacina::dal::DAL;
use cloacina::dal::unified::task_execution::RunnerClaimResult;
use cloacina::database::universal_types::UniversalUuid;
use cloacina::dispatcher::TaskReadyEvent;
use cloacina::executor::{ClaimedTask, TaskContextBuilder, TaskResultHandler, WorkflowExecutor};
use cloacina::models::task_execution::NewTaskExecution;
use cloacina::models::task_execution_metadata::NewTaskExecutionMetadata;
use cloacina::models::workflow_execution::NewWorkflowExecution;
use cloacina::retry::RetryPolicy;
use cloacina::runner::DefaultRunner;
use cloacina::{Context, TaskError, TaskNamespace, task, workflow};
use serde_json::{Value, json};

use crate::fixtures::get_all_fixtures;

/// Stores what the task got, for the assertions.
fn note(context: &mut Context<Value>) -> Result<(), TaskError> {
    let got = json!(context.data());
    context.insert("last_read", got)?;
    Ok(())
}

#[workflow(
    name = "branches_diamond",
    description = "One dependency changes the keys"
)]
pub mod diamond {
    use super::*;

    #[task(id = "split", dependencies = [])]
    pub async fn split(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.insert("status", json!("new"))?;
        context.insert("draft", json!(true))?;
        context.insert("other", json!(1))?;
        Ok(())
    }

    #[task(id = "extract", dependencies = ["split"])]
    pub async fn extract(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.update("status", json!("done"))?;
        context.remove("draft");
        Ok(())
    }

    #[task(id = "enrich", dependencies = ["split"])]
    pub async fn enrich(_context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }

    /// Returns a new context with only its own key.
    #[task(id = "fresh", dependencies = ["split"])]
    pub async fn fresh(context: &mut Context<Value>) -> Result<(), TaskError> {
        *context = Context::new();
        context.insert("fresh", json!(1))?;
        Ok(())
    }

    #[task(
        id = "last",
        dependencies = ["extract", "fresh", "enrich"],
        trigger_rules = context_value("status", equals, "done")
    )]
    pub async fn last(context: &mut Context<Value>) -> Result<(), TaskError> {
        note(context)
    }
}

#[workflow(
    name = "branches_long",
    description = "The change is one task before the dependency"
)]
pub mod long_branch {
    use super::*;

    #[task(id = "split", dependencies = [])]
    pub async fn split(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.insert("status", json!("new"))?;
        Ok(())
    }

    #[task(id = "b", dependencies = ["split"])]
    pub async fn b(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.update("status", json!("done"))?;
        Ok(())
    }

    #[task(id = "d", dependencies = ["b"])]
    pub async fn d(_context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(id = "c", dependencies = ["split"])]
    pub async fn c(_context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(id = "last", dependencies = ["d", "c"])]
    pub async fn last(context: &mut Context<Value>) -> Result<(), TaskError> {
        note(context)
    }
}

/// What the task `last` of `workflow` got, on each backend.
async fn last_read(workflow: &str) -> Vec<(&'static str, Value)> {
    let mut read = Vec::new();
    for (backend, fixture) in get_all_fixtures().await {
        let mut guard = fixture.lock().unwrap_or_else(|e| e.into_inner());
        guard.reset_database().await;
        guard.initialize().await;
        let mut builder = DefaultRunner::builder()
            .database_url(&guard.get_database_url())
            .runtime_arc(Arc::new(cloacina::Runtime::new()));
        if backend == "postgres" {
            builder = builder.schema(&guard.get_schema());
        }
        let runner = builder.build().await.expect("runner");
        let result = runner
            .execute(workflow, Context::new())
            .await
            .expect("the run ends");
        runner.shutdown().await.expect("shutdown");
        let got = result.final_context.get("last_read").cloned();
        read.push((backend, got.unwrap_or(Value::Null)));
    }
    read
}

/// The trigger rule of `last` reads the same merge: with the old value it
/// would skip the task.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_and_a_removal_of_one_dependency_stay() {
    for (backend, got) in last_read("branches_diamond").await {
        let expected = json!({"status": "done", "other": 1, "fresh": 1, "task_attempt": 1});
        assert_eq!(got, expected, "{backend}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_further_up_a_branch_stays() {
    for (backend, got) in last_read("branches_long").await {
        assert_eq!(got["status"], "done", "{backend}");
    }
}

/// A run whose tasks this test runs itself, through the functions that the
/// executors use.
struct Run {
    dal: DAL,
    id: UniversalUuid,
}

impl Run {
    async fn new(dal: DAL, first: Value) -> Self {
        let context: Context<Value> = Context::from_data(serde_json::from_value(first).unwrap());
        let context_id = dal.context().create(&context).await.unwrap();
        let id = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "branches".into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id,
            })
            .await
            .unwrap()
            .id;
        Self { dal, id }
    }

    /// A running task, with a content of `task_configuration` that is not ours.
    async fn start(&self, task: &str) -> ClaimedTask {
        self.create(task, "Running").await
    }

    async fn create(&self, task: &str, status: &str) -> ClaimedTask {
        let task_name = namespace(task).to_string();
        let row = self
            .dal
            .task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: self.id,
                task_name: task_name.clone(),
                status: status.into(),
                attempt: 1,
                max_attempts: 3,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: r#"{"kept":true}"#.into(),
            })
            .await
            .unwrap();
        ClaimedTask {
            task_execution_id: row.id,
            workflow_execution_id: self.id,
            task_name,
            attempt: 1,
        }
    }

    async fn got(&self, dependencies: &[&str]) -> Value {
        let claimed = ClaimedTask {
            task_execution_id: UniversalUuid::new_v4(),
            workflow_execution_id: self.id,
            task_name: namespace("reader").to_string(),
            attempt: 1,
        };
        let mut context = TaskContextBuilder::new(self.dal.clone())
            .build(&claimed, &namespaces(dependencies))
            .await
            .unwrap();
        context.remove("task_attempt");
        json!(context.data())
    }

    /// Ends `claimed` with `body`, as an executor that holds the claim
    /// `runner`.
    async fn end(
        &self,
        claimed: &ClaimedTask,
        dependencies: &[&str],
        runner: Option<UniversalUuid>,
        body: impl FnOnce(&mut Context<Value>),
    ) {
        let builder = TaskContextBuilder::new(self.dal.clone());
        let dependencies = namespaces(dependencies);
        let input = builder.input(claimed, &dependencies).await.unwrap();
        let mut context = builder.build(claimed, &dependencies).await.unwrap();
        body(&mut context);
        let handler = TaskResultHandler::new(
            self.dal.clone(),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            runner,
        );
        let event = TaskReadyEvent::new(
            claimed.task_execution_id,
            self.id,
            claimed.task_name.clone(),
            1,
        );
        handler
            .handle_outcome_of(
                Some(input),
                &event,
                claimed,
                Ok(context),
                &RetryPolicy::default(),
                Duration::ZERO,
            )
            .await;
    }

    async fn task(
        &self,
        task: &str,
        dependencies: &[&str],
        body: impl FnOnce(&mut Context<Value>),
    ) {
        let claimed = self.start(task).await;
        self.end(&claimed, dependencies, None, body).await;
        assert_eq!(self.row(&claimed).await.status, "Completed");
    }

    /// Links a context to the task, as a server of 0.15.0 does: with no
    /// record, and before it marks the task.
    async fn save_as_0_15(&self, claimed: &ClaimedTask, value: Value) {
        let context: Context<Value> = Context::from_data(serde_json::from_value(value).unwrap());
        let context_id = self.dal.context().create(&context).await.unwrap();
        self.dal
            .task_execution_metadata()
            .upsert_task_execution_metadata(NewTaskExecutionMetadata {
                task_execution_id: claimed.task_execution_id,
                workflow_execution_id: self.id,
                task_name: claimed.task_name.clone(),
                context_id,
                context_size_bytes: None,
            })
            .await
            .unwrap();
    }

    async fn row(&self, claimed: &ClaimedTask) -> cloacina::models::task_execution::TaskExecution {
        self.dal
            .task_execution()
            .get_by_id(claimed.task_execution_id)
            .await
            .unwrap()
    }
}

fn namespace(task: &str) -> TaskNamespace {
    TaskNamespace::new("public", "embedded", "branches", task)
}

fn namespaces(tasks: &[&str]) -> Vec<TaskNamespace> {
    tasks.iter().map(|task| namespace(task)).collect()
}

/// An empty database of each backend.
macro_rules! on_each_backend {
    (|$backend:ident, $dal:ident| $body:block) => {
        for ($backend, fixture) in get_all_fixtures().await {
            let mut guard = fixture.lock().unwrap_or_else(|e| e.into_inner());
            guard.reset_database().await;
            guard.initialize().await;
            let $dal = DAL::new(guard.get_database());
            $body
        }
    };
}

fn set(key: &'static str, value: Value) -> impl FnOnce(&mut Context<Value>) {
    move |context| context.insert_as(key, value).unwrap()
}

#[tokio::test]
async fn the_record_keeps_the_other_content_and_holds_no_value() {
    on_each_backend!(|backend, dal| {
        let run = Run::new(dal, json!({"status": "new", "draft": 1, "id": 7})).await;
        run.task("split", &[], |_| {}).await;
        let claimed = run.start("b").await;
        run.end(&claimed, &["split"], None, |context| {
            context.update("status", json!("secret-value")).unwrap();
            context.remove("draft");
        })
        .await;
        let row = run.row(&claimed).await;
        let configuration: Value = serde_json::from_str(&row.task_configuration).unwrap();
        let saved = run
            .dal
            .task_execution_metadata()
            .get_by_task_execution(claimed.task_execution_id)
            .await
            .unwrap();
        assert_eq!(
            configuration,
            json!({
                "kept": true,
                "context_writes": {
                    "version": 1,
                    "context_id": saved.context_id.unwrap().to_string(),
                    "parents": ["split"],
                    "wrote": ["/status"],
                    "removed": {"draft": "b"},
                }
            }),
            "{backend}"
        );
    });
}

/// A runner that lost its claim comes back after the owner completed the task,
/// and before it.
#[tokio::test]
async fn a_late_runner_does_not_replace_the_context() {
    on_each_backend!(|backend, dal| {
        let run = Run::new(dal, json!({"status": "new"})).await;
        let (late, owner) = (UniversalUuid::new_v4(), UniversalUuid::new_v4());
        let claimed = run.create("b", "Ready").await;
        let dal = run.dal.task_execution();
        let claim = dal
            .claim_for_runner(claimed.task_execution_id, owner)
            .await
            .unwrap();
        assert!(matches!(claim, RunnerClaimResult::Claimed), "{backend}");

        let contexts = async || {
            let rows = run.dal.context().list::<Value>(100, 0).await.unwrap();
            rows.len()
        };
        let before = contexts().await;

        // Before the end of the owner.
        run.end(&claimed, &[], Some(late), set("status", json!("late")))
            .await;
        let row = run.row(&claimed).await;
        assert_eq!(row.status, "Ready", "{backend}");
        assert_eq!(row.task_configuration, r#"{"kept":true}"#, "{backend}");
        assert_eq!(run.got(&["b"]).await, json!({}), "{backend}");
        assert_eq!(contexts().await, before, "{backend}");

        run.end(&claimed, &[], Some(owner), set("status", json!("owner")))
            .await;
        let saved = run.row(&claimed).await.task_configuration;

        // After it.
        run.end(&claimed, &[], Some(late), set("status", json!("late")))
            .await;
        assert_eq!(
            run.got(&["b"]).await,
            json!({"status": "owner"}),
            "{backend}"
        );
        assert_eq!(
            run.row(&claimed).await.task_configuration,
            saved,
            "{backend}"
        );
        // CLOACINA-T-1788: the late runner left no context row.
        assert_eq!(contexts().await, before + 1, "{backend}");
    });
}

/// An attempt of 0.15.0 saved a context and did not end. The next attempt
/// saves a context and a record that belong together.
#[tokio::test]
async fn a_retried_task_has_the_record_of_its_last_attempt() {
    on_each_backend!(|backend, dal| {
        let run = Run::new(dal, json!({"status": "new", "rows": 0})).await;
        run.task("split", &[], |_| {}).await;
        run.task("c", &["split"], |_| {}).await;
        let b = run.start("b").await;
        run.save_as_0_15(&b, json!({"status": "first", "rows": 1}))
            .await;
        run.end(&b, &["split"], None, set("status", json!("second")))
            .await;
        assert_eq!(
            run.got(&["b", "c"]).await,
            json!({"status": "second", "rows": 0}),
            "{backend}"
        );
    });
}

/// During an upgrade, a run has tasks of a server of 0.15.0 and of this one.
/// Where the old task matters, the dependency listed last wins, and the run
/// goes on.
#[tokio::test]
async fn a_run_with_a_task_of_0_15_keeps_the_rule_of_0_15() {
    on_each_backend!(|backend, dal| {
        let run = Run::new(dal, json!({"status": "new"})).await;
        let split = run.start("split").await;
        run.save_as_0_15(&split, json!({"status": "new"})).await;
        run.dal
            .task_execution()
            .mark_completed(split.task_execution_id, None)
            .await
            .unwrap();
        run.task("b", &["split"], set("status", json!("done")))
            .await;
        run.task("c", &["split"], |_| {}).await;
        assert_eq!(run.got(&["b", "c"]).await["status"], "new", "{backend}");
        assert_eq!(run.got(&["c", "b"]).await["status"], "done", "{backend}");
        // The next merge of the same run too.
        run.task("m", &["b", "c"], |_| {}).await;
        assert_eq!(run.got(&["m", "b"]).await["status"], "done", "{backend}");
    });
}
