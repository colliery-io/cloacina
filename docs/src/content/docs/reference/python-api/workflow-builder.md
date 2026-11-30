---
title: "WorkflowBuilder"
description: "WorkflowBuilder class for creating workflows"
sidebar:
  order: 30
reviewer: "automation"
review_date: "2025-01-07"
---

The `WorkflowBuilder` class makes workflows. With it, you add tasks, set a
description, a priority and tags, and build a workflow object.

:::note[Note]
**Which pattern to use**

Cloaca has three ways to define a workflow. You cannot use one in place of
another. Select the pattern for the deployment of the workflow:

1. **Context manager, `with cloaca.WorkflowBuilder(...) as builder:`**: for **in-process** workflows that you run yourself with `DefaultRunner`. The `@cloaca.task` functions in the block register in the namespace of the `WorkflowBuilder`. At the end of the block, the `WorkflowBuilder` builds the workflow from these tasks. It registers the workflow in the runtime that your `DefaultRunner` reads. This is the usual case, and the tutorials use it.
2. **`build()` and `register_workflow_constructor`**: also in process, for workflows that your code makes (for example, a factory that makes workflow variants from a configuration). You call `build()` yourself and register a constructor function. See [Build Workflows with WorkflowBuilder](../../../how-to/workflows/build-workflows-with-the-builder/).
3. **`@cloaca.task` decorators with no builder**: for **packaged `.cloacina` workflows** that a server or a daemon loads. The package loader gives the workflow context. Thus a packaged module declares tasks with `@cloaca.task` and does **not** make a `WorkflowBuilder`.

**Pitfall:** a packaged workflow module with a `WorkflowBuilder` does not load, because the loader already gives the workflow context. A packaged module uses only the decorators. See [Packaging Python Workflows](../../../how-to/embed/packaging-python-workflows/).
:::

This page tells about patterns 1 and 2 (in process). For pattern 3, see the
packaging guides.

## Constructor

### `WorkflowBuilder(name, *, tenant=None, package=None, workflow=None)`

Make a `WorkflowBuilder`.

**Parameters:**
- `name` (str): The workflow name
- `tenant` (str, optional, keyword-only): The tenant ID of the task namespace. The default is `"public"`.
- `package` (str, optional, keyword-only): The package name of the task namespace. The default is `"embedded"`.
- `workflow` (str, optional, keyword-only): The workflow ID of the task namespace. The default is `name`.

The keyword arguments set the namespace in which the `@cloaca.task` functions
of the `with` block register. At the end of the block, the `WorkflowBuilder` registers
the workflow under the `workflow` ID. For in-process use, the defaults are
correct.

**Example:**
```python
import cloaca

builder = cloaca.WorkflowBuilder("data_processing_workflow")
```

**Naming rules:**
- Use a name that is unique in your application.
- Use snake_case or kebab-case.
- Do not use spaces or special characters.
- Use a name that tells the purpose of the workflow.

## Configuration Methods

### `description(description)`

Set the description of the workflow.

**Parameters:**
- `description` (str): A description of the workflow for persons

**Example:**
```python
builder = cloaca.WorkflowBuilder("etl_workflow")
builder.description("Extract data from API, transform format, and load to database")
```

### `priority(priority)`

Set the [priority](../../../explanation/priority/) of the workflow. The
dispatcher sends the waiting tasks of a workflow with a higher priority
first. Each task of an execution gets this priority, if the task does not set
its own with `@task(priority=...)`.

**Parameters:**
- `priority` (int): 0 (the highest) to 10 (the lowest). A workflow that sets
  no priority has priority 5. A value outside 0 to 10 raises `ValueError`.

**Example:**
```python
builder = cloaca.WorkflowBuilder("nightly_history_load")
builder.priority(8)
```

The `priority` tag in the tag examples below is only a label. It does not
change the order of the work.

### `tag(key, value)`

Add a tag to the workflow, for metadata and grouping.

**Parameters:**
- `key` (str): The tag key
- `value` (str): The tag value

