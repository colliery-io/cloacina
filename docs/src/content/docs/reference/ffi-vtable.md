---
title: "FFI Vtable Reference"
description: "Method-by-method specification of the CloacinaPlugin FFI vtable: indices 0-10, interface version 8, optional-since semantics, and wire types."
sidebar:
  order: 31
---

A Rust package (a `.cloacina` archive) exports a fixed foreign function
interface (FFI) vtable. The host calls each method by its **position
index**. The `CloacinaPlugin` trait in
`crates/cloacina-workflow-plugin/src/lib.rs` declares the vtable.

fidius dispatches the calls at run time. fidius is the plugin framework
that Cloacina uses to load shared libraries and to call them by index. It
is on crates.io as the crates `fidius`, `fidius-core` and `fidius-host`.
The host side uses `fidius-host`. The plugin side uses `fidius-core`.

The fidius crates own the application binary interface (ABI):

- the descriptor layout (`PluginDescriptor` and `PluginRegistry`)
- the descriptor magic bytes `FIDIUS\0\0`
- the FNV-1a `interface_hash` of the trait shape
- the wire format, which is **bincode**

`cloacina-workflow-plugin` exports the method indices as constants:

```rust
pub const METHOD_GET_TASK_METADATA: usize = 0;
pub const METHOD_EXECUTE_TASK: usize = 1;
pub const METHOD_GET_GRAPH_METADATA: usize = 2;
pub const METHOD_EXECUTE_GRAPH: usize = 3;
pub const METHOD_GET_REACTOR_METADATA: usize = 4;
pub const METHOD_GET_TRIGGER_METADATA: usize = 5;
pub const METHOD_INVOKE_TRIGGER_POLL: usize = 6;
pub const METHOD_GET_TRIGGERLESS_GRAPH_METADATA: usize = 7;
pub const METHOD_INVOKE_TRIGGERLESS_GRAPH: usize = 8;
pub const METHOD_GET_INPUT_INTERFACE: usize = 9;
pub const METHOD_GET_CONSTRUCTOR_METADATA: usize = 10;
```

The trait and the constants are in the same file. Thus a change to the
method order and a change to the constants go in the same diff.
`cloacina::computation_graph::packaging_bridge` re-exports all the
constants except `METHOD_GET_INPUT_INTERFACE`.

## Method Index 0 — `get_task_metadata`

| | |
|---|---|
| Wire input | `()` |
| Wire output | `Result<PackageTasksMetadata, PluginError>` |
| Optional since | — (always present) |

This method returns the task catalog of the package. For each task, the
catalog gives its namespace, its dependencies, its description and its
source location. The reconciler calls this method at load time, in step 6
of the [reconciler pipeline](../../explanation/service/reconciler-pipeline/).
For each task, it registers a `DynamicLibraryTask` constructor in the host
`Runtime`.

`PackageTasksMetadata` has these fields: `workflow_name`, `package_name`,
`package_description`, `package_author`, `workflow_fingerprint`,
`graph_data_json`, `tasks`, `triggers` and `reactor_subscriptions`.
`reactor_subscriptions` is the list of reactors the workflow subscribes to,
each a `ReactorSubscriptionDecl` with `reactor` (`String`) and `when`
(`Option<String>`, a CEL condition). The reconciler writes one subscription
row for each at load.

The wire format is positional. Each `TaskMetadataEntry` has these fields,
in this order:

| Field | Type | Meaning |
|---|---|---|
| `index` | `u32` | The index of the task in the workflow. |
| `id` | `String` | The local task ID. |
| `namespaced_id_template` | `String` | The template of the namespaced ID. |
| `dependencies` | `Vec<String>` | The local IDs of the upstream tasks. |
| `description` | `String` | The task description. |
| `source_location` | `String` | The source file location. |
| `trigger_rules` | `String` | The trigger rules, as JSON. The default is `{"type":"Always"}`. |
| `requires_handle` | `bool` | `true` if the task takes a `TaskHandle`. |
| `retry_policy` | `String` | The `RetryPolicy` of the task, as JSON. An empty string means the default policy. |
| `timeout_seconds` | `Option<u64>` | The time limit of the task. `None` means the limit of the executor. |
| `pool` | `Option<String>` | The agent pool of the task. `None` means the pool `default`. |
| `cpu` | `Option<String>` | The CPU request, as a Kubernetes quantity. |
| `memory` | `Option<String>` | The memory request, as a Kubernetes quantity. |
| `inline` | `bool` | The value of `#[task(inline = true)]`. |
| `priority` | `Option<u8>` | The priority of the task, 0 (highest) to 10. `None` means the priority of the workflow. |
| `workflow_priority` | `Option<u8>` | The priority of the workflow of the task. `None` means the default, 5. |

