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

//! # Cloacina
//!
//! Cloacina is a workflow orchestration engine for Rust and Python. It runs
//! durable workflows of tasks, with retries and recovery, and in-process
//! computation graphs that react to events. Its one hard dependency is a
//! database, PostgreSQL or SQLite; it needs no broker, no queue and no
//! coordinator.
//!
//! This crate is the engine. You use it two ways:
//!
//! - **Embedded.** Add `cloacina` to your application and run workflows in
//!   its process, against a database you already run. Embedding is a full
//!   way to run Cloacina in production, not a reduced mode.
//! - **As a service.** `cloacina-server` uses this crate. It serves
//!   many tenants with an HTTP and WebSocket API and a web UI. You ship
//!   workflows to it as `.cloacina` packages: `cloacina-compiler` builds
//!   them, and a fleet of `cloacina-agent` processes runs their tasks.
//!   `cloacinactl` is the command line for both, and runs packages on one
//!   machine with `cloacinactl daemon`.
//!
//! The Python package `cloaca` (crate `cloacina-python`) is the same engine
//! with a Python surface.
//!
//! The guides, tutorials and reference are on the
//! [docs site](https://colliery-io.github.io/cloacina/). Start with
//! [What is Cloacina?](https://colliery-io.github.io/cloacina/explanation/what-is-cloacina/)
//! and the [Glossary](https://colliery-io.github.io/cloacina/reference/glossary/).
//!
//! ## The primitives
//!
//! - **Workflow**: a DAG of tasks, where the task is the unit of scheduling
//!   and execution. Each task boundary is a database write, so a run (an
//!   *execution*) survives a restart. Tasks share data through a
//!   [`Context`], retry by a [`RetryPolicy`], and run when their
//!   [`TriggerRule`] holds. Define them with `#[task]` and `#[workflow]`, or
//!   build them with [`WorkflowBuilder`].
//! - **Trigger**: starts work. A cron schedule or a polled [`Trigger`]
//!   (`#[trigger]`) fires a workflow; the [`Scheduler`] runs both.
//! - **Computation graph**: a DAG where one traversal is the unit of
//!   execution. Its nodes run together in memory, with no database write
//!   between them (`#[computation_graph]`).
//! - **Accumulator**: turns an external stream into boundary events for a
//!   reactor (`#[stream_accumulator]`, `#[polling_accumulator]`,
//!   `#[batch_accumulator]`, `#[passthrough_accumulator]`,
//!   `#[state_accumulator]`).
//! - **Reactor**: a trigger that fires when its accumulators meet its
//!   firing criteria (`#[reactor]`). Graphs and workflows subscribe to a
//!   reactor's firings.
//!
//! The two kinds of work compose: a workflow can subscribe to a reactor, and
//! a task can invoke a computation graph.
//!
//! ## Backends
//!
//! The connection URL selects the backend at runtime
//! (`postgresql://…` or `sqlite://…`). The features `postgres` and `sqlite`
//! are both on by default; turn one off for a smaller build. Multi-tenancy
//! (one PostgreSQL schema per tenant) and horizontal scaling need
//! PostgreSQL. See
//! [Database Backends](https://colliery-io.github.io/cloacina/explanation/service/database-backends/).
//!
//! ## Packages
//!
//! A `.cloacina` package is a source archive of workflows, triggers and
//! graphs, in Rust or Python. The module [`packaging`] builds one. The module
//! [`registry`] stores packages and loads them into a running engine. See
//! [Packaging](https://colliery-io.github.io/cloacina/explanation/primitives/packaging/).
//!
//! ## Example
//!
//! A one-task workflow, run in-process against SQLite:
//!
//! ```rust,no_run
//! use cloacina::executor::WorkflowExecutor;
//! use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
//! use cloacina::{task, workflow, Context, TaskError};
//!
//! #[workflow(name = "my_workflow", description = "A simple workflow")]
//! pub mod my_workflow {
//!     use super::*;
//!
//!     #[task(id = "process_data", dependencies = [])]
//!     pub async fn process_data(
//!         context: &mut Context<serde_json::Value>,
//!     ) -> Result<(), TaskError> {
//!         context.insert("processed", serde_json::json!(true))?;
//!         Ok(())
//!     }
//! }
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let runner =
//!         DefaultRunner::with_config("sqlite://my_app.db", DefaultRunnerConfig::default())
//!             .await?;
//!     let result = runner.execute("my_workflow", Context::new()).await?;
//!     println!("status: {:?}", result.status);
//!     runner.shutdown().await?;
//!     Ok(())
//! }
//! ```
//!
//! The [embedded tutorials](https://colliery-io.github.io/cloacina/tutorials/embed/)
//! go on from here: context, retries, cron, multi-tenancy, triggers,
//! computation graphs and accumulators.
//!
//! ## Module map
//!
//! Workflows and their runs:
//!
//! - [`prelude`]: the common types in one import.
//! - [`mod@task`]: the [`Task`] trait, task state and namespaces.
//! - [`mod@workflow`]: workflow construction, dependency checks and
//!   content-based versions.
//! - [`context`]: the data a workflow's tasks share.
//! - [`retry`]: retry policies and backoff.
//! - [`error`]: the error types.
//! - [`runner`]: [`DefaultRunner`], which runs whole workflows.
//! - [`runtime`]: [`Runtime`], the scoped registry of tasks, workflows,
//!   triggers, graphs and stream backends.
//! - [`graph`]: the serializable graph of a workflow.
//! - [`workflow_instance`]: a workflow bound to parameter values.
//! - [`input_interface`]: re-export of the helpers for declared workflow
//!   inputs.
//! - [`mod@var`]: variables resolved from `CLOACINA_VAR_*` environment variables.
//!
//! Scheduling and execution:
//!
//! - [`execution_planner`]: turns workflows into stored execution plans and
//!   marks tasks ready.
//! - [`dispatcher`]: sends ready tasks to the configured executor.
//! - [`executor`]: runs tasks and reports results.
//! - [`mod@trigger`]: polled triggers and their cursors.
//! - [`cron_evaluator`]: re-export of the cron expression evaluator.
//! - [`cron_trigger_scheduler`]: the [`Scheduler`] that runs cron and trigger
//!   schedules.
//! - [`cron_recovery`]: retries a cron run that a scheduler claimed but did
//!   not give to the executor.
//!
//! Computation graphs:
//!
//! - [`mod@computation_graph`]: the graph scheduler, the graph types and
//!   trigger-less graphs.
//! - [`mod@reactor`]: the reactor runtime, its endpoints, its state and its
//!   owner.
//! - [`accumulator`]: the accumulator traits, their runtimes and the stream
//!   backends.
//!
//! Storage, whose code is in the crate `cloacina-storage`:
//!
//! - [`database`]: connections, migrations and admin of the database.
//! - [`dal`]: the data access layer over both backends.
//! - [`models`]: the database models.
//! - [`tenant_scope`]: tenant keys for process-wide registries.
//!
//! Packages and security:
//!
//! - [`packaging`]: builds `.cloacina` packages.
//! - [`registry`]: stores packages and loads them (the reconciler).
//! - [`crypto`]: Ed25519 package signing and encryption of private keys.
//! - [`security`]: signing keys and trust ([`security::DbKeyManager`]).
//! - [`python_runtime`]: the seam to the Python runtime of `cloacina-python`.
//! - [`inventory_entries`]: the entries the macros register at link time.
//!
//! Service support, used by `cloacina-server` and `cloacina-agent`:
//!
//! - [`fleet`]: the plugin interface version. The poll and reactor packets
//!   and the release rules build only with `server-internal`.
//!   The other wire types are in the `cloacina-fleet-protocol` crate.
//! - [`delivery`]: the relay that pushes rows of the delivery outbox.
//! - `run_alerts` (feature `server-internal`): run-finished notices for the
//!   alert webhook.
//! - [`task_logs`]: the log span of a task attempt, and error details.
//! - [`metric_labels`]: bounded label values for workflow metrics.
//! - [`logging`]: `tracing` setup.
//! - `flag_reference` (feature `flag-reference`): the flags of a command
//!   line, as JSON.
//!
//! The re-exports at the crate root are the types most programs need. The
//! `macros` feature, on by default, gives the macros: `#[task]`,
//! `#[workflow]`, `#[trigger]`, `#[computation_graph]`, `#[reactor]` and the
//! accumulator macros. Their attributes are in the
//! [Macros reference](https://colliery-io.github.io/cloacina/reference/macros/).
//!
//! The `test-support` feature is only for the tests of the Cloacina crates.
//! It is not part of the public API, and semver does not cover it.
//!
//! The `server-internal` feature is only for three binaries of Cloacina,
//! `cloacina-server`, `cloacina-agent` and `cloacina-compiler`, and for the
//! crate `cloacina-service-dal`. It builds the code that only they use:
//!
//! - the models of the service tables, for the DAL in `cloacina-service-dal`;
//! - the poll and reactor packets of the fleet, and the release rules and
//!   resource parsers of the agent;
//! - the sweeper and the `LISTEN` loop of the delivery outbox;
//! - the fleet secret transport, the workflow secret files and the API key
//!   hashes;
//! - the run alerts.
//!
//! It also shows in the docs the parts of the outbox, audit, priority and
//! owner-address DAL that the core uses too. An item of [`dal`] or [`models`]
//! that the docs hide is not part of the public API, and semver does not cover
//! it.
//!
//! It is not part of the public API, and semver does not cover it. The
//! `test-support` feature turns it on.

