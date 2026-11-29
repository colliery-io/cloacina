---
title: "Packaged Triggers"
description: "Define event-driven triggers in packaged Python workflows for deployment to the Cloacina daemon"
sidebar:
  order: 24
  label: "14 — Packaged Triggers"
---

In this tutorial, you define triggers next to your Python tasks. Then you put them in a package
and deploy the package to the Cloacina daemon.
[Tutorial 07](../07-event-triggers/) showed the trigger API. This tutorial shows how to declare
triggers and workflows in a package. The reconciler registers them when it loads the package.
The reconciler is the part of the daemon that finds, validates and registers packages.

## Learning Objectives

- Define triggers next to tasks in a packaged workflow
- Know that the `@cloaca.trigger` decorator *is* the declaration. The manifest has no trigger section.
- Put a workflow with a trigger in a `.cloacina` archive
- See how the reconciler connects triggers to workflows when it loads a package

## Prerequisites

- You completed [Tutorial 07: Event Triggers](../07-event-triggers/).
- You know the daemon. See [Running the Daemon](../../../how-to/embed/running-the-daemon/).

## Time Estimate

20-25 minutes

## Step 1: Define the Workflow

Start with the workflow that the trigger fires. In your entry module
(`workflow/data_ingest/tasks.py`), declare tasks with **bare `@cloaca.task`
decorators at module level**. In a packaged workflow, the loader makes the
workflow context from `workflow_name` in `package.toml`.

:::caution
Do *not* put the tasks in a `WorkflowBuilder`. A `WorkflowBuilder` hides the context of the loader,
and the package then loads with no tasks.
:::

```python
import cloaca
from datetime import datetime

@cloaca.task(dependencies=[])
def validate(context):
    """Validate the incoming data file."""
    filename = context.get("filename", "unknown")
    print(f"  Validating: {filename}")
    context.set("valid", True)
    return context

@cloaca.task(dependencies=["validate"])
def load(context):
    """Load validated data into the warehouse."""
    filename = context.get("filename", "unknown")
    print(f"  Loading: {filename}")
    context.set("loaded_at", datetime.now().isoformat())
    return context
```

This is a usual workflow. It has no trigger yet.

## Step 2: Define the Trigger

Add a trigger at module level, next to the tasks. The loader registers triggers
separately from the task graph of the workflow:

```python
@cloaca.trigger(
    name="inbox_watcher",
    on="data_ingest",          # the workflow this trigger fires (its workflow_name)
    poll_interval="5s",
    allow_concurrent=False
)
def inbox_watcher():
    """
    Poll for new files in the inbox directory.

    Returns TriggerResult.fire() with context when a new file
    is detected, or TriggerResult.skip() when nothing is found.
    """
    # In a real trigger, you'd check a filesystem, API, queue, etc.
    import os
    inbox = os.environ.get("INBOX_PATH", "/data/inbox/")

    new_files = [f for f in os.listdir(inbox) if f.endswith(".parquet")]
    if new_files:
        filename = new_files[0]
        ctx = cloaca.Context({
            "filename": filename,
            "trigger_name": "inbox_watcher",
            "triggered_at": datetime.now().isoformat(),
        })
        return cloaca.TriggerResult.fire(ctx)

    return cloaca.TriggerResult.skip()
```

The parameters:

- `name` identifies the trigger. If you leave it out, the name of the function is the name of the trigger.
- **`on` names the workflow that the trigger fires.** Here it is `data_ingest`, the `workflow_name` in `package.toml`.
- `poll_interval` sets how frequently the scheduler calls the function. The default is `30s`.
- `allow_concurrent=False` stops a second execution for the same context while one is active.

Make sure that `on` is correct. If you leave out `on`, the reconciler uses the name of the trigger
(`inbox_watcher`) as the workflow name. That name is not `data_ingest`, so nothing fires.
The decorator is the *only* place where you declare these values. No manifest entry must agree with it.

## Step 3: Declare Triggers in Code, Not in the Manifest

The package manifest has **no trigger section**. The `@cloaca.trigger` decorator *is* the declaration.
The reconciler imports your `entry_module`, and the decorator records the trigger: its name, poll interval and configuration.
Then the reconciler reads the `on` value of the trigger and writes a schedule that binds the trigger to that workflow (`data_ingest`).

