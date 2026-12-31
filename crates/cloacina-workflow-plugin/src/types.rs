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

//! Shared types that cross the FFI boundary via fidius wire format.
//!
//! fidius serializes and deserializes these types automatically. They need
//! no manual `#[repr(C)]` structs and no `CStr` handling.

use serde::{Deserialize, Serialize};

// ============================================================================
// Plugin interface types (cross FFI boundary)
// ============================================================================

/// Metadata for a single task within a workflow package.
///
/// The wire format is positional: the fields cross the boundary in the
/// order of this struct. A new field goes at the end.
///
/// The host's `DynamicLibraryTask` gets `retry_policy()` and `timeout()`
/// from `retry_policy` and `timeout_seconds`, and `placement()` from
/// `pool`, `cpu`, `memory`, `inline`, `priority` and `workflow_priority`.
/// Thus the server applies the retry policy, the time limit, the pool and
/// the requests of a packaged task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskMetadataEntry {
    /// Task index within the workflow
    pub index: u32,
    /// Local task identifier (e.g., "extract_data")
    pub id: String,
    /// Template for namespaced ID (e.g., "{tenant}::{pkg}::workflow::task")
    pub namespaced_id_template: String,
    /// Task dependency IDs (local names)
    pub dependencies: Vec<String>,
    /// Human-readable description
    pub description: String,
    /// Source file location
    pub source_location: String,
    /// Serialized trigger-rules JSON for conditional execution (CLOACINA-T-0721).
    /// Carries the `trigger_rules()` of the task across the cdylib FFI
    /// boundary, so packaged workflows honour conditional execution and skips.
    /// Without it, the host's `DynamicLibraryTask` gave each task `Always`.
    /// Defaults to `{"type":"Always"}` for a package from before this field.
    #[serde(default = "default_trigger_rules")]
    pub trigger_rules: String,
    /// CLOACINA-T-0897: whether this task takes a `TaskHandle` parameter.
    ///
    /// The executor gates the ENTIRE handle path on `Task::requires_handle()`.
    /// The host-side `DynamicLibraryTask` cannot know the flag, because the
    /// flag is in the packaged `Task` impl, on the far side of the FFI
    /// boundary. Without this field, each packaged task reports the trait
    /// default (`false`). Then the executor makes no handle and registers
    /// nothing for deferral, and `defer_until` fails with `TASK_NOT_RUNNING`.
    ///
    /// Defaults to `false` for a package from before this field. That is
    /// correct: such a package cannot use a handle.
    #[serde(default)]
    pub requires_handle: bool,
    /// CLOACINA-T-1014: the task's `RetryPolicy`, as JSON.
    ///
    /// `#[task(retry_attempts = .., ..)]` builds the policy inside the
    /// package. Without this field, the host's `DynamicLibraryTask` gave each
    /// packaged task the default policy (3 attempts, all errors). So
    /// `retry_attempts = 0` and `retry_condition = "never"` did nothing.
    /// It is a JSON string, like `trigger_rules`, because the policy has
    /// tagged enums. The positional wire format cannot carry tagged enums.
    ///
    /// Empty means "the default policy".
    #[serde(default)]
    pub retry_policy: String,
    /// CLOACINA-T-1014: the task's own time limit in seconds, from
    /// `#[task(timeout_seconds = N)]`. `None` means the task has no limit of
    /// its own and the executor's limit applies.
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    /// CLOACINA-T-1027: the agent pool the task runs in on a fleet, from
    /// `#[task(pool = "large")]`. `None` means the pool `default`.
    #[serde(default)]
    pub pool: Option<String>,
    /// CLOACINA-T-1027: the task's CPU request, a Kubernetes quantity as the
    /// author wrote it (`500m`, `4`). `None` means no request.
    #[serde(default)]
    pub cpu: Option<String>,
    /// CLOACINA-T-1027: the task's memory request, a Kubernetes quantity as
    /// the author wrote it (`512Mi`, `32Gi`). `None` means no request.
    #[serde(default)]
    pub memory: Option<String>,
    /// The value of `#[task(inline = true)]`. On a fleet, the agent runs an
    /// inline task in the agent process, not in a worker process.
    #[serde(default)]
    pub inline: bool,
    /// CLOACINA-T-1045: the task's own priority, from
    /// `#[task(priority = 2)]`: 0 (the highest) to 10. `None` means the task
    /// takes the priority of its workflow.
    #[serde(default)]
    pub priority: Option<u8>,
    /// CLOACINA-T-1045: the priority of the task's workflow, from
    /// `#[workflow(priority = 2)]`. Each task entry carries it, so the host
    /// knows the workflow's priority from the tasks it loads. `None` means
    /// the default priority, 5.
    #[serde(default)]
    pub workflow_priority: Option<u8>,
}

impl TaskMetadataEntry {
    /// The task's placement (CLOACINA-T-1027): pool, requests and the inline
    /// mark, as one value; and its priority (CLOACINA-T-1045).
    pub fn placement(&self) -> cloacina_workflow::TaskPlacement {
        cloacina_workflow::TaskPlacement {
            pool: self.pool.clone(),
            cpu: self.cpu.clone(),
            memory: self.memory.clone(),
            inline: self.inline,
            priority: self.priority,
            workflow_priority: self.workflow_priority,
        }
    }
}

/// Default trigger-rules JSON (`Always`), for the back-compat deserialization
/// of a package from before the metadata carried `trigger_rules`.
fn default_trigger_rules() -> String {
    "{\"type\":\"Always\"}".to_string()
}

/// The declared input interface of one injectable surface (COLLIERY-I-0127).
/// It goes over a dedicated FFI entrypoint (`get_input_interface`), not in
/// the `PackageTasksMetadata` wire struct. So the ABI of the task metadata
/// stays the same.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputInterfaceEntry {
    /// `"workflow"`, `"graph"`, or `"reactor"`.
    pub surface_kind: String,
    /// The name of the surface (workflow name, graph name, reactor name).
    pub surface_name: String,
    /// JSON array of `cloacina_api_types::InputSlot`, serialized. It is a
    /// string, so the fidius wire stays simple. The host parses it.
    pub slots_json: String,
}

