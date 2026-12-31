---
title: "Packaged Triggers"
description: "Define event-driven triggers in packaged Python workflows for deployment to the Cloacina daemon"
sidebar:
  order: 24
  label: "14 — Packaged Triggers"
---

In this optional tutorial, you define a trigger next to your Python tasks. Then you put them in a package
and deploy the package to the Cloacina daemon. [Tutorial 07](../07-event-triggers/) showed the trigger API.
When the reconciler of the daemon loads the package, it registers the workflow and the trigger.
See [Running the Daemon](../../../how-to/embed/running-the-daemon/).

## Step 1: Define the workflow

In your entry module (`workflow/data_ingest/tasks.py`), declare the tasks with **bare `@cloaca.task`
decorators at module level**. The loader makes the workflow context from `workflow_name` in `package.toml`.

:::caution
Do *not* put the tasks in a `WorkflowBuilder`. The tasks of a `WorkflowBuilder` are not in the workflow
of the package. The compiler of a server refuses such a package.
:::

```python title="data-ingest/workflow/data_ingest/tasks.py"
import cloaca
from datetime import datetime

@cloaca.task(dependencies=[])
def validate(context):
    print(f"  Validating: {context.get('filename', 'unknown')}")
    context.set("valid", True)
    return context

@cloaca.task(dependencies=["validate"])
def load(context):
    context.set("loaded_at", datetime.now().isoformat())
    return context
```

## Step 2: Define the trigger

Add a trigger at module level, next to the tasks:

```python title="data-ingest/workflow/data_ingest/tasks.py"
import os

@cloaca.trigger(
    name="inbox_watcher",
    on="data_ingest",          # the workflow that this trigger fires (its workflow_name)
    poll_interval="5s",
    allow_concurrent=False
)
def inbox_watcher():
    inbox = os.environ.get("INBOX_PATH", "/data/inbox/")
    new_files = [f for f in os.listdir(inbox) if f.endswith(".parquet")]
    if new_files:
        return cloaca.TriggerResult.fire(cloaca.Context({"filename": new_files[0]}))
    return cloaca.TriggerResult.skip()
```

The parameters:

- `name` identifies the trigger. If you leave it out, the name of the function is the name of the trigger.
- **`on` names the workflow that the trigger fires.** Here it is `data_ingest`, the `workflow_name` in `package.toml`. If you leave out `on`, the reconciler uses the name of the trigger (`inbox_watcher`) as the workflow name, and nothing fires.
- `poll_interval` sets how frequently the scheduler calls the function. The default is `30s`.
- `allow_concurrent=False` stops a second execution for the same context while one is active.

The decorator is the declaration of the trigger. The package manifest has **no trigger section**: if `package.toml` has a `[[triggers]]` section or a `package_type` key, Cloacina rejects the package. The reconciler imports your `entry_module`, the decorator records the trigger, and the reconciler writes a schedule that binds the trigger to the workflow of `on`. Thus the decorator must run when Python imports the module.

## Step 3: Set up the package

```
data-ingest/
├── package.toml
└── workflow/
    └── data_ingest/
        ├── __init__.py
        └── tasks.py        # @cloaca.task + @cloaca.trigger here
```

```toml
[package]
name = "data-ingest"
version = "1.0.0"

[metadata]
language = "python"
workflow_name = "data_ingest"
entry_module = "data_ingest.tasks"
requires_python = ">=3.10"
```

[Packaging Python Workflows](../../../how-to/embed/packaging-python-workflows/) gives the full format and the steps to build the archive.

## Step 4: Test locally

Before you make the package, test the workflow in your process. Put the **import** in a `WorkflowBuilder`
with the same name as `workflow_name`. The `WorkflowBuilder` gives the context that the loader gives.
This test calls the trigger function directly. The runner also polls the trigger, because
a new runner takes each trigger that has `on`. Thus the workflow can run two times in this test.

```python title="data-ingest/workflow/test_local.py"
import cloaca

with cloaca.WorkflowBuilder("data_ingest"):
    import data_ingest.tasks   # registers validate, load and inbox_watcher

runner = cloaca.DefaultRunner(":memory:")
try:
    if data_ingest.tasks.inbox_watcher().is_fire_result():
        context = cloaca.Context({"filename": "orders_20260328.parquet"})
        print(runner.execute("data_ingest", context).status)
finally:
    runner.shutdown()
```

Put a file in a folder for the trigger to find. Then run the test in the folder `data-ingest/`:

```bash title="data-ingest"
mkdir inbox
touch inbox/orders_20260328.parquet
INBOX_PATH=inbox python workflow/test_local.py
```

The program prints `Completed`.

## Step 5: Deploy to the daemon

Copy the `.cloacina` package into the `packages` directory of the daemon home:

```bash
cp data-ingest-1.0.0.cloacina ~/.cloacina/packages/
```

The reconciler imports your `entry_module`, and your `@cloaca.trigger` decorator runs.
The reconciler then registers the trigger, and the scheduler starts to poll it.
