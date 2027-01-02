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

//! The scheduler starts no run of a paused workflow, and a new version of the
//! workflow is paused too (CLOACINA-T-1698).

use std::sync::Arc;
use std::time::Duration;

use cloacina::dal::{DAL, PackageBlobStore};
use cloacina::executor::WorkflowExecutor;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::*;
use serde_json::Value;

use crate::fixtures::get_or_init_fixture;

pub(crate) fn registry(dal: &DAL) -> WorkflowRegistryImpl<PackageBlobStore> {
    let database = dal.database().clone();
    WorkflowRegistryImpl::new(PackageBlobStore::new(database.clone()), database).unwrap()
}

/// Uploads `version` of a package whose workflow is `workflow`. It waits for
/// its build. Returns the id of its row.
pub(crate) async fn upload(dal: &DAL, workflow: &str, version: &str) -> uuid::Uuid {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    std::fs::create_dir_all(source.join("workflow/tasks")).unwrap();
    std::fs::write(
        source.join("package.toml"),
        format!(
            "[package]\nname = \"{workflow}-package\"\nversion = \"{version}\"\n\
             interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
             extension = \"cloacina\"\n\n[metadata]\nworkflow_name = \"{workflow}\"\n\
             language = \"python\"\nentry_module = \"tasks\"\n"
        ),
    )
    .unwrap();
    let archive = dir.path().join("package.cloacina");
    fidius_core::package::pack_package(&source, Some(&archive)).unwrap();
    registry(dal)
        .register_workflow_package(std::fs::read(&archive).unwrap())
        .await
        .unwrap()
}

/// Ends the build of the uploaded version `id`: the version is in service.
pub(crate) async fn build(dal: &DAL, id: uuid::Uuid) {
    let registry = registry(dal);
    let claimed = registry.claim_next_build().await.unwrap().unwrap();
    assert_eq!(claimed.id, id);
    registry.mark_build_success(id, Vec::new()).await.unwrap();
}

#[task(id = "t1698_work", dependencies = [])]
async fn t1698_work(_context: &mut Context<Value>) -> Result<(), TaskError> {
    Ok(())
}

#[tokio::test]
async fn a_cron_schedule_of_a_paused_workflow_starts_no_run_until_the_resume() {
    const WORKFLOW: &str = "t1698_paused";
    let fixture = get_or_init_fixture().await;
    let mut fixture = fixture.lock().unwrap_or_else(|e| e.into_inner());
    fixture.initialize().await;
    fixture.reset_database().await;

    let workflow = Workflow::builder(WORKFLOW)
        .add_task(Arc::new(t1698_work_task()))
        .unwrap()
        .build()
        .unwrap();
    let runtime = cloacina::Runtime::empty();
    runtime.register_task(
        TaskNamespace::new(
            workflow.tenant(),
            workflow.package(),
            workflow.name(),
            "t1698_work",
        ),
        || Arc::new(t1698_work_task()) as Arc<dyn cloacina::Task>,
    );
    runtime.register_workflow(WORKFLOW.to_string(), move || workflow.clone());
    let runner = DefaultRunner::builder()
        .database_url(&fixture.get_database_url())
        .schema(&fixture.get_schema())
        .with_config(
            DefaultRunnerConfig::builder()
                .cron_poll_interval(Duration::from_millis(200))
                .enable_registry_reconciler(false)
                .build()
                .unwrap(),
        )
        .runtime(runtime)
        .build()
        .await
        .unwrap();
    let dal = runner.dal();
    let registry = registry(&dal);

    let first = upload(&dal, WORKFLOW, "1.0.0").await;
    build(&dal, first).await;
    registry.set_workflow_paused(WORKFLOW, true).await.unwrap();
    runner
        .register_cron_workflow(WORKFLOW, "* * * * * *", "UTC")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        runner.list_executions().await.unwrap().len(),
        0,
        "a fire of a paused workflow started a run"
    );

    let second = upload(&dal, WORKFLOW, "2.0.0").await;
    build(&dal, second).await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        runner.list_executions().await.unwrap().len(),
        0,
        "a fire of the new version of a paused workflow started a run"
    );

    let resumed = registry.set_workflow_paused(WORKFLOW, false).await.unwrap();
    assert_eq!(resumed, Some(second));
    let started = tokio::time::timeout(Duration::from_secs(30), async {
        while runner.list_executions().await.unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    assert!(started.await.is_ok(), "no run after the resume");
    runner.shutdown().await.unwrap();
}

/// CLOACINA-T-1772. A pause of the workflow is not committed yet when a trigger
/// starts a run. The start waits for the pause and writes nothing. A person can
/// start a run in the pause. After the resume the same fire starts its run.
#[tokio::test]
async fn a_pause_during_the_start_of_a_fired_run_holds_it() {
    use super::cron_basic::fixture_schema_database;
    use crate::dal::execution_status_race::while_held;
    use cloacina::execution_planner::RunPriority;

    const WORKFLOW: &str = "t1772_held";
    const PAUSE: &[&str] = &["UPDATE workflow_packages SET paused = (1 = 1)"];
    let fixture = get_or_init_fixture().await;
    let mut fixture = fixture.lock().unwrap_or_else(|e| e.into_inner());
    fixture.initialize().await;
    fixture.reset_database().await;
    let dal = fixture.get_dal();
    let mut workflow = Workflow::builder(WORKFLOW)
        .add_task(Arc::new(t1698_work_task()))
        .unwrap()
        .build()
        .unwrap();
    workflow.set_package("t1772_held-package");
    let runtime = cloacina::Runtime::empty();
    runtime.register_workflow(WORKFLOW.to_string(), move || workflow.clone());
    let version = upload(&dal, WORKFLOW, "1.0.0").await;
    build(&dal, version).await;
    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(false)
        .enable_registry_reconciler(false)
        .build()
        .unwrap();
    let database = fixture_schema_database(&fixture);
    let runner = DefaultRunner::with_database(database, config, Some(Arc::new(runtime)))
        .await
        .unwrap();
    let run = uuid::Uuid::new_v4();
    let mut context = Context::new();
    context.insert("rows", serde_json::json!([7])).unwrap();
    let fire = || {
        let context = context.clone_data();
        runner.execute_async_as(run, WORKFLOW, context, RunPriority::default(), None)
    };
    let held = while_held(&dal, PAUSE, fire()).await;
    let error = held.err().expect("the pause holds the run").to_string();
    assert!(error.contains("until the resume"), "{error}");
    let runs = runner.list_executions().await.unwrap();
    assert_eq!(runs.len(), 0, "a run started in the pause");
    let contexts = dal.context().list::<Value>(10, 0).await.unwrap();
    assert_eq!(contexts.len(), 0, "the held run left a context");

    let by_hand = runner.execute_async(WORKFLOW, Context::new()).await;
    by_hand.unwrap();
    let registry = registry(&dal);
    registry.set_workflow_paused(WORKFLOW, false).await.unwrap();
    fire().await.unwrap();
    let runs = runner.list_executions().await.unwrap();
    assert_eq!(runs.len(), 2);
    runner.shutdown().await.unwrap();
}
