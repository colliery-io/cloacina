---
title: "Embedded Explanation"
description: "How the embedded engine works: C4 diagrams of an application that embeds Cloacina and of the daemon, the Python runtime, and the performance trade-offs of a workflow."
sidebar:
  order: 40
  label: "Explanation"
---

Background for running Cloacina in your own process.

- [Python Runtime Architecture](python-runtime-architecture/): the PyO3 boundary and the GIL.
- [Workflow Performance and Design Trade-offs](performance/): task size, context size, concurrency and the backend.

## The embedded system

The diagrams below show Cloacina with no server, in the
[C4 model](https://c4model.com/). The diagrams of the server are in
[The system](../engine/architecture-overview/#the-system). To change a
diagram, see [C4 diagrams](../../contributing/c4-diagrams/).

### Containers of a Rust application

```mermaid
C4Container
    title Containers of a Rust application that embeds Cloacina

    ContainerDb(db, "Database", "SQLite or PostgreSQL", "Holds the executions, the tasks, the contexts and the schedules.")

    Container_Boundary(application, "Application") {
        Container(application_code, "Application code", "Rust", "Defines the tasks and the workflows, and starts the runner.")
        Container(cloacina, "cloacina", "Rust crate", "Schedules and runs the tasks in the process of the application.")
    }

    Rel(application_code, cloacina, "Calls DefaultRunner", "Rust call")
    Rel(cloacina, db, "Reads and writes all state", "SQL")

    UpdateRelStyle(application_code, cloacina, $offsetX="-55", $offsetY="-40")
    UpdateRelStyle(cloacina, db, $offsetX="30", $offsetY="-70")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

The application and the library are one process. The library is not a
program: the diagram shows it as a container because it is the part that
Cloacina supplies. The scheme of the database URL selects the backend:
`sqlite://` or `postgres://`. `DefaultRunner` runs the migrations when it
starts. Two applications can share one PostgreSQL database; see
[Horizontal scaling](../service/horizontal-scaling/).

### Containers of a Python application

```mermaid
C4Container
    title Containers of a Python application that embeds Cloacina

    ContainerDb(db, "Database", "SQLite or PostgreSQL", "Holds the executions, the tasks, the contexts and the schedules.")

    Container_Boundary(application, "Application") {
        Container(application_code, "Application code", "Python", "Defines the tasks and the workflows, and starts the runner.")
        Container(cloaca, "cloaca", "Python module, PyO3", "Gives the API of the library to Python.")
        Container(cloacina, "cloacina", "Rust crate", "Schedules and runs the tasks in the process of the application.")
    }

    Rel(application_code, cloaca, "Calls DefaultRunner", "Python call")
    Rel(cloaca, application_code, "Calls the task functions", "Python call")
    Rel(cloaca, cloacina, "Calls DefaultRunner", "Rust call")
    Rel(cloacina, db, "Reads and writes all state", "SQL")

    UpdateRelStyle(application_code, cloaca, $offsetX="-55", $offsetY="-40")
    UpdateRelStyle(cloaca, application_code, $offsetX="-60", $offsetY="50")
    UpdateRelStyle(cloaca, cloacina, $offsetX="-55", $offsetY="-40")
    UpdateRelStyle(cloacina, db, $offsetX="30", $offsetY="-70")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

The `cloaca` wheel contains the Rust library: `pip install cloaca` installs
the two containers on the right as one extension module. For the parts of
`cloaca`, see [Python Runtime Architecture](python-runtime-architecture/).

### Components of the library

```mermaid
C4Component
    title Components of the cloacina library in an application

    ContainerDb(db, "Database", "SQLite or PostgreSQL", "Holds the executions, the tasks, the contexts and the schedules.")

    Container_Boundary(application, "Application") {
        Component(scheduler, "Scheduler", "Rust", "Starts a workflow when a cron schedule is due or a trigger fires.")
        Component(task_scheduler, "TaskScheduler", "Rust", "Writes an execution and its tasks, and marks a task Ready.")
        Component(thread_task_executor, "ThreadTaskExecutor", "Rust", "Claims a task and runs it in this process.")
        Component(default_runner, "DefaultRunner", "Rust", "Builds and starts the other components, and starts an execution.")
        Component(default_dispatcher, "DefaultDispatcher", "Rust", "Gives a ready task to the executor.")
        Component(runtime, "Runtime", "Rust", "Holds the registered tasks, workflows and triggers.")
        Component(application_code, "Application code", "Rust or Python", "Defines the tasks and the workflows, and starts the runner.")
    }

    Rel(application_code, default_runner, "Calls execute")
    Rel(scheduler, default_runner, "Starts a workflow")
    Rel(default_runner, task_scheduler, "Schedules an execution")
    Rel(task_scheduler, default_dispatcher, "Sends a TaskReadyEvent")
    Rel(default_dispatcher, thread_task_executor, "Calls execute")
    Rel(thread_task_executor, runtime, "Gets the task")
    Rel(scheduler, db, "Reads the schedules", "SQL")
    Rel(task_scheduler, db, "Writes executions and tasks", "SQL")
    Rel(thread_task_executor, db, "Claims the task, saves the context", "SQL")

    UpdateRelStyle(scheduler, db, $offsetX="10", $offsetY="-50")
    UpdateRelStyle(task_scheduler, db, $offsetX="120", $offsetY="70")
    UpdateRelStyle(thread_task_executor, db, $offsetX="20", $offsetY="-65")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

Read the diagram from the bottom: the application code calls
`DefaultRunner`. `DefaultRunner` starts `TaskScheduler` and `Scheduler` as
Tokio tasks.
`Scheduler` runs only when cron scheduling or trigger scheduling is on. A
cron recovery service, a registry reconciler and a stale-claim sweeper also
run as Tokio tasks by default; the diagram does not show them. `Runtime::new` fills
the registries from the tasks and the workflows that the macros declare; a
Python application fills them through `cloaca`. `TaskScheduler` and
`Scheduler` also read `Runtime`. `DefaultRunner` reads the database while it
waits for the result of an execution. For the path of a task from Ready to
Completed, see [Task execution](../engine/dispatcher-architecture/).

## The daemon

`cloacinactl daemon` is one process that embeds the same library. It has no
HTTP API and no application code: the workflows come from `.cloacina`
packages in its watch directories.

```mermaid
C4Component
    title Components of cloacinactl daemon

    ContainerDb(watch_directories, "Watch directories", "Files", "Hold the .cloacina packages.")
    ContainerDb(db, "Database", "SQLite", "Holds the executions, the tasks, the contexts and the schedules.")

    Container_Boundary(cloacinactl_daemon, "cloacinactl daemon") {
        Component(package_watcher, "PackageWatcher", "Rust, notify", "Sends a signal when a .cloacina file changes.")
        Component(filesystem_workflow_registry, "FilesystemWorkflowRegistry", "Rust", "Lists the packages in the watch directories.")
        Component(default_runner, "DefaultRunner", "Rust", "Runs the schedules, the triggers and the tasks.")
        Component(run, "run", "Rust, tokio", "Reconciles on a signal, on a timer and on SIGHUP.")
        Component(registry_reconciler, "RegistryReconciler", "Rust", "Loads each new package and unloads each removed package.")
    }

    Rel(package_watcher, watch_directories, "Watches")
    Rel(package_watcher, run, "Sends a ReconcileSignal")
    Rel(run, registry_reconciler, "Calls reconcile")
    Rel(registry_reconciler, filesystem_workflow_registry, "Lists the packages")
    Rel(filesystem_workflow_registry, watch_directories, "Reads the packages")
    Rel(registry_reconciler, default_runner, "Registers tasks and schedules")
    Rel(default_runner, db, "Reads and writes all state", "SQL")

    UpdateRelStyle(package_watcher, watch_directories, $offsetY="-50")
    UpdateRelStyle(filesystem_workflow_registry, watch_directories, $offsetY="-50")
    UpdateRelStyle(default_runner, db, $offsetY="-50")
    UpdateRelStyle(run, registry_reconciler, $offsetX="-40", $offsetY="-40")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

`run` is the function of the `daemon` command; it holds the event loop.
The database is the file `cloacina.db` in the daemon home (`~/.cloacina`
by default), and the daemon always uses SQLite. The daemon loads Python
packages only, and only when `cloacinactl` has the `python` feature. It
refuses a Rust package and a package that declares a computation graph or a
reactor. `DefaultRunner` has the components of the diagram above. The
daemon also serves its health as JSON on the Unix socket `daemon.sock` in
the daemon home; `cloacinactl daemon status` and `cloacinactl daemon health`
read it.