The host's `DynamicLibraryTask` gets `retry_policy()` and `timeout()` from
`retry_policy` and `timeout_seconds`. Thus the server applies the
`retry_attempts`, `retry_condition` and `timeout_seconds` of a packaged
task. The host gets `placement()` from `pool`, `cpu`, `memory`, `inline`,
`priority` and `workflow_priority`. Thus the pool and the requests of a
packaged task go to the placement of the fleet.

## Method Index 1 — `execute_task`

| | |
|---|---|
| Wire input | `TaskExecutionRequest { task_name: String, context_json: String, resolved_secrets: BTreeMap<String, BTreeMap<String, String>>, task_execution_id: String }` |
| Wire output | `Result<TaskExecutionResult, PluginError>` (with `success: bool`, `context_json: Option<String>`, `error: Option<String>`) |
| Optional since | — |

This method runs a named task with a JSON context. The host calls it on a
`tokio::task::spawn_blocking` thread. The plugin runs the task on its own
tokio runtime. The `context_json` of the result holds the updated
context.

`resolved_secrets` holds the value of each secret that the context
references with `{"$secret"}`. The key is the concrete secret name. The
value is a map of `{field: value}`. A resolver object cannot cross the
plugin boundary. Thus the host resolves the secrets before the call. The
plugin shell then attaches the values through a `MapSecretResolver`, and
`context.secret(...)` works the same in the package.

The map is empty when the task references no secrets. The `Debug` output
of `TaskExecutionRequest` shows the secret names only, never the values.

`task_execution_id` is the UUID of the running task, as a string. A
packaged task that calls `handle.defer_until(..)` uses this ID when it
calls back into the host. If the ID is empty, the packaged `TaskHandle`
refuses to start.

## Method Index 2 — `get_graph_metadata`

| | |
|---|---|
| Wire input | `()` |
| Wire output | `Result<GraphPackageMetadata, PluginError>` |
| Optional since | — |

This method returns the metadata of the primary reactor-bound computation
graph of the package. The slot comes from the older model with one reactor
for each graph. Now, `#[reactor(...)]` declares a reactor on its own, and
a graph binds to it with `trigger = reactor("name")`. Refer to
[Reactor Lifecycle](../../explanation/service/reconciler-pipeline/).

`GraphPackageMetadata` has these fields:

- `graph_name` and `package_name`
- `reaction_mode`: `when_any` or `when_all`
- `input_strategy`: `latest` or `sequential`. The default is `latest`.
- `accumulators`: the accumulator declarations
- `trigger_reactor`: the name of the bound reactor, or `None`
- `graph_data_json`: the node and edge topology, as JSON, or `None`

A package with no graph returns a `PluginError`. The loader treats any
call error as "no primary graph".

## Method Index 3 — `execute_graph`

| | |
|---|---|
| Wire input | `GraphExecutionRequest { cache: HashMap<String, String> }` |
| Wire output | `Result<GraphExecutionResult, PluginError>` (with `success: bool`, `terminal_outputs_json: Option<Vec<String>>`, `error: Option<String>`) |
| Optional since | — |

This method runs the graph of the package with a snapshot of the
accumulator boundary values. The key of `cache` is the source name. The
value is the boundary value, as JSON. The host calls the method on a
`spawn_blocking` thread at each fire. `terminal_outputs_json` holds the
output of each terminal node, as JSON.

## Method Index 4 — `get_reactor_metadata`

| | |
|---|---|
| Wire input | `()` |
| Wire output | `Result<Vec<ReactorPackageMetadata>, PluginError>` |
| Optional since | **v2** |

This method returns the reactor declarations of the package. Each
`ReactorPackageMetadata` has `name`, `package_name`, `reaction_mode` and
`accumulators`. The reconciler treats `CallError::NotImplemented` and
`Ok(Vec::new())` the same: the package declares no reactors. It then skips
the reactor step for that package.

## Method Index 5 — `get_trigger_metadata`

| | |
|---|---|
| Wire input | `()` |
| Wire output | `Result<Vec<TriggerPackageMetadata>, PluginError>` |
| Optional since | **v2** |