/// Descriptor that the optional `get_input_interface()` plugin method returns
/// (method index 9, since interface version 3). It holds the declared input
/// interfaces of each injectable surface in the package (COLLIERY-I-0127).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InputInterfaceDescriptor {
    /// One entry for each injectable surface of the package.
    pub entries: Vec<InputInterfaceEntry>,
}

/// Complete metadata for a workflow package, returned by `get_task_metadata()`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageTasksMetadata {
    /// Name of the workflow (from `#[workflow(name = "...")]`)
    pub workflow_name: String,
    /// Cargo package name (from `CARGO_PKG_NAME`)
    pub package_name: String,
    /// Package description
    pub package_description: Option<String>,
    /// Package author
    pub package_author: Option<String>,
    /// Deterministic fingerprint for ABI/content tracking
    pub workflow_fingerprint: Option<String>,
    /// JSON-encoded workflow graph data
    pub graph_data_json: Option<String>,
    /// All tasks in this workflow
    pub tasks: Vec<TaskMetadataEntry>,
    /// Names of the triggers this workflow subscribes to, from the
    /// `#[workflow(triggers = [...])]` macro argument. The reconciler binds
    /// each named trigger to this workflow at load time. (T-A)
    #[serde(default)]
    pub triggers: Vec<String>,
    /// CLOACINA-T-1224: the reactors this workflow subscribes to, from
    /// `#[workflow(triggers = [reactor("name", when = "...")])]`. The
    /// reconciler writes a subscription row for each at load and removes the
    /// rows at unload. Last field: the wire format is positional, so it
    /// rides plugin interface version 8.
    #[serde(default)]
    pub reactor_subscriptions: Vec<ReactorSubscriptionDecl>,
}

/// One reactor a workflow subscribes to (CLOACINA-T-1224). Each fire of the
/// reactor starts the workflow when the CEL condition `when` holds. With no
/// condition, each fire starts it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactorSubscriptionDecl {
    /// The reactor name.
    pub reactor: String,
    /// The CEL condition, with the variables `payload`, `reactor` and
    /// `tenant`. The host checks it when the package loads.
    #[serde(default)]
    pub when: Option<String>,
}

/// Request to execute a task within a workflow package.
///
/// The `Debug` output shows the secret names only, never the values.
#[derive(Clone, Serialize, Deserialize)]
pub struct TaskExecutionRequest {
    /// Name of the task to execute (local ID)
    pub task_name: String,
    /// JSON-serialized execution context
    pub context_json: String,
    /// CLOACINA-T-0895: secrets that the host resolved for this invocation, as
    /// CONCRETE secret name → `{field: value}`. A resolver object cannot cross
    /// the plugin boundary. So the host first resolves each secret that a
    /// `{"$secret"}` references, and sends the VALUES.
    ///
    /// The plugin shell
    /// attaches them to the rebuilt execution scope with `MapSecretResolver`.
    /// So `context.secret(...)` works the same inside the package. Empty when
    /// the task references no secrets. The host never logs them, and never
    /// writes them into the durable context.
    pub resolved_secrets:
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    /// CLOACINA-T-0897: the running task's execution UUID, as a string.
    ///
    /// A packaged task that calls `handle.defer_until(..)` must name itself
    /// when it calls back into the host. The host has no other way to know
    /// WHICH of many concurrent tasks asks it to release a slot. The plugin
    /// shell installs the id for the duration of the invocation.
    ///
    /// Empty when the host did not supply one. Then the packaged `TaskHandle`
    /// does not exist, and does not defer against an anonymous task.
    #[serde(default)]
    pub task_execution_id: String,
    /// CLOACINA-T-1310: the host's log context for this call. The package
    /// sends it with each log line. So the host writes the line in the span
    /// of the task, also from a thread of the own runtime of the package.
    /// 0: the span current on the calling thread.
    #[serde(default)]
    pub log_context: u64,
}

// Secret values must never appear in logs — a manual Debug keeps names only.
impl std::fmt::Debug for TaskExecutionRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskExecutionRequest")
            .field("task_name", &self.task_name)
            .field("context_json", &self.context_json)
            .field(
                "resolved_secrets",
                &self.resolved_secrets.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// Result of a task execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskExecutionResult {
    /// Whether the task completed successfully
    pub success: bool,
    /// Updated JSON-serialized context (on success)
    pub context_json: Option<String>,
    /// Error message (on failure)
    pub error: Option<String>,
    /// CLOACINA-T-1723: the keys that the task removed from the context with
    /// `Context::remove`. A key that is only missing in `context_json` is not
    /// a removal.
    #[serde(default)]
    pub removed_keys: Vec<String>,
}

// ============================================================================
// Computation graph plugin interface types (cross FFI boundary)
// ============================================================================

/// Metadata for a computation graph package, returned by `get_graph_metadata()`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphPackageMetadata {
    /// Name of the computation graph
    pub graph_name: String,
    /// Cargo package name
    pub package_name: String,
    /// Reaction mode: "when_any" or "when_all"
    pub reaction_mode: String,
    /// Input strategy: "latest" or "sequential". The default is "latest".
    #[serde(default = "default_input_strategy")]
    pub input_strategy: String,
    /// Accumulator declarations
    pub accumulators: Vec<AccumulatorDeclarationEntry>,
    /// Name of the reactor that this graph binds to. `Some(name)` opts into
    /// shared-reactor binding: graph packages that name the same reactor
    /// share one reactor instance in the runtime (CLOACINA-T-0544 fan-out). `None` is
    /// the default when one declaration holds the graph and its reactor. It
    /// gives each graph its own generated reactor name, with a 1:1 lifecycle.
    /// `#[serde(default)]` keeps this backward compatible with packages from
    /// before CLOACINA-T-0544 M5.
    #[serde(default)]
    pub trigger_reactor: Option<String>,
    /// Serialized node/edge topology of the graph, as JSON
    /// `{"nodes":[{"id","inputs":[..]}],"edges":[{"from","to","label":null|"Variant"}]}`.
    /// The `#[computation_graph]` macro (Rust) or the Python graph definition
    /// emits it, so the API and the UI can draw the DAG of the graph.
    /// `None` or empty for a package from before the topology. (CLOACINA-T-0673)
    #[serde(default)]
    pub graph_data_json: Option<String>,
}

