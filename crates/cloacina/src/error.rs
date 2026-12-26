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
    /// The JSON serialization or deserialization of the context data fails. The
    /// field holds the `serde_json` error.
    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// The context does not hold the key. The field holds the key.
    #[error("Key not found: {0}")]
    KeyNotFound(String),

    /// The value of a key does not have the type that the caller asks for. The field
    /// holds the key. It comes from `cloacina_workflow::ContextError::TypeMismatch`.
    #[error("Type mismatch for key {0}")]
    TypeMismatch(String),

    /// An insert names a key that the context already holds. The field holds the key.
    #[error("Key already exists: {0}")]
    KeyExists(String),

    /// A database operation of the context fails. The field holds the Diesel error.
    /// A database error of `cloacina_workflow` becomes a Diesel error of kind
    /// `Unknown` with the same text.
    #[error("Database error: {0}")]
    Database(#[from] diesel::result::Error),

    /// The connection pool cannot give a connection. The field holds the text of the
    /// pool error.
    #[error("Connection pool error: {0}")]
    ConnectionPool(String),

    /// The context has no valid execution scope. The field holds the message. It
    /// comes from `cloacina_workflow::ContextError::InvalidScope`.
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
    /// The registry already has a task with this namespace. `TaskRegistry::register`
    /// and `TaskRegistry::register_arc` return it.
    #[error("Task with id '{id}' already registered")]
    DuplicateTaskId {
        /// The task namespace as text.
        id: String,
    },

    /// The task id of the namespace is empty. `TaskRegistry::register` and
    /// `TaskRegistry::register_arc` return it.
    #[error("Invalid task id: {message}")]
    InvalidTaskId {
        /// The reason, as text.
        message: String,
    },

    /// The registration of a task fails. No code in the repository makes this
    /// variant.
    #[error("Task registration failed: {message}")]
    RegistrationFailed {
        /// The reason, as text.
        message: String,
    },
}

/// Errors that can occur during Workflow and dependency validation.
///
/// Validation errors show structural problems in the task graph
/// that prevent safe execution.
#[derive(Debug, Error)]
pub enum ValidationError {
    /// The task graph has a cycle. The workflow validation, the topological sort
    /// of the graph and the registry check of the dependencies return it.
    #[error("Circular dependency detected: {cycle:?}")]
    CyclicDependency {
        /// The task names of the cycle, in order.
        cycle: Vec<String>,
    },

    /// A task depends on a task that the workflow or the registry does not have.
    #[error("Missing dependency: task '{task}' depends on '{dependency}' which is not registered")]
    MissingDependency {
        /// The namespace of the task that has the dependency, as text.
        task: String,
        /// The namespace of the dependency that is not there, as text.
        dependency: String,
    },

    /// Two tasks have the same id. The field holds the id. No code in the
    /// repository makes this variant.
    #[error("Duplicate task ID: {0}")]
    DuplicateTaskId(String),

    /// The validation of a workflow finds no tasks.
    #[error("Workflow cannot be empty")]
    EmptyWorkflow,

    /// The dependency graph of the task registry has a cycle.
    #[error("Invalid dependency graph: {message}")]
    InvalidGraph {
        /// The reason, as text.
        message: String,
    },

    /// The execution planner does not find the workflow of an execution in the
    /// registry. The field holds the workflow name.
    #[error("Workflow not found in registry: {0}")]
    WorkflowNotFound(String),

    /// An operation rejects its input. Examples are an API key of role `agent`
    /// with no tenant, and a backfill range that does not serialize.
    #[error("Workflow execution failed: {message}")]
    ExecutionFailed {
        /// The reason, as text.
        message: String,
    },

    /// The scheduling of a task fails. No code in the repository makes this
    /// variant.
    #[error("Task scheduling failed: {task_id}")]
    TaskSchedulingFailed {
        /// The id of the task.
        task_id: String,
    },

    /// The execution planner cannot parse the trigger rule of a task. The field
    /// holds the parse error as text.
    #[error("Invalid trigger rule format: {0}")]
    InvalidTriggerRule(String),

