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

//! # Cloacina: Embedded Workflow Framework for Rust
//!
//! Cloacina is a **library** for building resilient task workflows directly within your Rust applications.
//! Unlike standalone orchestration services (Airflow, Prefect), Cloacina embeds into your existing
//! applications to manage complex multi-step workflows with automatic retry, state persistence,
//! and dependency resolution.
//!
//! ## What Cloacina Is
//!
//! - **Embedded Framework**: Integrates directly into your Rust applications
//! - **Resilient Execution**: Automatic retries, failure recovery, and state persistence
//! - **Type-Safe Workflows**: Compile-time validation of task dependencies and data flow
//! - **Database-Backed**: Uses PostgreSQL or SQLite for reliable state management
//! - **Multi-Tenant Ready**: PostgreSQL schema-based isolation for complete tenant separation
//! - **Async-First**: Built on tokio for high-performance concurrent execution
//! - **Content-Versioned**: Automatic workflow versioning based on task code and structure
//!
//! ## What Cloacina Is Not
//!
//! - **Standalone Service**: Not a separate process you deploy and manage
//! - **Distributed Scheduler**: Doesn't coordinate tasks across multiple machines
//! - **Web Platform**: No built-in UI or REST API (though you can build one)
//! - **General-Purpose Cron**: Built-in cron triggers schedule *workflows* (see
//!   [`DefaultRunner::register_cron_workflow`](runner::DefaultRunner::register_cron_workflow)),
//!   not arbitrary system jobs
//! - **Message Queue**: Not designed for high-throughput message processing
//! - **State Machine**: Focuses on task execution rather than state transitions
//!
//! ## Perfect For
//!
//! - **Data Processing Applications**: ETL workflows within your data services
//! - **Background Job Processing**: Complex multi-step jobs in web applications
//! - **Batch Processing**: Resilient batch operations with dependency management
//! - **Integration Workflows**: Multi-step API integrations with error recovery
//! - **Report Generation**: Multi-step report creation with data dependencies
//! - **Data Migration**: Complex data transformation and loading operations
//!
//! ## Quick Start Tutorial
//!
//! ### Your First Task
//!
//! Define a task using the `#[task]` macro:
//!
//! ```rust,ignore
//! use cloacina::*;
//!
//! #[task(
//!     id = "process_data",
//!     dependencies = []
//! )]
//! async fn process_data(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
//!     // Your business logic here
//!     context.insert("processed", serde_json::json!(true))?;
//!     println!("Data processed successfully!");
//!     Ok(())
//! }
//! ```
//!
//! ### Building a Workflow
//!
//! Group related tasks into a workflow by applying the `#[workflow]` attribute
//! macro to a module. The workflow registers itself by name; you execute it
//! through a runner (next section):
//!
//! ```rust,ignore
//! use cloacina::*;
//!
//! #[workflow(
//!     name = "etl_pipeline",
//!     description = "Extract, Transform, Load workflow"
//! )]
//! pub mod etl_pipeline {
//!     use super::*;
//!
//!     #[task(id = "extract", dependencies = [])]
//!     pub async fn extract_data(ctx: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
//!         ctx.insert("raw_data", serde_json::json!({"users": [1, 2, 3]}))?;
//!         Ok(())
//!     }
//!
//!     #[task(id = "transform", dependencies = ["extract"])]
//!     pub async fn transform_data(ctx: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
//!         if let Some(data) = ctx.get("raw_data") {
//!             ctx.insert("transformed_data", serde_json::json!({"processed": data}))?;
//!         }
//!         Ok(())
//!     }
//!
//!     #[task(id = "load", dependencies = ["transform"])]
//!     pub async fn load_data(ctx: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
//!         println!("Loading data to warehouse...");
//!         Ok(())
//!     }
//! }
//! ```
//!
//! ### Execution with Database Persistence
//!
//! ```rust,ignore
//! use cloacina::executor::WorkflowExecutor;
//! use cloacina::runner::DefaultRunner;
//! use cloacina::Context;
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     // Initialize the runner with a database connection
//!     let runner = DefaultRunner::new("postgresql://user:pass@localhost/mydb").await?;
//!
//!     // Execute workflow with automatic state persistence
//!     let context = Context::new();
//!     let result = runner.execute("etl_pipeline", context).await?;
//!
//!     println!("Workflow completed: {:?}", result.status);
//!     runner.shutdown().await?;
//!     Ok(())
//! }
//! ```
//!
//! ## Multi-Tenant Support
//!
//! Cloacina provides complete tenant isolation with zero collision risk:
//!
//! ### PostgreSQL Schema-Based Multi-Tenancy
//!
//! ```rust,ignore
//! use cloacina::runner::DefaultRunner;
//!
//! // Each tenant gets their own PostgreSQL schema
//! let tenant_a = DefaultRunner::with_schema(
//!     "postgresql://user:pass@localhost/cloacina",
//!     "tenant_a"
//! ).await?;
//!
//! let tenant_b = DefaultRunner::with_schema(
//!     "postgresql://user:pass@localhost/cloacina",
//!     "tenant_b"
//! ).await?;
//!
//! // Or using the builder pattern
//! let runner = DefaultRunner::builder()
//!     .database_url("postgresql://user:pass@localhost/cloacina")
//!     .schema("my_tenant")
//!     .build()
//!     .await?;
//! ```
//!
//! ### SQLite File-Based Multi-Tenancy
//!
//! ```rust,ignore
//! // Each tenant gets their own database file
//! let tenant_a = DefaultRunner::new("sqlite://./tenant_a.db").await?;
//! let tenant_b = DefaultRunner::new("sqlite://./tenant_b.db").await?;
//! ```
//!
//! Benefits:
//! - **Zero collision risk** - Impossible for tenants to access each other's data
//! - **No query changes** - All existing DAL code works unchanged
//! - **Performance** - No overhead from filtering every query
//! - **Clean separation** - Each tenant can even have different schema versions
//!
//! ## Core Concepts
//!
//! ### Tasks
//!
//! Tasks are the fundamental units of work. Use the `#[task]` macro for the most convenient definition:
//!
//! ```rust,ignore
//! #[task(
//!     id = "my_task",
//!     dependencies = ["other_task_id"],
//!     retry_attempts = 3,
//!     retry_backoff = "exponential"
//! )]
//! async fn my_task(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
//!     // Task implementation
//!     Ok(())
//! }
//! ```
//!
//! Task attributes:
//! - `id`: Unique identifier for the task (defaults to the function name)
//! - `dependencies`: List of task IDs that must complete before this task runs
//! - `retry_attempts`, `retry_delay_ms`, `retry_max_delay_ms`, `retry_jitter`,
//!   `retry_backoff` (`"fixed"` | `"linear"` | `"exponential"`),
//!   `retry_condition`: Optional configuration for automatic retries
//! - `timeout_seconds`: Optional time limit of the task's own, in seconds; it
//!   replaces the executor's limit for this task
//! - `pool`, `cpu`, `memory`: Optional agent pool and CPU and memory requests
//!   (Kubernetes quantities, e.g. `"500m"`, `"32Gi"`) for an execution-agent
//!   fleet; the fleet places the task by them and does not limit it
//! - `inline`: Optional mark for a task that runs inside the agent process
//! - `trigger_rules`: Optional conditions for task execution
//!
//! ### Context
//!
//! The Context is a type-safe container for sharing data between tasks:
//!
//! ```rust,ignore
//! // Insert data
//! context.insert("user_id", serde_json::json!(12345))?;
//! context.insert("config", serde_json::json!({"env": "prod"}))?;
//!
//! // Read data in later tasks
//! if let Some(user_id) = context.get("user_id") {
//!     println!("Processing for user: {}", user_id);
//! }
//! ```
//!
//! Context features:
//! - Type-safe serialization with serde_json
//! - Atomic updates for data consistency
//! - Automatic persistence to database
//! - Thread-safe access patterns
//!
//! ### Dependency Management
//!
//! Cloacina automatically resolves task dependencies and executes them in the correct order:
//!
//! ```rust,ignore
//! #[task(id = "a", dependencies = [])]
//! async fn task_a(_: &mut Context<serde_json::Value>) -> Result<(), TaskError> { Ok(()) }
//!
//! #[task(id = "b", dependencies = ["a"])]  // Runs after A
//! async fn task_b(_: &mut Context<serde_json::Value>) -> Result<(), TaskError> { Ok(()) }
//!
//! #[task(id = "c", dependencies = ["a", "b"])]  // Runs after A and B
//! async fn task_c(_: &mut Context<serde_json::Value>) -> Result<(), TaskError> { Ok(()) }
//!
//! // Execution order: A → B → C
//! ```
//!
//! Dependency features:
//! - Automatic cycle detection
//! - Parallel execution of independent tasks
//! - Runtime validation of dependency chains
//! - Visual dependency graph generation
//!
//! ## Architecture Overview
//!
//! ```mermaid
//! graph TB
//!     subgraph "Your Application"
//!         A[Task Definitions]
//!         B[Workflow Builder]
//!         C[Workflow Execution]
//!     end
//!
//!     subgraph "Cloacina Core"
//!         D[Task Registry]
//!         E[Context Management]
//!         F[Dependency Resolution]
//!         G[Scheduler Engine]
//!     end
//!
//!     subgraph "Persistence Layer"
//!         H[Data Access Layer]
//!         I[Database Models]
//!         J[PostgreSQL Database]
//!     end
//!
//!     A --> D
//!     B --> F
//!     C --> G
//!     D --> H
//!     E --> H
//!     F --> H
//!     G --> H
//!     H --> I
//!     I --> J
//! ```
//!
//! ## Task Execution Lifecycle
//!
//! ```mermaid
//! sequenceDiagram
//!     participant App as Your App
//!     participant W as Workflow
//!     participant S as Scheduler
//!     participant T as Task
//!     participant DB as Database
//!
//!     App->>W: Build workflow
//!     W->>W: Validate dependencies
//!     App->>S: Execute workflow
//!     S->>DB: Load/create execution state
//!     S->>S: Plan execution order
//!     loop For each task level
//!         S->>T: Execute task(s)
//!         T->>T: Process data
//!         T->>DB: Persist context updates
//!         T->>S: Signal completion
//!     end
//!     S->>App: Return results
//! ```
//!
//! ## Error Handling and Retries
//!
//! Configure retry policies for resilient execution:
//!
//! ```rust,ignore
//! use std::time::Duration;
//!
//! #[task(
//!     id = "network_task",
//!     dependencies = [],
//!     retry_policy = RetryPolicy::builder()
//!         .max_attempts(3)
//!         .initial_delay(Duration::from_secs(1))
//!         .backoff_strategy(BackoffStrategy::Exponential { base: 2.0, multiplier: 1.0 })
//!         .retry_condition(RetryCondition::TransientOnly)
//!         .build()
//! )]
//! async fn network_task(ctx: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
//!     // Network operation that might fail and will be retried
//!     Ok(())
//! }
//! ```
//!
//! Retry features:
//! - Configurable backoff strategies
//! - Conditional retry based on error type
//! - Maximum attempt limits
//! - Custom retry conditions
//! - Exponential and linear backoff
//!
//! ## Conditional Execution
//!
//! Use trigger rules for conditional task execution:
//!
//! ```rust,ignore
//! #[task(
//!     id = "conditional_task",
//!     dependencies = ["validation_task"],
//!     trigger_rules = serde_json::json!({
//!         "type": "Conditional",
//!         "condition": {
//!             "field": "validation_passed",
//!             "operator": "Equals",
//!             "value": true
//!         }
//!     })
//! )]
//! async fn conditional_task(ctx: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
//!     // Only runs if validation_passed == true in context
//!     Ok(())
//! }
//! ```
//!
//! Trigger rule features:
//! - Field-based conditions
//! - Multiple operators (Equals, NotEquals, GreaterThan, etc.)
//! - Complex boolean expressions
//! - Context-aware evaluation
//!
//! ## Database Setup
//!
//! Cloacina requires PostgreSQL for state persistence:
//!
//! ```bash
//! # Create database
//! createdb myapp_pipelines
//!
//! # Set connection string
//! export DATABASE_URL="postgresql://user:password@localhost/myapp_pipelines"
//! ```
//!
//! Database features:
//! - Automatic schema migrations
//! - Transaction support
//! - Connection pooling
//! - Execution history tracking
//! - State persistence
//!
//! ## Feature Overview
//!
//! - **Type Safety**: Leverages Rust's type system for compile-time guarantees
//! - **Content-Based Versioning**: Automatic workflow versioning based on task code and structure
//! - **Async/Await**: Built on tokio for high-performance async execution
//! - **Database Integration**: PostgreSQL support with Diesel ORM
//! - **Dependency Resolution**: Automatic topological sorting and cycle detection
//! - **Error Recovery**: Comprehensive error types and checkpoint support
//! - **Macro Support**: Convenient procedural macros for task definition with code fingerprinting
//! - **Logging**: Structured logging with configurable levels
//! - **Metrics**: Built-in performance monitoring
//! - **Testing**: Comprehensive test utilities and mocks
//!
//! ## Documentation Navigation
//!
//! ### Learn Cloacina (Tutorials)
//! - [Your First Workflow](mod@crate::task) - Start here for macro-based task creation
//! - [Multi-Task Workflows](mod@crate::workflow) - Building complex dependency chains
//! - [Working with Data](crate::context) - Context management and serialization
//! - [Error Handling](crate::retry) - Retry policies and failure recovery
//!
//! ### Solve Problems (How-To Guides)
//! - [Task Patterns](mod@crate::task) - Common task implementation patterns
//! - [Testing Strategies] - Unit and integration testing approaches
//! - [Database Operations](crate::dal) - Working with execution history
//! - [Error Recovery](crate::error) - Handling partial failures and recovery
//!
//! ### API Reference
//! - [`Task`] - Core task trait and macro
//! - [`Workflow`] - Workflow construction and management
//! - [`Context`] - Data container for inter-task communication
//! - [`TaskScheduler`] - Execution engine and scheduling
//! - [Error Types](crate::error) - Complete error hierarchy
//!
//! ### Understand the Design (Explanations)
//! - [Architecture Decisions](crate) - Why Cloacina works the way it does
//! - [Execution Model](crate::executor) - How tasks are scheduled and run
//! - [Versioning Strategy](mod@crate::workflow) - Content-based workflow versioning
//! - [Recovery Mechanisms](crate::execution_planner) - Checkpoint and restart concepts
//!
//! ## Modules
//!
//! - [`context`]: Context management for sharing data between tasks
//! - [`task`](mod@task): Core task trait and registry functionality
//! - [`workflow`](mod@workflow): Workflow construction and dependency management
//! - [`registry`]: Dynamic workflow package loading and storage
//! - [`database`]: Database connection and persistence
//! - [`error`]: Comprehensive error types
//! - [`models`]: Database models and schemas
//! - [`dal`]: Data access layer
//! - [`execution_planner`]: Task scheduler for persistent workflow execution
//! - [`executor`]: Unified execution engine
//! - [`logging`]: Structured logging setup
//! - [`retry`]: Retry policies and backoff strategies

