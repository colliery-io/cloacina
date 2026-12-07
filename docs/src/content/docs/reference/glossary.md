---
title: "Glossary"
description: "Definitions of key terms and concepts in the Cloacina ecosystem"
sidebar:
  order: 55
---

The terms of Cloacina, in alphabetical order. The documentation uses each term
with one meaning only. The [generated API reference](../api/) gives each type,
trait and function.

---

### Accumulator

A long-lived component that gets events from an external data source, changes
each event into a typed boundary value, and sends the value to its reactor.
See [Accumulator Design](../../explanation/engine/accumulator-design/).

### Agent

The `cloacina-agent` binary. It registers with a server, gets work packets
over the delivery WebSocket and runs each task in a worker process. It has no
database connection.

### API key

The credential that a client sends to the server. A key belongs to one tenant,
or it is an admin key. The word "token" is only for an OpenID Connect (OIDC)
token or a WebSocket ticket. Each `/v1/...` error has the body of the
[API Error Envelope](../api-error-envelope/).

### Backoff strategy

The rule that sets the delay between the retries of a failed task: `Fixed`,
`Linear` or `Exponential`. A retry policy holds it.

### Boundary

One value that an accumulator sends to its reactor. The reactor keeps the
last boundary of each source in its input cache.

### CEL predicate

