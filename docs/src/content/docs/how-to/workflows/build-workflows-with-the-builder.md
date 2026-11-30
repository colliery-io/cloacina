---
title: "Build Workflows with WorkflowBuilder"
description: "How to define, check and inspect in-process Python workflows with WorkflowBuilder, including dynamic and conditional task sets."
sidebar:
  order: 10
---

This guide shows how to make in-process Python workflows with
`cloaca.WorkflowBuilder`. It shows how to define the tasks, how to make dynamic
or conditional task sets, how to inspect the result and how to catch errors.

For each method, its parameters and its errors, see the
[WorkflowBuilder reference](../../../reference/python-api/workflow-builder/).

## Prerequisites

- The `cloaca` Python package.
- Tasks that you declare with `@cloaca.task` (see the
  [Task Decorator reference](../../../reference/python-api/task/)).
- A `DefaultRunner` to run the workflow (see the
  [DefaultRunner reference](../../../reference/python-api/runner/)).

:::note[Note]
This guide is about **in-process** workflows. For a packaged `.cloacina`
workflow, declare the tasks with `@cloaca.task` at the top level of the module.
Do not make a `WorkflowBuilder`: the loader gives the workflow context. See
[Packaging Python Workflows](../../embed/packaging-python-workflows/).
:::

## How the builder works

Use `WorkflowBuilder` as a context manager:

1. Open a `with cloaca.WorkflowBuilder("<name>") as builder:` block.
2. Declare each task with `@cloaca.task` in the block.
3. Set the description, the tags or the priority on `builder`.

When the block ends, the builder collects each task that you declared in the
block. It checks the workflow and registers it under `<name>`. You do not need
to call `add_task`, `build` or `register_workflow_constructor`.

If you declare a `@cloaca.task` outside a `WorkflowBuilder` block, the
decorator raises `ValueError`:

```text
No workflow context available. Tasks must be defined within a WorkflowBuilder context manager.
```

The builder puts each task in the namespace
`<tenant>::<package>::<workflow>::<task_id>`. The defaults are `public` for the
tenant, `embedded` for the package and the builder name for the workflow. To
change them, use the keyword arguments `tenant=`, `package=` and `workflow=`.

## Build a complete workflow

Define the tasks in the block, then run the workflow by its name.

```python
import cloaca
from datetime import datetime

with cloaca.WorkflowBuilder("user_processing_workflow") as builder:
    builder.description("Fetch, validate, process, and save user data")
    builder.tag("category", "data_processing")
    builder.tag("frequency", "hourly")

    @cloaca.task()
    def fetch_users(context):
        """Fetch user data."""
        users = [
            {"id": 1, "name": "Robin", "email": "robin@example.com"},
            {"id": 2, "name": "Sam", "email": "sam@example.com"},
        ]
        context.set("users", users)
        context.set("fetch_time", datetime.now().isoformat())
        return context

    @cloaca.task(dependencies=["fetch_users"])
    def validate_users(context):
        """Keep the users that have a valid email address."""
        users = context.get("users", [])
        valid_users = [u for u in users if u.get("email") and "@" in u["email"]]
        context.set("valid_users", valid_users)
        context.set("validation_count", len(valid_users))
        return context

    @cloaca.task(dependencies=["validate_users"])
    def process_users(context):
        """Mark each valid user as active."""
        valid_users = context.get("valid_users", [])
        processed_users = [
            {**u, "processed_at": datetime.now().isoformat(), "status": "active"}
            for u in valid_users
        ]
        context.set("processed_users", processed_users)
        return context

    @cloaca.task(dependencies=["process_users"])
    def save_results(context):
        """Record the result."""
        processed_users = context.get("processed_users", [])
        context.set("saved_count", len(processed_users))
        context.set("save_time", datetime.now().isoformat())
        return context

if __name__ == "__main__":
    runner = cloaca.DefaultRunner("sqlite://users.db")

    context = cloaca.Context({"batch_id": "batch_001", "requested_by": "scheduler"})
    result = runner.execute("user_processing_workflow", context)

    if result.status == "Completed":
        final_context = result.final_context
        print(f"Processed {final_context.get('saved_count')} users")
        print(f"Completed at: {final_context.get('save_time')}")

    runner.shutdown()
```