This method returns the trigger declarations of the package. The
reconciler sends each entry with `cron_expression: Some(...)` to the cron
scheduler, through `CronWorkflowRegistrar`. For each other entry, the host
makes an `FfiTriggerImpl` adapter. The adapter sends `Trigger::poll()` to
the plugin through method 6.

Each `TriggerPackageMetadata` has these fields:

| Field | Type | Meaning |
|---|---|---|
| `name` | `String` | The trigger name. |
| `workflow_name` | `String` | The workflow that the trigger fires (`#[trigger(on = "...")]`). An empty value means `name`. |
| `package_name` | `String` | The Cargo package name. |
| `poll_interval` | `String` | The poll interval, for example `5s`. The host ignores it for a cron trigger. |
| `cron_expression` | `Option<String>` | The cron expression. |
| `allow_concurrent` | `bool` | `true` if concurrent executions are allowed. |
| `timezone` | `Option<String>` | The IANA timezone of the cron expression. `None` means UTC. |
| `catchup_policy` | `Option<String>` | `"skip"` or `"run_all"`, from `#[trigger(catchup = "...")]`. |
| `max_active_runs` | `Option<u32>` | The limit of active runs, from `#[trigger(max_active_runs = ...)]`. |

The host reads `timezone`, `catchup_policy` and `max_active_runs` only for
a cron trigger.

## Method Index 6 — `invoke_trigger_poll`

| | |
|---|---|
| Wire input | `TriggerInvokeRequest { trigger_name: String }` |
| Wire output | `Result<TriggerInvokeResult, PluginError>` (with `fire: bool`, `context_json: Option<String>`, `error: Option<String>`) |
| Optional since | **v2** |

This method polls a named trigger across the FFI boundary. The method is
necessary because `inventory` entries do not cross the linker boundary of
a shared library. Thus the host cannot make an `Arc<dyn Trigger>` from the
inventory of the plugin.

The `FfiTriggerImpl` adapter keeps the trigger metadata from
registration: the poll interval, the cron expression and the
`allow_concurrent` flag. Thus only the `poll()` call crosses the boundary
at each tick.

The host calls this method on a `tokio::task::spawn_blocking` thread. Thus
the synchronous fidius call does not block the async runtime of the host
while the `poll()` code runs. If the result has an `error`, the host returns
`TriggerError::PollError`.

## Method Index 7 — `get_triggerless_graph_metadata`

| | |
|---|---|
| Wire input | `()` |
| Wire output | `Result<Vec<TriggerlessGraphMetadataEntry>, PluginError>` |
| Optional since | **v2** |

This method returns the trigger-less computation graphs of the package. A
trigger-less graph has no reactor and uses no accumulator boundaries. A
workflow task invokes it directly, with
`#[task(invokes = computation_graph("graph_name"))]`.

Each entry has `name`, `package_name` and `terminal_node_names`. The
reconciler makes a host-side `TriggerlessGraphRegistration` adapter for
each entry. The adapter sends each invocation through method 8.

## Method Index 8 — `invoke_triggerless_graph`

| | |
|---|---|
| Wire input | `TriggerlessGraphInvokeRequest { graph_name: String, context_json: String }` |
| Wire output | `Result<TriggerlessGraphInvokeResult, PluginError>` (with `success: bool`, `terminal_outputs_json: Option<String>`, `error: Option<String>`) |
| Optional since | **v2** |

This method invokes a named trigger-less graph with a workflow context. It
uses the same pattern as method 6. The tokio runtime of the plugin runs
the graph, and the host gets the terminal outputs.
`terminal_outputs_json` is a JSON array in the order of
`terminal_node_names`.

## Method Index 9 — `get_input_interface`

| | |
|---|---|
| Wire input | `()` |
| Wire output | `Result<InputInterfaceDescriptor, PluginError>` (with `entries: Vec<InputInterfaceEntry>`) |
| Optional since | **v3** |

This method returns the declared **input interface** of the package: the
typed surfaces that a caller can inject values into. The workflow entry
holds the declared params of the workflow. The `accumulator` and `reactor`
entries hold their boundary slots.

Each `InputInterfaceEntry` is `{ surface_kind, surface_name, slots_json }`.
`slots_json` is a JSON array of `cloacina_api_types::InputSlot`, kept as a
string. The host parses it.

This method is separate from `TaskMetadataEntry` on purpose. A new field
in `TaskMetadataEntry` changes a struct that each package serializes. Thus
the interface has its own optional method, and the task metadata stays
the same.

