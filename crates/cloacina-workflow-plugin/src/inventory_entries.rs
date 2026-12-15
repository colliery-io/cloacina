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

//! Inventory entry types reachable from packaged cdylibs.
//!
//! These types are in `cloacina-workflow-plugin`, a leaf crate that packaged
//! cdylibs depend on. So the unified `cloacina::package!()` shell macro can
//! walk `inventory::iter::<T>` at FFI call time, without the full `cloacina`
//! engine.
//!
//! `cloacina` (the host engine) re-exports `TaskEntry`,
//! `ComputationGraphEntry`, `ReactorEntry`, `TriggerEntry` and
//! `TriggerlessGraphEntry` in its `inventory_entries` module. So the existing
//! engine code paths compile unchanged.
//!
//! T-C (CLOACINA-T-0549) moved `TaskEntry` and `ComputationGraphEntry` here.
//! So the shell bodies of `get_task_metadata`, `execute_task`,
//! `get_graph_metadata` and `execute_graph` can walk these inventories from
//! packaged cdylibs. CLOACINA-T-0552 moved `TriggerEntry` and `TriggerlessGraphEntry`
//! here. `WorkflowEntry` and `StreamBackendEntry` stay in
//! `cloacina/src/inventory_entries.rs`, because they return engine-only
//! types.

use cloacina_computation_graph::{ComputationGraphRegistration, GraphResult, ReactorRegistration};
use cloacina_workflow::{Context, Task, TaskNamespace, Trigger};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

// ----------------------------------------------------------------------------
// Trigger-less computation graph types (CLOACINA-T-0552 — relocated from
// cloacina/src/computation_graph/triggerless.rs so packaged cdylibs can
// reach them).
// ----------------------------------------------------------------------------

/// The compiled function emitted for a trigger-less computation graph.
///
/// Takes the workflow context of the graph invocation. Returns a
/// `GraphResult` with its terminal outputs already serialized to
/// `serde_json::Value`.
pub type TriggerlessGraphFn = Arc<
    dyn Fn(Context<::serde_json::Value>) -> Pin<Box<dyn Future<Output = GraphResult> + Send>>
        + Send
        + Sync,
>;

/// Runtime-side description of a trigger-less computation graph.
pub struct TriggerlessGraphRegistration {
    /// Graph name (the macro's `mod` name).
    pub name: String,
    /// Compiled graph function.
    pub graph_fn: TriggerlessGraphFn,
    /// Names of each terminal node in declaration order. A workflow-task
    /// invocation writes each terminal output into the context after the
    /// invocation, under the matching name.
    pub terminal_node_names: Vec<String>,
}

/// Compile-time link from a `Graph` handle to its trigger-less invocation
/// surface.
///
/// The `#[computation_graph]` macro emits an `impl TriggerlessGraph for
/// __CGHandle_<mod>` only when the graph is trigger-less.
pub trait TriggerlessGraph: cloacina_computation_graph::Graph {
    /// Construct a fresh `TriggerlessGraphFn` wrapping the compiled fn.
    fn compiled_fn() -> TriggerlessGraphFn;
    /// Names of every terminal node in declaration order.
    fn terminal_node_names() -> &'static [&'static str];
}

/// Reactor entry that the `#[reactor]` attribute macro emits. The `package!()`
/// shell walks `inventory::iter::<ReactorEntry>` at FFI call time. It makes
/// the `Vec<ReactorPackageMetadata>` of `get_reactor_metadata`.
pub struct ReactorEntry {
    /// The name of the reactor.
    pub name: &'static str,
    /// Makes the registration of the reactor.
    pub constructor: fn() -> ReactorRegistration,
}
inventory::collect!(ReactorEntry);

/// Accumulator entry that the accumulator attribute macros emit
/// (`#[state_accumulator]`, `#[batch_accumulator]`, `#[polling_accumulator]`,
/// `#[stream_accumulator]`, `#[passthrough_accumulator]`). The `package!()`
/// shell walks `inventory::iter::<AccumulatorEntry>` for the graph and reactor
/// metadata. So a packaged Rust reactor reports the REAL kind and config of
/// each accumulator. Before, a hardcoded `"passthrough"` silently degraded
/// each declared state, batch or polling accumulator (CLOACINA-T-0896,
/// Rust-cdylib side).
pub struct AccumulatorEntry {
    /// The name of the accumulator.
    pub name: &'static str,
    /// "passthrough" | "stream" | "polling" | "batch" | "state".
    pub accumulator_type: &'static str,
    /// String-keyed config (for example `capacity`, `flush_interval`,
    /// `interval`, `topic`). The manifest override and the packaging bridge
    /// use the same channel.
    pub config: fn() -> std::collections::HashMap<String, String>,
}
inventory::collect!(AccumulatorEntry);

/// One poll of a packaged polling accumulator: the value as JSON text,
/// `None` for no change, or why the value is not JSON (CLOACINA-T-1378).
pub type AccumulatorPollFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<String>, String>> + Send>>;