The dependencies set the order of the tasks. The order in which you declare
them in the block has no effect.

`sqlite://users.db` is a relative path. The runner reads `sqlite:///users.db`
as the absolute path `/users.db`.

## Advanced patterns

### Add tasks dynamically

To make a set of tasks at run time, declare the tasks in a loop. Give each task
a unique `id`. Each workflow has its own namespace, so declare the tasks of each
variant in its own block.

```python
def define_dynamic_workflow(task_count):
    """Define and register a workflow with task_count parallel tasks."""
    with cloaca.WorkflowBuilder(f"dynamic_workflow_{task_count}") as builder:
        builder.description(f"Dynamic workflow with {task_count} parallel tasks")

        @cloaca.task(id="initialize")
        def initialize(context):
            return context

        parallel_ids = []
        for i in range(task_count):
            task_id = f"parallel_task_{i}"

            @cloaca.task(id=task_id, dependencies=["initialize"])
            def parallel_task(context):
                return context

            parallel_ids.append(task_id)

        @cloaca.task(id="aggregate_results", dependencies=parallel_ids)
        def aggregate_results(context):
            return context

# Register three variants.
for count in [2, 4, 8]:
    define_dynamic_workflow(count)
```

### Build conditionally

To change the task set with a parameter, put the task declarations in an `if`
statement in the block.

```python
def define_deploy_workflow(environment):
    """Define and register a deploy workflow for one environment."""
    with cloaca.WorkflowBuilder(f"deploy_workflow_{environment}") as builder:
        builder.tag("environment", environment)

        @cloaca.task()
        def prepare_deployment(context):
            return context

        before_deploy = ["prepare_deployment"]

        if environment == "production":
            @cloaca.task(dependencies=["prepare_deployment"])
            def backup_database(context):
                return context

            before_deploy.append("backup_database")

        @cloaca.task(dependencies=before_deploy)
        def deploy_application(context):
            return context

        @cloaca.task(dependencies=["deploy_application"])
        def verify_deployment(context):
            return context

define_deploy_workflow("staging")
define_deploy_workflow("production")
```

### Register a workflow under another name

`cloaca.register_workflow_constructor(name, constructor)` calls `constructor`
one time, at once. The constructor must return a `Workflow`. The function
registers that workflow under `name`.

```python
def create_manual_workflow():
    with cloaca.WorkflowBuilder("manual_workflow") as builder:
        @cloaca.task(id="manual_task")
        def manual_task(context):
            context.set("manual_executed", True)
            return context

        builder.description("Manually registered workflow")
        builder.add_task("manual_task")
        return builder.build()

cloaca.register_workflow_constructor("manual_workflow_alias", create_manual_workflow)
```

A `with` block that ends while `register_workflow_constructor` runs the
constructor registers nothing itself, so the workflow is registered once,
under `manual_workflow_alias`, and not under `manual_workflow`. A call of
`create_manual_workflow()` outside `register_workflow_constructor` registers
it under `manual_workflow`, as any block does.

## Check and inspect a workflow

### Get a Workflow object

`builder.build()` checks the tasks that you added with `builder.add_task` and
returns a `Workflow` object. `add_task` takes a task ID or the decorated
function. Call both in the block, after the task declarations.

```python
with cloaca.WorkflowBuilder("inspect_workflow") as builder:
    @cloaca.task()
    def extract(context):
        return context

    @cloaca.task(dependencies=["extract"])
    def transform(context):
        return context

    @cloaca.task(dependencies=["transform"])
    def load(context):
        return context

    builder.add_task("extract")
    builder.add_task(transform)   # A function reference also works.
    builder.add_task("load")
    workflow = builder.build()
```

### Inspect the order and the parallel groups

A `Workflow` object has the properties `name`, `description` and `version`.
It also has these methods:

| Method | Returns |
|---|---|
| `topological_sort()` | The task namespaces in the order of execution. |
| `get_execution_levels()` | A list of levels. Each level is a list of task namespaces with no dependency between them. |
| `get_roots()` | The tasks with no dependencies. |
| `get_leaves()` | The tasks that no other task depends on. |
| `validate()` | `None`. Raises `ValueError` if the workflow is not valid. |

