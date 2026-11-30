---
title: "Glossary"
description: "Definitions of key terms and concepts in the Cloacina ecosystem"
sidebar:
  order: 55
---

The terms of Cloacina, in alphabetical order. The documentation uses each term
with one meaning only.

---

### Accumulator

A long-lived component that gets events from an external data source. It
changes each event into a typed boundary value and sends the value to its
reactor. See [Accumulator Design](../../explanation/engine/accumulator-design/).

### Agent

The `cloacina-agent` binary. An agent registers with a server, gets work
packets over the delivery WebSocket and runs each task in a worker process. It
has no database connection. See [Worker process](#worker-process).

### API key

The credential that a client sends to the server. A key belongs to one tenant,
or it is an admin key. The word "token" is only for an OpenID Connect (OIDC)
token or a WebSocket ticket.

### ApiError

The error body of each `/v1/...` HTTP route:
`{"error": "human-readable message", "code": "machine_code"}`. The `code` is a
stable snake_case string, for example `unauthorized` or `signature_required`.
Clients can make decisions on the `code`. See
[API Error Envelope](../api-error-envelope/).

### Backoff strategy

The rule that sets the delay between the retries of a failed task. The
variants are `Fixed`, `Linear` (the delay grows by a multiplier for each
attempt) and `Exponential` (the delay grows by a base to the power of the
attempt). `Custom` is reserved. A retry policy holds the backoff strategy.

### Boundary

One value that an accumulator sends to its reactor. The reactor keeps the
last boundary of each source in its InputCache.

### CEL predicate

A [Common Expression Language (CEL)](https://github.com/google/cel-spec)
expression on the subscription of a workflow to a reactor. The server compiles
it when you subscribe, and evaluates it on the payload of each reactor
firing. If the result is `true`, the server dispatches an execution. If the
result is `false`, the subscription moves past the firing. If the evaluation
fails, the server dispatches nothing and tries the firing again on the next
tick. After 5 failures in a row, the subscription moves past the firing. See
[Filter Reactor Firings with CEL](../../how-to/computation-graphs/filter-reactor-firings-with-cel/).

### Claim

A database row lock that stops two runners from running one task at the same
time. A runner writes its ID and a heartbeat time on the task row when it
claims the task. If the heartbeat of a claim gets too old, the stale claim
sweeper releases the claim. See
[Guaranteed Cron Scheduling](../../explanation/engine/cron-scheduling/).

### Cloaca

The Python package of Cloacina (`cloaca`). It gives workflows, computation
graphs and the runner to Python through PyO3. See
[Python Bindings](../python-api/).

### Cloacina

The Rust engine for workflows and computation graphs. It has DAG workflow
execution, computation graphs, cron scheduling, multi-tenancy and packages.
See [Architecture Overview](../../explanation/engine/architecture-overview/).

### `cloacinactl`

The CLI for operators and developers. Its commands are `<noun> <verb>`, for
tenants, keys, packages, executions, computation graphs and configuration
profiles. `cloacinactl daemon` runs a local service. Install it with
`scripts/install.sh` or from GitHub Releases. See [CLI Reference](../cli/) and
[Installing cloacinactl](../../how-to/install/).

### Compiler

The `cloacina-compiler` binary. It compiles uploaded `.cloacina` source
archives into cdylib artifacts. It polls the database for packages with
`build_status = pending`. It has no HTTP link to the server. It resolves the
dependencies in an offline fetch phase, then builds with time limits and
`setrlimit` limits. It writes the result to the database. Its own listener
serves `/health`, `/v1/status` and `/metrics`. See
[Compiler Deployment Runbook](../../how-to/service/compiler-deployment-runbook/).

### `cloacina-python`

The Rust crate that builds the `cloaca` wheel. The Python bindings are in
their own crate, so the `cloacina` library does not depend on PyO3. See
[Python Runtime Architecture](../../explanation/embed/python-runtime-architecture/).

### `complete_task_transaction`

The executor step that ends a successful task. It first saves the output
context. Then it marks the task `Completed`, if the runner still holds the
claim. These are two writes, not one database transaction. If the context
save fails, the task stays `Running`, and the stale claim sweeper runs it
again.

### Computation graph

A compiled, in-process graph of nodes. Short form: graph. A reactor fires
the graph when its criteria are met. One run of a graph is a traversal. See
[Computation Graph Architecture](../../explanation/engine/architecture/).

### Context

A key-value container that moves between the tasks of a workflow. Each task
gets the context of its dependencies and can add values for later tasks. The
runner saves the context in the database after each task. See
[Context System](../../explanation/engine/context-management/).

### Cron schedule

A trigger that fires a workflow from a cron expression. The catchup policy of
the schedule sets what happens to fire times that the scheduler missed: `skip`
or `run_all`. Cron recovery runs again a fire that the scheduler claimed but
did not give to the executor. See
[Cron Scheduling Architecture](../../explanation/engine/cron-scheduling/).

### DAG

Directed Acyclic Graph. The dependency structure of the tasks of a workflow.
A task runs only after its dependencies end, as its trigger rules allow. The
structure has no cycles.

### DAL

Data Access Layer. The layer over PostgreSQL and SQLite. The same application
code runs on the two backends. The DAL handles the differences in UUID
storage, schemas and query syntax. See
[Database Backends](../../explanation/service/database-backends/).

### DefaultRunner

The runner: the main implementation of the `WorkflowExecutor` trait. It
starts the background services: the task scheduler, the cron and trigger
scheduler, cron recovery, the registry reconciler and the stale claim sweeper.
It is the entry point to execute workflows.

### DefaultRunnerConfig

The configuration of `DefaultRunner`. Make it with
`DefaultRunnerConfig::builder()`. It sets the concurrency limits, heartbeat
intervals, stale claim thresholds and other values. See
[Configuration Reference](../configuration/).

### Dispatcher

The component between the scheduler and the executor. It gets a
`TaskReadyEvent` from the scheduler and sends the task to the one executor
that the runner has. See
[Dispatcher Architecture](../../explanation/engine/dispatcher-architecture/).

### Entry node

A computation graph node that reads from the InputCache, not from another
node. Its input is optional: `Option<&T>` in Rust, the value or `None` in
Python. `None` means that the source has sent no data yet.

### Execution

One run of a workflow, with a UUID. An execution goes from `Pending` to a
terminal state: `Completed`, `Failed` or `Cancelled`. One workflow can have
many executions at the same time.

### Executor

The component that runs dispatched tasks. The thread executor runs them in
the process and limits concurrency with slots. The fleet executor of the
server sends them to agents.

### FFI

Foreign Function Interface. The runner loads a compiled package as a dynamic
library through a C ABI (Application Binary Interface) boundary, with
fidius. The host and the package do not need the same Rust compiler version.
See [Packages and the FFI Boundary](../../explanation/engine/packaging/).

### fidius

The library that changes Rust traits into stable C ABI plugins. It
serializes the data across the FFI boundary with bincode, in debug and in
release builds. See [Packages and the FFI Boundary](../../explanation/engine/packaging/).

### Filtered subscription

A subscription of a workflow to a reactor, with a CEL predicate. Only a
firing for which the predicate is `true` dispatches an execution. See
[Filter Reactor Firings with CEL](../../how-to/computation-graphs/filter-reactor-firings-with-cel/)
and [Subscription Fan-out](../../explanation/engine/subscription-fan-out/).

### GraphResult

The result of one traversal. `Completed { outputs, outputs_json, terminal_names }`
holds the outputs of the terminal nodes that ran and the name of each one.
`Error(GraphError)` tells that the graph failed.

### Helm chart

The Kubernetes packaging. `charts/cloacina-server/` deploys the server, with
a local PostgreSQL subchart. `charts/cloacina-agent/` deploys agents. See
[Deploying to Kubernetes](../../how-to/service/deploying-to-kubernetes/).

### InputCache

A map from SourceName to serialized bytes. The reactor updates it each time
an accumulator sends a boundary. When the graph fires, the entry nodes read
their input from it.

### Install script

`scripts/install.sh`, served at `get.cloacina.dev`. It downloads the
`cloacinactl` release archive for Linux x86_64, Linux aarch64 or macOS aarch64
from GitHub Releases. It checks the SHA-256 checksum and stops if the
checksum does not match. It installs only `cloacinactl`, into
`~/.cloacina/bin` by default. Use `--prefix DIR` to change the directory and
`--version vX.Y.Z` to pin a version. See
[Installing cloacinactl](../../how-to/install/).

### Inventory (registration)

The way Cloacina finds tasks, workflows, triggers, reactors and computation
graphs. The macros write `inventory::submit!` entries, for example
`TaskEntry` and `ReactorEntry`. At startup,
`cloacina::Runtime::seed_from_inventory()` registers each entry of the local
binary. Inventory entries do not cross shared library boundaries, so packages
use the FFI vtable. See
[Inventory and Runtime Seeding](../../explanation/engine/inventory-and-runtime-seeding/).

### Method-index vtable

The table of methods that the host calls in a package cdylib. The
`CloacinaPlugin` trait (interface version 8) has eleven methods, indices 0 to
10. `cloacina-workflow-plugin` exports a constant for each index, from
`METHOD_GET_TASK_METADATA = 0` to `METHOD_GET_CONSTRUCTOR_METADATA = 10`.
Methods 4 to 10 are optional. An older package returns
`CallError::NotImplemented` for a method it does not have, and the host reads
this as "the package declares none". See [FFI Vtable Reference](../ffi-vtable/).

### Multi-tenancy

Many tenants in one Cloacina deployment, each with its own data. On
PostgreSQL, each tenant has its own schema. See
[Multi-Tenancy Architecture](../../explanation/service/multi-tenancy/).

### Node

A function in a computation graph. It changes the data from its inputs into
an output. Edges connect the nodes into a topology. Each node runs one time
in each traversal.

### Package

A `.cloacina` archive: a tar and bzip2 source archive. It holds
`package.toml` and the Rust crate source (`Cargo.toml`, `src/`) or a Python
`workflow/` tree, and an optional `package.sig`. A package has no compiled
library: the compiler builds the cdylib and stores it in the database. The
reconciler loads packages at runtime. See
[Package Format](../../explanation/engine/package-format/).

### `package!()` macro

The macro `cloacina_workflow_plugin::package!()`, at the crate root of a
package. It writes the full `CloacinaPlugin` implementation, with all eleven
methods. At FFI call time it reads the inventory entries of the cdylib. Its
expansion is only active with `feature = "packaged"`, which the compiler
sets. Call it by the `cloacina_workflow_plugin::` path. A second call in one
crate does not compile. See
[Package Shell Macro Reference](../package-shell-macro/).

### Reactor

A trigger that gets boundaries from accumulators and fires the computation
graph bound to it. Declare it with
`#[reactor(name = ..., accumulators = [...], criteria = ...)]`. It owns the
InputCache of its accumulators. After each boundary, it checks its criteria
(`when_any` or `when_all`). When the criteria are met, it fires one
traversal. Workflows can subscribe to the firings of a reactor. See
[Filtered subscription](#filtered-subscription).

### Reactor unload

The removal of a reactor, in two parts. The computation graph scheduler stops
the reactor, stops its accumulators and removes its endpoint keys
(`ComputationGraphScheduler::unload_reactor`). Then the runtime removes the
reactor constructor (`Runtime::unregister_reactor`). If a graph of another
package still subscribes to the reactor, the unload fails: unload the
subscriber first. See [Reactor Lifecycle](../../explanation/engine/reactor-lifecycle/).

### Reconciler

The background service that reads the package registry and loads new
packages. It loads the compiled libraries through FFI and makes their
workflows available to the runner. See
[Packaging & FFI](../../explanation/engine/packaging/).

### Reconciler load order

The six steps that the reconciler does for each package, in this order:

1. Cron triggers.
2. Custom poll triggers.
3. Reactors.
4. Trigger-less computation graphs.
5. Reactor-bound computation graphs.
6. Workflows.

An unload does the same steps in the reverse order. See
[Reconciler Load Order](../../explanation/service/reconciler-pipeline/).

### Recovery

The restart of tasks after a runner stops. The stale claim sweeper finds
tasks whose claim heartbeat is too old and sets them back to `Ready`. If a
task goes stale after its last allowed recovery, the sweeper marks it
`Failed` with an `ABANDONED:` error.

### Retry policy

The retry configuration of a task: the maximum number of attempts, the
first delay, the backoff strategy and the retry conditions.

### Runner

An instance of `DefaultRunner` on one database. See
[DefaultRunner](#defaultrunner).

### Scheduler

The background service that finds tasks whose dependencies are met. It
applies the trigger rules, marks the tasks `Ready` and sends them to the
dispatcher.

### Schema isolation

The PostgreSQL multi-tenancy model: each tenant has its own schema, with its
own copy of the tables. See
[Multi-Tenancy Architecture](../../explanation/service/multi-tenancy/).

### Server

The `cloacina-server` binary. It serves the `/v1/...` HTTP API, the WebSocket
routes and `/metrics`. It hosts tenants, packages and computation graphs.
It ships as a binary, as the container image
`ghcr.io/colliery-io/cloacina-server` and as a Helm chart. See
[Deploying the API Server](../../how-to/service/deploying-the-api-server/).

### Slot

A concurrency permit of the thread executor. A task takes a slot when it
starts and gives it back when it ends. The number of slots is the maximum
number of tasks that a runner runs at the same time.

### SourceName

The name of an accumulator source. The keys of the InputCache are source
names.

### Stale claim

A claim whose heartbeat is older than the stale claim threshold, for example
because its runner stopped. The stale claim sweeper releases it, so another
runner can claim the task.

### Task

One unit of work in a workflow: an async function with dependencies, an
optional retry policy and optional trigger rules. A task gets a context, and
optionally a `TaskHandle`. It returns a context or a `TaskError`.

### TaskError

The error of a task function. Variants include `ExecutionFailed`,
`ValidationFailed`, `Timeout`, `DependencyNotSatisfied` and `ContextError`.
The retry policy decides from the error if the task runs again.

### TaskHandle

An optional second parameter of a task function. `defer_until` releases the
slot of the task while it waits for an external condition. The task takes a
slot again when the condition is true. See
[Task Deferral](../../explanation/engine/task-deferral/).

### Tenant

One isolated user group of a server. A tenant has its own schema, API keys,
packages and agents.

### Terminal node

A computation graph node with no node after it. The outputs of the terminal
nodes are the outputs in `GraphResult`.

### Topology

The structure of nodes and edges of a computation graph. It sets the
execution order and the data flow. The macro checks at compile time that it
has no cycles.

### Traversal

One run of a computation graph.

### Trigger

A component that fires a workflow. A poll trigger runs a function at an
interval and fires the workflow when the function says so. A cron schedule is
a trigger on time. A reactor is a trigger for a computation graph.

### Trigger rule

A condition on one task. It replaces the default rule (run when all
dependencies succeed). The rules are `Always`, `All`, `Any` and `None`, over
the conditions `TaskSuccess`, `TaskFailed`, `TaskSkipped` and `ContextValue`.
See [Trigger Rules](../../explanation/engine/trigger-rules/).

### Trigger-less computation graph

A computation graph with no reactor. A workflow task calls it, with
`#[task(invokes = computation_graph("graph_name"))]`, or a Python task calls
it. Its entry nodes read the workflow context. Its terminal outputs go back
into the context by name. The FFI vtable has
`METHOD_GET_TRIGGERLESS_GRAPH_METADATA` (index 7) and
`METHOD_INVOKE_TRIGGERLESS_GRAPH` (index 8) for it. See
[Trigger-less Computation Graphs](../../explanation/engine/trigger-less-graphs/).

### UniversalUuid

A UUID type for the two backends. PostgreSQL stores it as `UUID`. SQLite
stores it as a `BLOB`. The same Rust code works on the two backends.

### `var` / `var_or`

Functions that read variables from the environment. `cloacina::var("NAME")`
reads `CLOACINA_VAR_NAME` and returns `VarNotFound` if it is not set.
`cloacina::var_or("NAME", "default")` returns the default if it is not set.
The values are strings. Python has `cloaca.var()` and `cloaca.var_or()`. See
[Variable Registry](../../how-to/embed/variable-registry/).

### Verification org

The UUID that `--verification-org-id` gives to the server. With
`--require-signatures`, the server verifies an upload against the trusted
keys of its tenant first. Then it verifies against the trusted keys of the
verification org, if one is set. A key of the verification org is trusted for
each tenant. See
[Require Signed Packages](../../how-to/service/require-signed-packages/).

### Worker process

A child process of an agent (`cloacina-agent __worker`) that runs one task.
If a task uses too much memory or crashes, it stops only its own worker. The
agent stops a worker at the time limit, at the memory limit and on a cancel.

### Workflow

A set of tasks with dependencies, in a DAG. A runner registers a workflow by
name. A workflow can have many executions at the same time. Each execution
has its own context and task states. See
[Architecture Overview](../../explanation/engine/architecture-overview/).

### WorkflowExecutor

The trait of a runner: `execute()`, `execute_async()`,
`get_execution_status()`, `cancel_execution()`, `pause_execution()`,
`resume_execution()`, `list_executions()`, `shutdown()` and more.
`DefaultRunner` is the main implementation.

### WorkflowStatus

The state of an execution. The variants are `Pending` (not started),
`Running`, `Completed`, `Failed`, `Cancelled` and `Paused` (it can go back to
`Running`).