/// The poll function of a `#[polling_accumulator]` (CLOACINA-T-1378). The
/// `package!()` shell finds it by name in `invoke_accumulator_poll`, so a host
/// can run the poll of a packaged Rust polling accumulator. The accumulator's
/// type and interval are in its [`AccumulatorEntry`].
pub struct PollingAccumulatorEntry {
    /// The accumulator: the name of the function.
    pub name: &'static str,
    /// Starts one poll.
    pub poll: fn() -> AccumulatorPollFuture,
}
inventory::collect!(PollingAccumulatorEntry);

/// Constructor-node entry that `constructor!(...)` emits inside a
/// `#[workflow]`, in PACKAGED mode (CLOACINA-T-0832). A packaged cdylib cannot
/// link the WASM constructor loader. So it does not build the node: it
/// DECLARES it. The `package!()` shell walks
/// `inventory::iter::<ConstructorEntry>`, and projects each entry into a
/// [`crate::ConstructorPackageMetadata`] for `get_constructor_metadata()`.
/// The server links wasmtime. It resolves each entry with
/// `load_constructor_node(.., GrantSpec::from_pairs(grants))`, and puts the
/// task node into the rebuilt workflow DAG.
///
/// `config`, `grants` and `dependencies` are functions (`fn() -> ..`),
/// because they carry owned `String`/`Value` data that cannot be `const`.
/// `grants` has the raw `(kind, patterns)` shape that the cross-surface
/// lowering already makes.
pub struct ConstructorEntry {
    /// The workflow this constructor node belongs to.
    pub workflow: &'static str,
    /// The DAG node id (what dependents reference).
    pub id: &'static str,
    /// Provider package reference, `"name[@version]"` (the `from = ` field).
    pub from: &'static str,
    /// The constructor's `constructor.json` name inside the provider.
    pub constructor: &'static str,
    /// Author config as `(name, value)` pairs in written order; bound by name.
    pub config: fn() -> Vec<(String, serde_json::Value)>,
    /// Tenant capability grants as raw `(kind, patterns)` pairs (CLOACINA-T-0834).
    pub grants: fn() -> Vec<(String, Vec<String>)>,
    /// Upstream DAG node ids this constructor depends on.
    pub dependencies: fn() -> Vec<String>,
}
inventory::collect!(ConstructorEntry);

/// Task entry that `#[task]` emits. The `package!()` shell walks
/// `inventory::iter::<TaskEntry>`. It builds the metadata of each task in
/// `get_task_metadata`, and finds the task to run by name in `execute_task`.
pub struct TaskEntry {
    /// Makes the task namespace when called. It cannot be const, because
    /// `TaskNamespace` contains `String`.
    pub namespace: fn() -> TaskNamespace,
    /// Task constructor: makes a new task object at each call.
    pub constructor: fn() -> Arc<dyn Task>,
}
inventory::collect!(TaskEntry);

/// Workflow descriptor entry that `#[workflow]` emits. It gives the metadata
/// fields that the unified `cloacina::package!()` shell cannot infer from
/// `TaskEntry` alone (description, author, fingerprint, graph_data,
/// triggers). The `get_task_metadata` body of the shell walks it to fill
/// `PackageTasksMetadata`. (T-C / COLLIERY-I-0101)
pub struct WorkflowDescriptorEntry {
    /// The name of the workflow.
    pub name: &'static str,
    /// The description of the workflow.
    pub description: &'static str,
    /// The author of the workflow.
    pub author: &'static str,
    /// The fingerprint of the workflow: a hash of its tasks that the macro
    /// computes.
    pub fingerprint: &'static str,
    /// The task graph of the workflow, as JSON text.
    pub graph_data_json: &'static str,
    /// Trigger names this workflow subscribes to (from
    /// `#[workflow(triggers = ["..."])]`).
    pub triggers: fn() -> ::std::vec::Vec<::std::string::String>,
    /// COLLIERY-I-0127: declared input params as a JSON array of
    /// `cloacina_api_types::InputSlot` (serialized). The code of the
    /// `#[workflow(params(...))]` macro makes it at runtime, with
    /// `cloacina_workflow::schema_for`. Returns `"[]"` for a workflow that
    /// declares no params.
    pub params: fn() -> ::std::string::String,
    /// CLOACINA-T-1045: the workflow's priority from
    /// `#[workflow(priority = N)]`, 0 (the highest) to 10. `None` when the
    /// workflow declares none.
    pub priority: ::core::option::Option<u8>,
    /// CLOACINA-T-1224: the reactors the workflow subscribes to (from
    /// `#[workflow(triggers = [reactor("name", when = "...")])]`).
    pub reactor_subscriptions: fn() -> ::std::vec::Vec<crate::types::ReactorSubscriptionDecl>,
}
inventory::collect!(WorkflowDescriptorEntry);

