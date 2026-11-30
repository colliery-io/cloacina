---
title: "Reconciler Pipeline"
description: "The ordered steps the registry reconciler runs to load and unload a package, the two ways it reads a package, and why the order is fixed."
sidebar:
  order: 21
---

The `RegistryReconciler` turns a stored `.cloacina` package into registered
tasks, a workflow, schedules, reactors and a graph, and takes them away
again when the package is unloaded. Each runner has one. It polls its
registry (every 5 seconds by default, `registry_reconcile_interval`) and
loads each new package version and unloads each removed one.

- On `cloacina-server`, each tenant's runner has a reconciler over the
  tenant's packages in the database.
- On `cloacinactl daemon`, the reconciler reads the packages of the daemon's
  watch directory.

## Two ways to read a package

A package's metadata (its tasks, triggers, reactors and graph) is in its
code. How the reconciler reads it depends on whether it may run that code.

- **From the metadata document (server default).** The tenant's compiler
  describes each package in a child process and stores a metadata document
  with the build. The server reads only that document: it opens no library
  and imports no Python module. Tasks are registered with no code behind
  them and run on the tenant's agents. See
  [Tenant code and the server process](../security-model/#tenant-code-and-the-server-process).
- **In process (daemon, and a server with `--single-trust`).** The
  reconciler opens the package's library and reads its metadata through the
  plugin interface ([FFI Vtable Reference](../../../reference/ffi-vtable/)),
  or imports the Python package.

Before either, with `--require-signatures`, the reconciler checks the
package's signature against the tenant's trusted keys and refuses a package
that does not pass.

## The load order

In process, a Rust package loads in this order:

1. **Cron schedules.** Each cron trigger becomes a schedule row. Poll
   triggers get their schedule rows here too.
2. **Poll triggers.** Each one is registered with the trigger scheduler.
3. **Reactors.** Each reactor is started with its accumulators in the graph
   scheduler.
4. **Graphs with no trigger.** These are graphs that a task invokes
   (`#[task(invokes = "...")]`).
5. **The reactor-bound graph.** It binds to its reactor, which must be
   loaded already. Constructor nodes the package declares are resolved here
   too.
6. **Tasks and the workflow.** The tasks are registered, then the workflow,
   and the workflow's trigger subscriptions are checked.

From the metadata document the order is: cron schedules, reactors, the
graph, then tasks, the workflow and its subscriptions, then poll triggers
(whose code runs on agents). Before any of it the server refuses a package
whose code would have to run in the server process.

## Why the order is fixed

Each step depends only on steps before it:

- A workflow can subscribe to a trigger (`triggers = ["my_trigger"]`). The
  check fails unless the trigger is registered, so triggers load before the
  workflow.
- A graph names its reactor. `load_graph()` fails with "reactor 'X' not
  loaded" unless the reactor runs, so reactors load before graphs.
- A task that invokes a graph needs the graph registered, so graphs with no
  trigger load before tasks.

## Unload

Unload goes the other way: the workflow, graphs with no trigger, the graph
(unbound from its reactor), the package's own reactors, triggers and cron
schedule rows, then the tasks (which drops the loaded library).

A reactor that another package's graph still binds to is not torn down:
`unload_reactor` refuses with
`reactor 'X' has N bound subscriber(s): [...]; unbind them first`. The rest
of the package is unloaded, the reconciler keeps the refused reactors on its
record, and tries again on its next pass. Unload the subscribing package
first.

## Failures

A load that fails at any step is not recorded as loaded. The schedule rows
it made are removed, so a failed load leaves no schedule firing. A row that
existed before the load (a reload of a version) keeps its `next_run_at` and
`last_run_at`. One package's load never changes what another package
registered.

A computation graph that does not load fails the package load, and the
version is refused: its build status becomes `failed` with the reason in
`build_error`, which `cloacinactl package versions` and the API show, as
for a failed build. The version stays out of service. This covers a reactor
that does not start, a graph library that cannot be read or opened, a
package that declares more than one reactor-bound graph, a graph the graph
scheduler does not take (for example a graph name already loaded, or a
reactor of another package with another input strategy), a trigger-less
graph that cannot be read or registered, and a Python graph that its import
does not register. The reactors the refused load started are stopped.

A graph that subscribes to the reactor of another package is checked against
that reactor's contract, the accumulators it declares:

- An accumulator of the graph that is not in the contract refuses the
  version, with a reason that names the accumulator and the reactor. A
  publisher whose new version changes its contract makes the next load of
  each subscriber that names a removed accumulator refused, too.
- In a Python package, the graph's accumulator list must equal the
  reactor's, in order: the reactor contract check of the scheduler refuses
  the version on any difference, with a reason that names both lists.
- In a Rust package, a publisher that is not loaded yet fails the load, and
  the version is not refused: the reconciler tries it again on its next
  pass, and it loads once the publishing package is loaded.

The reconciler records what each load registered (task namespaces, workflow
name, trigger names, schedule ids, reactor names, graph names), so unload
undoes exactly that, also when the package file is gone or replaced.

## See also

- [FFI Vtable Reference](../../../reference/ffi-vtable/): the plugin methods read in process.
- [Reactor Lifecycle](../../engine/reactor-lifecycle/): how a reactor starts and stops.
- [Inventory and Runtime Seeding](../../engine/inventory-and-runtime-seeding/): embedded registration compared with packaged loading.
