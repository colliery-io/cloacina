---
title: "WorkflowBuilder"
description: "WorkflowBuilder class for creating workflows, and the Workflow object that it builds"
sidebar:
  order: 30
reviewer: "automation"
review_date: "2025-01-07"
---

The `WorkflowBuilder` class makes workflows. With it, you add tasks, set a
description, a priority and tags, and build a [`Workflow`](#workflow) object.

:::note[Note]
**Which pattern to use**

Cloaca has three ways to define a workflow. You cannot use one in place of
another. Select the pattern for the deployment of the workflow:

1. **Context manager, `with cloaca.WorkflowBuilder(...) as builder:`**: for **in-process** workflows that you run yourself with `DefaultRunner`. At the end of the block, the `WorkflowBuilder` builds the workflow from the `@cloaca.task` functions of the block, and registers it for your `DefaultRunner`. This is the usual case.
2. **`build()` and `register_workflow_constructor`**: also in process, for workflows that your code makes (for example, a factory that makes workflow variants from a configuration). You call `build()` yourself and register a constructor function. See [Build Workflows with WorkflowBuilder](../../../how-to/workflows/build-workflows-with-the-builder/).
3. **`@cloaca.task` decorators only**: for **packaged `.cloacina` workflows** that a server or a daemon loads. The package loader gives the workflow context, so the module does **not** make a `WorkflowBuilder`.

**Pitfall:** the build of a package fails when its module uses a `WorkflowBuilder`. See [In a package](#in-a-package).
:::

```python
import cloaca

with cloaca.WorkflowBuilder("hello_workflow") as builder:
    builder.description("Simple hello world workflow")

    @cloaca.task()
    def hello_task(context):
        context.set("message", "Hello, World!")
        return context
# The WorkflowBuilder registers the workflow here.
```

## Constructor

### `WorkflowBuilder(name, *, tenant=None, package=None, workflow=None)`

- `name` (str): The workflow name. Use a name that is unique in your application.
- `tenant` (str, optional, keyword-only): The tenant ID of the task namespace. The default is `"public"`.
- `package` (str, optional, keyword-only): The package name of the task namespace. The default is `"embedded"`.
- `workflow` (str, optional, keyword-only): The workflow ID of the task namespace. The default is `name`.

The keyword arguments set the namespace of the `@cloaca.task` functions of
the `with` block. For in-process use, the defaults are correct. In a package,
`tenant` and `package` have no effect.

## In a package

A package has one workflow, the `workflow_name` of its `package.toml`. The
compiler refuses an upload whose module uses a `WorkflowBuilder` or
`register_workflow_constructor`. See
[Packaging Python Workflows](../../../how-to/embed/packaging-python-workflows/).

A package that an earlier compiler built continues to load, and a daemon loads
a Python package with no compiler. These rules then apply to a workflow that the
module makes with a `WorkflowBuilder`, on a daemon and on a server with
`--single-trust`:

- It belongs to the tenant and the package that load. The arguments `tenant`
  and `package` have no effect, and the log has a warning.
- It goes when the package goes.
- The name of a workflow that a `package.toml` declares, or that another
  package has, stays with that workflow. The `WorkflowBuilder` registers nothing
  under that name, and the log has a warning.
- `workflow list` does not show it. A trigger can start it.

## Methods

| Method | Notes |
|--------|-------|
| `description(description)` | Set the description of the workflow. |
| `priority(priority)` | Set the [priority](../../../explanation/priority/) of the workflow: 0 (the highest) to 10 (the lowest). A workflow that sets no priority has priority 5. A value outside 0 to 10 raises `ValueError`. The dispatcher sends the waiting tasks of a workflow with a higher priority first. Each task of an execution gets this priority, if the task does not set its own with `@task(priority=...)`. |
| `tag(key, value)` | Add a tag (strings) for metadata and grouping. A tag does not change the order of the work, also a tag with the key `priority`. |
| `add_task(task)` | Add a task for `build()`: a task ID string (the `id` of a `@cloaca.task` function in the namespace of the builder), or a task function (its name is the task ID). Raises `ValueError` if the namespace has no task with that ID. It sets the tasks for `build()` and for the `with` block: a block that calls `add_task` registers a workflow with those tasks only. |
| `build()` | Check the structure of the workflow and return a `Workflow`. All `WorkflowBuilder` failures raise `ValueError`. |

`build()` and the end of a `with` block check these points:

- The workflow has one task or more.
- No two tasks have the same ID.
- The workflow has no circular dependencies.
- Each dependency is a task of the workflow.

## Context manager

At the end of the `with` block, the `WorkflowBuilder` does these steps:

1. It adds the tasks given to `add_task` to the workflow. If the block did not call `add_task`, it adds all tasks of its namespace.
2. It keeps the description, the tags and the priority that you set in the block.
3. It checks the workflow. If the check fails, it raises `ValueError`.
4. It registers the workflow under its workflow ID.

If the block raises an exception, the `WorkflowBuilder` registers no workflow,
and the exception goes on.

## Workflow

`build()` returns a `Workflow`: a built workflow that a runner can execute.
You cannot change it, and you can run it many times with different contexts.

**Properties (read-only):**

- `name` (str): The name of the workflow
- `description` (str): The description of the workflow, or an empty string
- `version` (str): The workflow version, which the `WorkflowBuilder` calculates from the content of the workflow

**Methods.** These methods return the full task namespace of each task, in
the form `tenant_id::package_name::workflow_id::task_id`:

- `topological_sort()` → `list[str]`: the tasks in a valid execution order
- `get_execution_levels()` → `list[list[str]]`: the tasks in levels. The tasks of one level can run in parallel.
- `get_roots()` → `list[str]`: the tasks with no dependencies
- `get_leaves()` → `list[str]`: the tasks on which no task depends
- `validate()`: raises `ValueError` if the structure of the workflow is not valid

`repr(workflow)` gives `Workflow(name='<name>', tasks=<number of tasks>)`.

### `register_workflow_constructor(name, constructor)`

Calls `constructor` one time, immediately. The constructor must return a
`Workflow`. The function registers that workflow under `name`, so that a
`DefaultRunner` can execute it. If the constructor raises an exception or
does not return a `Workflow`, the function raises `ValueError`. A
`with WorkflowBuilder(...)` block that ends in the constructor registers
nothing itself, so the function registers the workflow under `name` only.

```python
workflow = builder.build()
cloaca.register_workflow_constructor("my_workflow", lambda: workflow)
result = runner.execute("my_workflow", cloaca.Context({"input_data": "example"}))
```

## Workflow inputs

`@cloaca.workflow_params(...)` declares the typed inputs of a packaged
workflow. See [Declare workflow inputs](../../../how-to/embed/declare-workflow-inputs/).
A trigger or a cron schedule gives no params. Thus give a default to each
param of a workflow that a trigger or a cron schedule fires.

## Related classes

- **[Context](../context/)**: the data of a workflow
- **[DefaultRunner](../runner/)**: runs the built workflows
- **[Task Decorator](../task/)**: defines the tasks of a workflow