fn default_input_strategy() -> String {
    "latest".to_string()
}

/// Declaration of an accumulator within a computation graph package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccumulatorDeclarationEntry {
    /// Accumulator name (used as source name and WebSocket endpoint)
    pub name: String,
    /// Accumulator type: "passthrough", "stream", "polling", "batch", "state"
    pub accumulator_type: String,
    /// Type-specific configuration (e.g., topic, interval, flush_interval)
    #[serde(default)]
    pub config: std::collections::HashMap<String, String>,
}

/// Request to execute a computation graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphExecutionRequest {
    /// Cache entries: source name → JSON-serialized boundary value
    pub cache: std::collections::HashMap<String, String>,
}

/// Metadata for one reactor that this package declares, from
/// `get_reactor_metadata()`. It has the shape of `GraphPackageMetadata`. The
/// reactor publishes accumulators and a reaction mode. Downstream computation
/// graphs, in this package or in other packages, subscribe to it by name.
/// (T-A — COLLIERY-I-0101)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReactorPackageMetadata {
    /// Reactor name (used as the reactor's identity in the runtime registry
    /// and as the binding target for `trigger = reactor("name")` graph refs).
    pub name: String,
    /// Cargo package name (sourcing context for diagnostics).
    pub package_name: String,
    /// Reaction mode: "when_any" or "when_all".
    pub reaction_mode: String,
    /// Accumulator declarations.
    pub accumulators: Vec<AccumulatorDeclarationEntry>,
    /// The accumulators the reaction mode reads (CLOACINA-T-1189). Empty:
    /// each accumulator. Last field: the FFI wire is positional bincode
    /// (interface version 8). `default` reads a stored package document from
    /// before the field.
    #[serde(default)]
    pub criteria_accumulators: Vec<String>,
    /// The provider member that decides when this reactor fires
    /// (`#[reactor(from = .., constructor = ..)]` in a packaged build,
    /// CLOACINA-T-1292). `None`: the declared criteria decide. Last field: the
    /// FFI wire is positional bincode (interface version 8, not released).
    #[serde(default)]
    pub member: Option<ProviderMemberRef>,
}

/// Metadata for one `constructor!(...)` DAG node of a PACKAGED workflow, from
/// `get_constructor_metadata()` (CLOACINA-T-0832). The packaged cdylib cannot
/// link the WASM constructor loader. So it publishes this declaration, and the
/// server resolves it with
/// `load_constructor_node(.., GrantSpec::from_pairs(grants))`. The server
/// then puts the task node into the rebuilt workflow DAG. The capability
/// `grants` (CLOACINA-T-0834) come with it. The same fidius two-key gate as the
/// embedded path enforces them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConstructorPackageMetadata {
    /// The workflow this constructor node belongs to.
    pub workflow: String,
    /// The DAG node id (what dependents reference).
    pub id: String,
    /// Provider package reference, `"name[@version]"`.
    pub from: String,
    /// The constructor's `constructor.json` name inside the provider.
    pub constructor: String,
    /// Author config as `(name, JSON-encoded value)` pairs in written order;
    /// the host binds them by name. Each value is a JSON **string**, not a
    /// `serde_json::Value`. This type crosses the fidius bincode wire, and the
    /// wire does not support the `deserialize_any` of `Value`. The host parses
    /// each value with `serde_json::from_str` before it binds it.
    pub config: Vec<(String, String)>,
    /// Tenant capability grants as raw `(kind, patterns)` pairs.
    pub grants: Vec<(String, Vec<String>)>,
    /// Upstream DAG node ids this constructor depends on.
    pub dependencies: Vec<String>,
}

/// Metadata entry for one trigger-less computation graph of this package,
/// from `get_triggerless_graph_metadata()`. `terminal_node_names` is a copy
/// of the field on `TriggerlessGraphRegistration`. So the host's
/// `register_triggerless_graph` registration has the same order. Workflow
/// tasks invoke the graph, and write each terminal output into the context
/// under its name. (CLOACINA-T-0553 follow-up — Trigger-less CG FFI bridge)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerlessGraphMetadataEntry {
    /// Graph name (the `#[computation_graph]` mod name).
    pub name: String,
    /// Cargo package name (sourcing context for diagnostics).
    pub package_name: String,
    /// Terminal node names in declaration order. The host adapter uses
    /// them when it registers the graph into the scoped Runtime. So
    /// `#[task(invokes = computation_graph(...))]` writes the right
    /// keys back into the context after the invocation.
    pub terminal_node_names: Vec<String>,
}

/// Request to invoke a trigger-less computation graph from the host
/// across the FFI boundary. The host's `FfiTriggerlessGraph` adapter
/// sends one for each workflow-task invocation. (CLOACINA-T-0553 follow-up
/// — Trigger-less CG FFI bridge)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerlessGraphInvokeRequest {
    /// Inventory-registered graph name to invoke.
    pub graph_name: String,
    /// Serialized `Context<serde_json::Value>` carrying inputs.
    pub context_json: String,
}

/// Result of a cross-FFI trigger-less graph invocation. It is
/// `GraphResult::Completed { outputs }` / `GraphResult::Error(...)` in a
/// shape that the wire format can carry: the terminal outputs are a JSON
/// string (see `terminal_outputs_json`). The host's `FfiTriggerlessGraph`
/// makes the `GraphResult` again from it. (CLOACINA-T-0553 follow-up — Trigger-less
/// CG FFI bridge)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerlessGraphInvokeResult {
    /// `true` if the graph_fn of the cdylib returned `Completed { .. }`,
    /// `false` if it returned `Error(_)`. When `error` has a value, this
    /// field has no meaning.
    pub success: bool,
    /// Serialized terminal outputs. Usually a JSON object with the name of
    /// the terminal node that gave each output as its key. It has no entry
    /// for a terminal that did not run (CLOACINA-T-1263). When the traversal
    /// gives no names, it is a JSON array indexed by `terminal_node_names`.
    /// `None` for a graph that returns no terminal output values (the
    /// typical packaged shape).
    pub terminal_outputs_json: Option<String>,
    /// A description, when the graph_fn of the cdylib returned `Error(_)`
    /// or the inventory has no graph of the name.
    pub error: Option<String>,
}

