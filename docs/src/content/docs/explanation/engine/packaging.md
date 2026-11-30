---
title: "Packages and the FFI Boundary"
description: "Why packaged code is a separately built cdylib, how the host calls it through fidius, why a library is loaded once and never closed, and how packaged graphs and accumulators work"
sidebar:
  order: 30
  label: "Packages and FFI"
---

Embedded code is linked into the application at compile time: a task or a graph
is a function in the same binary. Packaged code is built separately into a
shared library (`.so`, `.dylib`, `.dll`) and loaded at run time. This page
explains how the host calls that library and the rules that follow from the
split. For the archive itself, see [Package format](../package-format/).

## Why a package does not link the engine

A package is compiled against `cloacina-workflow` (tasks, context, triggers),
`cloacina-workflow-plugin` (the FFI interface and the `package!()` shell) and,
for graphs, `cloacina-computation-graph` (`InputCache`, `GraphResult`, the bincode
helpers). It never links `cloacina`. So a package carries no database driver,
executor or scheduler, and builds fast. Embedded code gets the same types through
`cloacina`, so the author API is the same in both modes.

## The interface: fidius

Cloacina uses [fidius](https://crates.io/crates/fidius) to turn a Rust trait into
a stable C ABI. fidius serializes the arguments and results of each call, catches
a panic in the plugin and returns it as an error, sizes the buffers, and checks
the ABI before any call. There are no hand-written `extern "C"` functions and no
raw pointers in the types.

The trait is `CloacinaPlugin` in `cloacina-workflow-plugin`, declared with
`#[fidius::plugin_interface(version = 8, buffer = PluginAllocated)]`. It has
eleven methods, called by index:

| Index | Method | Gives |
|---|---|---|
| 0 | `get_task_metadata` | The tasks and their dependencies |
| 1 | `execute_task` | Runs one task on a context |
| 2 | `get_graph_metadata` | The graph: name, criteria, input strategy, accumulators |
| 3 | `execute_graph` | Runs the graph on a cache |
| 4 | `get_reactor_metadata` | The reactors of the package |
| 5 | `get_trigger_metadata` | The triggers of the package |
| 6 | `invoke_trigger_poll` | Polls one trigger |
| 7 | `get_triggerless_graph_metadata` | The trigger-less graphs |
| 8 | `invoke_triggerless_graph` | Runs one trigger-less graph |
| 9 | `get_input_interface` | The declared workflow params |
| 10 | `get_constructor_metadata` | The constructor nodes of the package |

Methods 4 to 8 are optional since version 2, method 9 since version 3, and
method 10 since version 4. A plugin that does not have an optional method answers
`NotImplemented`, which the host reads as "this package declares none". The
[FFI vtable reference](../../../reference/ffi-vtable/) gives the wire types.

The version changes when a type that crosses the boundary changes its layout.
The wire format is bincode, which is positional: a field added in the middle
would make an old plugin's bytes decode wrong. A version mismatch fails at load,
so a stale artifact is refused and never misread. The version moved to 8 when
`TriggerPackageMetadata` gained `timezone`; before that, `TaskExecutionRequest`
gained `resolved_secrets` and `task_execution_id`, and `TaskMetadataEntry`
gained `requires_handle`.

The plugin can also call the host, through two host interfaces:

- `CloacinaHost` (`release_slot`, `reclaim_slot`, `set_sub_status`) lets a
  packaged task [defer](../task-deferral/). Each call names the task execution
  by id, because the callback arrives on a blocking-pool thread where the
  executor's task-local state is not visible.
- `CloacinaLog` sends the plugin's log lines to the host's log.

A plugin that uses neither imports nothing.

## How a plugin is built

`cloacina::package!();`, once at the crate root, writes the whole FFI side. It
walks the crate's own inventory (every `#[task]`, `#[trigger]`, `#[reactor]`,
accumulator and `#[computation_graph]` declaration) and emits an
`impl CloacinaPlugin` with all eleven methods, plus the fidius registry that
exports the one symbol the host looks for, `fidius_get_registry`. The author
writes none of this. See the [`package!()` reference](../../../reference/package-shell-macro/).

