---
title: "Python Runtime Architecture"
description: "How the Python surface sits on the Rust runtime: the crate split, C4 component diagrams of the cloaca module, the PyO3 boundary, the GIL, and the two ways the cloaca module is made."
sidebar:
  order: 10
---

This page explains how the Python module `cloaca` sits on the Rust runtime,
and what that costs.

## A crate of its own

The Python bindings are the crate `cloacina-python`, apart from the core
crate `cloacina`. So `cloacina` has no PyO3 or maturin in its dependencies:
Python support is the wheel (`pip install cloaca`), not a feature flag of
the library. The wheel wraps `cloacina-python`, which depends on `cloacina`.
`cloaca.DefaultRunner`, `@cloaca.task`, `cloaca.WorkflowBuilder` and the rest
are PyO3 types over the same Rust types the Rust crate exposes.

## The components of cloaca

The diagrams show a Python application that embeds Cloacina, in the
[C4 model](https://c4model.com/). For the containers of this application,
see [The embedded system](../#the-embedded-system). For the diagrams of the
server, see [The system](../../engine/architecture-overview/#the-system).

The first diagram shows a call from Python into Rust: the application
starts an execution.

```mermaid
C4Component
    title Components of cloaca that start an execution

    Container(application_code, "Application code", "Python", "Defines the tasks and the workflows, and starts the runner.")
    Container(cloacina, "cloacina", "Rust crate", "Schedules and runs the tasks in the process of the application.")
    ContainerDb(db, "Database", "SQLite or PostgreSQL", "Holds the executions, the tasks, the contexts and the schedules.")

    Container_Boundary(cloaca, "cloaca") {
        Component(py_default_runner, "PyDefaultRunner", "Rust, PyO3", "Sends each call of cloaca.DefaultRunner to the runtime thread.")
        Component(run_event_loop, "run_event_loop", "Rust, tokio", "Runs on the runtime thread and calls the runner for each message.")
    }

    Rel(application_code, py_default_runner, "Calls execute", "Python call")
    Rel(py_default_runner, run_event_loop, "Sends a RuntimeMessage", "Channel")
    Rel(run_event_loop, cloacina, "Calls DefaultRunner", "Rust call")
    Rel(cloacina, db, "Reads and writes all state", "SQL")

    UpdateRelStyle(application_code, py_default_runner, $offsetY="-50")
    UpdateRelStyle(run_event_loop, cloacina, $offsetY="-50")
    UpdateRelStyle(py_default_runner, run_event_loop, $offsetX="-70", $offsetY="-40")
    UpdateRelStyle(cloacina, db, $offsetX="-70", $offsetY="-40")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

All the shapes but the database are in one process. `PyDefaultRunner`
starts one thread with a Tokio runtime, the runtime thread, and builds the
`DefaultRunner` of `cloacina` on it. A method of `cloaca.DefaultRunner`
releases the GIL, sends a `RuntimeMessage` and waits for the answer.

The second diagram shows a call from Rust into Python: the library runs a
task.

```mermaid
C4Component
    title Components of an application that run a Python task

    Container_Boundary(application, "Application") {
        Component(application_code, "Application code", "Python", "Defines the tasks and the workflows, and starts the runner.")
        Component(task_decorator, "TaskDecorator", "Rust, PyO3", "Makes a PythonTaskWrapper for a function that has @cloaca.task.")
        Component(runtime, "Runtime", "Rust", "Holds the registered tasks, workflows and triggers.")
        Component(python_task_wrapper, "PythonTaskWrapper", "Rust, PyO3", "Runs a Python function as a task, on a blocking thread with the GIL.")
        Component(thread_task_executor, "ThreadTaskExecutor", "Rust", "Claims a task and runs it in this process.")
    }

    Rel(application_code, task_decorator, "Decorates a function")
    Rel(task_decorator, runtime, "Registers the wrapper")
    Rel(thread_task_executor, runtime, "Gets the task")
    Rel(thread_task_executor, python_task_wrapper, "Calls execute")
    Rel(python_task_wrapper, application_code, "Calls the function")

    UpdateRelStyle(application_code, task_decorator, $offsetX="-55", $offsetY="-40")
    UpdateRelStyle(task_decorator, runtime, $offsetX="-55", $offsetY="-40")
    UpdateRelStyle(thread_task_executor, python_task_wrapper, $offsetX="-40", $offsetY="-40")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

`TaskDecorator` and `PythonTaskWrapper` are in `cloaca`; `Runtime` and
`ThreadTaskExecutor` are in `cloacina`. `PythonTaskWrapper` implements the
`Task` trait of the library, so
`ThreadTaskExecutor` runs a Python task as it runs a Rust task.
`WorkflowBuilder` and `@cloaca.trigger` register in the same `Runtime` as
`@cloaca.task`. The runner uses that `Runtime`, so it finds a workflow that
the application registered before it made the runner. For the other
components of `cloacina`, see
[Components of the library](../#components-of-the-library).

## The PyO3 boundary

Every Python call crosses into Rust:

- **Scheduling runs in Rust, not in a Python event loop.** A Python task body
  is a plain `def` function. The runtime runs it on tokio's blocking-thread
  pool (`spawn_blocking`) and takes the GIL only for the Python call. There
  is no asyncio integration.
- **Context values cross as JSON.** The conversion happens at every task
  boundary, so large or binary state is expensive to pass through the
  context again and again.
- **The GIL is held while Python code runs.** The bindings release the GIL
  before they block on a Rust future, in one bridge
  (`crates/cloacina-python/src/gil.rs`). A Python task body holds the GIL for
  its whole run, so CPU-bound Python tasks do not run in parallel on threads
  the way Rust tasks do.

## One authoring surface, two ways it is made

The `cloaca` module is made in two ways: as the pip wheel, and as a module
that a host binary (`cloacina-agent`, the compiler's describe step,
`cloacinactl daemon`, or a server that loads packages in its own process)
puts into its embedded interpreter before it imports a Python package.
Both call the same registration function (`register_authoring` in
`crates/cloacina-python/src/lib.rs`), so `@cloaca.task`, `@cloaca.trigger`,
`WorkflowBuilder` and the other authoring symbols are the same in both. The
wheel adds the host symbols that only a program that runs workflows itself
needs: `DefaultRunner`, `DefaultRunnerConfig`, `WorkflowResult`, `TaskResult` and the
PostgreSQL admin classes.

## Rust and Python track each other

The two surfaces cover the same features: each Rust macro has a Python
decorator or builder, listed in the
[Python API Reference](../../../reference/python-api/). A Rust feature that
Python lacks is a gap to close, not a design choice.

## See also

- [Architecture Overview](../../engine/architecture-overview/)
