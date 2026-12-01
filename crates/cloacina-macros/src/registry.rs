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

//! Compile-time task registry for dependency management and validation.
//!
//! This module provides a registry system that tracks tasks and their dependencies
//! during compilation. `#[workflow]` looks here for a dependency that is not in its own module.
//! Task IDs are unique per workflow, and `#[workflow]` checks that in its own
//! module, not here (CLOACINA-T-1208).
//!
//! The registry is implemented as a global singleton using `once_cell` and `Mutex`
//! for thread-safe access during compilation.

use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::sync::Mutex;

/// Global compile-time registry instance for task tracking
static COMPILE_TIME_TASK_REGISTRY: Lazy<Mutex<CompileTimeTaskRegistry>> =
    Lazy::new(|| Mutex::new(CompileTimeTaskRegistry::new()));

/// Information about a registered task
#[derive(Debug, Clone)]
pub struct TaskInfo {
    /// Unique identifier for the task
    pub id: String,
    /// List of task IDs that this task depends on
    pub dependencies: Vec<String>,
}

/// Registry that maintains task information and dependency relationships
/// during compilation
#[derive(Debug)]
pub struct CompileTimeTaskRegistry {
    /// Map of task IDs to their information
    tasks: HashMap<String, TaskInfo>,
    /// Adjacency list representation of the dependency graph
    dependency_graph: HashMap<String, Vec<String>>,
}

impl CompileTimeTaskRegistry {
    /// Creates a new empty task registry
    pub fn new() -> Self {
        Self {
            tasks: HashMap::new(),
            dependency_graph: HashMap::new(),
        }
    }

    /// Register a task in the compile-time registry
    ///
    /// The same ID may come more than once: two workflows in one crate may
    /// each have a task `fetch`. A task ID is unique per workflow, and
    /// `#[workflow]` checks that in its own module (CLOACINA-T-1208).
    ///
    /// # Arguments
    /// * `task_info` - Information about the task to register
    pub fn register_task(&mut self, task_info: TaskInfo) {
        let task_id = task_info.id.clone();
        self.dependency_graph
            .insert(task_id.clone(), task_info.dependencies.clone());
        self.tasks.insert(task_id, task_info);
    }

    /// Get all registered task IDs.
    ///
    /// Used by `workflow_attr.rs` for IDE integration and error message
    /// suggestions when a workflow references an unknown task.
    pub fn get_all_task_ids(&self) -> Vec<String> {
        self.tasks.keys().cloned().collect()
    }
}

/// Run `f` with the global compile-time registry.
///
/// The lock is taken with `lock()`, never skipped: macro expansion calls
/// this one call at a time, and the lock is not held between calls. A lock
/// poisoned by a panic in an earlier call is read through (CLOACINA-T-1208).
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
