---
title: "Reconciler Pipeline"
description: "The ordered steps the registry reconciler runs to load and unload a package, the two ways it reads a package, and why the order is fixed."
sidebar:
  order: 21
---

The `RegistryReconciler` turns a stored `.cloacina` package into registered
tasks, a workflow, schedules, reactors and a graph, and takes them away
again when the package is unloaded. Each runner has one: on
`cloacina-server` each tenant's runner reads the tenant's packages in the
database, and on `cloacinactl daemon` it reads the watch directory. It polls
every 5 seconds by default (`registry_reconcile_interval`).

## Two ways to read a package

By default the server reads only the metadata document that the tenant's
compiler stored with the build; it opens no library and imports no Python
module, and the tasks run on the tenant's agents (see
[Tenant code and the server process](../security-model/#tenant-code-and-the-server-process)).
The daemon, and a server with `--single-trust`, open the library through the
[plugin interface](../../../reference/ffi-vtable/) or import the Python
package. With `--require-signatures`, the signature is checked first. A
process imports one Python package at a time: the import of a second tenant
waits until the first import ends.

## The load order

1. **Poll triggers.** Each one is registered with the trigger scheduler.
2. **Reactors.** Each reactor is started with its accumulators in the graph
   scheduler.
3. **Graphs with no trigger**, which a task invokes
   (`#[task(invokes = "...")]`).
4. **The reactor-bound graph.** It binds to its reactor, which must be
   loaded already. Constructor nodes the package declares are resolved here
   too.
5. **Tasks and the workflow.** The tasks are registered, then the workflow,
   and the reconciler checks its trigger subscriptions.
6. **Schedules.** Each cron trigger and each poll trigger gets its schedule
   row. No step after this one fails the load.
7. **In service.** The schedulers and the executors now see the package, with
   all its parts at the same time.

Before step 7, only the reconciler sees what the load registered. An execution
of the workflow cannot start, and a fire of a trigger waits. After step 7, each
new execution gets a pin to the version that made its workflow.

That is the order in process. From the metadata document it is: reactors and
the graph, tasks and the workflow, poll triggers (whose code runs on agents),
then the schedules. The server does not start a reactor or load a
graph: the reconciler hands the reactors and the graph of the package to the
server's reactor assigner, which gives each reactor to an agent of the tenant
(see [Reactors on agents](../execution-agent-fleet/#reactors-on-agents)).

## Why the order is fixed

Each step depends only on steps before it:

- A workflow can subscribe to a trigger (`triggers = ["my_trigger"]`). The
  load fails when no package has the trigger. The trigger can be in a package
  that loads later in the same pass: see
  [Packages that need each other](#packages-that-need-each-other).
- A graph names its reactor. The reactor can be in a package that loads later
  in the same pass: see
  [Packages that need each other](#packages-that-need-each-other). When no
  package has the reactor, the load fails with "no such reactor is loaded".
- A task that invokes a graph needs the graph registered.

## Packages that need each other

A pass loads the packages in the order of their uploads. When a workflow
subscribes to a trigger that is not there yet, its package waits before step 6.
At the end of the pass, the reconciler looks at each package that waits:

1. A package whose triggers are now there goes into service.
2. A package that needs a trigger that no package has fails.
3. Packages that need only the triggers of each other go into service together.

A Rust graph can use a reactor of another package. A load that does not find
the reactor stops and leaves nothing. The reconciler loads that package again
at the end of the pass, when the reactor is there.

So the order of two uploads that one pass gets has no effect.

A reactor that starts in a pass fires after the end of that pass. So, after a
restart, the graphs of all the packages get the saved events of the reactor.

## Unload

Unload goes the other way: the workflow, graphs with no trigger, the graph
(unbound from its reactor), the package's own reactors, the triggers, then the
tasks and the constructor nodes. The schedule rows go at the end of the pass.

A new version of a package is an unload and a load in one pass: the
reconciler unloads the old version, then loads the new one. The schedule rows
of the old version stay in the database until the end of the pass:

- A trigger that both versions declare keeps its row, with the time of its
  last run, its next fire, its pause and the cursor of a poll trigger. The
  catch-up policy and the limit on active runs are those that the new version
  declares, or the defaults.
- A cron fire that comes due while no version is loaded stays due. It runs
  after the load, by the catch-up policy of the trigger. No fire runs twice.
- A poll trigger can answer "fire" while its workflow is unloaded. With no new
  cursor, the server keeps the fire, and starts its execution after the load.
  A pause holds it until the resume. The server keeps it in memory: a stop of
  the server loses it, and so does a new version without the trigger. With a
  new cursor, the server keeps nothing. The next poll gets the old cursor and
  sees the same rows.
- A workflow of another package can subscribe to a poll trigger. When that
  workflow is unloaded or paused at the fire, the server keeps the fire for it,
  with or without a new cursor. It does the same after a database error. See
  [Fan-out](../../primitives/scheduling/trigger/#fan-out).
- A trigger that the new version does not declare loses its row at the end of
  the pass. A cron trigger with a new expression or a new timezone gets a new
  row, and its first fire counts from the load.
- The registry decides which rows go. When the version in service is one that
  this server has not loaded, the rows stay until the next pass. This occurs
  when a newer version comes into service during the pass, and when a second
  server went back to the earlier version after a failed load.

No restart is necessary.

An open execution ends on the version that it started with. So a process that
runs tasks itself keeps the tasks of the old version, by their package row, when
the rest of that version is unloaded. At the end of each pass, the reconciler
drops the versions that no open execution uses. When a task needs a version
that is not loaded, for example after a restart, the reconciler loads the tasks
of that version from the registry. It first loads the versions in service. It
registers no trigger, graph, reactor or schedule of the old version. With
`--require-signatures`, this load makes the same signature check. A revoke of
the key refuses an old version too, and cancels its executions. For the full
rule, see
[Executions that are open at a change](../../engine/workflow-versioning/#executions-that-are-open-at-a-change).

A reactor that another package's graph still binds to is not torn down:
`unload_reactor` refuses with
`reactor 'X' has N bound subscriber(s): [...]; unbind them first`. The rest
of the package is unloaded, and the reconciler keeps the refused reactors on
its record and tries again on its next pass. It does not find and unload the
subscribing packages itself: a silent cascade of unloads across packages
would hide a configuration mistake. Unload the subscribers first.

### Two registries

A loaded reactor is recorded in two places. The graph scheduler
(`ComputationGraphScheduler`) holds one running entry per reactor: the
reactor task, its accumulator tasks, the manual-command channel, the
subscriber map and the endpoint-registry keys (for example
`/v1/ws/reactor/{name}`). The host `Runtime` holds one constructor per
reactor name, which makes a fresh `ReactorRegistration` when one is needed.
Embedded reactors get it from `seed_from_inventory()`; packaged reactors get
it from the reconciler, through FFI method 4 (`get_reactor_metadata`).

So unload has two parts. `unload_reactor()` stops the reactor: it sends the
shutdown signal, waits at most 5 seconds for the reactor task and for each
accumulator task, and removes the endpoint keys. Then
`Runtime::unregister_reactor(name)` drops the constructor. Without the
second part, each reload leaves the old constructor in `Runtime`, and a
long-running process collects one dead entry per reload. A reactor that the
bound-subscriber guard refuses keeps its constructor.

A restart is not an unload. The supervisor of the graph scheduler restarts a
reactor that crashed (see
[Supervision](../../engine/architecture/#supervision)). A restart keeps the
running entry and replaces only the parts that failed.

## The files of a Python package

A process that imports Python packages unpacks each version into a folder of
its own. The files stay after the import, because a function of the package can
import one more module or read a data file at any time.

- **How long.** The files stay while the version is in service, and while an
  open execution that started with it uses it. A task, a trigger, a graph or a
  poll function that runs at that moment also keeps them. Then the process
  removes them. With the limit of 16 old versions for each tenant, an old
  version can go before its execution ends. It is unpacked again when a task
  needs it.
- **Where.** The folders are in `cloacina-packages-<random>` in the temporary
  folder (`TMPDIR`, else `/tmp`). Give that folder space for the unpacked size
  of the packages in service, with their vendored libraries, and for the old
  versions that open executions use.
- **Vendored libraries.** A library has one version for the process. When a
  version goes and Python has a library from its vendor folder, that vendor
  folder stays until the process stops. A later version with the same libraries
  uses it and leaves no folder of its own.
- **A stop.** The process holds a lock on its folder. After a kill, the lock is
  free, and the next process that loads packages removes the folder.

- **A system that empties the temporary folder.** macOS removes a file there
  that nothing used for 3 days, also one of a process that runs. The modules
  that the process imported continue to run. The first import of another module
  fails, and so does a read of a data file, until the process loads the package
  again. On macOS, give a process that runs for days a `TMPDIR` that the system
  does not empty. `systemd-tmpfiles` on Linux does not touch the folder,
  because of the lock.

An agent keeps the files of a package in its own work folder.

## Failures

A load that fails at any step is not recorded as loaded. It writes no schedule
row, so a failed load leaves no schedule firing. A row that existed before the
load keeps its `next_run_at` and `last_run_at`. One
package's load never changes what another package registered.

The import of a Python package registers its tasks, its workflow, its
triggers and its reactors, and only the reconciler sees them. When the load
fails, in the import or after it, each of them is removed. A graph and the
reactors that the load started stop. So no run starts on the code of a version
that did not load, and the next version has only its own tasks.

When the load of a new version fails, the server goes back to the version
that was in service. The registry retired that version when the new one was
built, and the pass unloaded it before the load. The same pass then does
two steps:

1. The registry makes the earlier version active again and retires the
   version that failed, in one transaction. The failed version keeps its
   build status and gets the reason in `load_error`:
   `version <NEW> did not load: <error>; the server went back to version
   <EARLIER>`. `cloacinactl package versions` shows the reason under the
   row.
2. The reconciler loads the earlier version again: its tasks, its workflow,
   its triggers and its schedules. The schedule rows are the same ones, so a
   cron fire that came due during the failed load runs now.

The reconciler does not try the failed version again. To try it again, run
`cloacinactl package activate <NAME> <VERSION>`; if its load fails again,
the server goes back again. A newer upload that waits for its build still
becomes active when it is built.

The earlier version is the one that this server had loaded when the other
version became active. It is not the newest older version: after 1.0.0 in
service and two failed uploads, 1.1.0 and 1.2.0, the server runs 1.0.0. The
rule is the same when `package activate` names a version that then fails to
load.

A server can restart between the build of a new version and its first load.
The version that was in service is then the one that a server loaded last: the
registry keeps the time of the last load of each version. When the first load of
the new version fails, the server goes back to that version. When it passes, the
triggers that only the earlier version declares lose their schedule rows. Their
names come from the metadata document of the earlier version.

A version with nothing to go back to stays the active version, and no
version of the package is loaded. This is so for the first version of a
package, and for a version that a server has loaded before. `package versions`
shows it as `not loaded` with the reason, and a run start fails with the same
reason.

### The next try of a failed load

The error of a load does not tell if its cause passes. So the reconciler tries
each failed load again, with a longer wait after each failure: 5, 10, 20, 40, 80
and 160 seconds, then 5 minutes. The first wait is the interval of the passes
(`--reconcile-interval-s`). A failed load is due sooner in two cases:

- **Another package loaded.** It can be the publisher that the failed package
  waits for.
- **A person activated the version** (`cloacinactl package activate <NAME>
  <VERSION>`), also when it is the active version already.

The log has an error line for the first failure, and for a failure with another
reason. A repeat of the same reason is a `DEBUG` line.

A version that waits for its metadata document did not fail. Its
`load_status` is `waiting`, and each pass looks for the document.

With more than one server replica, the first replica whose load fails moves
the registry back. Each other replica loads the version that the registry
lists at its next pass. A server that runs tasks on agents registers a
package from its metadata document, and that load follows the same rule.
An agent reads the active version for each new run, so after the return it
fetches the earlier version.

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
- In a Rust package, a reactor that no package of the pass has fails the load,
  and the version is not refused: the reconciler tries it again on the pass
  after the publishing package loaded. When an earlier version was in service,
  the package goes back to it, and the reconciler does not try the new version
  again.

The reconciler records what each load registered (task namespaces, workflow
name, trigger names, schedule ids, reactor names, graph names), so unload
undoes exactly that, also when the package file is gone or replaced.

## See also

- [Computation Graph Architecture](../../engine/architecture/): the graph scheduler that runs reactors.
