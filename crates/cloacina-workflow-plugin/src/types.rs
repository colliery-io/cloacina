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
//! These types are serialized/deserialized by fidius automatically —
//! no manual `#[repr(C)]` structs or `CStr` handling needed.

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
    /// Serialized trigger-rules JSON for conditional execution (CLOACI-T-0721).
    /// Carries the task's `trigger_rules()` across the cdylib FFI boundary so
    /// packaged workflows honour conditional execution / skips — without it the
    /// host's `DynamicLibraryTask` defaulted every task to `Always`. Defaults to
    /// `{"type":"Always"}` for packages built before this field existed.
    #[serde(default = "default_trigger_rules")]
    pub trigger_rules: String,
    /// CLOACI-T-0897: whether this task takes a `TaskHandle` parameter.
    ///
    /// The executor gates the ENTIRE handle path on `Task::requires_handle()`,
    /// and the host-side `DynamicLibraryTask` has no way to know — the flag
    /// lives in the packaged `Task` impl, on the far side of the FFI boundary.
    /// Without carrying it here, every packaged task reports the trait default
    /// (`false`), so no handle is built, nothing is registered for deferral,
    /// and `defer_until` fails with `TASK_NOT_RUNNING`.
    ///
    /// Defaults to `false` for packages built before this field existed, which
    /// is correct: they could not have used a handle anyway.
    #[serde(default)]
    pub requires_handle: bool,
    /// CLOACINA-T-1014: the task's `RetryPolicy`, as JSON.
    ///
    /// The policy is built by `#[task(retry_attempts = .., ..)]` inside the
    /// package. Without it here the host's `DynamicLibraryTask` gave every
    /// packaged task the default policy (3 attempts, all errors), so
    /// `retry_attempts = 0` and `retry_condition = "never"` did nothing.
    /// Kept as a JSON string, like `trigger_rules`: the policy's enums are
    /// tagged, which the positional wire format cannot carry.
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

/// Default trigger-rules JSON (`Always`) for back-compat deserialization of
/// packages built before `trigger_rules` was carried in the metadata.
fn default_trigger_rules() -> String {
    "{\"type\":\"Always\"}".to_string()
}

/// One injectable surface's declared input interface (CLOACI-I-0128). Carried
/// over a dedicated FFI entrypoint (`get_input_interface`), separate from the
/// `PackageTasksMetadata` wire struct so the per-task metadata ABI is untouched.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputInterfaceEntry {
    /// `"workflow"`, `"accumulator"`, or `"reactor"`.
    pub surface_kind: String,
    /// The surface's name (workflow name, accumulator/source name, reactor name).
    pub surface_name: String,
    /// JSON array of `cloacina_api_types::InputSlot`, serialized. Kept as a
    /// string so the fidius wire stays simple; the host parses it.
    pub slots_json: String,
}

/// Descriptor returned by the optional `get_input_interface()` plugin method
/// (method index 9, since interface version 3) — the declared input interfaces
/// for every injectable surface in the package (CLOACI-I-0128).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InputInterfaceDescriptor {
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
    /// Names of triggers this workflow subscribes to. Sourced from the
    /// `#[workflow(triggers = [...])]` macro arg. The reconciler binds
    /// each named trigger → this workflow at load time. (T-A)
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

/// One reactor a workflow subscribes to (CLOACINA-T-1224): each fire of the
/// reactor starts the workflow, when the CEL condition `when` holds (no
/// condition: every fire).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactorSubscriptionDecl {
    /// The reactor name.
    pub reactor: String,
    /// The CEL condition, with the variables `payload`, `reactor` and
    /// `tenant`. Checked when the package loads.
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
    /// CLOACI-T-0895: secrets the host resolved for this invocation, keyed by
    /// CONCRETE secret name → `{field: value}`. A resolver object cannot cross
    /// the plugin boundary, so the host resolves every `{"$secret"}`-referenced
    /// secret up front and ships the VALUES; the plugin shell attaches them to
    /// the rebuilt execution scope via `MapSecretResolver` so
    /// `context.secret(...)` works identically inside the package. Empty when
    /// the task references no secrets. Never logged, never serialized into the
    /// durable context.
    pub resolved_secrets:
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    /// CLOACI-T-0897: the running task's execution UUID, as a string.
    ///
    /// A packaged task that calls `handle.defer_until(..)` must name itself
    /// when it calls back into the host — the host has no other way to know
    /// WHICH of many concurrent tasks is asking for its slot to be released.
    /// The plugin shell installs it for the duration of the invocation.
    ///
    /// Empty when the host did not supply one; the packaged `TaskHandle` then
    /// refuses to exist rather than deferring against an anonymous task.
    #[serde(default)]
    pub task_execution_id: String,
    /// CLOACINA-T-1310: the host's log context for this call. The package
    /// sends it with each log line, so the host writes the line in the span
    /// of the task, also from a thread of the package's own runtime. 0: the
    /// span current on the calling thread.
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
    /// Name of the reactor this graph is bound to. `Some(name)` opts into
    /// shared-reactor binding — multiple graph packages naming the same
    /// reactor share a single reactor instance in the runtime (T-0544
    /// fan-out). `None` (today's bundled-form default) gets a per-graph
    /// synthesized reactor name with 1:1 lifecycle. `#[serde(default)]`
    /// keeps this backward compatible with packages built before T-0544 M5.
    #[serde(default)]
    pub trigger_reactor: Option<String>,
    /// Serialized node/edge topology of the graph, as JSON
    /// `{"nodes":[{"id","inputs":[..]}],"edges":[{"from","to","label":null|"Variant"}]}`.
    /// Emitted by the `#[computation_graph]` macro (Rust) or the Python graph
    /// builder, so the API/UI can render the CG DAG. `None`/empty for packages
    /// predating topology emission. (CLOACI-T-0673)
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
    /// Accumulator type: "passthrough", "stream", "polling", "batch"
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