// Re-export cloacina_workflow crate for macro-generated code compatibility
// This makes cloacina_workflow available to any crate that depends on cloacina
pub extern crate cloacina_workflow;

// Re-export cloacina_computation_graph for packaged CG plugins that use `cloacina::computation_graph::*` paths
pub use cloacina_computation_graph;

// Re-export cloacina_workflow_plugin so macros emitted into library-mode user
// crates (which only depend on `cloacina`, not on `cloacina-workflow-plugin`
// directly) can resolve inventory entry types and the `inventory` submit! /
// iter! surface via `::cloacina::cloacina_workflow_plugin::*`. Packaged
// cdylibs still address the crate directly as `::cloacina_workflow_plugin::*`
// because they don't have `cloacina` in their dep graph (slim cdylib design).
// The `#[workflow]` / `#[reactor]` / `#[trigger]` / `#[computation_graph]`
// macros emit cfg-gated branches that pick whichever path resolves.
pub extern crate cloacina_workflow_plugin;

/// Prelude module for convenient imports.
///
/// The prelude provides convenient access to the most commonly used types
/// in Cloacina. Import everything with:
///
/// ```rust
/// use cloacina::prelude::*;
/// ```
///
/// This gives you access to:
/// - Core types: [`Context`], [`Task`], [`Workflow`], [`WorkflowBuilder`]
/// - Error types: [`TaskError`], [`WorkflowError`], [`ExecutorError`]
/// - Retry configuration: [`RetryPolicy`], [`BackoffStrategy`]
/// - Task state and scheduling: [`TaskState`], [`TriggerRule`]
/// - Execution: [`DefaultRunner`], [`WorkflowExecutor`]
/// - Macros: `#[task]` and `#[workflow]` (when "macros" feature is enabled)
pub mod prelude {
    // Core types
    pub use crate::context::Context;
    pub use crate::task::{Task, TaskRegistry, TaskState};
    pub use crate::workflow::{DependencyGraph, Workflow, WorkflowBuilder, WorkflowMetadata};