Each task appears as its full namespace, for example
`public::embedded::inspect_workflow::extract`.

```python
def inspect_workflow(workflow):
    """Print the structure of a workflow."""
    print(f"Workflow: {workflow.name}")
    print(f"Version: {workflow.version}")
    print(f"Description: {workflow.description}")

    print(f"Execution order: {' -> '.join(workflow.topological_sort())}")
    print(f"Root tasks: {workflow.get_roots()}")
    print(f"Leaf tasks: {workflow.get_leaves()}")

    # The tasks in one level have no dependency between them,
    # so they can run in parallel.
    for i, level in enumerate(workflow.get_execution_levels()):
        print(f"  Level {i}: {level}")

inspect_workflow(workflow)
```

## Handle errors

### Know the common build errors

Each builder error is a `ValueError`:

| Cause | When | Message starts with |
|---|---|---|
| `add_task` names a task that is not in the namespace of the builder | at `add_task` | `Task '<id>' not found in registry.` |
| `add_task` gets an object that is not a string or a function | at `add_task` | `Task must be either a string task ID or a function object` |
| `build` with no tasks | at `build` | `Failed to build workflow: Workflow cannot be empty` |
| A dependency names a task that the workflow does not have | at `build`, or when the block ends | `Failed to build workflow: Missing dependency` or `Workflow validation failed: Missing dependency` |
| A circular dependency | at `build`, or when the block ends | `Failed to build workflow: Circular dependency detected` or `Workflow validation failed: Circular dependency detected` |

```python
import cloaca

# A task that the builder cannot find.
builder = cloaca.WorkflowBuilder("broken_workflow")
try:
    builder.add_task("nonexistent_task")
except ValueError as e:
    print(f"Missing task error: {e}")

# A circular dependency. The error occurs when the block ends.
try:
    with cloaca.WorkflowBuilder("circular_workflow") as builder:
        @cloaca.task(dependencies=["task_b"])
        def task_a(context):
            return context

        @cloaca.task(dependencies=["task_a"])
        def task_b(context):
            return context
except ValueError as e:
    print(f"Circular dependency error: {e}")
```

### Build defensively

To keep one bad workflow from stopping the program, catch `ValueError` around
the block.

```python
def define_workflow_safely(name, define_tasks, description=None):
    """Define a workflow. Return False if the definition fails."""
    try:
        with cloaca.WorkflowBuilder(name) as builder:
            if description:
                builder.description(description)
            define_tasks()
        print(f"Registered workflow: {name}")
        return True
    except ValueError as e:
        print(f"Failed to define workflow {name}: {e}")
        return False

def etl_tasks():
    @cloaca.task()
    def extract(context):
        return context

    @cloaca.task(dependencies=["extract"])
    def load(context):
        return context

define_workflow_safely("safe_workflow", etl_tasks, "Safely defined workflow")
```

The decorators in `etl_tasks` run in the block, so they use the workflow
context of the block.

## Best practices

### Name workflows clearly

Use descriptive names, and use one naming style in an application.

```python
# Good: descriptive and consistent.
cloaca.WorkflowBuilder("user_registration_workflow")
cloaca.WorkflowBuilder("daily_sales_report")

# Avoid: not descriptive, or a different style.
cloaca.WorkflowBuilder("workflow1")
cloaca.WorkflowBuilder("UserWorkflow")
```

### Put the definitions in functions

Put each `with` block in a function. Call each function one time at startup.
Then the runner knows each workflow name before you run it.

```python
def define_all_workflows():
    """Define and register each workflow of the application."""
    define_deploy_workflow("staging")
    define_deploy_workflow("production")
    for count in [2, 4, 8]:
        define_dynamic_workflow(count)

define_all_workflows()
```

## Related reference

- **[WorkflowBuilder](../../../reference/python-api/workflow-builder/)**: the full builder API.
- **[Context](../../../reference/python-api/context/)**: the data that the tasks share.
- **[DefaultRunner](../../../reference/python-api/runner/)**: runs the workflows.
- **[Task Decorator](../../../reference/python-api/task/)**: declares the tasks.
- **[Workflow](../../../reference/python-api/workflow/)**: the object that `build()` returns.
