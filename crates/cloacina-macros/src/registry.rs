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

//! The compile-time task registry, for dependency checks.
//!
//! The registry records the tasks and their dependencies during compilation.
//! `#[workflow]` looks here for a dependency that is not in its own module.
//! A task ID is unique in its workflow. `#[workflow]` checks that in its own
//! module, not here (CLOACINA-T-1208).
//!
//! The registry is a global singleton. It uses `once_cell` and a `Mutex`, so
//! access during compilation is thread-safe.

use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::sync::Mutex;

/// The global compile-time registry of tasks.
static COMPILE_TIME_TASK_REGISTRY: Lazy<Mutex<CompileTimeTaskRegistry>> =
    Lazy::new(|| Mutex::new(CompileTimeTaskRegistry::new()));

/// The information about a registered task.
#[derive(Debug, Clone)]
pub struct TaskInfo {
    /// The task ID.
    pub id: String,
    /// The IDs of the tasks that this task depends on.
    pub dependencies: Vec<String>,
}

/// The registry of the tasks and their dependencies during compilation.
#[derive(Debug)]
pub struct CompileTimeTaskRegistry {
    /// The map of task IDs to their information.
    tasks: HashMap<String, TaskInfo>,
    /// The dependency graph, as an adjacency list.
    dependency_graph: HashMap<String, Vec<String>>,
}

impl CompileTimeTaskRegistry {
    /// Create a new, empty task registry.
    pub fn new() -> Self {
        Self {
            tasks: HashMap::new(),
            dependency_graph: HashMap::new(),
        }
    }

    /// Register a task in the compile-time registry.
    ///
    /// The same ID can come more than once: two workflows in one crate can
    /// each have a task `fetch`. A task ID is unique in its workflow, and
    /// `#[workflow]` checks that in its own module (CLOACINA-T-1208).
    ///
    /// # Arguments
    /// * `task_info` - The information about the task.
    pub fn register_task(&mut self, task_info: TaskInfo) {
        let task_id = task_info.id.clone();
        self.dependency_graph
            .insert(task_id.clone(), task_info.dependencies.clone());
        self.tasks.insert(task_id, task_info);
    }

    /// Get all registered task IDs.
    ///
    /// `workflow_attr.rs` uses it when a workflow refers to an unknown task.
    /// A dependency on a registered ID passes the check.
    pub fn get_all_task_ids(&self) -> Vec<String> {
        self.tasks.keys().cloned().collect()
    }
}

/// Run `f` with the global compile-time registry.
///
/// The function always takes the lock with `lock()` (CLOACINA-T-1208). Macro
/// expansion makes one call at a time, and no call keeps the lock after it
/// returns. If a panic in an earlier call poisoned the lock, the function
/// still reads the registry.
pub fn with_registry<R>(f: impl FnOnce(&mut CompileTimeTaskRegistry) -> R) -> R {
    let mut guard = COMPILE_TIME_TASK_REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    f(&mut guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: &str) -> TaskInfo {
        TaskInfo {
            id: id.to_string(),
            dependencies: vec![],
        }
    }

    // CLOACINA-T-1208: two workflows in one crate may each have a task
    // `fetch`; `#[workflow]` checks the IDs of its own module.
    #[test]
    fn two_workflows_may_register_the_same_task_id() {
        let mut registry = CompileTimeTaskRegistry::new();
        registry.register_task(info("fetch"));
        registry.register_task(info("fetch"));
        assert_eq!(registry.get_all_task_ids(), vec!["fetch".to_string()]);
    }
}