    // Trigger types
    pub use crate::trigger::{Trigger, TriggerConfig, TriggerError, TriggerResult};

    // Error types
    pub use crate::error::{ExecutorError, TaskError, WorkflowError};

    // Retry configuration
    pub use crate::retry::{BackoffStrategy, RetryCondition, RetryPolicy, RetryPolicyBuilder};

    // Task scheduling
    pub use crate::execution_planner::{
        TaskScheduler, TriggerCondition, TriggerRule, ValueOperator,
    };

    // Execution
    pub use crate::executor::{
        WorkflowExecution, WorkflowExecutionError, WorkflowExecutionResult, WorkflowExecutor,
        WorkflowStatus,
    };
    pub use crate::runner::{DefaultRunner, DefaultRunnerBuilder, DefaultRunnerConfig};

    // Universal types for database interop
    pub use crate::database::{UniversalBool, UniversalTimestamp, UniversalUuid};

    // Re-export macros when feature is enabled
    #[cfg(feature = "macros")]
    pub use cloacina_macros::{task, workflow};
}

// #[cfg(feature = "auth")]
// pub mod auth;
pub mod computation_graph;
pub mod context;
pub mod cron_evaluator;
pub mod cron_recovery;
/// Cron and event-trigger schedule management.
/// For task readiness and workflow execution planning, see [`execution_planner`].
pub mod cron_trigger_scheduler;
pub mod crypto;
pub mod dal;
pub mod database;
pub mod delivery;
pub mod dispatcher;
pub mod error;
/// Task readiness evaluation, workflow processing, and stale claim sweeping.
/// For cron and trigger scheduling, see [`cron_trigger_scheduler`].
pub mod execution_planner;
pub mod executor;
#[cfg(feature = "flag-reference")]
pub mod flag_reference;
pub mod fleet;
pub mod graph;
pub mod input_interface;
pub mod inventory_entries;
pub mod logging;
pub mod metric_labels;
pub mod models;
pub mod packaging;
pub mod python_runtime;
pub mod registry;
pub mod retry;
pub mod run_alerts;
pub mod runner;
pub mod runtime;
pub mod workflow_instance;