/// Request to invoke the `poll()` of a trigger from the host across the FFI
/// boundary. The reconciler uses it to poll triggers. So it does not depend
/// on `inventory` across the cdylib linker boundary, which fails when the
/// fixture and example crates compile on their own. The host's
/// `FfiTriggerImpl` adapter sends one for each scheduled poll. (CLOACINA-T-0553
/// follow-up — Trigger FFI bridge)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerInvokeRequest {
    /// Inventory-registered trigger name to poll.
    pub trigger_name: String,
    /// The trigger's last cursor as JSON text, or `None` when it has none
    /// (CLOACINA-T-1308). Last field: the wire form is positional.
    pub cursor_json: Option<String>,
}

/// Result of a cross-FFI trigger poll. It is `cloacina_workflow::TriggerResult`
/// in a shape that the wire format can carry: the `Context` becomes a JSON
/// string, so it can cross the bincode boundary. The host's
/// `FfiTriggerImpl::poll` makes the `TriggerResult` again from it. (CLOACINA-T-0553
/// follow-up — Trigger FFI bridge)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerInvokeResult {
    /// `true` if the trigger returned `Fire(_)`, `false` if it returned
    /// `Skip`. When `error` has a value, this field has no meaning.
    pub fire: bool,
    /// Serialized `Context<serde_json::Value>` for the `Fire(Some(ctx))`
    /// case. `None` for `Fire(None)` and `Skip`.
    pub context_json: Option<String>,
    /// A description, when the `poll()` of the cdylib returned `Err(_)`, or
    /// the cdylib has no trigger of the name. The host converts it to
    /// `TriggerError::PollError`, so the polling supervisor can log and back
    /// off.
    pub error: Option<String>,
    /// The cursor for the next poll as JSON text, or `None` for no cursor
    /// (CLOACINA-T-1308). Last field: the wire form is positional.
    pub cursor_json: Option<String>,
}

/// Request to run one poll of a polling accumulator of the package
/// (CLOACINA-T-1378). The host sends one at each interval of the accumulator.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccumulatorPollRequest {
    /// The accumulator: the name of its `#[polling_accumulator]` function.
    pub accumulator_name: String,
    /// The time limit of this poll in milliseconds. `0`: no limit.
    pub timeout_ms: u64,
}

/// The result of one poll of a polling accumulator (CLOACINA-T-1378).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccumulatorPollResult {
    /// The polled value as JSON text. `None`: the poll function gave `None`
    /// (no change), or `error` has a value.
    pub value_json: Option<String>,
    /// Why the poll gave no value. The package has no polling accumulator of
    /// the name, or the poll function panicked. Or the poll passed its time
    /// limit, or its value is not JSON. The host logs it and polls again at
    /// the next interval.
    pub error: Option<String>,
}

/// Metadata for one trigger that this package declares, from
/// `get_trigger_metadata()`. The reconciler sends cron triggers
/// (`cron_expression.is_some()`) to the cron scheduler, and custom-poll
/// triggers to the runtime trigger registry. (T-A — COLLIERY-I-0101)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerPackageMetadata {
    /// Trigger name.
    pub name: String,
    /// Target workflow that this trigger fires: the `#[trigger(on = "...")]`
    /// binding. For a cron trigger, the reconciler registers the schedule for
    /// THIS workflow, not for `name` (the identity of the trigger).
    /// `#[serde(default)]` keeps older package metadata (before CLOACINA-T-0669,
    /// without this field) deserializable. Empty falls back to `name`.
    #[serde(default)]
    pub workflow_name: String,
    /// Cargo package name (sourcing context for diagnostics).
    pub package_name: String,
    /// Polling interval as a humantime-parseable string (for example "5s",
    /// "1m"). The host ignores it when `cron_expression.is_some()`.
    pub poll_interval: String,
    /// Cron expression (for example "*/10 * * * *"). When present, the
    /// reconciler sends this trigger to the cron scheduler.
    #[serde(default)]
    pub cron_expression: Option<String>,
    /// Whether the trigger allows concurrent executions.
    #[serde(default)]
    pub allow_concurrent: bool,
    /// IANA timezone of the cron expression (the
    /// `#[trigger(timezone = "...")]` attribute). `None` means UTC. The host
    /// reads it only when `cron_expression.is_some()`. (CLOACINA-T-1019)
    #[serde(default)]
    pub timezone: Option<String>,
    /// Catch-up policy of the cron schedule (the `#[trigger(catchup = "...")]`
    /// attribute): `"skip"` or `"run_all"`. `None` means the trigger declares
    /// none. The host reads it only when `cron_expression.is_some()`.
    /// (CLOACINA-T-1020)
    #[serde(default)]
    pub catchup_policy: Option<String>,
    /// Limit on active runs of the cron schedule (the
    /// `#[trigger(max_active_runs = ...)]` attribute), 1 or more. `None`
    /// means the trigger declares none. The host reads it only when
    /// `cron_expression.is_some()`. (CLOACINA-T-1020)
    #[serde(default)]
    pub max_active_runs: Option<u32>,
    /// The provider member this trigger runs (`#[trigger(from = .., constructor
    /// = ..)]`, CLOACINA-T-1292). `None`: the own trigger code of the package,
    /// which the host polls through `invoke_trigger_poll`. `Some`: the host
    /// loads the member from the providers in the package, and polls it. Last
    /// field: the FFI wire is positional bincode (interface version 8, not
    /// released). `default` reads a stored package document from before the
    /// field.
    #[serde(default)]
    pub member: Option<ProviderMemberRef>,
    /// The time limit of one poll, as `"<n>ms"` (the `#[trigger(poll_timeout
    /// = "..")]` attribute, CLOACINA-T-1306). `None`: the trigger sets none. A
    /// member trigger then has 60 s, and a trigger function has the limit of
    /// the host. Last field: the FFI wire is positional bincode (interface
    /// version 8, not released). `default` reads a stored package document
    /// from before the field.
    #[serde(default)]
    pub poll_timeout: Option<String>,
}

