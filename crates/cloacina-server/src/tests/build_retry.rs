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

//! A build that a node or k3s restart lost builds again (CLOACINA-T-1591),
//! on Postgres. The build pass reads and writes the rows of the tenant in the
//! database. A fake actuator holds the build Jobs.

use super::*;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use cloacina::cloacina_workflow_plugin::BuildLimits;
use cloacina::dal::UnifiedRegistryStorage;
use cloacina::database::{DatabaseAdmin, TenantConfig};
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use uuid::Uuid;

use crate::actuator::builds::{
    BuildPass, BuildQueues, BuildRows, BuildRun, BuildStart, BuildState, DalBuildRows, FailureKind,
    LiveBuild,
};
use crate::actuator::{ActuatorError, FleetActuator, ReconcileOutcome};

/// The rows of the database, with only the queue of one tenant. Other tests
/// leave tenants in the database; the pass does not touch their rows.
pub(super) struct OneTenant {
    pub(super) rows: DalBuildRows,
    pub(super) tenant: String,
}

#[async_trait]
impl BuildRows for OneTenant {
    async fn queues(&self) -> Result<BuildQueues, String> {
        let mut queues = self.rows.queues().await?;
        queues.read.retain(|(t, _)| *t == self.tenant);
        queues.unread.retain(|t| *t == self.tenant);
        Ok(queues)
    }
    async fn building(&self, tenant_id: &str) -> Result<Vec<Uuid>, String> {
        self.rows.building(tenant_id).await
    }
    async fn claim(&self, tenant_id: &str) -> Result<Option<(Uuid, String, BuildLimits)>, String> {
        self.rows.claim(tenant_id).await
    }
    async fn maintenance_limits(&self, tenant_id: &str) -> Result<Vec<BuildLimits>, String> {
        self.rows.maintenance_limits(tenant_id).await
    }
    async fn fail(&self, tenant_id: &str, id: Uuid, reason: &str) -> Result<bool, String> {
        self.rows.fail(tenant_id, id, reason).await
    }
    async fn release(&self, tenant_id: &str, id: Uuid) -> Result<bool, String> {
        self.rows.release(tenant_id, id).await
    }
}

/// The build Jobs, in memory.
#[derive(Default)]
struct Jobs {
    builds: Mutex<Vec<LiveBuild>>,
    started: Mutex<Vec<Uuid>>,
}

impl Jobs {
    /// The pod of the live build of the row ends with `state`.
    fn end(&self, state: BuildState) {
        for b in self.builds.lock().unwrap().iter_mut() {
            b.state = state.clone();
        }
    }
}

#[async_trait]
impl FleetActuator for Jobs {
    async fn reconcile(
        &self,
        _tenant_id: &str,
        desired: u32,
    ) -> Result<ReconcileOutcome, ActuatorError> {
        Ok(ReconcileOutcome {
            running: desired,
            ..Default::default()
        })
    }
    fn max_builds(&self) -> Option<u32> {
        Some(16)
    }
    async fn list_builds(&self) -> Result<Vec<LiveBuild>, ActuatorError> {
        Ok(self.builds.lock().unwrap().clone())
    }
    async fn start_build(&self, start: &BuildStart) -> Result<(), ActuatorError> {
        let BuildRun::Package { id, .. } = &start.run else {
            return Ok(());
        };
        self.started.lock().unwrap().push(*id);
        self.builds.lock().unwrap().push(LiveBuild {
            tenant_id: start.tenant_id.clone(),
            name: format!("cloacina-build-{id}"),
            package_id: Some(*id),
            state: BuildState::Running,
        });
        Ok(())
    }
    async fn delete_build(&self, build: &LiveBuild) -> Result<(), ActuatorError> {
        self.builds.lock().unwrap().retain(|b| b.name != build.name);
        Ok(())
    }
    fn kind(&self) -> &'static str {
        "fake"
    }
}