A [Common Expression Language (CEL)](https://github.com/google/cel-spec)
expression on the subscription of a workflow to a reactor. The server
dispatches an execution only for a firing on which it is `true`. A
subscription with a predicate is a filtered subscription. See
[Filter Reactor Firings with CEL](../../how-to/embed/subscribe-workflow-to-reactor/).

### Claim

A database row lock that stops two runners from running one task at the same
time. The runner writes its ID and a heartbeat time on the task row. A claim
whose heartbeat is too old is a **stale claim**: the stale claim sweeper
releases it, so another runner can claim the task.

### Cloaca

The Python package of Cloacina (`cloaca`), built by the `cloacina-python`
crate with PyO3. See [Python API](../python-api/).

### Cloacina

The Rust engine for workflows and computation graphs. See
[Architecture Overview](../../explanation/engine/architecture-overview/).

### `cloacinactl`

The CLI for operators and developers. Its commands are `<noun> <verb>`.
`cloacinactl daemon` runs a local service. See [CLI Reference](../cli/) and
[Installing cloacinactl](../../how-to/install/).

### Compiler

The `cloacina-compiler` binary. It builds uploaded `.cloacina` source archives
into cdylib artifacts. It has no HTTP link to the server. A compiler that you
start polls the database for pending packages. With an actuator, the server
starts one compiler for each build, with `--build-id`. See
[Run cloacina-compiler in Production](../../how-to/service/running-the-compiler/).

### Computation graph

A compiled, in-process graph of nodes. Short form: graph. A reactor fires the
graph when its criteria are met. See
[Computation Graph Architecture](../../explanation/engine/architecture/).

### Context

A key-value container that moves between the tasks of a workflow. The runner
saves it in the database after each task. See
[Context System](../../explanation/engine/context-management/).

### Cron schedule

A trigger that fires a workflow from a cron expression. Its catchup policy
(`skip` or `run_all`) sets what happens to missed fire times. See
[Cron Scheduling Architecture](../../explanation/engine/cron-scheduling/).

### DAG

Directed Acyclic Graph: the dependency structure of the tasks of a workflow.

### DAL

Data Access Layer: the layer over PostgreSQL and SQLite, so that the same
code runs on the two backends. See
[Database Backends](../../explanation/service/database-backends/).

### Dispatcher

The component between the scheduler and the executor. It sends each ready
task to the executor of the runner. See
[Dispatcher Architecture](../../explanation/engine/dispatcher-architecture/).

### Entry node

A computation graph node that reads from the input cache, not from another
node. Its input is `None` while the source has sent no data.

### Execution

One run of a workflow, with a UUID. It goes from `Pending` to `Completed`,
`Failed` or `Cancelled`. One workflow can have many executions at the same
time.

### Executor

The component that runs dispatched tasks. The thread executor runs them in
the process, with slots. The fleet executor of the server sends them to
agents.

### FFI

Foreign Function Interface. The runner loads a compiled package as a dynamic
library through a C ABI boundary, with **fidius**, a library that makes Rust
traits into C ABI plugins. See
[Packages and the FFI Boundary](../../explanation/engine/packaging/) and the
[FFI Vtable Reference](../ffi-vtable/).

### Input cache

The map from source name to the last boundary of that source. The entry
nodes read their input from it when the graph fires.

### Inventory (registration)

The way Cloacina finds tasks, workflows, triggers, reactors and computation
graphs. The macros write `inventory::submit!` entries, and the runtime
registers the entries of the local binary at startup. Inventory entries do
not cross shared library boundaries, so packages use the FFI vtable. See
[Inventory and Runtime Seeding](../../explanation/engine/inventory-and-runtime-seeding/).

### Multi-tenancy

Many tenants in one deployment, each with its own data. On PostgreSQL, each
tenant has its own schema (**schema isolation**). See
[Multi-Tenancy Architecture](../../explanation/service/multi-tenancy/).

### Node

A function in a computation graph. Edges connect the nodes into a topology.
Each node runs one time in each traversal.

### Package

A `.cloacina` archive: a tar and bzip2 source archive with `package.toml` and
the source of a Rust crate or a Python workflow. The compiler builds it; the
reconciler loads it. See [Package Format](../../explanation/engine/package-format/).

### `package!()` macro

The macro `cloacina_workflow_plugin::package!()`, at the crate root of a
package. It writes the `CloacinaPlugin` implementation of the package. See
[Package Shell Macro Reference](../package-shell-macro/).

### Reactor

A trigger that gets boundaries from accumulators and fires the computation
graph bound to it, when its criteria (`when_any` or `when_all`) are met.
Workflows can subscribe to its firings.

### Reconciler

The background service that reads the package registry, loads new packages
and unloads removed ones. See
[Reconciler Load Order](../../explanation/service/reconciler-pipeline/).

### Recovery

The restart of tasks after a runner stops. The stale claim sweeper sets a
stale task back to `Ready`. After its last allowed recovery, it marks the
task `Failed` with an `ABANDONED:` error.

### Retry policy

The retry configuration of a task: the maximum number of attempts, the first
delay, the backoff strategy and the retry conditions.

### Runner

An instance of `DefaultRunner` on one database. It starts the background
services (scheduler, cron and trigger scheduler, cron recovery, reconciler
and stale claim sweeper) and runs workflows.

### Scheduler

The background service that finds tasks whose dependencies are met, applies
the trigger rules, marks the tasks `Ready` and sends them to the dispatcher.

### Server

The `cloacina-server` binary. It serves the `/v1/...` HTTP API, the WebSocket
routes and `/metrics`, and hosts tenants, packages and computation graphs.
See [Deploying the API Server](../../how-to/service/deploying-the-api-server/).

### Slot

A concurrency permit of the thread executor. A task takes a slot when it
starts and gives it back when it ends.

### Source name

The name of an accumulator source: a key of the input cache.

### Task

One unit of work in a workflow: an async function with dependencies, an
optional retry policy and optional trigger rules. It gets a context, and
optionally a `TaskHandle`, and returns a context or a `TaskError`.

### TaskHandle

An optional second parameter of a task function. Its `defer_until` releases
the slot of the task while it waits for an external condition. See
[Task Deferral](../../explanation/engine/task-deferral/).

### Tenant

One isolated user group of a server, with its own schema, API keys, packages
and agents.

### Terminal node

A computation graph node with no node after it. Its output is an output of
the graph.

### Topology

The structure of nodes and edges of a computation graph. The macro checks at
compile time that it has no cycles.

### Traversal

One run of a computation graph.

### Trigger

A component that fires a workflow. A poll trigger runs a function at an
interval. A cron schedule is a trigger on time. A reactor is a trigger for a
computation graph.

### Trigger rule

A condition on one task that replaces the default rule (run when all
dependencies succeed). See [Trigger Rules](../../explanation/engine/trigger-rules/).

### Trigger-less computation graph

A computation graph with no reactor. A workflow task invokes it
(`#[task(invokes = computation_graph("graph_name"))]`) with its context. See
[Trigger-less Computation Graphs](../../explanation/engine/trigger-less-graphs/).

### `var` / `var_or`

Functions that read the environment variable `CLOACINA_VAR_<NAME>`. See
[Variable Registry](../../how-to/embed/variable-registry/).

### Verification org

The UUID that `--verification-org-id` gives to the server. Each tenant trusts
the keys of the verification org for package signatures. See
[Require Signed Packages](../../how-to/service/require-signed-packages/).

### Worker process

A child process of an agent that runs one task. If a task uses too much
memory or crashes, it stops only its own worker.

### Workflow

A set of tasks with dependencies, in a DAG. A runner registers a workflow by
name. See [Architecture Overview](../../explanation/engine/architecture-overview/).