/// A consumer's reference to one member of a provider (CLOACINA-T-1292): the
/// `from`, `constructor`, `config` and `grants` keys of a `#[trigger]` or a
/// `#[reactor]` declaration. Same encoding as [`ConstructorPackageMetadata`]:
/// each config value is a JSON string, because `serde_json::Value` cannot cross
/// the bincode wire. The runtime pin is not on the wire (as for task members).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderMemberRef {
    /// Provider package reference, `"name[@version]"`.
    pub from: String,
    /// The member's name in the provider's manifest.
    pub constructor: String,
    /// Author config as `(name, JSON-encoded value)` pairs in written order.
    pub config: Vec<(String, String)>,
    /// Capability grants as raw `(kind, patterns)` pairs.
    pub grants: Vec<(String, Vec<String>)>,
}

/// Result of a computation graph execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphExecutionResult {
    /// Whether the graph completed successfully
    pub success: bool,
    /// JSON-serialized terminal node outputs (on success)
    pub terminal_outputs_json: Option<Vec<String>>,
    /// Error message (on failure)
    pub error: Option<String>,
}

// ============================================================================
// Package manifest metadata (for package.toml [metadata] section)
// ============================================================================

/// Host-defined metadata schema for cloacina packages.
///
/// This struct defines the required and the optional fields of the
/// `[metadata]` section of the `package.toml` of a package. The loader
/// validates it at load time, with `PackageManifest<CloacinaMetadata>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloacinaMetadata {
    /// Name of the workflow. Optional: Rust packages get it from
    /// `#[workflow(name = "...")]`. Python packages still set it here.
    #[serde(default)]
    pub workflow_name: Option<String>,
    /// Name of the computation graph. Python computation graph packages use
    /// it. On the Python load path, it also tells a computation graph package
    /// from a workflow package. (T-E: replaces the old `package_type` field.)
    #[serde(default)]
    pub graph_name: Option<String>,
    /// Package language: "rust" or "python"
    pub language: String,
    /// Human-readable description
    #[serde(default)]
    pub description: Option<String>,
    /// Author information
    #[serde(default)]
    pub author: Option<String>,
    /// Minimum Python version (Python packages only, e.g., ">=3.11")
    #[serde(default)]
    pub requires_python: Option<String>,
    /// Python entry module (Python packages only, e.g., "workflow.tasks")
    #[serde(default)]
    pub entry_module: Option<String>,
    /// Reaction mode for computation graphs: "when_any" or "when_all"
    #[serde(default)]
    pub reaction_mode: Option<String>,
    /// Input strategy for computation graphs: "latest" or "sequential"
    #[serde(default)]
    pub input_strategy: Option<String>,
    /// Accumulator configuration overrides (from package.toml, merged with FFI defaults)
    #[serde(default)]
    pub accumulators: Vec<AccumulatorConfig>,
    /// Constructor providers that this package consumes (CLOACINA-T-0831). The
    /// key is the Cargo package name of the provider: the `from` that a
    /// `cloaca.constructor(...)` / `constructor!(...)` references. For PYTHON
    /// packages (no Cargo.toml), this is the AUTHORITATIVE list that the
    /// compiler resolves and puts in the package. Each value is a Cargo-style
    /// dependency spec (version string, or a path/git table). Rust packages do
    /// not need it: their Cargo.toml is the source of truth.
    #[serde(default)]
    pub providers: std::collections::HashMap<String, ProviderDep>,
    /// What `cloacinactl package build` put in `vendor/` (Python packages
    /// only, CLOACINA-T-1048): the Python version and the platforms. Absent
    /// when the package has no dependencies, or when a person filled
    /// `vendor/` by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendored: Option<crate::python_env::Vendored>,
    /// The source of the package (CLOACINA-T-1372): the repository, the
    /// commit and the package folder in the repository. It also tells whether
    /// the tree had uncommitted changes. `cloacinactl package pack` fills it
    /// inside a git checkout. Absent: the package says nothing of its source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PackageSource>,
    /// `[metadata.build]` (CLOACINA-T-1485): the CPU, the memory and the
    /// timeout of the build of the package, Rust or Python. Absent: the
    /// operator's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<crate::build_limits::BuildLimits>,
}

/// `[metadata] source` of `package.toml` (CLOACINA-T-1372). Each field is
/// optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageSource {
    /// The remote URL of the repository, with no credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The commit that `cloacinactl package pack` packed (`HEAD`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The package folder, from the repository root, with `/`. `.` is the
    /// root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `true` when the package folder had uncommitted changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirty: Option<bool>,
}

/// One `[metadata.providers]` dependency spec — a Cargo-style dependency
/// expression for a constructor provider (CLOACINA-T-0831).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProviderDep {
    /// `provider = "0.1"` — a crates.io version requirement.
    Version(String),
    /// `provider = { version = "0.1" }` / `{ path = "…" }` / `{ git = "…", tag = "…" }`
    /// — the escape hatches, mirroring Cargo dependency tables.
    Detailed {
        /// A version requirement.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        /// A path to the provider crate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// The URL of a git repository.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        git: Option<String>,
        /// A git tag.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        /// A git branch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        /// A git commit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rev: Option<String>,
    },
}

impl ProviderDep {
    /// Render this spec as the literal TOML dependency VALUE for a generated
    /// Cargo.toml (`"0.1"` or `{ path = "…" }`). So cargo resolves version,
    /// path and git providers the same way.
    pub fn to_toml_value(&self) -> String {
        match self {
            ProviderDep::Version(v) => format!("{v:?}"),
            ProviderDep::Detailed {
                version,
                path,
                git,
                tag,
                branch,
                rev,
            } => {
                let mut parts: Vec<String> = Vec::new();
                if let Some(v) = version {
                    parts.push(format!("version = {v:?}"));
                }
                if let Some(p) = path {
                    parts.push(format!("path = {p:?}"));
                }
                if let Some(g) = git {
                    parts.push(format!("git = {g:?}"));
                }
                if let Some(t) = tag {
                    parts.push(format!("tag = {t:?}"));
                }
                if let Some(b) = branch {
                    parts.push(format!("branch = {b:?}"));
                }
                if let Some(r) = rev {
                    parts.push(format!("rev = {r:?}"));
                }
                format!("{{ {} }}", parts.join(", "))
            }
        }
    }
}