// CLOACINA-T-1635: CI fails on a public item with no doc, and on a
// function that returns `Result` with no `# Errors` section.
#![warn(missing_docs)]
#![warn(clippy::missing_errors_doc)]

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
/// - Macros: `#[task]` and `#[workflow]` (with the `macros` feature)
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

// The storage layer is the crate `cloacina-storage`.
#[cfg(feature = "server-internal")]
pub use cloacina_storage::run_alerts;
pub use cloacina_storage::{
    context, dal, database, dispatch_backend, error, interact_on_backend, models,
};

pub mod accumulator;
pub mod computation_graph;
pub mod cron_evaluator;
pub mod cron_recovery;
/// Cron and event-trigger schedule management.
/// For task readiness and workflow execution planning, see [`execution_planner`].
pub mod cron_trigger_scheduler;
pub mod crypto;
pub mod delivery;
pub mod dispatcher;
/// Evaluates task readiness, processes workflows and sweeps stale claims.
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
pub mod packaging;
pub mod python_runtime;
pub mod reactor;
pub mod registry;
pub mod retry;
pub mod runner;
pub mod runtime;
pub mod workflow_instance;

// Re-export the `inventory` crate so macros can emit `cloacina::inventory::submit!`
// without requiring users to add `inventory` as a direct dependency.
pub use inventory;
// Re-export `serde_json` for the same reason (CLOACINA-T-0805): the accumulator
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

