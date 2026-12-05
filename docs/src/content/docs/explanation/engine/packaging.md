---
title: "Packages and the FFI Boundary"
description: "Why packaged code is a separately built cdylib, how the host calls it through fidius, why a library is loaded once and never closed, and how packaged graphs and accumulators work"
sidebar:
  order: 30
  label: "Packages and FFI"
---

Embedded code is linked into the application at compile time. Packaged code is
built separately into a shared library (`.so`, `.dylib`, `.dll`) and loaded
at run time. This page explains how the host calls that library and the rules
that follow. For the archive, see [Package format](../package-format/).

## Why a package does not link the engine

A package is compiled against `cloacina-workflow` (tasks, context, triggers),
`cloacina-workflow-plugin` (the FFI interface and the `package!()` shell) and,
for graphs, `cloacina-computation-graph` (`InputCache`, `GraphResult`, the bincode
helpers). It never links `cloacina`. So a package carries no database driver,
executor or scheduler, and builds fast. Embedded code gets the same types through
`cloacina`, so the author API is the same in both modes.

## The interface: fidius

Cloacina uses [fidius](https://crates.io/crates/fidius) to turn a Rust trait into
a stable C ABI. fidius serializes each call, returns a panic in the plugin as an
error, sizes the buffers and checks the ABI, so there are no hand-written
`extern "C"` functions and no raw pointers in the types.

The trait is `CloacinaPlugin` in `cloacina-workflow-plugin`, declared with
`#[fidius::plugin_interface(version = 9, buffer = PluginAllocated)]`. Its
twelve methods are called by index; the
[FFI vtable reference](../../../reference/ffi-vtable/) lists them, the version
since which each is optional, and the wire types. A plugin that lacks an
optional method answers `NotImplemented`, which the host reads as "this
package declares none".

The version changes when a type that crosses the boundary changes its layout.
The wire format is bincode, which is positional: a field added in the middle
would make an old plugin's bytes decode wrong. A version mismatch fails at load,
so a stale artifact is refused and never misread.

The plugin can also call the host, through two host interfaces:

- `CloacinaHost` (`release_slot`, `reclaim_slot`, `set_sub_status`) lets a
  packaged task [defer](../task-deferral/). Each call names the task execution
  by id, because the callback arrives on a thread where the executor's
  task-local state is not visible.
- `CloacinaLog` sends the plugin's log lines to the host's log.

A plugin that uses neither imports nothing.

`cloacina::package!();`, once at the crate root, writes the whole FFI side: it
walks the crate's own inventory and emits an `impl CloacinaPlugin` plus the
fidius registry that exports `fidius_get_registry`, the one symbol the host
looks for. See the [`package!()` reference](../../../reference/package-shell-macro/).

The host loads a library with `fidius_host::loader::load_library`, which checks
the magic bytes, the fidius ABI version, the wire format, and the interface
hash derived from the `CloacinaPlugin` definition. A plugin built against
another version of `cloacina-workflow-plugin` fails the hash check; both sides
depend on exactly that one crate, which is what makes the check meaningful.

## A library is loaded once and never closed

The host loads a library once, when the package is registered, and every call
goes through that handle. The package loader never closes (`dlclose`) a library it has opened. The
`inventory` crate keeps a global linked list that each library adds to from a
constructor function at load. Closing a library unmaps its list nodes while the
list still points at them; the next library to load walks the broken list and
the process dies (on macOS, with SIGKILL). So the package loader keeps every
handle it opens. The cost is memory: each version of a package that was loaded
stays mapped until the process ends.

A synchronous fidius call must not use a handle from two threads at once. The
host holds each graph plugin's handle behind a mutex and calls it in
`spawn_blocking`, so a call does not block the async runtime.

A task call is different. `execute_task` is an `async fn`, and the host calls
it with fidius's `call_method_async`. The mutex covers only the start of the
call, so the tasks of one package run at the same time. Each task runs on the
async runtime of the package; the host sets one worker for each CPU. A task
that waits holds no host thread. When the host drops the call (a time limit, a
cancel), the task stops at its next `.await`. The task id and the log context
go with the task future across each `.await`. A task that the package starts
itself, for example with `tokio::spawn`, gets no task id and no log context. The library
file is written to a temporary directory that lives as long as the handle.

## Packaged computation graphs

For a package with a graph, the reconciler:

1. Calls method 2 for the graph metadata (name, reaction mode, input strategy,
   accumulators, reactor, topology).
2. Merges the accumulator settings of `package.toml` into those defaults.
3. Builds one accumulator factory per accumulator, and wraps the plugin in a
   `CompiledGraphFn` closure that calls method 3.
4. Hands the declaration to the graph scheduler.

The cache crosses the boundary as `GraphExecutionRequest { cache:
HashMap<String, String> }`: inside the bincode call, each boundary value is a
JSON string. JSON keeps the values readable and avoids a coupling of type
layouts between two binaries built apart.

### Accumulator settings in the manifest

The `[[metadata.accumulators]]` entries of the manifest (`name`,
`accumulator_type`, `config`) can override the type and settings of each
accumulator that the code declares. The same compiled graph can then use a
passthrough accumulator in development (events pushed by hand) and a stream
accumulator in production.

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

- [Package format](../package-format/) · [Macros and runtime seeding](../inventory-and-runtime-seeding/) · [`package!()` reference](../../../reference/package-shell-macro/)