/// Accumulator configuration from package.toml metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccumulatorConfig {
    /// Accumulator name (must match a name in the graph's react declaration)
    pub name: String,
    /// Accumulator type override: "passthrough", "stream", "batch"
    #[serde(default = "default_accumulator_type")]
    pub accumulator_type: String,
    /// Type-specific config (topic, group, flush_interval, etc.)
    #[serde(default)]
    pub config: std::collections::HashMap<String, String>,
}

fn default_accumulator_type() -> String {
    "passthrough".to_string()
}

impl CloacinaMetadata {
    /// Check if this package contains a workflow.
    /// (T-E: post-removal of `package_type`, "is workflow" is "not CG-only".)
    pub fn has_workflow(&self) -> bool {
        self.graph_name.is_none() || self.workflow_name.is_some()
    }

    /// Check if this package contains a computation graph.
    /// (T-E: post-removal of `package_type`, presence of `graph_name`
    /// signals a CG package on the Python load path. Rust packages get
    /// the actual signal from FFI metadata extraction.)
    pub fn has_computation_graph(&self) -> bool {
        self.graph_name.is_some()
    }

    /// Get the workflow name as a `&str`. Used by the cloacina-python
    /// loader to derive the workflow registry key from the manifest.
    pub fn effective_workflow_name(&self) -> Option<&str> {
        self.workflow_name.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_task_metadata_serde_round_trip() {
        let entry = TaskMetadataEntry {
            index: 0,
            id: "extract_data".to_string(),
            namespaced_id_template: "{tenant}::{pkg}::pipeline::extract_data".to_string(),
            dependencies: vec![],
            description: "Extract data from sources".to_string(),
            source_location: "src/lib.rs".to_string(),
            trigger_rules: "{\"type\":\"Always\"}".to_string(),
            requires_handle: false,
            retry_policy: "{\"max_attempts\":0}".to_string(),
            timeout_seconds: Some(600),
            pool: Some("large".to_string()),
            cpu: Some("4".to_string()),
            memory: Some("32Gi".to_string()),
            inline: true,
            priority: Some(2),
            workflow_priority: Some(7),
        };

        let json = serde_json::to_string(&entry).unwrap();
        let roundtrip: TaskMetadataEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.id, "extract_data");
        assert_eq!(roundtrip.index, 0);
        assert_eq!(roundtrip.retry_policy, "{\"max_attempts\":0}");
        assert_eq!(roundtrip.timeout_seconds, Some(600));
        // CLOACINA-T-1027: the pool, the requests and the inline mark.
        assert_eq!(roundtrip.pool.as_deref(), Some("large"));
        assert_eq!(roundtrip.cpu.as_deref(), Some("4"));
        assert_eq!(roundtrip.memory.as_deref(), Some("32Gi"));
        assert!(roundtrip.inline);
        let placement = roundtrip.placement();
        assert_eq!(placement.pool_name(), "large");
        assert_eq!(placement.cpu_millis(), Some(4000));
        assert_eq!(placement.memory_bytes(), Some(32 << 30));
        // CLOACINA-T-1045: the task's priority and its workflow's.
        assert_eq!(roundtrip.priority, Some(2));
        assert_eq!(roundtrip.workflow_priority, Some(7));
        assert_eq!(placement.priority, Some(2));
        assert_eq!(placement.workflow_priority, Some(7));
    }