The manifest (`package.toml`) holds only the identity of the package and `[metadata]`.
If the manifest has a `[[triggers]]` section or a `package_type` key, Cloacina rejects the package.

Thus the decorator `@cloaca.trigger` must run when Python imports the module. Put it at module level, as you do with `@cloaca.task`.

## Step 4: Set Up the Package

A `.cloacina` package has a `package.toml` at the top, and your module tree in
`workflow/`:

```
data-ingest/
├── package.toml
└── workflow/
    └── data_ingest/
        ├── __init__.py
        └── tasks.py        # @cloaca.task + @cloaca.trigger here
```

`package.toml`:

```toml
[package]
name = "data-ingest"
version = "1.0.0"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
language = "python"
workflow_name = "data_ingest"
entry_module = "data_ingest.tasks"
description = "File ingestion workflow with inbox watcher trigger"
requires_python = ">=3.10"
```

`entry_module` is the dotted path, **relative to `workflow/`**, that the loader
imports to find the tasks and triggers. If a Python package has no `entry_module`, the loader uses
the package name with `_` in place of `-`, and `.tasks` after it. Here, that is `data_ingest.tasks`.

The `[package]` keys `interface`, `interface_version` and `extension` have these values by default, so you can leave them out.
See [Packaging Python Workflows](../../../how-to/embed/packaging-python-workflows/)
for the full format and the steps to build and deploy.

## Step 5: Test Locally

Before you make the package, test the workflow in your process. The module uses bare decorators.
Thus put the **import** in a `WorkflowBuilder` with the same name as `workflow_name`.
The `WorkflowBuilder` gives the context that the package loader gives. Use it only for local tests, not in the package.

This test calls the trigger function directly. The runner does not poll the trigger.

```python
import cloaca

with cloaca.WorkflowBuilder("data_ingest"):
    import data_ingest.tasks   # registers validate/load + inbox_watcher

def test_trigger_and_workflow():
    """Simulate what the daemon does on trigger fire."""
    runner = cloaca.DefaultRunner(":memory:")

    try:
        # Simulate a trigger poll that fires
        result = data_ingest.tasks.inbox_watcher()

        if result.is_fire_result():
            # Execute the workflow with the trigger's context
            context = cloaca.Context({
                "filename": "orders_20260328.parquet",
                "trigger_name": "inbox_watcher",
            })
            wf_result = runner.execute("data_ingest", context)
            print(f"Workflow status: {wf_result.status}")
    finally:
        runner.shutdown()
```

## Step 6: Deploy to the Daemon

Copy your `.cloacina` package into the `packages` directory of the daemon home (`~/.cloacina/packages/` by default).
The reconciler imports your `entry_module`, and your `@cloaca.trigger` decorator runs.
The reconciler then registers the trigger, and the scheduler starts to poll it.

```bash
cp data-ingest-1.0.0.cloacina ~/.cloacina/packages/
```

:::note[No manifest entry for triggers]
The `@cloaca.trigger` decorator is the declaration. Thus `package.toml` has no `triggers`
list that must agree with the code. If you add one, or a `package_type` key, Cloacina rejects the package.
Make sure that the decorator runs when Python imports the module.
:::

## What You Learned

- `@cloaca.trigger` *is* the declaration. It records the trigger when Python imports the module. Its `on=` names the workflow that the trigger fires.
- The manifest (`package.toml`) holds only the identity of the package and `[metadata]`. It has no trigger section.
- Triggers go in the same `.cloacina` archive as the tasks.
- The reconciler imports your `entry_module` when it loads the package, and connects the triggers to the workflows.

## Where to go next

This optional tutorial follows [07 — Event Triggers](../07-event-triggers/).
It puts a trigger in a `.cloacina` package. It is the last tutorial.

- [Packaging Python Workflows](../../../how-to/embed/packaging-python-workflows/): the full `package.toml` format and the build steps
- [Running the Daemon](../../../how-to/embed/running-the-daemon/): deploy your package
- [Package Format](../../../explanation/engine/package-format/): the contents of a `.cloacina` archive