// Re-export the `inventory` crate so macros can emit `cloacina::inventory::submit!`
// without requiring users to add `inventory` as a direct dependency.
pub use inventory;
// Re-export `serde_json` for the same reason (CLOACI-T-0805): the accumulator
// macros route JSON handling through `cloacina::serde_json` so umbrella users
// don't need a direct serde_json dep.
pub use serde_json;
// Re-export `tracing` for the same reason (CLOACINA-T-1228): a stream
// accumulator with state logs through `cloacina::tracing` when its saved
// state cannot be loaded.
#[doc(hidden)]
pub use tracing;
pub mod security;
pub mod task;
pub mod task_logs;
pub mod tenant_scope;
pub mod trigger;
pub mod var;
pub mod workflow;

pub use logging::init_logging;
pub use var::{var, var_or};

#[cfg(test)]
pub use logging::init_test_logging;

#[cfg(test)]
pub fn setup_test() {
    init_test_logging();
}

pub use database::connection::Database;

// Re-export key types for convenience
pub use cloacina_computation_graph::{
    Graph, ReactionMode as ComputationReactionMode, Reactor, ReactorConstructor,
    ReactorConstructorRef, ReactorRegistration,
};
pub use computation_graph::ComputationGraphRegistration;
pub use computation_graph::{TriggerlessGraph, TriggerlessGraphFn, TriggerlessGraphRegistration};
pub use context::Context;
// CLOACINA-T-1174: the context key of the attempt number.
pub use cloacina_workflow::TASK_ATTEMPT_KEY;
// CLOACI-T-0858: the secret resolution side channel (D-1). The trait + error
// types live in cloacina-workflow (authoring surface); re-export for consumers.
pub use cloacina_workflow::{SecretAccessError, SecretResolver, SecretResolverError};
pub use cron_evaluator::{CronError, CronEvaluator};
pub use cron_recovery::{CronRecoveryConfig, CronRecoveryService};
pub use cron_trigger_scheduler::{Scheduler, SchedulerConfig};
#[cfg(feature = "postgres")]
pub use database::{AdminError, DatabaseAdmin, TenantConfig, TenantCredentials};
pub use database::{UniversalBool, UniversalTimestamp, UniversalUuid};
pub use dispatcher::{
    DefaultDispatcher, DispatchError, Dispatcher, ExecutionResult, ExecutionStatus,
    ExecutorMetrics, TaskExecutor, TaskReadyEvent,
};
pub use error::{
    CheckpointError, ContextError, ExecutorError, RegistrationError, SubgraphError, TaskError,
    ValidationError, WorkflowError,
};
pub use execution_planner::{TaskScheduler, TriggerCondition, TriggerRule, ValueOperator};
pub use executor::{
    ExecutorConfig, TaskHandle, TaskResult, ThreadTaskExecutor, WorkflowExecution,
    WorkflowExecutionError, WorkflowExecutionResult, WorkflowExecutor, WorkflowStatus,
    return_task_handle, take_task_handle, with_task_handle,
};
pub use graph::{
    DependencyEdge, GraphEdge, GraphMetadata, GraphNode, TaskNode, WorkflowGraph, WorkflowGraphData,
};
pub use inventory_entries::{
    ComputationGraphEntry, ReactorEntry, StreamBackendEntry, StreamBackendFactoryFn, TaskEntry,
    TriggerEntry, TriggerlessGraphEntry, WorkflowEntry,
};
pub use retry::{BackoffStrategy, RetryCondition, RetryPolicy, RetryPolicyBuilder};
pub use runner::DefaultRunnerBuilder;
pub use runner::{DefaultRunner, DefaultRunnerConfig};
pub use runtime::{LoadedTaskVersion, Runtime};
pub use task::namespace::parse_namespace;
pub use task::{Task, TaskNamespace, TaskRegistry, TaskState};
pub use tenant_scope::{TenantKey, TenantOwner, TenantResolveMiss, TenantScope};
pub use trigger::{Trigger, TriggerConfig, TriggerError, TriggerResult};
pub use workflow::{DependencyGraph, Workflow, WorkflowBuilder, WorkflowMetadata};

// Re-export the macros from cloacina-macros
#[cfg(feature = "macros")]
pub use cloacina_macros::{
    batch_accumulator, computation_graph, passthrough_accumulator, polling_accumulator, reactor,
    state_accumulator, stream_accumulator, task, trigger, workflow,
};

// The `#[pymodule] fn cloaca` entry point moved to the `cloacina-python`
// crate in CLOACI-T-0529. Maturin now points at that crate directly.