**Example:**
```python
builder = cloaca.WorkflowBuilder("daily_report")
builder.description("Generate daily sales report")
builder.tag("department", "sales")
builder.tag("frequency", "daily")
builder.tag("priority", "high")
```

**Common tags:**
- `department`: the team or the department that owns the workflow
- `environment`: dev, staging, production
- `priority`: low, medium, high, critical
- `schedule`: daily, weekly, monthly, on-demand
- `category`: for example `etl`, `reporting`, `monitoring` or `cleanup`

## Task Management

### `add_task(task)`

Add a task to the workflow for `build()`.

**Parameters:**
- `task` (str or callable): A task ID string, or a task function

**Raises:** `ValueError` if the namespace of the `WorkflowBuilder` has no task with that ID

**Example:**
```python
with cloaca.WorkflowBuilder("etl_workflow") as builder:
    @cloaca.task()
    def extract_data(context):
        return context

    @cloaca.task(dependencies=["extract_data"])
    def transform_data(context):
        return context

    # Method 1: add by task ID (a string)
    builder.add_task("extract_data")

    # Method 2: add by function
    builder.add_task(transform_data)

    workflow = builder.build()
```

**Task resolution:**
- **String**: the `id` of a `@cloaca.task` function in the namespace of the `WorkflowBuilder`.
- **Function**: a `@cloaca.task` function. The `WorkflowBuilder` uses the name of the function as the task ID.

`add_task` sets the tasks of the workflow, for `build()` and for the `with`
block. If the block calls `add_task`, the workflow that the block registers
has only the tasks given to `add_task`. If the block does not call it, the
workflow has all tasks of the namespace.

## Building Workflows

### `build()`

Check the structure of the workflow and build it.

**Returns:** a `Workflow` object

**Raises:**
- `ValueError`: if the structure of the workflow has a problem. All `WorkflowBuilder` failures raise `ValueError`.

**Example:**
```python
with cloaca.WorkflowBuilder("my_workflow") as builder:
    @cloaca.task(id="task_1")
    def task_1(context):
        return context

    @cloaca.task(id="task_2", dependencies=["task_1"])
    def task_2(context):
        return context

    builder.description("Sample workflow")
    builder.add_task("task_1")
    builder.add_task("task_2")

    workflow = builder.build()
```

**Checks:**
- The workflow has one task or more.
- No two tasks have the same ID.
- The workflow has no circular dependencies.
- Each dependency is a task of the workflow.

## Context Manager Support

`WorkflowBuilder` supports the context manager protocol. At the end of the
`with` block, the `WorkflowBuilder` registers the workflow.

### `with WorkflowBuilder(...) as builder:`

At the end of the block, the `WorkflowBuilder` does these steps:

1. It adds the tasks given to `add_task` to the workflow. If the block did not call `add_task`, it adds all tasks of its namespace.
2. It keeps the description, the tags and the priority that you set in the block.
3. It checks the workflow. If the check fails, it raises `ValueError`.
4. It registers the workflow under its workflow ID.

If the block raises an exception, the `WorkflowBuilder` registers no workflow,
and the exception goes on.

**Example:**
```python
import cloaca

with cloaca.WorkflowBuilder("hello_workflow") as builder:
    builder.description("Simple hello world workflow")

    @cloaca.task()
    def hello_task(context):
        context.set("message", "Hello, World!")
        return context
# The `WorkflowBuilder` registers the workflow here.

# You can run the workflow now
runner = cloaca.DefaultRunner("sqlite://app.db")
context = cloaca.Context()
result = runner.execute("hello_workflow", context)
```

## Task-Oriented Guidance

For examples, workflows that your code makes, conditional construction and
validation, and for help with errors and best practices, see
[Build Workflows with WorkflowBuilder](../../../how-to/workflows/build-workflows-with-the-builder/).

## Related Classes

- **[Context](../context/)**: the data of a workflow
- **[DefaultRunner](../runner/)**: runs the built workflows
- **[Task Decorator](../task/)**: defines the tasks of a workflow
- **[Workflow](../workflow/)**: the built workflow object
