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

//! Core types and structures for the Cloacina task execution system.
//!
//! This module defines the fundamental types used throughout the executor system,
//! including execution scopes, dependency management, and configuration structures.
//! These types are used to coordinate task execution, manage dependencies between tasks,
//! and configure the behavior of the execution engine.

use crate::database::UniversalUuid;

/// Execution scope information for a context
///
/// This structure holds metadata about the current execution context, including
/// identifiers for both workflow and task executions. It is used to track and
/// correlate execution contexts throughout the system.
#[derive(Debug, Clone)]
pub struct ExecutionScope {
    /// Unique identifier for the workflow execution
    pub workflow_execution_id: UniversalUuid,
    /// Optional unique identifier for the specific task execution
    pub task_execution_id: Option<UniversalUuid>,
    /// Optional name of the task being executed
    pub task_name: Option<String>,
}

/// Configuration settings for the executor
///
/// This structure defines various parameters that control the behavior of the
/// task execution system, including concurrency limits and timing parameters.
#[derive(Debug, Clone)]
pub struct ExecutorConfig {
    /// Maximum number of tasks that can run concurrently
    pub max_concurrent_tasks: usize,
    /// Maximum time a task is allowed to run before timing out
    pub task_timeout: std::time::Duration,
    /// Enable runner-level task claiming for horizontal scaling.
    /// When enabled, the executor claims tasks before executing and heartbeats during.
    pub enable_claiming: bool,
    /// Heartbeat interval for claimed tasks (only used when claiming is enabled).
    pub heartbeat_interval: std::time::Duration,
    /// The warning and the hard limit on the size of a task context
    /// (CLOACINA-T-1047).
    pub context_limits: super::context_size::ContextSizeLimits,
}

impl Default for ExecutorConfig {
    /// Creates a new executor configuration with default values
    ///
    /// Default values:
    /// * max_concurrent_tasks: 4
    /// * task_timeout: 5 minutes
    /// * enable_claiming: false (opt-in)
    /// * heartbeat_interval: 10 seconds
    /// * context_limits: a warning at 1 MiB, a hard limit at 16 MiB
    fn default() -> Self {
        Self {
            max_concurrent_tasks: 4,
            task_timeout: std::time::Duration::from_secs(300), // 5 minutes
            enable_claiming: true,
            heartbeat_interval: std::time::Duration::from_secs(10),
            context_limits: super::context_size::ContextSizeLimits::default(),
        }
    }
}

