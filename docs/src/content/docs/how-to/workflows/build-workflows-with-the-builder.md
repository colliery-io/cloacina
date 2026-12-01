---
title: "Build Workflows with WorkflowBuilder"
description: "How to define, check and inspect in-process Python workflows with WorkflowBuilder, including dynamic and conditional task sets."
sidebar:
  order: 10
---

This guide shows how to make in-process Python workflows with `cloaca.WorkflowBuilder`, with dynamic or conditional task sets. For each method, its parameters and its errors, see the [WorkflowBuilder reference](../../../reference/python-api/workflow-builder/) and the [Workflow reference](../../../reference/python-api/workflow-builder/).

:::note[Note]
This guide is about **in-process** workflows. For a packaged `.cloacina` workflow, do not make a `WorkflowBuilder`. See [Packaging Python Workflows](../../embed/packaging-python-workflows/).
:::

## How the builder works

1. Open a `with cloaca.WorkflowBuilder("<name>") as builder:` block.
2. Declare each task with `@cloaca.task` in the block.
3. Set the description, the tags or the priority on `builder`.

When the block ends, the `WorkflowBuilder` collects each task that you declared in the block. It checks the workflow and registers it under `<name>`. You do not need to call `add_task`, `build` or `register_workflow_constructor`.

If you declare a `@cloaca.task` outside a `WorkflowBuilder` block, the decorator raises `ValueError`: `No workflow context available. Tasks must be defined within a WorkflowBuilder context manager.`

The `WorkflowBuilder` puts each task in the namespace `<tenant>::<package>::<workflow>::<task_id>`. The defaults are `public` for the tenant, `embedded` for the package and the name of the `WorkflowBuilder` for the workflow. To change them, use the keyword arguments `tenant=`, `package=` and `workflow=`.

```python
import cloaca

with cloaca.WorkflowBuilder("user_processing_workflow") as builder:
    builder.description("Fetch and validate user data")
    builder.tag("category", "data_processing")

    @cloaca.task()
    def fetch_users(context):
        context.set("users", [{"id": 1, "name": "Robin", "email": "robin@example.com"}])
        return context

    @cloaca.task(dependencies=["fetch_users"])
    def validate_users(context):
        users = context.get("users", [])
        context.set("valid_users", [u for u in users if "@" in u.get("email", "")])
        return context

runner = cloaca.DefaultRunner("sqlite://users.db")
result = runner.execute("user_processing_workflow", cloaca.Context({"batch_id": "batch_001"}))
runner.shutdown()
```

The dependencies set the order of the tasks. The order in which you declare them in the block has no effect.

`sqlite://users.db` is a relative path. The runner reads `sqlite:///users.db` as the absolute path `/users.db`.

## Add tasks dynamically

To make a set of tasks at run time, declare the tasks in a loop. Give each task a unique `id`. Each workflow has its own namespace, so declare the tasks of each variant in its own block. Put each block in a function, and call the functions at startup, so that the runner knows each workflow name before you run it.

```python
def define_dynamic_workflow(task_count):
    with cloaca.WorkflowBuilder(f"dynamic_workflow_{task_count}"):
        @cloaca.task(id="initialize")
        def initialize(context):
            return context

        parallel_ids = []
        for i in range(task_count):
            @cloaca.task(id=f"parallel_task_{i}", dependencies=["initialize"])
            def parallel_task(context):
                return context
            parallel_ids.append(f"parallel_task_{i}")

        @cloaca.task(id="aggregate_results", dependencies=parallel_ids)
        def aggregate_results(context):
            return context

for count in [2, 4, 8]:
    define_dynamic_workflow(count)
```

## Build conditionally

To change the task set with a parameter, put the task declarations in an `if` statement in the block:

```python
def define_deploy_workflow(environment):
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
```

## Register a workflow under another name

`cloaca.register_workflow_constructor(name, constructor)` calls `constructor` one time, at once. The constructor must return a `Workflow`. The function registers that workflow under `name`. To get a `Workflow`, call `builder.add_task(...)` for each task (a task ID or the decorated function), then `builder.build()`, in the block after the task declarations. A `with` block that ends while `register_workflow_constructor` runs the constructor registers nothing itself, so the function registers the workflow once, under `name`. A `with` block that ends outside `register_workflow_constructor` registers the workflow under its own name, as any block does.

## Inspect a workflow

A `Workflow` object has the methods `topological_sort()`, `get_execution_levels()`, `get_roots()`, `get_leaves()` and `validate()`. Each task appears as its full namespace, for example `public::embedded::inspect_workflow::extract`. The tasks in one level of `get_execution_levels()` have no dependency between them, so they can run in parallel.

## Build errors

Each `WorkflowBuilder` error is a `ValueError`. To keep one bad workflow from stopping the program, catch `ValueError` around the block.

| Cause | When | Message starts with |
|---|---|---|
| `add_task` names a task that is not in the namespace of the builder | at `add_task` | `Task '<id>' not found in registry.` |
| `add_task` gets an object that is not a string or a function | at `add_task` | `Task must be either a string task ID or a function object` |
| `build` with no tasks | at `build` | `Failed to build workflow: Workflow cannot be empty` |
| A dependency names a task that the workflow does not have | at `build`, or when the block ends | `Failed to build workflow: Missing dependency` or `Workflow validation failed: Missing dependency` |
| A circular dependency | at `build`, or when the block ends | `Failed to build workflow: Circular dependency detected` or `Workflow validation failed: Circular dependency detected` |
