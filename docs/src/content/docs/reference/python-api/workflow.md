---
title: "Workflow"
description: "A Workflow object is a built workflow that a runner can execute"
sidebar:
  order: 60
---

The `Workflow` class is a built workflow that a runner can execute. Usually,
you make a workflow with the [WorkflowBuilder](../workflow-builder/) class.

## Overview

A workflow holds its tasks, their dependencies and its metadata. These set the
order in which the tasks run. You cannot change a built workflow. You can run
it many times with different contexts.

## Creating Workflows

Make a workflow with the `WorkflowBuilder`:

```python
import cloaca

with cloaca.WorkflowBuilder("my_workflow") as builder:
    @cloaca.task()
    def task_a(context):
        context.set("step", "A completed")
        return context

    @cloaca.task(dependencies=["task_a"])
    def task_b(context):
        previous_step = context.get("step")
        context.set("step", f"{previous_step}, B completed")
        return context

    builder.description("Example workflow with dependencies")
    builder.add_task("task_a")
    builder.add_task("task_b")

    workflow = builder.build()
```

## Declaring input params

`@cloaca.workflow_params(...)` declares the typed inputs of a packaged
workflow. A caller gives these inputs when it requests an execution. This is
the Python form of Rust's `#[workflow(params(...))]`. Put it on the entry task
of the workflow. Each entry is `name=Type` (required) or
`name=(Type, default)` (optional).

The compiler parses these entries from the package source when it builds the
package. It makes a JSON Schema `InputSlot` from each entry. The slots are in
the `declared_params` of the workflow, and the Run dialog of the web UI shows
them as a typed form. At run time, the decorator does nothing: it gives back
the decorated function without a change.

```python
@cloaca.workflow_params(
    source_id=str,             # required
    batch_size=(int, 500),     # optional, default 500
)
@cloaca.task(dependencies=[])
def prepare(context):
    return context
```

| Form | Meaning |
|---|---|
| `name=Type` | A required param. `Type` is `str`, `int`, `float`, `bool`, `list` or `dict`. |
| `name=(Type, default)` | An optional param with a default. |

The compiler drops a param with a different type, and the build does not
fail.

The execute API of the server checks the declared params. It refuses a
request with no value for a required param. It also refuses a value with the
wrong type. It does not refuse a key that the workflow does not declare. For
the full flow (Rust, Python and
the `declared_params` API), see
[Declare workflow inputs](../../../how-to/embed/declare-workflow-inputs/).

> A trigger or a cron schedule fires a workflow with no params from a caller.
> Thus give a default to each param of such a workflow. Then it can fire
> without a person.

## Workflow Properties and Methods

The built `Workflow` object has three read-only properties and five
inspection methods (`crates/cloacina-python/src/workflow.rs`, `PyWorkflow`).

**Properties:**

- `name` (str): The name of the workflow
- `description` (str): The description of the workflow, or an empty string
- `version` (str): The workflow version, which the `WorkflowBuilder` calculates from the content of the workflow

**Methods:**

The methods return the full task namespace of each task, in the form
`tenant_id::package_name::workflow_id::task_id`.

- `topological_sort()` → `list[str]`: the tasks in a valid execution order
- `get_execution_levels()` → `list[list[str]]`: the tasks in levels. The tasks of one level can run in parallel.
- `get_roots()` → `list[str]`: the tasks with no dependencies
- `get_leaves()` → `list[str]`: the tasks on which no task depends
- `validate()`: raises `ValueError` if the structure of the workflow is not valid

`repr(workflow)` gives `Workflow(name='<name>', tasks=<number of tasks>)`.

```python
print(f"Workflow name: {workflow.name}")
print(f"Description: {workflow.description}")
print(f"Version: {workflow.version}")
print(f"Execution order: {workflow.topological_sort()}")
print(f"Parallel levels: {workflow.get_execution_levels()}")
```

## Execution

A [DefaultRunner](../runner/) runs workflows:

```python
runner = cloaca.DefaultRunner("sqlite://:memory:")

# Register the workflow
cloaca.register_workflow_constructor("my_workflow", lambda: workflow)

context = cloaca.Context({"input_data": "example"})
result = runner.execute("my_workflow", context)

print(f"Execution status: {result.status}")
print(f"Final context: {result.final_context.to_dict()}")
```

`register_workflow_constructor(name, constructor)` calls `constructor` one
time, immediately. The constructor must return a `Workflow`. The function
registers that workflow under `name`. If the constructor raises an exception
or does not return a `Workflow`, the function raises `ValueError`. A
`with WorkflowBuilder(...)` block that ends in the constructor registers
nothing itself, so the workflow is registered under `name` only.

## Workflow Validation

The `WorkflowBuilder` checks the workflow when it builds it:

```python
try:
    workflow = builder.build()
    print("Workflow is valid")
except ValueError as e:
    print(f"Validation failed: {e}")
```

Common validation errors:
- Circular dependencies between tasks
- A dependency on a task that is not in the workflow
- Two tasks with the same ID
- A workflow with no tasks

## See Also

- **[WorkflowBuilder](../workflow-builder/)**: build workflows
- **[Task Decorator](../task/)**: define the tasks of a workflow
- **[DefaultRunner](../runner/)**: run workflows
- **[Context](../context/)**: the data that tasks share
- **Tutorials**: for full examples (ETL, parallel fan-in, error handling), see the [embedded tutorials](../../../tutorials/embed/), in particular [Dependencies](../../../tutorials/embed/03-dependencies/) and [Error Handling](../../../tutorials/embed/04-error-handling/).
