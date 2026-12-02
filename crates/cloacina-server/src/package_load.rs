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

//! Load a tenant's packages on this replica when a request needs one that is
//! not loaded yet (CLOACINA-T-1312).
//!
//! Each replica loads packages on its own reconcile timer. A request that
//! comes to a replica after a version is in service and before that
//! replica's next pass would not find the workflow, graph, reactor or
//! accumulator. The routes that need one call these helpers when they miss:
//! the tenant's reconciler on this replica runs one pass now, from the
//! stored metadata document only (CLOACINA-A-0019), and the route looks
//! again. One pass per tenant runs at a time; a name that no package in
//! service holds costs one read of the registry, not a pass.

use std::sync::Arc;
use std::time::Duration;

use tracing::warn;

use cloacina::DefaultRunner;
use cloacina::registry::ReconcileNow;

use crate::AppState;
use crate::routes::auth::AuthenticatedKey;

/// How long a request waits for the pass it asked for. The pass goes on
/// after it.
pub const LOAD_NOW_TIMEOUT: Duration = Duration::from_secs(10);

/// The runner that serves `tenant_id` on this replica: the global runner for
/// `public`, the tenant's runner (made if there is none) for the others.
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

/// Ask the runner of `tenant_id` on this replica to load now the packages in
/// service that it has not loaded. `None` when there is no runner or it has
/// no reconciler.
pub async fn load_now(state: &AppState, tenant_id: &str) -> Option<ReconcileNow> {
    match tenant_runner(state, tenant_id).await {
        Ok(runner) => runner.load_packages_now(LOAD_NOW_TIMEOUT).await,
        Err(e) => {
            warn!(tenant_id = %tenant_id, "no load now: {e}");
            None
        }
    }
}

/// `true` when `workflow` is loaded in the runtime of `runner`: at once, or
/// after the pass that a miss asks for.
pub async fn workflow_loaded(runner: &DefaultRunner, workflow: &str) -> bool {
    if runner.runtime().get_workflow(workflow).is_some() {
        return true;
    }
    runner.load_packages_now(LOAD_NOW_TIMEOUT).await;
    runner.runtime().get_workflow(workflow).is_some()
}

/// For the graph routes, whose paths name no tenant: a pass now for the
/// tenant of the caller's key, after the route did not find its graph,
/// reactor or accumulator. A key with no tenant asks for none.
pub async fn load_for_caller(state: &AppState, auth: &AuthenticatedKey) {
    if let Some(tenant) = auth.tenant_id.as_deref() {
        load_now(state, tenant).await;
    }
}