/// Metadata for a single reactor declared by this package, returned by
/// `get_reactor_metadata()`. Mirrors `GraphPackageMetadata` shape: the
/// reactor publishes accumulators and a reaction mode that downstream
/// computation graphs (in this or other packages) can subscribe to by name.
/// (T-A — I-0102)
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
    /// every accumulator. Last field: the FFI wire is positional bincode
    /// (interface version 8). `default` reads a stored package document
    /// written before the field.
    #[serde(default)]
    pub criteria_accumulators: Vec<String>,
    /// The provider member that decides when this reactor fires
    /// (`#[reactor(from = .., constructor = ..)]` in a packaged build,
    /// CLOACINA-T-1292). `None`: the declared criteria decide. Last field: the
    /// FFI wire is positional bincode (interface version 8, not released).
    #[serde(default)]
    pub member: Option<ProviderMemberRef>,
}

/// Metadata for a single `constructor!(...)` DAG node declared by a PACKAGED
/// workflow, returned by `get_constructor_metadata()` (CLOACI-T-0832). The
/// packaged cdylib can't link the WASM constructor loader, so it publishes this
/// declaration and the server resolves it via
/// `load_constructor_node(.., GrantSpec::from_pairs(grants))` — injecting the
/// resulting task node into the rebuilt workflow DAG. The capability `grants`
/// (CLOACI-T-0834) ride along and are enforced through the same fidius two-key
/// gate as the embedded path.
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
    /// bound by name. Each value is a JSON **string** (not `serde_json::Value`):
    /// this type crosses the fidius bincode wire, and `Value`'s `deserialize_any`
    /// is unsupported there — the host parses each value back with
    /// `serde_json::from_str` before binding.
    pub config: Vec<(String, String)>,
    /// Tenant capability grants as raw `(kind, patterns)` pairs.
    pub grants: Vec<(String, Vec<String>)>,
    /// Upstream DAG node ids this constructor depends on.
    pub dependencies: Vec<String>,
}

/// Metadata entry for a single trigger-less computation graph declared
/// by this package, returned by `get_triggerless_graph_metadata()`.
/// `terminal_node_names` mirrors the field on
/// `TriggerlessGraphRegistration` so the host's
/// `register_triggerless_graph` registration carries the same
/// ordering — workflow tasks invoke the graph and write each terminal
/// output into context under the corresponding name. (T-0553 follow-up
/// — Trigger-less CG FFI bridge)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerlessGraphMetadataEntry {
    /// Graph name (the `#[computation_graph]` mod name).
    pub name: String,
    /// Cargo package name (sourcing context for diagnostics).
    pub package_name: String,
    /// Terminal node names in declaration order. The host adapter uses
    /// this when registering the graph into the scoped Runtime so
    /// `#[task(invokes = computation_graph(...))]` writes the right
    /// keys back into context after invocation.
    pub terminal_node_names: Vec<String>,
}

/// Request to invoke a trigger-less computation graph from the host
/// across the FFI boundary. The host's `FfiTriggerlessGraph` adapter
/// sends one of these per workflow-task invocation. (T-0553 follow-up
/// — Trigger-less CG FFI bridge)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerlessGraphInvokeRequest {
    /// Inventory-registered graph name to invoke.
    pub graph_name: String,
    /// Serialized `Context<serde_json::Value>` carrying inputs.
    pub context_json: String,
}

