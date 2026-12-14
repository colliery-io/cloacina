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

//! The check of the task placements of a package at load time
//! (CLOACINA-T-1027).
//!
//! A task can name an agent pool and request CPU and memory
//! (`Task::placement()`). The server knows the pools of a tenant and the
//! capacity of one agent of a pool. This crate does not know them.
//! So the server registers a [`TaskPlacementCheck`], and the registry
//! reconciler calls it when it loads a package. At that time the reconciler
//! knows the tasks of the package for the first time (for a Rust package, after its compile).
//!
//! When the check refuses a package, the reconciler does not load it. The row
//! of the package gets build status `failed`, with the reason in `build_error`
//! ([`WorkflowRegistry::refuse_package`](super::traits::WorkflowRegistry::refuse_package)).
//! A publisher reads a failed build at the same place.
//!
//! A process that registers no check (an embedded runner, the daemon) loads
//! every package: it has no agent pools to check.

use std::sync::{Arc, OnceLock};

use cloacina_workflow::TaskPlacement;

/// One task of a package, for the check: its id and what it declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedTask {
    /// The task's id inside its workflow (`generate_reports`).
    pub task_id: String,
    /// The task's pool, requests and inline mark.
    pub placement: TaskPlacement,
}

/// Decides if the tasks of a package can run in the agent pools of a tenant.
#[async_trait::async_trait]
pub trait TaskPlacementCheck: Send + Sync {
    /// Returns `Ok(())` when each task fits in its pool.
    /// `Err(reason)` refuses the package. The reason is one plain sentence for
    /// the publisher. It names the task, the pool and the numbers.
    async fn check(&self, tenant_id: &str, tasks: &[PlacedTask]) -> Result<(), String>;
}

static TASK_PLACEMENT_CHECK: OnceLock<Arc<dyn TaskPlacementCheck>> = OnceLock::new();

/// Registers the check of this process. The first registration wins, and
/// this function ignores a later one. The server calls it once at start.
pub fn register_task_placement_check(check: Arc<dyn TaskPlacementCheck>) {
    let _ = TASK_PLACEMENT_CHECK.set(check);
}

/// Returns the check of this process, if the process registered one.
pub fn task_placement_check() -> Option<Arc<dyn TaskPlacementCheck>> {
    TASK_PLACEMENT_CHECK.get().cloned()
}