    /// CLOACINA-T-1246: a trigger rule names a task that the workflow does not
    /// have, so the task that the rule gates would wait for ever.
    #[error(
        "Trigger rule of task '{task}' names task '{named}', which is not in the workflow; \
         name a task of the workflow by its short name or its full name"
    )]
    UnknownTriggerRuleTask {
        /// The name of the task that has the trigger rule.
        task: String,
        /// The task name that the rule gives.
        named: String,
    },

    /// CLOACINA-T-0602 — the caller gave `subscribe_workflow_to_reactor` a
    /// CEL expression that does not compile.
    #[error("Invalid predicate expression: {0}")]
    InvalidPredicate(String),

    /// The execution planner cannot parse a task name, or cannot get the
    /// dependencies of a task. The field holds the cause as text.
    #[error("Invalid task name format: {0}")]
    InvalidTaskName(String),

    /// The execution planner cannot load or merge the context of a task.
    #[error("Context value evaluation failed: {key}")]
    ContextEvaluationFailed {
        /// The context that fails, as text: `context_id:<id>` or
        /// `dependency_context:<error>`.
        key: String,
    },

    // Recovery-specific errors
    /// A recovery operation fails. No code in the repository makes this variant.
    #[error("Recovery operation failed: {message}")]
    RecoveryFailed {
        /// The reason, as text.
        message: String,
    },

    /// The recovery of a task stops after a number of attempts. No code in the
    /// repository makes this variant.
    #[error("Task recovery abandoned: {task_id} after {attempts} attempts")]
    TaskRecoveryAbandoned {
        /// The id of the task.
        task_id: String,
        /// The count of recovery attempts.
        attempts: i32,
    },

    /// The recovery of a workflow execution fails. No code in the repository
    /// makes this variant.
    #[error("Workflow recovery failed: {workflow_execution_id}")]
    WorkflowRecoveryFailed {
        /// The id of the workflow execution.
        workflow_execution_id: uuid::Uuid,
    },

    /// The code cannot connect to the database. No code in the repository makes
    /// this variant.
    #[error("Database connection error: {message}")]
    DatabaseConnection {
        /// The reason, as text.
        message: String,
    },

    /// A database query fails, or a stored value or an input of the query is not
    /// valid. Examples are a schema name that is not valid, and a stored JSON
    /// list that does not parse.
    #[error("Database query error: {message}")]
    DatabaseQuery {
        /// The reason, as text.
        message: String,
    },

    /// A Diesel operation fails. The field holds the Diesel error.
    #[error("Database error: {0}")]
    Database(#[from] diesel::result::Error),

    /// The connection pool cannot give a connection, or a pool task fails. The
    /// field holds the error as text.
    #[error("Connection pool error: {0}")]
    ConnectionPool(String),

    /// CLOACINA-T-0625 — a request asked a delivery-outbox row for a state
    /// transition that its current state does not permit. Examples: an ack
    /// of a pending row, or any transition of a terminal `acked` row.
    #[error("Invalid delivery-outbox state transition: {from} -> {to} (row {id})")]
    InvalidStateTransition {
        /// The id of the delivery-outbox row.
        id: i64,
        /// The state of the row now.
        from: String,
        /// The state that the request asks for.
        to: String,
    },

    /// A context operation fails. The field holds the [`ContextError`].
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
    /// A Diesel operation fails. The field holds the Diesel error. The retry
    /// policy treats it as transient.
    #[error("Database error: {0}")]
    Database(#[from] diesel::result::Error),

    /// The connection pool cannot give a connection. The field holds the text of
    /// the pool error. The retry policy treats it as transient.
    #[error("Connection pool error: {0}")]
    ConnectionPool(String),

    /// The registry has no task of this name. The field holds the task name. No
    /// code in the repository makes this variant.
    #[error("Task not found in registry: {0}")]
    TaskNotFound(String),

    /// The task code returns an error, or an agent reports a failure. The field
    /// holds the [`TaskError`].
    #[error("Task execution error: {0}")]
    TaskExecution(#[from] TaskError),

    /// A context operation fails. The field holds the [`ContextError`].
    #[error("Context error: {0}")]
    Context(#[from] ContextError),

    /// The task runs past its time limit. The limit is the timeout of the task,
    /// or the `task_timeout` of the executor config.
    #[error("Task execution timeout")]
    TaskTimeout,

    /// The executor loses the claim of the task while the task runs, and it
    /// stops the task.
    #[error("Task claim lost to another runner")]
    ClaimLost,

    /// The acquisition of a semaphore permit fails. The field holds the Tokio
    /// error.
    #[error("Semaphore acquisition error: {0}")]
    Semaphore(#[from] tokio::sync::AcquireError),

    /// The workflow execution of this id is not there. The field holds the id.
    /// No code in the repository makes this variant.
    #[error("Workflow execution not found: {0}")]
    WorkflowExecutionNotFound(Uuid),

    /// A JSON serialization or deserialization fails. The field holds the
    /// `serde_json` error.
    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// The context scope is not valid. The field holds the message. No code in
    /// the repository makes this variant.
    #[error("Invalid context scope: {0}")]
    InvalidScope(String),

    /// A validation fails. The field holds the [`ValidationError`].
    #[error("Validation error: {0}")]
    Validation(#[from] ValidationError),

    /// The code of `executor::context_builder` cannot load or parse the context
    /// of a dependency. The field holds the reason as text.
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
    /// The workflow already has a task with this namespace. The field holds the
    /// namespace as text.
    #[error("Duplicate task: {0}")]
    DuplicateTask(String),

    /// The workflow has no task with this namespace. The field holds the
    /// namespace as text.
    #[error("Task not found: {0}")]
    TaskNotFound(String),

    /// A dependency is not valid. The field holds the message. No code in the
    /// repository makes this variant.
    #[error("Invalid dependency: {0}")]
    InvalidDependency(String),

    /// The tasks have a cycle. The field holds the task names of the cycle. No
    /// code in the repository makes this variant.
    #[error("Cyclic dependency: {0:?}")]
    CyclicDependency(Vec<String>),

    /// A task is not reachable. The field holds the task name. No code in the
    /// repository makes this variant.
    #[error("Unreachable task: {0}")]
    UnreachableTask(String),

    /// A registry operation fails. The field holds the message. No code in the
    /// repository makes this variant.
    #[error("Registry error: {0}")]
    RegistryError(String),

    /// A task operation fails. The field holds the message. No code in the
    /// repository makes this variant.
    #[error("Task error: {0}")]
    TaskError(String),

    /// A validation fails. The field holds the message. No code in the
    /// repository makes this variant.
    #[error("Validation error: {0}")]
    ValidationError(String),
}

/// Errors that can occur in the creation of Workflow subgraphs.
///
/// Subgraph errors occur when code takes parts of a Workflow for
/// partial execution or analysis.
#[derive(Debug, Error)]
pub enum SubgraphError {
    /// The workflow has no task with this namespace. The field holds the
    /// namespace as text.
    #[error("Task not found: {0}")]
    TaskNotFound(String),

    /// The subgraph code does not support the operation. The field holds the
    /// message. No code in the repository makes this variant.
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