/// Starts the test logging, for the unit tests of this crate.
#[cfg(test)]
pub fn setup_test() {
    init_test_logging();
}

pub use database::connection::Database;

// Re-export key types for convenience
pub use cloacina_computation_graph::{
    Graph, ReactionMode, Reactor, ReactorConstructor, ReactorConstructorRef, ReactorRegistration,
};
pub use computation_graph::ComputationGraphRegistration;
pub use computation_graph::{TriggerlessGraph, TriggerlessGraphFn, TriggerlessGraphRegistration};
pub use context::Context;
// CLOACINA-T-1174: the context key of the attempt number.
pub use cloacina_workflow::TASK_ATTEMPT_KEY;
// CLOACINA-T-0858: the secret resolution side channel (D-1). The trait + error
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

/// The items that the code of the cloacina macros names (CLOACINA-T-1433).
///
/// Macro output reaches the crate through this module or through the root
/// re-exports, never through a deep module path. Thus the module tree can
/// change without a change to the code of user crates. This module is not
/// public API: its content follows the macros of the same release.
#[doc(hidden)]
pub mod __macro_support {
    pub use crate::accumulator::{
        Accumulator, AccumulatorContext, AccumulatorError, BatchAccumulator,
        BatchAccumulatorConfig, PollingAccumulator, StateAccumulator, record_dropped_event,
    };
    pub use crate::computation_graph::GraphResult;
    pub use crate::input_interface::{
        InputSlot, ProbeFallback, ProbeTyped, SchemaProbe, default_json, schema_for, slots_to_json,
    };
    #[cfg(feature = "constructors-wasm")]
    pub use crate::registry::loader::grants::GrantSpec;
    #[cfg(feature = "constructors-wasm")]
    pub use crate::registry::loader::{
        ProviderRuntime, TriggerBinding, load_constructor_node_pinned,
        load_trigger_constructor_node_pinned_in, provider_search_path,
    };
    pub use tracing;
}

// The `#[pymodule] fn cloaca` entry point moved to the `cloacina-python`
// crate in CLOACINA-T-0529. Maturin now points at that crate directly.