/// Represents a task that has been claimed for execution
///
/// This structure contains the metadata for a task that has been claimed
/// by an executor instance and is ready to be processed.
#[derive(Debug)]
pub struct ClaimedTask {
    /// Unique identifier for this task execution
    pub task_execution_id: UniversalUuid,
    /// ID of the workflow execution this task belongs to
    pub workflow_execution_id: UniversalUuid,
    /// Name of the task being executed
    pub task_name: String,
    /// Current attempt number for this task execution
    pub attempt: i32,
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // ExecutionScope tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_execution_scope_full() {
        let wf_exec_id = UniversalUuid::new_v4();
        let task_id = UniversalUuid::new_v4();
        let scope = ExecutionScope {
            workflow_execution_id: wf_exec_id,
            task_execution_id: Some(task_id),
            task_name: Some("my_task".to_string()),
        };
        assert_eq!(scope.workflow_execution_id, wf_exec_id);
        assert_eq!(scope.task_execution_id, Some(task_id));
        assert_eq!(scope.task_name.as_deref(), Some("my_task"));
    }

    #[test]
    fn test_execution_scope_minimal() {
        let wf_exec_id = UniversalUuid::new_v4();
        let scope = ExecutionScope {
            workflow_execution_id: wf_exec_id,
            task_execution_id: None,
            task_name: None,
        };
        assert!(scope.task_execution_id.is_none());
        assert!(scope.task_name.is_none());
    }

    #[test]
    fn test_execution_scope_clone() {
        let scope = ExecutionScope {
            workflow_execution_id: UniversalUuid::new_v4(),
            task_execution_id: Some(UniversalUuid::new_v4()),
            task_name: Some("cloned_task".to_string()),
        };
        let cloned = scope.clone();
        assert_eq!(cloned.workflow_execution_id, scope.workflow_execution_id);
        assert_eq!(cloned.task_execution_id, scope.task_execution_id);
        assert_eq!(cloned.task_name, scope.task_name);
    }

    #[test]
    fn test_execution_scope_debug() {
        let scope = ExecutionScope {
            workflow_execution_id: UniversalUuid::new_v4(),
            task_execution_id: None,
            task_name: Some("debug_task".to_string()),
        };
        let debug_str = format!("{:?}", scope);
        assert!(debug_str.contains("ExecutionScope"));
        assert!(debug_str.contains("debug_task"));
    }

    // -----------------------------------------------------------------------
    // ExecutorConfig tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_executor_config_default() {
        let config = ExecutorConfig::default();
        assert_eq!(config.max_concurrent_tasks, 4);
        assert_eq!(config.task_timeout, std::time::Duration::from_secs(300));
        assert!(config.enable_claiming);
        assert_eq!(
            config.heartbeat_interval,
            std::time::Duration::from_secs(10)
        );
    }

    #[test]
    fn test_executor_config_custom() {
        let config = ExecutorConfig {
            max_concurrent_tasks: 16,
            task_timeout: std::time::Duration::from_secs(60),
            enable_claiming: false,
            heartbeat_interval: std::time::Duration::from_secs(5),
            ..ExecutorConfig::default()
        };
        assert_eq!(config.max_concurrent_tasks, 16);
        assert_eq!(config.task_timeout, std::time::Duration::from_secs(60));
        assert!(!config.enable_claiming);
        assert_eq!(config.heartbeat_interval, std::time::Duration::from_secs(5));
    }

    #[test]
    fn test_executor_config_clone() {
        let config = ExecutorConfig {
            max_concurrent_tasks: 8,
            task_timeout: std::time::Duration::from_secs(120),
            enable_claiming: true,
            heartbeat_interval: std::time::Duration::from_secs(15),
            ..ExecutorConfig::default()
        };
        let cloned = config.clone();
        assert_eq!(cloned.max_concurrent_tasks, config.max_concurrent_tasks);
        assert_eq!(cloned.task_timeout, config.task_timeout);
        assert_eq!(cloned.enable_claiming, config.enable_claiming);
        assert_eq!(cloned.heartbeat_interval, config.heartbeat_interval);
    }

    #[test]
    fn test_executor_config_debug() {
        let config = ExecutorConfig::default();
        let debug_str = format!("{:?}", config);
        assert!(debug_str.contains("ExecutorConfig"));
        assert!(debug_str.contains("max_concurrent_tasks"));
        assert!(debug_str.contains("4"));
    }

    // -----------------------------------------------------------------------
    // ClaimedTask tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_claimed_task_construction() {
        let task_exec_id = UniversalUuid::new_v4();
        let wf_exec_id = UniversalUuid::new_v4();
        let task = ClaimedTask {
            task_execution_id: task_exec_id,
            workflow_execution_id: wf_exec_id,
            task_name: "tenant::pkg::wf::my_task".to_string(),
            attempt: 1,
        };
        assert_eq!(task.task_execution_id, task_exec_id);
        assert_eq!(task.workflow_execution_id, wf_exec_id);
        assert_eq!(task.task_name, "tenant::pkg::wf::my_task");
        assert_eq!(task.attempt, 1);
    }

    #[test]
    fn test_claimed_task_retry_attempt() {
        let task = ClaimedTask {
            task_execution_id: UniversalUuid::new_v4(),
            workflow_execution_id: UniversalUuid::new_v4(),
            task_name: "t::p::w::task".to_string(),
            attempt: 3,
        };
        assert_eq!(task.attempt, 3);
    }

    #[test]
    fn test_claimed_task_debug() {
        let task = ClaimedTask {
            task_execution_id: UniversalUuid::new_v4(),
            workflow_execution_id: UniversalUuid::new_v4(),
            task_name: "t::p::w::debug_task".to_string(),
            attempt: 0,
        };
        let debug_str = format!("{:?}", task);
        assert!(debug_str.contains("ClaimedTask"));
        assert!(debug_str.contains("debug_task"));
    }
}
