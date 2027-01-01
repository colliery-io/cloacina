---
title: "FFI Vtable Reference"
description: "Method-by-method specification of the CloacinaPlugin FFI vtable: indices 0-11, interface version 10, optional-since semantics, and wire types."
sidebar:
  order: 31
---

A Rust package (a `.cloacina` archive) exports a fixed foreign function
interface (FFI) vtable: the `CloacinaPlugin` trait of
`cloacina-workflow-plugin`. The host calls each method by its **position
index**. fidius, the plugin framework of Cloacina, loads the shared library
and dispatches the calls. The [`package!()`](../package-shell-macro/) macro emits the vtable.

The [generated API reference](../api/rust/cloacina-workflow-plugin/)
gives the method-index constants (`METHOD_*`) and the rules of the ABI and
its versions. The [`types`](../api/rust/cloacina-workflow-plugin/types/)
page gives each wire type and its fields. This page tells what the host does
with each method. `cloacina::computation_graph::packaging_bridge`
re-exports all the constants except `METHOD_GET_INPUT_INTERFACE`.

| Index | Method | Wire output (in `Result<_, PluginError>`) | Optional since |
|---|---|---|---|
| 0 | `get_task_metadata` | `PackageTasksMetadata` | always present |
| 1 | `execute_task` | `TaskExecutionResult` | always present |
| 2 | `get_graph_metadata` | `GraphPackageMetadata` | always present |
| 3 | `execute_graph` | `GraphExecutionResult` | always present |
| 4 | `get_reactor_metadata` | `Vec<ReactorPackageMetadata>` | version 2 |
| 5 | `get_trigger_metadata` | `Vec<TriggerPackageMetadata>` | version 2 |
| 6 | `invoke_trigger_poll` | `TriggerInvokeResult` | version 2 |
| 7 | `get_triggerless_graph_metadata` | `Vec<TriggerlessGraphMetadataEntry>` | version 2 |
| 8 | `invoke_triggerless_graph` | `TriggerlessGraphInvokeResult` | version 2 |
| 9 | `get_input_interface` | `InputInterfaceDescriptor` | version 3 |
| 10 | `get_constructor_metadata` | `Vec<ConstructorPackageMetadata>` | version 4 |
| 11 | `invoke_accumulator_poll` | `AccumulatorPollResult` | version 9 |

The host treats `CallError::NotImplemented` from an optional method as
"the package declares none of these items".

## Method Index 0 — `get_task_metadata`

This method returns the task catalog of the package. For each task, the
catalog gives its namespace, its dependencies, its description and its
source location. The reconciler calls this method at load time, in step 6
of the [reconciler pipeline](../../explanation/service/reconciler-pipeline/).
For each task, it registers a `DynamicLibraryTask` constructor in the host
`Runtime`. The `reactor_subscriptions` of `PackageTasksMetadata` list the
reactors that the workflow subscribes to, each a `ReactorSubscriptionDecl`
with `reactor` and an optional CEL `when`. The reconciler writes one
subscription row for each at load.

The host's `DynamicLibraryTask` gets `retry_policy()` and `timeout()` from
`retry_policy` and `timeout_seconds`. Thus the server applies the
`retry_attempts`, `retry_condition` and `timeout_seconds` of a packaged
task. The host gets `placement()` from `pool`, `cpu`, `memory`, `inline`,
`priority` and `workflow_priority`. Thus the pool and the requests of a
packaged task go to the placement of the fleet.

## Method Index 1 — `execute_task`

This method runs a named task (`TaskExecutionRequest`: `task_name`,
`context_json`, `resolved_secrets`, `task_execution_id`, `log_context`). The
`context_json` of the result holds the updated context, and `removed_keys` the
keys that the task removed with `Context::remove`. The host lays the context over
the input and then takes out the removed keys.