/// Result of a cross-FFI trigger-less graph invocation. Mirrors
/// `GraphResult::Completed { outputs }` / `GraphResult::Error(...)` in
/// a wire-format-friendly shape: terminal outputs ride as a JSON string
/// (see `terminal_outputs_json`). The host's `FfiTriggerlessGraph` reconstructs
/// `GraphResult` from this. (T-0553 follow-up — Trigger-less CG FFI bridge)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerlessGraphInvokeResult {
    /// `true` if the cdylib's graph_fn returned `Completed { .. }`,
    /// `false` if it returned `Error(_)`. When `error` is set, this
    /// field is meaningless.
    pub success: bool,
    /// Serialized terminal outputs: a JSON object keyed by the name of
    /// the terminal node that gave each output, with no entry for a
    /// terminal that did not run (CLOACINA-T-1263); or, when the graph
    /// run gives no names, a JSON array indexed by `terminal_node_names`.
    /// `None` for graphs that don't return any terminal output values
    /// (the typical packaged shape).
    pub terminal_outputs_json: Option<String>,
    /// When the cdylib's graph_fn returned `Error(_)` or the named
    /// graph wasn't found in inventory, this carries a description.
    pub error: Option<String>,
}

/// Request to invoke a trigger's `poll()` from the host across the FFI
/// boundary. Used by the reconciler to drive trigger polling without
/// relying on `inventory` crossing the cdylib linker boundary (which
/// fails when fixtures/example crates are independently-compiled
/// workspaces). The host's `FfiTriggerImpl` adapter sends one of these
/// per scheduled poll. (T-0553 follow-up — Trigger FFI bridge)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerInvokeRequest {
    /// Inventory-registered trigger name to poll.
    pub trigger_name: String,
    /// The trigger's last cursor as JSON text, or `None` when it has none
    /// (CLOACINA-T-1308). Last field: the wire form is positional.
    pub cursor_json: Option<String>,
}

/// Result of a cross-FFI trigger poll. Mirrors `cloacina_workflow::TriggerResult`
/// but in a wire-format-friendly shape: the `Context` becomes a JSON
/// string so it can travel through the bincode boundary. The host's
/// `FfiTriggerImpl::poll` reconstructs `TriggerResult` from this. (T-0553
/// follow-up — Trigger FFI bridge)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerInvokeResult {
    /// `true` if the trigger returned `Fire(_)`, `false` if it returned
    /// `Skip`. When `error` is set, this field is meaningless.
    pub fire: bool,
    /// Serialized `Context<serde_json::Value>` for the `Fire(Some(ctx))`
    /// case. `None` for `Fire(None)` and `Skip`.
    pub context_json: Option<String>,
    /// When the cdylib's `poll()` returned `Err(_)` or could not find the
    /// requested trigger by name, this carries a description. The host
    /// converts it to `TriggerError::PollError` so the polling supervisor
    /// can log + back off.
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
    /// (no change), or `error` is set.
    pub value_json: Option<String>,
    /// Why the poll gave no value: the package has no polling accumulator of
    /// the name, the poll function panicked, the poll passed its time limit,
    /// or its value is not JSON. The host logs it and polls again at the next
    /// interval.
    pub error: Option<String>,
}