/// Computation graph entry that `#[computation_graph]` emits for the
/// reactor-triggered (split) form. The `package!()` shell walks
/// `inventory::iter::<ComputationGraphEntry>`. It builds the metadata of
/// `get_graph_metadata`, and runs the graph in `execute_graph`. A cdylib has
/// at most one entry: `get_graph_metadata` returns an error when it finds
/// more than one.
pub struct ComputationGraphEntry {
    /// The name of the computation graph.
    pub name: &'static str,
    /// Makes the registration of the graph.
    pub constructor: fn() -> ComputationGraphRegistration,
    /// Serialized node/edge topology JSON of this graph. The
    /// `#[computation_graph]` macro emits it, so `get_graph_metadata` can give
    /// the DAG to the API and the UI. Empty when the macro emits none.
    /// (CLOACINA-T-0673)
    pub graph_data_json: &'static str,
    /// COLLIERY-I-0127 (CLOACINA-T-0758): JSON array of `InputSlot`, one per cache source
    /// (accumulator name → boundary type). The macro reads it from the node fn
    /// signatures of the graph. A boundary type that derives
    /// `schemars::JsonSchema` gets a rich schema. Other types get a permissive
    /// `{}` (opt-in typing through the `SchemaProbe` autoref specialization).
    /// Returns `"[]"` for a graph with no cache sources (for example a
    /// trigger-less graph). The `package!` shell joins this source→schema map
    /// with the reactor declarations to answer `get_input_interface`.
    pub input_interface: fn() -> ::std::string::String,
}
inventory::collect!(ComputationGraphEntry);

/// Trigger entry that `#[trigger]` emits. The `package!()` shell walks
/// `inventory::iter::<TriggerEntry>` to fill `get_trigger_metadata`. It calls
/// the constructor of each entry, and reads `name` / `poll_interval` /
/// `cron_expression` / `allow_concurrent` from the trigger.
/// (CLOACINA-T-0552 moved it from `cloacina`, so packaged cdylibs can reach it.)
pub struct TriggerEntry {
    /// The name of the trigger.
    pub name: &'static str,
    /// Makes the trigger.
    pub constructor: fn() -> Arc<dyn Trigger>,
}
inventory::collect!(TriggerEntry);

/// The provider member behind a `#[trigger(from = .., constructor = ..)]`
/// declaration (CLOACINA-T-1292). A packaged build emits one beside the
/// [`TriggerEntry`] of the same name. The `package!()` shell sets
/// `TriggerPackageMetadata::member` from it, and the host loads and polls
/// the member. An embedded build loads the member itself and emits none.
pub struct TriggerMemberEntry {
    /// The name of the trigger.
    pub name: &'static str,
    /// The provider member that runs the trigger.
    pub member: fn() -> crate::types::ProviderMemberRef,
}
inventory::collect!(TriggerMemberEntry);

/// The [`Trigger`] a packaged build registers for a trigger that a provider
/// member runs (CLOACINA-T-1292). It carries the schedule for
/// `get_trigger_metadata`. The cdylib cannot load the member, so a poll through
/// `invoke_trigger_poll` fails with a message: the host polls the member.
#[derive(Debug, Clone)]
pub struct ProviderMemberTrigger {
    /// The name of the trigger.
    pub name: &'static str,
    /// The name of the workflow that the trigger fires.
    pub workflow: &'static str,
    /// The poll interval, in milliseconds.
    pub poll_interval_ms: u64,
    /// `true` when a new execution may start while one from the trigger still
    /// runs.
    pub allow_concurrent: bool,
    /// The time limit of one poll (CLOACINA-T-1306). It goes to the
    /// package metadata as the trigger's `poll_timeout`.
    pub poll_timeout_ms: u64,
}

#[cloacina_workflow::__private::async_trait::async_trait]
impl Trigger for ProviderMemberTrigger {
    fn name(&self) -> &str {
        self.name
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.poll_interval_ms)
    }

    fn allow_concurrent(&self) -> bool {
        self.allow_concurrent
    }

    fn workflow_name(&self) -> &str {
        self.workflow
    }

    fn poll_wait(&self) -> Option<std::time::Duration> {
        Some(std::time::Duration::from_millis(self.poll_timeout_ms))
    }

    async fn poll(
        &self,
    ) -> Result<cloacina_workflow::TriggerResult, cloacina_workflow::TriggerError> {
        Err(cloacina_workflow::TriggerError::PollError {
            message: format!(
                "trigger '{}' runs a provider member: the host loads and polls it, \
                 not the package library",
                self.name
            ),
        })
    }
}

/// Trigger-less computation graph entry that `#[computation_graph]` emits
/// for a graph without a `trigger = reactor(...)` clause. These graphs
/// operate on `Context<Value>`, not on `InputCache`. Workflow tasks invoke
/// them directly. (CLOACINA-T-0552 moved it from `cloacina`.)
pub struct TriggerlessGraphEntry {
    /// The name of the computation graph.
    pub name: &'static str,
    /// Makes the registration of the graph.
    pub constructor: fn() -> TriggerlessGraphRegistration,
}
inventory::collect!(TriggerlessGraphEntry);