It is an `async fn` since version 9. The host calls it with fidius's
`call_method_async`. The task runs on the async runtime of the package, with
one worker for each CPU. It holds no host thread while it waits. When the
host drops the call (a time limit, a cancel), the task stops at its next
await.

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

`log_context` is the host's log context of the call. The package sends it
with each log line through the `CloacinaLog` host interface (version 2).
The host writes the line in the span of the task. 0 means the span current
on the calling thread.

## Method Index 2 — `get_graph_metadata`

This method returns the metadata of the primary reactor-bound computation
graph of the package. The slot comes from the older model with one reactor
for each graph. Now, `#[reactor(...)]` declares a reactor on its own, and
a graph binds to it with `trigger = reactor("name")`. Refer to
[Reactor Lifecycle](../../explanation/service/reconciler-pipeline/).

A package with no graph returns a `PluginError`. The loader treats any
call error as "no primary graph".

## Method Index 3 — `execute_graph`

This method runs the graph of the package with a snapshot of the
accumulator boundary values (`GraphExecutionRequest { cache }`). The key of
`cache` is the source name. The
value is the boundary value, as JSON. The host calls the method on a
`spawn_blocking` thread at each fire. `terminal_outputs_json` holds the
output of each terminal node, as JSON.

## Method Index 4 — `get_reactor_metadata`

This method returns the reactor declarations of the package. The reconciler treats `CallError::NotImplemented` and
`Ok(Vec::new())` the same: the package declares no reactors. It then skips
the reactor step for that package.

## Method Index 5 — `get_trigger_metadata`

This method returns the trigger declarations of the package. The
reconciler sends each entry with `cron_expression: Some(...)` to the cron
scheduler, through `CronWorkflowRegistrar`. For each other entry, the host
makes an `FfiTriggerImpl` adapter. The adapter sends `Trigger::poll()` to
the plugin through method 6.

The host reads `timezone`, `catchup_policy` and `max_active_runs` only for
a cron trigger.

## Method Index 6 — `invoke_trigger_poll`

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

This method returns the trigger-less computation graphs of the package. A
trigger-less graph has no reactor and uses no accumulator boundaries. A
workflow task invokes it directly, with
`#[task(invokes = computation_graph("graph_name"))]`.

The reconciler makes a host-side `TriggerlessGraphRegistration` adapter for
each entry. The adapter sends each invocation through method 8.

## Method Index 8 — `invoke_triggerless_graph`

This method invokes a named trigger-less graph with a workflow context. It
uses the same pattern as method 6. The tokio runtime of the plugin runs
the graph, and the host gets the terminal outputs.
`terminal_outputs_json` is a JSON array in the order of
`terminal_node_names`.

## Method Index 9 — `get_input_interface`

This method returns the declared **input interface** of the package: the
typed surfaces that a caller can inject values into. The workflow entry
holds the declared params of the workflow. The `accumulator` and `reactor`
entries hold their boundary slots.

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

This method returns the `constructor!(...)` DAG nodes of the package. A
packaged library cannot link the WASM constructor loader. Thus the package
declares each node here. The host links wasmtime. It resolves the provider
with `load_constructor_node(.., GrantSpec::from_pairs(grants))` and adds
the task to the rebuilt workflow DAG.

Each `config` value is a JSON-encoded *string*, not a `serde_json::Value`.
The bincode wire of fidius does not support `deserialize_any`. The host
parses each value with `serde_json::from_str` before it binds the value.

The host treats `NotImplemented` as "the package declares no constructor
nodes". The `cloacina_workflow_plugin::package!()` shell fills the result
from `inventory::iter::<ConstructorEntry>`.
## Method Index 11 — `invoke_accumulator_poll`

This method runs one poll of a polling accumulator of the package. The host
calls it at each interval of the accumulator. The caller is the worker of the
reactor on an agent, or the process that loads the package: a daemon, or a
server with `--single-trust`.

