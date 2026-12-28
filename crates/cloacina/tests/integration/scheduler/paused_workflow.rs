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

use cloacina::dal::{DAL, UnifiedRegistryStorage};
use cloacina::executor::WorkflowExecutor;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::*;
use serde_json::Value;

use crate::fixtures::get_or_init_fixture;

pub(crate) fn registry(dal: &DAL) -> WorkflowRegistryImpl<UnifiedRegistryStorage> {
    let database = dal.database().clone();
    WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(database.clone()), database).unwrap()
}

/// Stores `version` of a package whose workflow is `workflow`. It waits for
/// its build. Returns the id of its row.
pub(crate) async fn upload(dal: &DAL, workflow: &str, version: &str) -> uuid::Uuid {
    let metadata = serde_json::from_value(serde_json::json!({
        "package_name": format!("{workflow}-package"),
        "workflow_name": workflow,
        "version": version,
        "description": null,
        "author": null,
        "tasks": [],
        "graph_data": null,
        "architecture": "any",
        "symbols": [],
    }))
    .unwrap();
    dal.workflow_packages()
        .store_package_metadata(
            &uuid::Uuid::new_v4().to_string(),
            &metadata,
            cloacina::models::workflow_packages::StorageType::Database,
            None,
        )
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
