---
title: "Packages and the FFI Boundary"
description: "The C4 diagrams of the path from a package upload to a loaded provider member, why packaged code is a separately built cdylib, how the host calls it through fidius, why a library is loaded once and never closed, and how packaged graphs and accumulators work"
sidebar:
  order: 30
  label: "Packages and FFI"
---

Embedded code is linked into the application at compile time. Packaged code is
built separately into a shared library (`.so`, `.dylib`, `.dll`) and loaded
at run time. This page explains how the host calls that library and the rules
that follow. For the archive, see [Package format](../package-format/).

## From an upload to a loaded member

These diagrams show how a package goes from an upload to code that runs, on a
server with agents. They are [C4 model](https://c4model.com/) diagrams. The
diagrams of the full system are in
[The system](../architecture-overview/#the-system) on the architecture
overview page.

A package can use a **provider**: a crate that holds one or more constructors
(tasks, triggers, accumulators or reactors). Each constructor is a **member**
of the provider. A Rust package names the provider as a Cargo dependency, and
a `constructor!` node selects a member with `from` and `constructor`. A Python
package names the provider in `[metadata.providers]` of `package.toml`.

A provider is one of two kinds. The provider crate sets its kind with
`runtime` in `[package.metadata.cloacina]` of its `Cargo.toml`:

| Kind | Built as | Loaded | Grants |
|------|----------|--------|--------|
| WASM (the default) | A `wasm32-wasip2` component, the same for each architecture | In a wasmtime sandbox | Enforced |
| Native | A cdylib for one target triple | In the process, with full trust | Advisory |

The compiler builds the two kinds, and stores them with the package. No host
downloads a provider when it loads a package.

### Containers

```mermaid
C4Container
    title Containers of providers and packaging

    Person(author, "Workflow author", "Writes workflows and computation graphs, and uploads them as packages.")
    System_Ext(registry, "Crate and wheel indexes", "crates.io and a Python package index, or mirrors of them.")

    System_Boundary(cloacina, "Cloacina") {
        Container(cloacinactl, "cloacinactl", "Rust CLI", "Packs, signs and uploads a package.")
        Container(agent, "cloacina-agent", "Rust", "Loads the library and the members, and runs them in worker processes.")
        Container(compiler, "cloacina-compiler --build-id", "Rust, cargo, uv", "Builds the library of one package and the providers that it names, then ends.")
        Container(server, "cloacina-server", "Rust, axum", "Checks and stores an upload, starts a build Job, and gives the build to the agents.")
        ContainerDb(db, "Database", "PostgreSQL", "Holds the uploaded archives, the built libraries and the provider archives.")
    }

    Rel(author, cloacinactl, "Packs and uploads a package")
    Rel(cloacinactl, server, "Uploads the archive", "HTTP")
    Rel(server, db, "Stores the archive, claims a build, reads the result", "SQL")
    Rel(server, compiler, "Starts a Job for each build", "Kubernetes API")
    Rel(compiler, db, "Stores the result", "SQL")
    Rel(compiler, registry, "Downloads crates and wheels", "HTTPS")
    Rel(agent, server, "Fetches the library and the providers", "HTTP")

    UpdateRelStyle(author, cloacinactl, $offsetY="-40")
    UpdateRelStyle(cloacinactl, server, $offsetX="-125")
    UpdateRelStyle(server, db, $offsetX="-45", $offsetY="105")
    UpdateRelStyle(server, compiler, $offsetX="50", $offsetY="-25")
    UpdateRelStyle(agent, server, $offsetX="40")
    UpdateRelStyle(compiler, db, $offsetX="40")
    UpdateRelStyle(compiler, registry, $offsetX="80")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

With the Kubernetes actuator, the server starts one Job for each build in
the namespace of the tenant, and the Job runs `cloacina-compiler --build-id`.
With the Docker actuator, each build is one container. The diagram does not
show Kubernetes or Docker, which run the Job or the container. It also does
not show the maintenance build (`--maintenance`), or a compiler that you
start yourself with no `--build-id`: that compiler claims its builds from the
database. See [The agent fleet](../../service/execution-agent-fleet/#the-server-how-a-package-build-starts).

The registry of uploaded packages is not a container. It is the type
`WorkflowRegistryImpl`, which the server and the compiler use to read and
write the package tables of the database. The code calls it the package
registry. The outside system "Crate and wheel indexes" on the diagram is a
different thing: the indexes that cargo and uv download from.

An agent has no database connection. It gets the library with
`GET /v1/agent/artifact/{digest}` and the providers with
`GET /v1/agent/providers/{digest}`.

### The build

```mermaid
C4Component
    title Components of a package build

    Container(server, "cloacina-server", "Rust, axum", "Checks the signature of an upload and registers the package.")
    ContainerDb(db, "Database", "PostgreSQL", "Holds the uploaded archives, the built libraries and the provider archives.")
    System_Ext(registry, "Crate and wheel indexes", "crates.io and a Python package index, or mirrors of them.")

    Container_Boundary(compiler, "cloacina-compiler --build-id") {
        Component(oneshot, "oneshot", "Rust", "Builds the row that the server claimed, and marks it success or failed.")
        Component(build, "build", "Rust, cargo, uv", "Unpacks the source and builds the library of the package.")
        Component(provider_bundle, "provider_bundle", "Rust, cargo", "Finds, builds and packs each provider that the package names.")
        Component(describe, "describe", "Rust, child process", "Opens the built library and writes the metadata document.")
    }

    Rel(server, db, "Stores the archive, claims the build", "SQL")
    Rel(oneshot, db, "Stores the library and the document", "SQL")
    Rel(oneshot, build, "Calls execute_build")
    Rel(build, provider_bundle, "Calls pack_providers_with")
    Rel(build, db, "Stores the provider archives", "SQL")
    Rel(build, describe, "Starts the child")
    Rel(provider_bundle, registry, "Downloads the provider crates", "HTTPS")

    UpdateRelStyle(server, db, $offsetX="-60", $offsetY="-45")
    UpdateRelStyle(oneshot, db, $offsetX="-310", $offsetY="-45")
    UpdateRelStyle(oneshot, build, $offsetX="-52", $offsetY="-40")
    UpdateRelStyle(build, provider_bundle, $offsetX="-70", $offsetY="-40")
    UpdateRelStyle(build, db, $offsetX="10", $offsetY="-45")
    UpdateRelStyle(build, describe, $offsetX="50")
    UpdateRelStyle(provider_bundle, registry, $offsetX="10", $offsetY="-35")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

In a compiler that you start with no `--build-id`, `loopp` takes the place of
`oneshot`: it claims the next build itself, in a loop.

`provider_bundle` is a module of `cloacina::packaging`; the compiler links
it. It finds a provider crate with `cargo metadata`, reads the kind from the
crate, and builds a WASM component or a cdylib. Each provider goes into the
table `package_providers` as one packed archive.

A native provider is built for the target triple of its compiler. A compiler
that runs with `--build-target` adds the libraries and the native providers
for one more target triple. A WASM provider is stored one time.

A Python package has no cargo build. For it, `build` gets the wheels of the
lock file with uv, and `provider_bundle` builds the providers of
`[metadata.providers]`.

The compiler process does not open the library that it built, because that
runs the code of the package. The `describe` child does it, with no database
URL in its environment.

### The load on an agent

```mermaid
C4Component
    title Components of a package load on an agent

    ContainerDb(db, "Database", "PostgreSQL", "Holds the uploaded archives, the built libraries and the provider archives.")

    Container_Boundary(server, "cloacina-server") {
        Component(routes_agent, "routes::agent", "Rust, axum", "Gives an agent the library and the providers of a package.")
        Component(registry_reconciler, "RegistryReconciler", "Rust", "Registers each built package from its metadata document.")
    }

    Container_Boundary(agent, "cloacina-agent") {
        Component(prepare_package, "prepare_package", "Rust", "Fetches the library and the providers one time for each digest.")
        ComponentDb(cache_dir, "cache_dir", "Files", "Holds the library and the unpacked providers of each package.")
        Component(load_rust_cdylib, "load_rust_cdylib", "Rust", "Loads the package into the runtime of a worker process.")
        Component(task_registrar, "TaskRegistrar", "Rust, fidius", "Opens the library and registers its tasks.")
        Component(constructor_loader, "constructor_loader", "Rust, fidius", "Loads the member that a constructor declaration names.")
    }

    Rel(routes_agent, db, "Reads the build", "SQL")
    Rel(registry_reconciler, db, "Reads the built packages", "SQL")
    Rel(prepare_package, routes_agent, "Fetches the library and the providers", "HTTP")
    Rel(prepare_package, cache_dir, "Writes the library, unpacks the providers")
    Rel(load_rust_cdylib, cache_dir, "Reads the library")
    Rel(load_rust_cdylib, task_registrar, "Calls register_package_tasks")
    Rel(load_rust_cdylib, constructor_loader, "Calls load_constructor_node")

    UpdateRelStyle(routes_agent, db, $offsetX="-105", $offsetY="-55")
    UpdateRelStyle(registry_reconciler, db, $offsetX="60", $offsetY="-50")
    UpdateRelStyle(prepare_package, routes_agent, $offsetY="-20")
    UpdateRelStyle(load_rust_cdylib, cache_dir, $offsetX="-46", $offsetY="-40")
    UpdateRelStyle(load_rust_cdylib, task_registrar, $offsetX="-20", $offsetY="70")
    UpdateRelStyle(load_rust_cdylib, constructor_loader, $offsetX="70")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

On a server, the reconciler opens no library: it registers the tasks, the
schedules and the triggers of a package from the document that the compiler
stored. The code of the package runs on an agent only. A server that runs
with `--single-trust`, the daemon and an application load a package in their
own process. There, `RegistryReconciler` does the steps of the agent:
`stage_bundled_providers` unpacks the provider archives, and
`step_load_constructor_nodes` loads each member.

`load_rust_cdylib` gets the constructor declarations of the library from
`PackageLoader` (`extract_constructor_metadata`), and loads one member for
each declaration. A package that has declarations and no providers does not
load.

`prepare_package` asks for the providers of the target triple of the agent.
If the server has no native provider for that triple, it gives the one of
the first build, and the load fails with an error that names the triple.

### The load of a member

```mermaid
C4Component
    title Components that load a member of a provider

    Container_Boundary(agent, "cloacina-agent") {
        ComponentDb(cache_dir, "cache_dir", "Files", "Holds the library and the unpacked providers of each package.")
        Component(constructor_loader, "constructor_loader", "Rust, fidius", "Loads the member that a constructor declaration names.")
        Component(grants, "grants", "Rust", "Translates the grants of a declaration into capabilities and an egress policy.")
        Component(native_provider, "Native provider", "cdylib for the host", "Runs its members in the process, with full trust.")
        Component(plugin_host, "PluginHost", "fidius-host, wasmtime", "Loads a WASM component into a sandbox with the capabilities that it gets.")
        Component(wasm_provider, "WASM provider", "wasm32-wasip2 component", "Runs its members in the sandbox.")
    }

    Rel(constructor_loader, cache_dir, "Reads provider.json")
    Rel(constructor_loader, grants, "Calls translate")
    Rel(constructor_loader, native_provider, "Calls load_native_library")
    Rel(constructor_loader, plugin_host, "Calls load_wasm_configured_with_grants")
    Rel(plugin_host, wasm_provider, "Starts an instance")

    UpdateRelStyle(constructor_loader, cache_dir, $offsetX="-53", $offsetY="-40")
    UpdateRelStyle(constructor_loader, grants, $offsetX="-39", $offsetY="-40")
    UpdateRelStyle(constructor_loader, native_provider, $offsetX="-140")
    UpdateRelStyle(constructor_loader, plugin_host, $offsetX="10")
    UpdateRelStyle(plugin_host, wasm_provider, $offsetX="-49", $offsetY="45")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

`provider.json` lists the members of a provider and gives its `runtime`. One
provider is one component. The loader sends the name of the member with its
configuration, and the component makes that member.

A declaration can pin the kind with `runtime = "wasm"` or
`runtime = "native"`. The load fails when the provider is of the other kind.
The load also fails when a declaration gives grants to a native provider and
does not pin `runtime = "native"`, because a native provider does not obey
grants.

A native task member keeps one configured handle for all its runs. A WASM
task member gets a new instance for each run.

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
`#[fidius::plugin_interface(version = 10, buffer = PluginAllocated)]`. Its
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

A runner opens the library of a package version one time. The steps of the load
and the calls of the tasks, graphs and triggers use that one library, so they
also share its `static` values. The runners of two tenants in one process each
open a library of their own.

The runner does not close (`dlclose`) the library when a new version replaces
the package. Code of the package can still run, for example a thread that it
started, and a close would crash the process. The cost is memory: each version
that the runner loaded stays open until the runner stops. An old version that
no execution needs keeps no worker threads.

**The limit on macOS.** macOS gives a process 512 thread-local keys. Each open
library uses one, and gives it back only when the process ends. So a process can
load about 450 package versions, for all its tenants together. The daemon can
load about 220, because it opens one more library to read the triggers of a
version. After that, the
load of a new version fails with `this process cannot open more package
libraries`, and the versions that are loaded continue to run. Start the process
again: it then opens only the versions in use. Linux does not have this limit. A
server that uses [execution agents](../../service/execution-agent-fleet/) opens
no package library on the two systems.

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