The package loader calls this method at load time. It treats
`CallError::NotImplemented` and any other call error as **"no declared
interface"**. An entry with `surface_kind == "workflow"` goes into the
declared params of the package. An entry of another kind becomes a
declared surface. The `cloacina_workflow_plugin::package!()` shell emits
this method. It fills the result from
`inventory::iter::<WorkflowDescriptorEntry>`.

## Method Index 10 — `get_constructor_metadata`

| | |
|---|---|
| Wire input | `()` |
| Wire output | `Result<Vec<ConstructorPackageMetadata>, PluginError>` |
| Optional since | **v4** |

This method returns the `constructor!(...)` DAG nodes of the package. A
packaged library cannot link the WASM constructor loader. Thus the package
declares each node here. The host links wasmtime. It resolves the provider
with `load_constructor_node(.., GrantSpec::from_pairs(grants))` and adds
the task to the rebuilt workflow DAG.

Each `ConstructorPackageMetadata` has these fields: `workflow`, `id`,
`from`, `constructor`, `config: Vec<(String, String)>`,
`grants: Vec<(String, Vec<String>)>` and `dependencies`.

Each `config` value is a JSON-encoded *string*, not a `serde_json::Value`.
The bincode wire of fidius does not support `deserialize_any`. The host
parses each value with `serde_json::from_str` before it binds the value.

The host treats `NotImplemented` as "the package declares no constructor
nodes". The `cloacina_workflow_plugin::package!()` shell fills the result
from `inventory::iter::<ConstructorEntry>`.

## Python Packages

A Python `.cloacina` package does not implement `CloacinaPlugin`. The
host loads it through PyO3. Thus the host process must have a Python
runtime. If the process has no Python runtime, the reconciler refuses
a Python package with this error:

```text
RegistryError::RegistrationFailed(
    "Python package <name> received but no PythonRuntime is attached to this process — this binary does not support Python workflows"
)
```

The server attaches a Python runtime at startup. A Rust package has no such
requirement.

## ABI Stability and Versioning

- The trait has the attribute
  `#[fidius::plugin_interface(version = 8, buffer = PluginAllocated)]`.
- fidius computes an `INTERFACE_HASH` from the trait shape. The workflow
  loaders do not check this hash. Instead, the loader reads the interface
  version from the library descriptor (`check_plugin_interface`).
- If the version is not the version of the host, the loader refuses the
  library. The error starts with `plugin interface mismatch` and names
  both versions.
- Version history:
  - **2 → 3**: added `get_input_interface` at method index 9,
    `#[optional(since = 3)]`.
  - **3 → 4**: added `get_constructor_metadata` at method index 10,
    `#[optional(since = 4)]`.
  - **4 → 5**: no new method. `TaskExecutionRequest` got the
    `resolved_secrets` field. This changes the bincode layout.
  - **5 → 6**: `TaskExecutionRequest` got `task_execution_id`. This
    changes the layout.
  - **6 → 7**: `TaskMetadataEntry` got `requires_handle`. This changes
    the layout.
  - **7 → 8**: `TriggerPackageMetadata` got `timezone`.
  - **8, no bump**: no release shipped version 8 before these fields, so
    they did not get a new version:
    - `TriggerPackageMetadata` got `catchup_policy` and `max_active_runs`.
    - `TaskMetadataEntry` got `retry_policy` and `timeout_seconds`.
    - `TaskMetadataEntry` got `pool`, `cpu`, `memory` and `inline`.
    - `TaskMetadataEntry` got `priority` and `workflow_priority`.
  - Build again each package that you built from an earlier commit of
    version 8.
- Methods 4 to 8 have `#[optional(since = 2)]`. Method 9 has
  `#[optional(since = 3)]`. Method 10 has `#[optional(since = 4)]`. The
  host treats `CallError::NotImplemented` from an optional method as
  "declares none".
- To add a method, do these steps in one edit:
  1. Increase the version.
  2. Mark the new method `#[optional(since = N)]`.
  3. Add the method-index constant.
- The [`cloacina_workflow_plugin::package!()`](../package-shell-macro/)
  shell macro then emits the new method.
- Do not delete or reorder a method. This breaks each built package.

## Related

- [`package!()` macro reference](../package-shell-macro/): the macro that emits this vtable.
- [Reconciler Pipeline](../../explanation/service/reconciler-pipeline/): how the host uses the vtable in the load steps.
- [Inventory and Runtime Seeding](../../explanation/engine/inventory-and-runtime-seeding/): why these methods exist.