    // CLOACINA-T-1027: metadata written before the placement fields existed
    // reads as "the pool `default`, no request, not inline".
    #[test]
    fn task_metadata_without_placement_fields_reads_as_the_default() {
        let json = r#"{"index":0,"id":"t","namespaced_id_template":"x","dependencies":[],
            "description":"d","source_location":"s"}"#;
        let entry: TaskMetadataEntry = serde_json::from_str(json).unwrap();
        // CLOACINA-T-1045: a package built before priorities declares none:
        // the task takes its workflow's priority, and the workflow has the
        // default.
        assert_eq!(entry.priority, None);
        assert_eq!(entry.workflow_priority, None);
        assert_eq!(entry.pool, None);
        assert_eq!(entry.cpu, None);
        assert_eq!(entry.memory, None);
        assert!(!entry.inline);
        assert!(entry.placement().is_default());
    }

    #[test]
    fn test_package_tasks_metadata_serde_round_trip() {
        let metadata = PackageTasksMetadata {
            workflow_name: "analytics_pipeline".to_string(),
            package_name: "analytics-pkg".to_string(),
            package_description: Some("Analytics workflow".to_string()),
            package_author: Some("Team".to_string()),
            workflow_fingerprint: Some("sha256:abc123".to_string()),
            graph_data_json: None,
            tasks: vec![TaskMetadataEntry {
                index: 0,
                id: "step_one".to_string(),
                namespaced_id_template: "{tenant}::{pkg}::analytics::step_one".to_string(),
                dependencies: vec![],
                description: "First step".to_string(),
                source_location: "src/lib.rs".to_string(),
                trigger_rules: "{\"type\":\"Always\"}".to_string(),
                requires_handle: false,
                retry_policy: String::new(),
                timeout_seconds: None,
                pool: None,
                cpu: None,
                memory: None,
                inline: false,
                priority: None,
                workflow_priority: None,
            }],
            triggers: Vec::new(),
            reactor_subscriptions: vec![ReactorSubscriptionDecl {
                reactor: "pricing".to_string(),
                when: Some("payload.price > 100".to_string()),
            }],
        };

        let json = serde_json::to_string(&metadata).unwrap();
        let roundtrip: PackageTasksMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.workflow_name, "analytics_pipeline");
        assert_eq!(roundtrip.tasks.len(), 1);
        assert_eq!(
            roundtrip.reactor_subscriptions,
            metadata.reactor_subscriptions
        );
    }

    /// CLOACINA-T-1224: metadata written before reactor subscriptions reads
    /// as none.
    #[test]
    fn package_tasks_metadata_without_reactor_subscriptions_reads_as_none() {
        let json = r#"{"workflow_name":"wf","package_name":"pkg","package_description":null,
            "package_author":null,"workflow_fingerprint":null,"graph_data_json":null,
            "tasks":[],"triggers":["nightly"]}"#;
        let metadata: PackageTasksMetadata = serde_json::from_str(json).unwrap();
        assert_eq!(metadata.triggers, vec!["nightly"]);
        assert!(metadata.reactor_subscriptions.is_empty());
    }

    #[test]
    fn test_task_execution_request_round_trip() {
        let mut secrets = std::collections::BTreeMap::new();
        secrets.insert(
            "oncall_api".to_string(),
            std::collections::BTreeMap::from([("token".to_string(), "v".to_string())]),
        );
        let request = TaskExecutionRequest {
            task_name: "extract_data".to_string(),
            context_json: r#"{"key": "value"}"#.to_string(),
            resolved_secrets: secrets,
            task_execution_id: "11111111-1111-4111-8111-111111111111".to_string(),
            log_context: 7,
        };

        let json = serde_json::to_string(&request).unwrap();
        let roundtrip: TaskExecutionRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.task_name, "extract_data");
        assert_eq!(roundtrip.log_context, 7);
        assert_eq!(
            roundtrip.resolved_secrets["oncall_api"]["token"],
            "v".to_string()
        );
        // Debug must render NAMES only — never a secret value.
        let dbg = format!("{request:?}");
        assert!(dbg.contains("oncall_api"));
        assert!(!dbg.contains("\"v\""));
    }

    #[test]
    fn test_task_execution_result_success() {
        let result = TaskExecutionResult {
            success: true,
            context_json: Some(r#"{"updated": true}"#.to_string()),
            error: None,
            removed_keys: vec!["draft".to_string()],
        };

        let json = serde_json::to_string(&result).unwrap();
        let roundtrip: TaskExecutionResult = serde_json::from_str(&json).unwrap();
        assert!(roundtrip.success);
        assert!(roundtrip.context_json.is_some());
        assert!(roundtrip.error.is_none());
        assert_eq!(roundtrip.removed_keys, ["draft"]);
    }

    #[test]
    fn test_task_execution_result_failure() {
        let result = TaskExecutionResult {
            success: false,
            context_json: None,
            error: Some("Task panicked".to_string()),
            removed_keys: Vec::new(),
        };

        let json = serde_json::to_string(&result).unwrap();
        let roundtrip: TaskExecutionResult = serde_json::from_str(&json).unwrap();
        assert!(!roundtrip.success);
        assert!(roundtrip.error.is_some());
    }

    #[test]
    fn test_cloacina_metadata_rust_from_toml() {
        let toml_str = r#"
            workflow_name = "analytics_pipeline"
            language = "rust"
            description = "Data analytics workflow"
            author = "Analytics Team"
        "#;

        let metadata: CloacinaMetadata = toml::from_str(toml_str).unwrap();
        assert_eq!(
            metadata.workflow_name.as_deref(),
            Some("analytics_pipeline")
        );
        assert_eq!(metadata.language, "rust");
        assert_eq!(
            metadata.description.as_deref(),
            Some("Data analytics workflow")
        );
        assert!(metadata.requires_python.is_none());
        assert!(metadata.entry_module.is_none());
    }

    #[test]
    fn test_cloacina_metadata_python_from_toml() {
        let toml_str = r#"
            workflow_name = "etl_pipeline"
            language = "python"
            description = "Python ETL workflow"
            requires_python = ">=3.11"
            entry_module = "workflow.tasks"
        "#;

        let metadata: CloacinaMetadata = toml::from_str(toml_str).unwrap();
        assert_eq!(metadata.workflow_name.as_deref(), Some("etl_pipeline"));
        assert_eq!(metadata.language, "python");
        assert_eq!(metadata.requires_python.as_deref(), Some(">=3.11"));
        assert_eq!(metadata.entry_module.as_deref(), Some("workflow.tasks"));
    }

    #[test]
    fn test_cloacina_metadata_vendored_record_from_toml() {
        let toml_str = r#"
            workflow_name = "etl_pipeline"
            language = "python"
            requires_python = ">=3.11"

            [vendored]
            python_version = "3.11"
            platforms = ["aarch64-linux", "x86_64-linux"]
            native = true
            lock_file = "requirements.lock"
        "#;
        let metadata: CloacinaMetadata = toml::from_str(toml_str).unwrap();
        let vendored = metadata.vendored.clone().unwrap();
        assert_eq!(vendored.python_version, "3.11");
        assert_eq!(vendored.platforms, vec!["aarch64-linux", "x86_64-linux"]);
        assert!(vendored.native);
        assert_eq!(vendored.lock_file.as_deref(), Some("requirements.lock"));

        // The record survives a write and a read; a manifest with no record
        // writes no `vendored` key.
        let text = toml::to_string(&metadata).unwrap();
        let back: CloacinaMetadata = toml::from_str(&text).unwrap();
        assert_eq!(back.vendored, Some(vendored));
        let plain: CloacinaMetadata = toml::from_str("language = \"python\"").unwrap();
        assert!(plain.vendored.is_none());
        assert!(!toml::to_string(&plain).unwrap().contains("vendored"));
    }

    /// CLOACINA-T-1372: `[metadata] source` reads, writes and reads back;
    /// each field is optional; the parser refuses an unknown key in it.
    #[test]
    fn test_cloacina_metadata_source_round_trip() {
        let toml_str = r#"
            workflow_name = "etl"
            language = "python"

            [source]
            repository = "https://git.example.com/team/jobs.git"
            commit = "0123456789abcdef0123456789abcdef01234567"
            path = "packages/etl"
            dirty = true
        "#;
        let metadata: CloacinaMetadata = toml::from_str(toml_str).unwrap();
        let source = metadata.source.clone().unwrap();
        assert_eq!(
            source.repository.as_deref(),
            Some("https://git.example.com/team/jobs.git")
        );
        assert_eq!(source.path.as_deref(), Some("packages/etl"));
        assert_eq!(source.dirty, Some(true));
        let text = toml::to_string(&metadata).unwrap();
        let back: CloacinaMetadata = toml::from_str(&text).unwrap();
        assert_eq!(back.source, Some(source));

        let partial: CloacinaMetadata =
            toml::from_str("language = \"rust\"\nsource = { commit = \"abc\" }").unwrap();
        let partial = partial.source.unwrap();
        assert_eq!(partial.commit.as_deref(), Some("abc"));
        assert_eq!(partial.repository, None);
        assert_eq!(partial.dirty, None);

        let plain: CloacinaMetadata = toml::from_str("language = \"rust\"").unwrap();
        assert!(plain.source.is_none());
        assert!(!toml::to_string(&plain).unwrap().contains("source"));

        let err = toml::from_str::<CloacinaMetadata>(
            "language = \"rust\"\nsource = { branch = \"main\" }",
        )
        .unwrap_err();
        assert!(err.to_string().contains("branch"), "{err}");
    }

    #[test]
    fn test_cloacina_metadata_minimal_rust() {
        let toml_str = r#"
            workflow_name = "simple_workflow"
            language = "rust"
        "#;

        let metadata: CloacinaMetadata = toml::from_str(toml_str).unwrap();
        assert_eq!(metadata.workflow_name.as_deref(), Some("simple_workflow"));
        assert_eq!(metadata.language, "rust");
        assert!(metadata.description.is_none());
    }

    #[test]
    fn test_cloacina_metadata_missing_language_fails() {
        let toml_str = r#"
            workflow_name = "no_language"
        "#;

        let result = toml::from_str::<CloacinaMetadata>(toml_str);
        assert!(result.is_err(), "Missing language field should fail");
    }

    #[test]
    fn test_cloacina_metadata_workflow_classification() {
        // T-E / COLLIERY-I-0101: post-removal of `package_type`, has_workflow() /
        // has_computation_graph() are derived from the presence of
        // workflow_name / graph_name. A package with only workflow_name is
        // a workflow; one with only graph_name is a CG; one with both is
        // both.
        let toml_str = r#"
            workflow_name = "legacy_workflow"
            language = "rust"
        "#;
        let metadata: CloacinaMetadata = toml::from_str(toml_str).unwrap();
        assert!(metadata.has_workflow());
        assert!(!metadata.has_computation_graph());
    }

    #[test]
    fn test_cloacina_metadata_computation_graph_from_toml() {
        let toml_str = r#"
            graph_name = "market_maker"
            language = "rust"
            reaction_mode = "when_any"
            input_strategy = "latest"
        "#;

        let metadata: CloacinaMetadata = toml::from_str(toml_str).unwrap();
        assert!(metadata.has_computation_graph());
        assert_eq!(metadata.graph_name.as_deref(), Some("market_maker"));
        assert_eq!(metadata.reaction_mode.as_deref(), Some("when_any"));
        assert!(metadata.workflow_name.is_none());
    }

    #[test]
    fn test_cloacina_metadata_legacy_package_type_rejected() {
        // T-E / COLLIERY-I-0101: deny_unknown_fields makes legacy `package_type` a
        // hard error at the deserializer; the reconciler rewraps with a
        // friendly migration message.
        let toml_str = r#"
            package_type = ["computation_graph"]
            workflow_name = "x"
            language = "rust"
        "#;
        let err = toml::from_str::<CloacinaMetadata>(toml_str).unwrap_err();
        assert!(
            err.to_string().contains("package_type"),
            "expected error to name `package_type`, got: {}",
            err
        );
    }

    #[test]
    fn test_cloacina_metadata_legacy_triggers_rejected() {
        let toml_str = r#"
            workflow_name = "x"
            language = "rust"

            [[triggers]]
            name = "t"
            workflow = "x"
            poll_interval = "5s"
            allow_concurrent = false
        "#;
        let err = toml::from_str::<CloacinaMetadata>(toml_str).unwrap_err();
        assert!(
            err.to_string().contains("triggers"),
            "expected error to name `triggers`, got: {}",
            err
        );
    }

    #[test]
    fn test_graph_package_metadata_round_trip() {
        let metadata = GraphPackageMetadata {
            graph_name: "market_maker".to_string(),
            package_name: "mm-pkg".to_string(),
            reaction_mode: "when_any".to_string(),
            input_strategy: "latest".to_string(),
            accumulators: vec![
                AccumulatorDeclarationEntry {
                    name: "orderbook".to_string(),
                    accumulator_type: "stream".to_string(),
                    config: [("topic".to_string(), "market.orderbook".to_string())]
                        .into_iter()
                        .collect(),
                },
                AccumulatorDeclarationEntry {
                    name: "pricing".to_string(),
                    accumulator_type: "passthrough".to_string(),
                    config: std::collections::HashMap::new(),
                },
            ],
            trigger_reactor: None,
            graph_data_json: None,
        };

        let json = serde_json::to_string(&metadata).unwrap();
        let roundtrip: GraphPackageMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.graph_name, "market_maker");
        assert_eq!(roundtrip.accumulators.len(), 2);
        assert_eq!(roundtrip.accumulators[0].accumulator_type, "stream");
        assert_eq!(
            roundtrip.accumulators[0].config.get("topic").unwrap(),
            "market.orderbook"
        );
    }

    #[test]
    fn test_graph_execution_request_round_trip() {
        let request = GraphExecutionRequest {
            cache: [("alpha".to_string(), r#"{"value": 42.0}"#.to_string())]
                .into_iter()
                .collect(),
        };

        let json = serde_json::to_string(&request).unwrap();
        let roundtrip: GraphExecutionRequest = serde_json::from_str(&json).unwrap();
        assert!(roundtrip.cache.contains_key("alpha"));
    }

    #[test]
    fn test_graph_execution_result_round_trip() {
        let result = GraphExecutionResult {
            success: true,
            terminal_outputs_json: Some(vec![r#"{"published": true}"#.to_string()]),
            error: None,
        };

        let json = serde_json::to_string(&result).unwrap();
        let roundtrip: GraphExecutionResult = serde_json::from_str(&json).unwrap();
        assert!(roundtrip.success);
        assert_eq!(roundtrip.terminal_outputs_json.unwrap().len(), 1);
    }
}