## Loading and the checks

The host loads a library with `fidius_host::loader::load_library`. Before it
returns, fidius checks:

1. **The magic bytes**: the library was built with fidius.
2. **The ABI version** of fidius itself.
3. **The interface hash**, derived from the `CloacinaPlugin` definition. A
   plugin built against another version of `cloacina-workflow-plugin` fails
   here.
4. **The wire format**: both sides use the same encoding.

Both the host and the plugin depend on exactly the one interface crate, which is
what makes the hash check meaningful.

## A library is loaded once and never closed

The host loads a library once, when the package is registered, and keeps it.
Each call goes through the same handle; the library is not opened for each
call.

The package loader does not close (`dlclose`) a library it has opened. The
`inventory` crate keeps a global linked list that each library adds to from a
constructor function at load. Closing a library unmaps its list nodes while the
list still points at them; the next library to load walks the broken list and
the process dies (on macOS, with SIGKILL). So the package loader keeps every
handle it opens. The cost is memory: each version of a package that was loaded
stays mapped until the process ends.

A fidius call is synchronous and a handle must not be called from two threads
at once. The host holds each graph plugin's handle behind a mutex and calls it
in `spawn_blocking`, so a call does not block the async runtime. The library
file is written to a temporary directory that lives as long as the handle.

## Packaged computation graphs

For a package with a graph, the reconciler:

1. Calls method 2 to get the graph metadata (`GraphPackageMetadata`: the graph
   name, the reaction mode, the input strategy, the accumulators, the reactor it
   binds to, and the topology as JSON).
2. Merges the accumulator settings of `package.toml` into the defaults from the
   metadata.
3. Loads the library, builds one accumulator factory per accumulator, and
   wraps the plugin in a `CompiledGraphFn` closure that calls method 3.
4. Hands the declaration to the graph scheduler, which spawns the accumulators
   and binds the graph to its reactor.

The cache crosses the boundary as `GraphExecutionRequest { cache:
HashMap<String, String> }`: inside the bincode call, each boundary value is a
JSON string. JSON keeps the values readable and avoids a coupling of type
layouts between two binaries built apart.

### Accumulator settings in the manifest

The manifest can override the type and settings of each accumulator that the
code declares. The same compiled graph can then use a passthrough accumulator in
development (events pushed by hand) and a stream accumulator in production:

```toml
[[metadata.accumulators]]
name = "orderbook"
accumulator_type = "stream"
[metadata.accumulators.config]
topic = "prod.market.orderbook"
group = "market-maker-prod"
```

`accumulator_type` is one of `passthrough`, `stream`, `state`, `batch` and
`polling`. Another value refuses the package at load: the version gets build
status `failed`, and the error lists the types.

The broker address is not in the package: the `broker` setting names a variable
that is read at run time, for example `broker = "KAFKA_BROKER"` reads
`CLOACINA_VAR_KAFKA_BROKER`.

### Accumulators in a packaged graph

The host cannot know the types of a graph that was compiled apart, so it does
not try to process them. Every host-side accumulator of a packaged graph forwards
bytes:

- **Passthrough** forwards each pushed JSON event to the reactor.
- **Stream** is the same forwarder, fed by a source from a constructor provider
  shipped in the package (the `provider` and `constructor` settings, for example
  `cloacina-provider-kafka`). The broker client ships in the provider, not in
  the host.

All typed work happens inside the plugin, in `execute_graph`.

## Python graphs

A Python graph does not go through fidius. The reconciler unpacks the package
and imports its entry module; the `cloaca.ComputationGraphBuilder` block
registers the graph in the same registry as a Rust graph, and the graph
scheduler treats both alike. A Python firing runs in the interpreter in
`spawn_blocking`.

## See also

- [Package format](../package-format/): the archive and `package.toml`.
- [Inventory and runtime seeding](../inventory-and-runtime-seeding/): why the
  host needs the FFI methods at all.
- [FFI vtable reference](../../../reference/ffi-vtable/).
- [`package!()` reference](../../../reference/package-shell-macro/).