The input is an `AccumulatorPollRequest`: `accumulator_name`, the name of the
`#[polling_accumulator]` function, and `timeout_ms`, the time limit of the
poll (`0` for no limit). The shell finds the `PollingAccumulatorEntry` of
that name and runs its poll function on a runtime of the package.

The output is an `AccumulatorPollResult`. `value_json` holds the value of the
poll as JSON text, or nothing when the function returned `None`. `error`
tells why a poll gave no value:

- The package has no accumulator of that name.
- The function panicked.
- The poll passed its time limit.
- The value is not JSON.

The host writes a warning for an error and polls again at the next interval.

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

## Host interfaces

The plugin can also call the host. Two host interfaces have their own
versions, and fidius binds each one by name at load time. A plugin that does
not use a host interface does not import it.

- `CloacinaHost` (version 1): `release_slot`, `reclaim_slot` and
  `set_sub_status`, for `handle.defer_until(..)` in a packaged task.
- `CloacinaLog` (in `host_log`, version 2): the host writes the log lines of
  the package with its own subscriber. `write_line` takes the log context id
  of the call first. `context_ended` tells the host that the code of a call
  stopped. The host does not bind a library built for version 1, and drops the
  log lines of that library.

## Version history

The interface version is **10**. The loader refuses a library of another
version (`plugin interface mismatch`); see the
[generated reference](../api/rust/cloacina-workflow-plugin/) for the rules.

- **2 → 3**: added `get_input_interface` at method index 9,
  `#[optional(since = 3)]`.
- **3 → 4**: added `get_constructor_metadata` at method index 10,
  `#[optional(since = 4)]`.
- **4 → 5**: no new method. `TaskExecutionRequest` got the
  `resolved_secrets` field. This changes the bincode layout.
- **5 → 6**: `TaskExecutionRequest` got `task_execution_id`, so a packaged
  task can name itself when it calls the host to defer. This changes the
  layout.
- **6 → 7**: `TaskMetadataEntry` got `requires_handle`. This changes the
  layout.
- **7 → 8**: `TriggerPackageMetadata` got `timezone`.
- **8, no bump**: no release shipped version 8 before these fields, so they
  did not get a new version:
  - `TriggerPackageMetadata` got `catchup_policy` and `max_active_runs`.
  - `TaskMetadataEntry` got `retry_policy` and `timeout_seconds`.
  - `TaskMetadataEntry` got `pool`, `cpu`, `memory` and `inline`.
  - `TaskMetadataEntry` got `priority` and `workflow_priority`.
- Build again each package that you built from an earlier commit of
  version 8.
- **8 → 9**: `execute_task` is an `async fn`, and `TaskExecutionRequest`
  got `log_context` at its end. Also at their end:
  `TriggerPackageMetadata` got `poll_timeout`, and `TriggerInvokeRequest`
  and `TriggerInvokeResult` got `cursor_json`, the trigger cursor as JSON
  text.
- **9, no bump**: added `invoke_accumulator_poll` at method index 11,
  `#[optional(since = 9)]`. No release shipped version 9 before this method.
  A package from an earlier commit of version 9 does not have the method.
  A host does not load a reactor of that package that has a polling
  accumulator. Build the package again.
- **9 → 10**: `TaskExecutionResult` got `removed_keys` at its end. The ABI of
  the fidius library
  went from 600 to 700, and a host loads only libraries of its own ABI. The
  server finds the packages to build again by the interface version, so it
  goes up with each fidius ABI.

The compiler records the interface version on each Rust package that it
builds, and on each Python package with a bundled native provider. An agent reports its version when it registers. The server sends a
package only to an agent with the same version.

## Related

- [`package!()` macro reference](../package-shell-macro/): the macro that emits this vtable.
- [Reconciler Pipeline](../../explanation/service/reconciler-pipeline/): how the host uses the vtable in the load steps.
- [Inventory and Runtime Seeding](../../explanation/engine/inventory-and-runtime-seeding/): why these methods exist.
