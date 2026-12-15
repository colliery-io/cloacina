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

//! Core types of the Cloacina task execution system.
//!
//! This module defines the basic types of the executor: the claimed task,
//! the dependency loader and the executor configuration. The executor uses these types
//! to run tasks, to load the contexts of task dependencies and to set its own behavior.

use crate::database::UniversalUuid;

/// Configuration settings of the executor
///
/// This structure holds the parameters that control the task execution system,
/// such as the concurrency limit and the time limits.
#[derive(Debug, Clone)]
pub struct ExecutorConfig {
    /// Maximum number of tasks that run at the same time
    pub max_concurrent_tasks: usize,
    /// Maximum time that a task can run before it times out
    pub task_timeout: std::time::Duration,
    /// Turns on task claiming at the runner level, so that many runners can share the work.
    /// With claiming on, the executor claims a task before it runs it, and sends heartbeats while it runs.
    pub enable_claiming: bool,
    /// Heartbeat interval for claimed tasks (the executor uses it only with claiming on).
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
    /// * enable_claiming: true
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

/// A task that an executor has claimed
///
/// This structure holds the metadata of a task that an executor
/// instance has claimed. The task is ready to run.
#[derive(Debug)]
pub struct ClaimedTask {
    /// Unique ID of this task execution
    pub task_execution_id: UniversalUuid,
    /// ID of the workflow execution that this task belongs to
    pub workflow_execution_id: UniversalUuid,
    /// Name of the task
    pub task_name: String,
    /// Current attempt number of this task execution
    pub attempt: i32,
}

#[cfg(test)]
mod tests {
    use super::*;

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
