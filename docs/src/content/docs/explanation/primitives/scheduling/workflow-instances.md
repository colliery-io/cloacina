---
title: "Workflow Instances"
description: "Define a workflow once, stamp out named, parameterized, scheduled copies of it."
sidebar:
  order: 30
---

A **workflow instance** binds values to the declared `params(...)` of a
workflow and gives the result a name and a schedule, so one workflow becomes
many independent schedules:

```
sync_file  (template, declares: source, dst, mode = "copy")
 ├── sync_prod     source=/prod     dst=/backup/prod     0 * * * *
 ├── sync_staging  source=/staging  dst=/backup/staging  0 3 * * *
 └── sync_archive  source=/archive  dst=/cold            0 4 * * 0
```

The workflow must declare its params first; see
[Declare and validate workflow inputs](../../../../how-to/embed/declare-workflow-inputs/).

An instance is **data, not code**: a serializable value of
`(workflow name + fully-resolved params)`. Defaults are snapshotted when the
instance is built, so a registered instance does not change when the
workflow's defaults change; re-register to adopt new defaults. Values are
validated against the declared params when the instance is created, with the
same check as a per-run context, so a missing required param fails up front
and not at every fire. Instance names are unique per workflow.

## Rust

```rust
use cloacina::workflow_instance::WorkflowInstance;
use cloacina::input_interface::{schema_for, InputSlot};

let declared = vec![
    InputSlot::required("source", schema_for::<String>()),
    InputSlot::required("dst", schema_for::<String>()),
    InputSlot::optional("mode", schema_for::<String>(), Some(serde_json::json!("copy"))),
];

let instance = WorkflowInstance::builder("sync_file")
    .param("source", "/prod")?
    .param("dst", "/backup/prod")?
    .build(&declared)?;          // validates and snapshots defaults

runner
    .register_cron_workflow_instance(&instance, "sync_prod", "0 * * * *", "UTC")
    .await?;

let row = runner.get_workflow_instance("sync_file", "sync_prod").await?;
runner.unregister_workflow_instance("sync_file", "sync_prod").await?;
```

## Python

```python
params = cloaca.Context({"source": "/prod", "dst": "/backup/prod"})
runner.register_workflow_instance(
    "sync_file", "sync_prod", "0 * * * *", "UTC", params
)
```

## Server

On a server, `cloacinactl instance create|list|inspect|delete` and the
`/v1/tenants/{tenant}/workflows/{name}/instances` routes manage instances; see
the [CLI](../../../../reference/cli/#instance) and the
[HTTP API](../../../../reference/http-api/#named-workflow-instances); the
Rust, Python and TypeScript clients have `create_instance`, `list_instances`,
`get_instance` and `delete_instance`. Without a cron expression, an instance
is a named binding that never fires on its own. Instances are tenant-scoped:
another tenant gets a 404. An instance is a schedule row, so
`cloacinactl trigger pause <workflow>` pauses it; there is no instance pause
verb.

## How params reach the workflow

At every fire, the stored params are merged into the run's context as **flat
top-level keys**, the same shape as a manual `execute`:

- The scheduler's **reserved keys always win**: `scheduled_time`,
  `schedule_id`, `schedule_timezone`, `schedule_expression`, `trigger_name`,
  `triggered_at`.
- On a trigger fire, bound params override same-named keys of the trigger's
  payload.
- On a cron fire, the scheduler's `interval_start` and `interval_end` replace
  a bound param of the same name; see
  [the interval of a run](../../../engine/cron-scheduling/#the-interval-of-a-run).

An instance is **not a closure**: it binds serializable data only, which
travels with the run in the context. It is **not a workflow version**: params
do not change the workflow's content hash.
