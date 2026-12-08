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

//! Loads the packages of a tenant on this replica when a request needs one
//! that the replica has not loaded yet (CLOACINA-T-1312).
//!
//! Each replica loads packages on its own reconcile timer. A version can go
//! into service before the next pass of a replica. A request to that replica
//! in this time does not find the workflow, graph, reactor or accumulator.
//! When a route does not find one, it calls these helpers. The reconciler of
//! the tenant on this replica then runs one pass, from the stored metadata
//! document only (CLOACINA-A-0019). Then the route looks again.
//!
//! One pass for each tenant runs at a time. A name that no package in service
//! holds costs one read of the registry, not a pass.

use std::sync::Arc;
use std::time::Duration;

use tracing::warn;

use cloacina::DefaultRunner;
use cloacina::registry::ReconcileNow;

use crate::AppState;
use crate::routes::auth::AuthenticatedKey;

/// How long a request waits for the pass that it asked for. The pass
/// continues after this time.
pub const LOAD_NOW_TIMEOUT: Duration = Duration::from_secs(10);

/// The runner that serves `tenant_id` on this replica. For `public`, it is
/// the global runner. For the other tenants, it is the runner of the tenant.
/// The function makes that runner when there is none.
pub async fn tenant_runner(
    state: &AppState,
    tenant_id: &str,
) -> Result<Arc<DefaultRunner>, String> {
    if tenant_id == "public" {
        return Ok(state.runner.clone());
    }
    let database = state
        .tenant_databases
        .resolve(tenant_id, &state.database)
        .await
        .map_err(|e| format!("tenant database: {e}"))?;
    state
        .tenant_runners
        .get_or_create(tenant_id, database)
        .await
        .map_err(|e| format!("tenant runner: {e}"))
}

/// Asks the runner of `tenant_id` on this replica to load the packages in
/// service that it has not loaded, now. `None` when there is no runner, or
/// when the runner has no reconciler.
pub async fn load_now(state: &AppState, tenant_id: &str) -> Option<ReconcileNow> {
    match tenant_runner(state, tenant_id).await {
        Ok(runner) => runner.load_packages_now(LOAD_NOW_TIMEOUT).await,
        Err(e) => {
            warn!(tenant_id = %tenant_id, "no load now: {e}");
            None
        }
    }
}

/// `true` when the runtime of `runner` has `workflow`: at once, or after the
/// pass that a miss asks for.
pub async fn workflow_loaded(runner: &DefaultRunner, workflow: &str) -> bool {
    if runner.runtime().get_workflow(workflow).is_some() {
        return true;
    }
    runner.load_packages_now(LOAD_NOW_TIMEOUT).await;
    runner.runtime().get_workflow(workflow).is_some()
}

/// For the graph routes, whose paths name no tenant. When the route did not
/// find its graph, reactor or accumulator, this asks for a pass for the tenant
/// of the key of the caller. A key with no tenant asks for no pass.
pub async fn load_for_caller(state: &AppState, auth: &AuthenticatedKey) {
    if let Some(tenant) = auth.tenant_id.as_deref() {
        load_now(state, tenant).await;
    }
}
