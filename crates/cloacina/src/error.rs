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

//! # Error Types
//!
//! This module defines the error types for all components of the Cloacina framework.
//! The error types have a hierarchical structure. It gives detailed context to debug
//! and handle errors.
//!
//! ## Error Categories
//!
//! - [`ContextError`]: Errors related to context operations (insert, update, serialization)
//! - [`TaskError`]: Errors that occur during task execution
//! - [`WorkflowError`]: Errors in workflow construction and validation
//! - [`ValidationError`]: Graph validation and dependency resolution errors
//! - [`CheckpointError`]: Errors in task checkpointing
//! - [`RegistrationError`]: Task registration and ID validation errors
//! - [`SubgraphError`]: Errors in the creation of Workflow subgraphs
//! - [`ExecutorError`]: Errors during task execution and workflow management
//!
//! ## Error Handling Patterns
//!
//! ```rust,ignore
//! use cloacina::*;
//!
//! # let mut context = Context::<i32>::new();
//! # let value = 42;
//! match context.insert("key", value) {
//!     Ok(()) => println!("Success"),
//!     Err(ContextError::KeyExists(key)) => {
//!         println!("Key '{}' already exists", key);
//!     }
//!     Err(ContextError::Serialization(e)) => {
//!         eprintln!("Failed to serialize: {}", e);
//!     }
//!     Err(e) => eprintln!("Other error: {}", e),
//! }
//! ```
//!
//! ## Error Type Details
//!
//! ### ContextError
//! Handles errors related to the execution context, including:
//! - Serialization failures
//! - Key management issues (not found, exists, type mismatch)
//! - Database and connection pool errors
//! - Invalid execution scope errors
//!
//! ### TaskError
//! Covers task execution failures, including:
//! - Execution failures with detailed context
//! - Dependency satisfaction issues
//! - Timeout conditions
//! - Context-related errors
//! - Validation and readiness check failures
//! - Trigger rule evaluation issues
//!
//! ### ValidationError
//! Encompasses workflow and graph validation issues:
//! - Circular dependencies
//! - Missing dependencies
//! - Duplicate task IDs
//! - Empty workflow conditions
//! - Invalid graph structures
//! - Database and connection issues
//! - Recovery-specific errors
//!
//! ### ExecutorError
//! Manages errors during task execution and workflow management:
//! - Database and connection pool issues
//! - Task registry problems
//! - Execution timeouts
//! - Semaphore acquisition failures
//! - Workflow execution issues
//! - Serialization errors
//! - Scope and validation errors
//!
//! ### CheckpointError
//! Handles task state persistence issues:
//! - Save and load failures
//! - Serialization errors
//! - Storage and validation problems
//!
//! ### RegistrationError
//! Manages task registration issues:
//! - Duplicate task IDs
//! - Invalid task IDs
//! - Registration failures
//!
//! ### WorkflowError
//! Covers workflow construction problems:
//! - Duplicate tasks
//! - Missing tasks
//! - Invalid dependencies
//! - Cyclic dependencies
//! - Unreachable tasks
//!
//! ### SubgraphError
//! Handles subgraph creation issues:
//! - Missing tasks
//! - Unsupported operations
//!
//! All error types implement the standard `Error` trait. They give detailed
//! error messages for debug and log output. Each error variant has the related
//! context, to help with troubleshooting and recovery.

use thiserror::Error;
use uuid::Uuid;

// Re-export TaskError and CheckpointError from cloacina_workflow
// This ensures type compatibility with macro-generated code
pub use cloacina_workflow::{CheckpointError, TaskError};

/// Errors that can occur during context operations.
///
/// Context errors cover data changes, serialization and key management
/// in the execution context.
#[derive(Debug, Error)]
pub enum ContextError {
    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("Key not found: {0}")]
    KeyNotFound(String),

    #[error("Type mismatch for key {0}")]
    TypeMismatch(String),

    #[error("Key already exists: {0}")]
    KeyExists(String),

    #[error("Database error: {0}")]
    Database(#[from] diesel::result::Error),

    #[error("Connection pool error: {0}")]
    ConnectionPool(String),

    #[error("Invalid execution scope: {0}")]
    InvalidScope(String),
}