/// Metadata for a single trigger declared by this package, returned by
/// `get_trigger_metadata()`. The reconciler routes cron-shaped triggers
/// (`cron_expression.is_some()`) to the cron scheduler and custom-poll
/// triggers to the runtime trigger registry. (T-A — I-0102)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerPackageMetadata {
    /// Trigger name.
    pub name: String,
    /// Target workflow this trigger fires — the `#[trigger(on = "...")]`
    /// binding. For cron triggers the reconciler registers the schedule against
    /// THIS workflow, not `name` (which is just the trigger's identity).
    /// `#[serde(default)]` keeps older package metadata (pre-CLOACI-T-0669,
    /// without this field) deserializable. Empty falls back to `name`.
    #[serde(default)]
    pub workflow_name: String,
    /// Cargo package name (sourcing context for diagnostics).
    pub package_name: String,
    /// Polling interval as a humantime-parseable string (e.g., "5s", "1m").
    /// Ignored when `cron_expression.is_some()`.
    pub poll_interval: String,
    /// Cron expression (e.g., "*/10 * * * *"). When present, the reconciler
    /// routes this trigger to the cron scheduler.
    #[serde(default)]
    pub cron_expression: Option<String>,
    /// Whether concurrent executions are allowed.
    #[serde(default)]
    pub allow_concurrent: bool,
    /// IANA timezone the cron expression is evaluated in (the
    /// `#[trigger(timezone = "...")]` attribute). `None` means UTC. Only read
    /// when `cron_expression.is_some()`. (CLOACINA-T-1019)
    #[serde(default)]
    pub timezone: Option<String>,
    /// Catch-up policy of the cron schedule (the `#[trigger(catchup = "...")]`
    /// attribute): `"skip"` or `"run_all"`. `None` means the trigger declares
    /// none. Only read when `cron_expression.is_some()`. (CLOACINA-T-1020)
    #[serde(default)]
    pub catchup_policy: Option<String>,
    /// Limit on active runs of the cron schedule (the
    /// `#[trigger(max_active_runs = ...)]` attribute), 1 or more. `None`
    /// means the trigger declares none. Only read when
    /// `cron_expression.is_some()`. (CLOACINA-T-1020)
    #[serde(default)]
    pub max_active_runs: Option<u32>,
    /// The provider member this trigger runs (`#[trigger(from = .., constructor
    /// = ..)]`, CLOACINA-T-1292). `None`: the package's own trigger code, polled
    /// through `invoke_trigger_poll`. `Some`: the host loads the member from the
    /// package's bundled providers and polls it. Last field: the FFI wire is
    /// positional bincode (interface version 8, not released). `default` reads a
    /// stored package document written before the field.
    #[serde(default)]
    pub member: Option<ProviderMemberRef>,
    /// The time limit of one poll, as `"<n>ms"` (the `#[trigger(poll_timeout
    /// = "..")]` attribute of a trigger that a provider member runs,
    /// CLOACINA-T-1306). `None`: the trigger sets none; a member trigger then
    /// has 60 s. Last field: the FFI wire is positional bincode (interface
    /// version 8, not released). `default` reads a stored package document
    /// written before the field.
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
/// This struct defines what fields are required/optional in the `[metadata]`
/// section of a package's `package.toml`. Validated at load time
/// via `PackageManifest<CloacinaMetadata>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloacinaMetadata {
    /// Name of the workflow. Optional — Rust packages source this from
    /// `#[workflow(name = "...")]`; Python packages still set it here.
    #[serde(default)]
    pub workflow_name: Option<String>,
    /// Name of the computation graph. Used by Python CG packages and as
    /// the signal that distinguishes CG from workflow packages on the
    /// Python load path. (T-E: replaces the old `package_type` field.)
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
    /// Constructor providers this package consumes (CLOACI-T-0831), keyed by the
    /// provider's Cargo package name — the `from` a `cloaca.constructor(...)` /
    /// `constructor!(...)` references. For PYTHON packages (no Cargo.toml) this is
    /// the AUTHORITATIVE list the compiler resolves + bundles; each value is a
    /// Cargo-style dependency spec (version string, or a path/git table). Rust
    /// packages don't need it (their Cargo.toml is the source of truth).
    #[serde(default)]
    pub providers: std::collections::HashMap<String, ProviderDep>,
    /// What `cloacinactl package build` put in `vendor/` (Python packages
    /// only, CLOACINA-T-1048): the Python version and the platforms. Absent
    /// when the package has no dependencies, or `vendor/` is filled by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendored: Option<crate::python_env::Vendored>,
    /// Where the package came from (CLOACINA-T-1372): the repository, the
    /// commit, the package folder in the repository and whether the tree had
    /// changes that were not committed. `cloacinactl package pack` fills it
    /// inside a git checkout. Absent: the package says nothing of its source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PackageSource>,
}

/// `[metadata] source` of `package.toml` (CLOACINA-T-1372). Each field is
/// optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageSource {
    /// The remote URL of the repository, with no credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The commit the package was packed from (`HEAD`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The package folder, from the repository root, with `/`. `.` is the
    /// root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `true` when the package folder had changes that were not committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirty: Option<bool>,
}

/// One `[metadata.providers]` dependency spec — a Cargo-style dependency
/// expression for a constructor provider (CLOACI-T-0831).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProviderDep {
    /// `provider = "0.1"` — a crates.io version requirement.
    Version(String),
    /// `provider = { version = "0.1" }` / `{ path = "…" }` / `{ git = "…", tag = "…" }`
    /// — the escape hatches, mirroring Cargo dependency tables.
    Detailed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        git: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rev: Option<String>,
    },
}

impl ProviderDep {
    /// Render this spec as the literal TOML dependency VALUE for a synthesized
    /// Cargo.toml (`"0.1"` or `{ path = "…" }`), so version/path/git providers
    /// resolve uniformly through cargo.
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
        };

        let json = serde_json::to_string(&result).unwrap();
        let roundtrip: TaskExecutionResult = serde_json::from_str(&json).unwrap();
        assert!(roundtrip.success);
        assert!(roundtrip.context_json.is_some());
        assert!(roundtrip.error.is_none());
    }

    #[test]
    fn test_task_execution_result_failure() {
        let result = TaskExecutionResult {
            success: false,
            context_json: None,
            error: Some("Task panicked".to_string()),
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
    /// each field is optional; an unknown key in it is refused.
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
        // T-E / I-0102: post-removal of `package_type`, has_workflow() /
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
        // T-E / I-0102: deny_unknown_fields makes legacy `package_type` a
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
