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

//! A package whose maintenance fetch waits for its next try
//! (CLOACINA-T-1499), on Postgres. The build pass reads the tenant's queue
//! from the database. While each package due for a check waits, the tenant
//! needs no maintenance build and the plan starts none. When the wait ends,
//! the plan starts one.

use super::*;

use crate::actuator::builds::{
    BuildCaps, BuildRows, DalBuildRows, MAX_BUILDS_PER_TENANT, plan_builds,
};
use cloacina::dal::UnifiedRegistryStorage;
use cloacina::database::{DatabaseAdmin, TenantConfig};
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;

#[tokio::test]
#[serial]
async fn no_maintenance_build_starts_while_each_due_package_waits_for_its_fetch() {
    let cleanup = Cleanup::new();
    let admin_db = cloacina::Database::new(TEST_DB_URL, "cloacina", 2);
    admin_db.run_migrations().await.expect("public migrations");
    let admin = DatabaseAdmin::new(admin_db.clone());
    let tenant = cleanup.tenant(&format!(
        "t1499_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    ));
    admin
        .create_tenant(TenantConfig {
            schema_name: tenant.clone(),
            username: tenant.clone(),
            password: String::new(),
        })
        .await
        .expect("create tenant");

    // A package in service, described, with a library of no recorded
    // interface: due for an interface check.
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
    registry.claim_next_build().await.unwrap().expect("claim");
    registry
        .mark_build_success(id, b"an old library".to_vec())
        .await
        .unwrap();
    assert!(
        registry
            .store_describe_error(id, "described")
            .await
            .unwrap()
    );

    let rows = DalBuildRows::new(
        admin_db.clone(),
        std::sync::Arc::new(crate::TenantDatabaseCache::new(TEST_DB_URL.to_string())),
    );
    let caps = BuildCaps {
        per_tenant: MAX_BUILDS_PER_TENANT,
        cluster: 100,
    };
    let starts = |queues: &[(String, crate::actuator::builds::BuildQueue)]| {
        let mine: Vec<_> = queues
            .iter()
            .filter(|(t, _)| *t == tenant)
            .cloned()
            .collect();
        assert_eq!(mine.len(), 1, "the tenant's queue is read");
        plan_builds(&mine, &[], caps).starts
    };

    let before = starts(&rows.queues().await.expect("queues").read);
    assert!(
        before.len() == 1 && before[0].maintenance,
        "a due package starts a maintenance build: {before:?}"
    );

    // The maintenance fetch failed: the package waits for its next try.
    assert!(
        registry
            .record_fetch_failure(id, 1, std::time::Duration::from_secs(3600))
            .await
            .unwrap()
    );
    let waiting = starts(&rows.queues().await.expect("queues").read);
    assert!(waiting.is_empty(), "{waiting:?}");
    assert!(
        rows.maintenance_limits(&tenant)
            .await
            .expect("limits")
            .is_empty()
    );

    // The wait ends.
    assert!(
        registry
            .defer_interface_check(id, std::time::Duration::ZERO)
            .await
            .unwrap()
    );
    let after = starts(&rows.queues().await.expect("queues").read);

    tenant_db.close();
    let _ = admin.remove_tenant(&tenant, &tenant).await;
    admin_db.close();

    assert!(
        after.len() == 1 && after[0].maintenance,
        "the package is due again: {after:?}"
    );
}