#[tokio::test]
#[serial]
async fn a_build_lost_to_a_restart_builds_again_and_the_retries_are_bounded() {
    let cleanup = Cleanup::new();
    let admin_db = cloacina::Database::new(TEST_DB_URL, "cloacina", 2);
    admin_db.run_migrations().await.expect("public migrations");
    let admin = DatabaseAdmin::new(admin_db.clone());
    let tenant = cleanup.tenant(&format!(
        "t1591_{}",
        &Uuid::new_v4().simple().to_string()[..12]
    ));
    admin
        .create_tenant(TenantConfig {
            schema_name: tenant.clone(),
            username: tenant.clone(),
            password: String::new(),
        })
        .await
        .expect("create tenant");
    let tenant_db =
        cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 2, Some(&tenant))
            .expect("tenant database");
    let registry = WorkflowRegistryImpl::new(
        UnifiedRegistryStorage::new(tenant_db.clone()),
        tenant_db.clone(),
    )
    .expect("registry");
    let mut uploader = WorkflowRegistryImpl::new(
        UnifiedRegistryStorage::new(tenant_db.clone()),
        tenant_db.clone(),
    )
    .expect("registry");
    let package = std::fs::read(fixture_path("python-workflow.cloacina")).expect("fixture");
    let id = uploader
        .register_workflow_package(package)
        .await
        .expect("upload");
    let row = || async {
        let row = registry
            .inspect_package_by_id(id)
            .await
            .expect("read the row")
            .expect("row");
        (row.build_status, row.build_error)
    };

    let pass = BuildPass::new(Arc::new(OneTenant {
        rows: DalBuildRows::new(
            admin_db.clone(),
            Arc::new(crate::TenantDatabaseCache::new(TEST_DB_URL.to_string())),
        ),
        tenant: tenant.clone(),
    }));
    let jobs = Jobs::default();

    // The first build starts.
    pass.run(&jobs).await;
    let first = jobs.started.lock().unwrap().clone();
    let first_row = row().await;

    // k3s restarts: the pod is lost and the Job fails with exit 255. The row
    // goes back to `pending`, and the next tick starts a new build.
    let lost = BuildState::Failed {
        kind: FailureKind::Exit,
        detail: "Unknown (exit 255)".to_string(),
    };
    jobs.end(lost.clone());
    pass.run(&jobs).await;
    let after_loss = row().await;
    pass.run(&jobs).await;
    let rebuilt = jobs.started.lock().unwrap().clone();
    let rebuilt_row = row().await;

    // Lost two more times: the second retry, then the bound.
    jobs.end(lost.clone());
    pass.run(&jobs).await;
    pass.run(&jobs).await;
    jobs.end(lost);
    pass.run(&jobs).await;
    pass.run(&jobs).await;
    let last = jobs.started.lock().unwrap().clone();
    let last_row = row().await;

    tenant_db.close();
    let _ = admin.remove_tenant(&tenant, &tenant).await;
    admin_db.close();

    assert_eq!(first, [id]);
    assert_eq!(first_row.0, "building");
    assert_eq!(after_loss.0, "pending", "{after_loss:?}");
    assert_eq!(rebuilt, [id, id], "a new build of the row starts");
    assert_eq!(rebuilt_row.0, "building");
    assert_eq!(last, [id; 3], "the first build and 2 retries");
    assert_eq!(
        last_row,
        (
            "failed".to_string(),
            Some("the build Job failed: Unknown (exit 255) (retried 2 times)".to_string())
        )
    );
    assert!(jobs.builds.lock().unwrap().is_empty(), "the Job is deleted");
}

#[tokio::test]
#[serial]
async fn the_compilers_verdict_ends_the_row_failed_with_no_retry() {
    let cleanup = Cleanup::new();
    let admin_db = cloacina::Database::new(TEST_DB_URL, "cloacina", 2);
    admin_db.run_migrations().await.expect("public migrations");
    let admin = DatabaseAdmin::new(admin_db.clone());
    let tenant = cleanup.tenant(&format!(
        "t1591_{}",
        &Uuid::new_v4().simple().to_string()[..12]
    ));
    admin
        .create_tenant(TenantConfig {
            schema_name: tenant.clone(),
            username: tenant.clone(),
            password: String::new(),
        })
        .await
        .expect("create tenant");
    let tenant_db =
        cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 2, Some(&tenant))
            .expect("tenant database");
    let mut registry = WorkflowRegistryImpl::new(
        UnifiedRegistryStorage::new(tenant_db.clone()),
        tenant_db.clone(),
    )
    .expect("registry");
    let package = std::fs::read(fixture_path("python-workflow.cloacina")).expect("fixture");
    let id = registry
        .register_workflow_package(package)
        .await
        .expect("upload");

    let pass = BuildPass::new(Arc::new(OneTenant {
        rows: DalBuildRows::new(
            admin_db.clone(),
            Arc::new(crate::TenantDatabaseCache::new(TEST_DB_URL.to_string())),
        ),
        tenant: tenant.clone(),
    }));
    let jobs = Jobs::default();
    pass.run(&jobs).await;

    // The compiler writes `failed`, then ends with exit 3 (CLOACINA-T-1503).
    registry
        .mark_build_failed(id, "cargo build failed: error[E0425]")
        .await
        .expect("mark failed");
    jobs.end(BuildState::Failed {
        kind: FailureKind::Exit,
        detail: "Error (exit 3)".to_string(),
    });
    pass.run(&jobs).await;
    pass.run(&jobs).await;
    let started = jobs.started.lock().unwrap().clone();
    let row = registry
        .inspect_package_by_id(id)
        .await
        .expect("read the row")
        .expect("row");

    tenant_db.close();
    let _ = admin.remove_tenant(&tenant, &tenant).await;
    admin_db.close();

    assert_eq!(started, [id], "no new build");
    assert_eq!(row.build_status, "failed");
    assert_eq!(
        row.build_error.as_deref(),
        Some("cargo build failed: error[E0425]")
    );
    assert!(jobs.builds.lock().unwrap().is_empty(), "the Job is deleted");
}