impl From<cloacina_workflow::ContextError> for ContextError {
    fn from(err: cloacina_workflow::ContextError) -> Self {
        match err {
            cloacina_workflow::ContextError::Serialization(e) => ContextError::Serialization(e),
            cloacina_workflow::ContextError::KeyNotFound(k) => ContextError::KeyNotFound(k),
            cloacina_workflow::ContextError::TypeMismatch(k) => ContextError::TypeMismatch(k),
            cloacina_workflow::ContextError::KeyExists(k) => ContextError::KeyExists(k),
            // CLOACINA-T-1241: a database error stays a database error. The
            // workflow crate has only the text; a diesel error of kind
            // `Unknown` carries it, and its display is the text.
            cloacina_workflow::ContextError::Database(msg) => {
                ContextError::Database(diesel::result::Error::DatabaseError(
                    diesel::result::DatabaseErrorKind::Unknown,
                    Box::new(msg),
                ))
            }
            cloacina_workflow::ContextError::ConnectionPool(msg) => {
                ContextError::ConnectionPool(msg)
            }
            cloacina_workflow::ContextError::InvalidScope(msg) => ContextError::InvalidScope(msg),
        }
    }
}

impl From<ContextError> for cloacina_workflow::ContextError {
    /// Each variant to its own variant (CLOACINA-T-1241).
    fn from(error: ContextError) -> Self {
        match error {
            ContextError::Serialization(e) => cloacina_workflow::ContextError::Serialization(e),
            ContextError::KeyNotFound(k) => cloacina_workflow::ContextError::KeyNotFound(k),
            ContextError::TypeMismatch(k) => cloacina_workflow::ContextError::TypeMismatch(k),
            ContextError::KeyExists(k) => cloacina_workflow::ContextError::KeyExists(k),
            ContextError::Database(e) => cloacina_workflow::ContextError::Database(e.to_string()),
            ContextError::ConnectionPool(msg) => {
                cloacina_workflow::ContextError::ConnectionPool(msg)
            }
            ContextError::InvalidScope(msg) => cloacina_workflow::ContextError::InvalidScope(msg),
        }
    }
}

impl ContextError {
    /// The [`TaskError`] of this error in task `task_id` (CLOACINA-T-1241).
    /// The caller names the task; there is no conversion with no task id.
    pub fn into_task_error(self, task_id: impl Into<String>) -> TaskError {
        TaskError::ContextError {
            task_id: task_id.into(),
            error: self.into(),
        }
    }
}

/// Errors that can occur during task registration.
///
/// A registration error stops the addition of a task to a registry,
/// because of a validation failure or a conflict.
#[derive(Debug, Error)]
pub enum RegistrationError {
    #[error("Task with id '{id}' already registered")]
    DuplicateTaskId { id: String },

    #[error("Invalid task id: {message}")]
    InvalidTaskId { message: String },

    #[error("Task registration failed: {message}")]
    RegistrationFailed { message: String },
}

/// Errors that can occur during Workflow and dependency validation.
///
/// Validation errors show structural problems in the task graph
/// that prevent safe execution.
#[derive(Debug, Error)]
pub enum ValidationError {
    #[error("Circular dependency detected: {cycle:?}")]
    CyclicDependency { cycle: Vec<String> },

    #[error("Missing dependency: task '{task}' depends on '{dependency}' which is not registered")]
    MissingDependency { task: String, dependency: String },

    #[error("Duplicate task ID: {0}")]
    DuplicateTaskId(String),

    #[error("Workflow cannot be empty")]
    EmptyWorkflow,

    #[error("Invalid dependency graph: {message}")]
    InvalidGraph { message: String },

    #[error("Workflow not found in registry: {0}")]
    WorkflowNotFound(String),

    #[error("Workflow execution failed: {message}")]
    ExecutionFailed { message: String },

    #[error("Task scheduling failed: {task_id}")]
    TaskSchedulingFailed { task_id: String },

    #[error("Invalid trigger rule format: {0}")]
    InvalidTriggerRule(String),

    /// CLOACINA-T-1246: a trigger rule names a task that the workflow does not
    /// have, so the task that the rule gates would wait for ever.
    #[error(
        "Trigger rule of task '{task}' names task '{named}', which is not in the workflow; \
         name a task of the workflow by its short name or its full name"
    )]
    UnknownTriggerRuleTask { task: String, named: String },

    /// CLOACINA-T-0602 — the caller gave `subscribe_workflow_to_reactor` a
    /// CEL expression that does not compile.
    #[error("Invalid predicate expression: {0}")]
    InvalidPredicate(String),

    #[error("Invalid task name format: {0}")]
    InvalidTaskName(String),

    #[error("Context value evaluation failed: {key}")]
    ContextEvaluationFailed { key: String },

    // Recovery-specific errors
    #[error("Recovery operation failed: {message}")]
    RecoveryFailed { message: String },

    #[error("Task recovery abandoned: {task_id} after {attempts} attempts")]
    TaskRecoveryAbandoned { task_id: String, attempts: i32 },

    #[error("Workflow recovery failed: {workflow_execution_id}")]
    WorkflowRecoveryFailed { workflow_execution_id: uuid::Uuid },

    #[error("Database connection error: {message}")]
    DatabaseConnection { message: String },

    #[error("Database query error: {message}")]
    DatabaseQuery { message: String },

    #[error("Database error: {0}")]
    Database(#[from] diesel::result::Error),

    #[error("Connection pool error: {0}")]
    ConnectionPool(String),

    /// CLOACINA-T-0625 — a request asked a delivery-outbox row for a state
    /// transition that its current state does not permit. Examples: an ack
    /// of a pending row, or any transition of a terminal `acked` row.
    #[error("Invalid delivery-outbox state transition: {from} -> {to} (row {id})")]
    InvalidStateTransition { id: i64, from: String, to: String },

    #[error("Context error: {0}")]
    Context(#[from] ContextError),
}

impl From<deadpool::managed::PoolError<deadpool_diesel::Error>> for ValidationError {
    fn from(err: deadpool::managed::PoolError<deadpool_diesel::Error>) -> Self {
        ValidationError::ConnectionPool(err.to_string())
    }
}

impl From<deadpool::managed::PoolError<deadpool_diesel::Error>> for ContextError {
    fn from(err: deadpool::managed::PoolError<deadpool_diesel::Error>) -> Self {
        ContextError::ConnectionPool(err.to_string())
    }
}

/// Errors that can occur during task execution.
#[derive(Debug, Error)]
pub enum ExecutorError {
    #[error("Database error: {0}")]
    Database(#[from] diesel::result::Error),

    #[error("Connection pool error: {0}")]
    ConnectionPool(String),

    #[error("Task not found in registry: {0}")]
    TaskNotFound(String),

    #[error("Task execution error: {0}")]
    TaskExecution(#[from] TaskError),

    #[error("Context error: {0}")]
    Context(#[from] ContextError),

    #[error("Task execution timeout")]
    TaskTimeout,

    #[error("Task claim lost to another runner")]
    ClaimLost,

    #[error("Semaphore acquisition error: {0}")]
    Semaphore(#[from] tokio::sync::AcquireError),

    #[error("Workflow execution not found: {0}")]
    WorkflowExecutionNotFound(Uuid),

    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("Invalid context scope: {0}")]
    InvalidScope(String),

    #[error("Validation error: {0}")]
    Validation(#[from] ValidationError),

    #[error("Context load failed: {0}")]
    ContextLoadFailed(String),

    /// A task context is over the hard size limit (CLOACINA-T-1047). The
    /// task fails with no retry, whatever its retry policy says: the next
    /// attempt would build the same context.
    #[error(
        "Context too large: the {kind} context of task '{task}' is {size_bytes} bytes, \
         over the limit of {limit_bytes} bytes. Largest keys: {largest_keys}. \
         Write large data to storage in the task and pass a reference in the context."
    )]
    ContextTooLarge {
        /// `result` (the context that the task returned) or `input` (the
        /// context that the executor built for the task from its dependencies).
        kind: &'static str,
        /// The full name of the task.
        task: String,
        /// The serialized size of the context.
        size_bytes: u64,
        /// The hard limit it is over.
        limit_bytes: u64,
        /// The largest top-level keys with their sizes, largest first.
        largest_keys: String,
    },
}

impl From<deadpool::managed::PoolError<deadpool_diesel::Error>> for ExecutorError {
    fn from(err: deadpool::managed::PoolError<deadpool_diesel::Error>) -> Self {
        ExecutorError::ConnectionPool(err.to_string())
    }
}

/// Errors that can occur during workflow construction and management.
///
/// Workflow errors occur when code builds or changes workflows.
#[derive(Debug, Error)]
pub enum WorkflowError {
    #[error("Duplicate task: {0}")]
    DuplicateTask(String),

    #[error("Task not found: {0}")]
    TaskNotFound(String),

    #[error("Invalid dependency: {0}")]
    InvalidDependency(String),

    #[error("Cyclic dependency: {0:?}")]
    CyclicDependency(Vec<String>),

    #[error("Unreachable task: {0}")]
    UnreachableTask(String),

    #[error("Registry error: {0}")]
    RegistryError(String),

    #[error("Task error: {0}")]
    TaskError(String),

    #[error("Validation error: {0}")]
    ValidationError(String),
}

/// Errors that can occur in the creation of Workflow subgraphs.
///
/// Subgraph errors occur when code takes parts of a Workflow for
/// partial execution or analysis.
#[derive(Debug, Error)]
pub enum SubgraphError {
    #[error("Task not found: {0}")]
    TaskNotFound(String),

    #[error("Unsupported operation: {0}")]
    UnsupportedOperation(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina_workflow::ContextError as WfError;

    fn json_error() -> serde_json::Error {
        serde_json::from_str::<serde_json::Value>("{").unwrap_err()
    }

    /// CLOACINA-T-1241: each variant of the workflow crate to its own variant.
    #[test]
    fn each_workflow_variant_maps_to_its_own_variant() {
        assert!(matches!(
            ContextError::from(WfError::Serialization(json_error())),
            ContextError::Serialization(_)
        ));
        assert!(matches!(
            ContextError::from(WfError::KeyNotFound("k".into())),
            ContextError::KeyNotFound(k) if k == "k"
        ));
        assert!(matches!(
            ContextError::from(WfError::TypeMismatch("k".into())),
            ContextError::TypeMismatch(k) if k == "k"
        ));
        assert!(matches!(
            ContextError::from(WfError::KeyExists("k".into())),
            ContextError::KeyExists(k) if k == "k"
        ));
        let db = ContextError::from(WfError::Database("gone".into()));
        assert!(matches!(db, ContextError::Database(_)), "{db:?}");
        assert_eq!(db.to_string(), "Database error: gone");
        assert!(matches!(
            ContextError::from(WfError::ConnectionPool("busy".into())),
            ContextError::ConnectionPool(m) if m == "busy"
        ));
        assert!(matches!(
            ContextError::from(WfError::InvalidScope("no execution".into())),
            ContextError::InvalidScope(m) if m == "no execution"
        ));
    }

    /// CLOACINA-T-1241: each variant to its own variant of the workflow crate.
    #[test]
    fn each_variant_maps_to_its_own_workflow_variant() {
        assert!(matches!(
            WfError::from(ContextError::Serialization(json_error())),
            WfError::Serialization(_)
        ));
        assert!(matches!(
            WfError::from(ContextError::KeyNotFound("k".into())),
            WfError::KeyNotFound(k) if k == "k"
        ));
        assert!(matches!(
            WfError::from(ContextError::TypeMismatch("k".into())),
            WfError::TypeMismatch(k) if k == "k"
        ));
        assert!(matches!(
            WfError::from(ContextError::KeyExists("k".into())),
            WfError::KeyExists(k) if k == "k"
        ));
        assert!(matches!(
            WfError::from(ContextError::Database(diesel::result::Error::NotFound)),
            WfError::Database(m) if m == diesel::result::Error::NotFound.to_string()
        ));
        assert!(matches!(
            WfError::from(ContextError::ConnectionPool("busy".into())),
            WfError::ConnectionPool(m) if m == "busy"
        ));
        assert!(matches!(
            WfError::from(ContextError::InvalidScope("no execution".into())),
            WfError::InvalidScope(m) if m == "no execution"
        ));
    }

    /// CLOACINA-T-1241: a database error goes there and back with its text.
    #[test]
    fn a_database_error_keeps_its_text_both_ways() {
        let there = ContextError::from(WfError::Database("gone".into()));
        assert!(matches!(WfError::from(there), WfError::Database(m) if m == "gone"));
    }

    /// CLOACINA-T-1241: a task error has the task id of the caller and the
    /// kind of the context error.
    #[test]
    fn a_task_error_has_the_task_id_of_the_caller() {
        let err = ContextError::InvalidScope("no execution".into()).into_task_error("load_data");
        let TaskError::ContextError { task_id, error } = err else {
            panic!("not a context error: {err:?}");
        };
        assert_eq!(task_id, "load_data");
        assert!(matches!(error, WfError::InvalidScope(m) if m == "no execution"));
    }
}
