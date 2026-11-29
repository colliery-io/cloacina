---
title: "Python API Reference"
description: "Complete Python API reference for the cloaca package"
sidebar:
  order: 40
  label: "API Reference"
---

This section is the reference for the classes, functions and decorators of the `cloaca` package.

## Where each name is available

The `cloaca` module has two forms. Both use one registration function
(`register_authoring`, `crates/cloacina-python/src/lib.rs`):

- The pip wheel (`pip install cloaca`).
- The module that the server or the agent makes when it loads a packaged Python workflow.

Each author symbol is in both forms.
The wheel also has a **host surface**. Use it to run workflows in your own process.

**Author surface (in both forms):**

- `Context`, `@cloaca.task`, `TaskHandle`, `@cloaca.constructor`
- The trigger-rule functions: `context_value`, `task_success`, `task_failed`,
  `task_skipped`, `all_of`, `any_of`, `none_of`, `always`
- `@cloaca.trigger`, `TriggerResult`, `@cloaca.reactor`
- `WorkflowBuilder`, `Workflow`, `register_workflow_constructor`
- `@cloaca.workflow_params`, `@cloaca.workflow_secrets`, `@cloaca.boundary_schema`
- `TaskNamespace`, `WorkflowContext`
- `RetryPolicy`, `RetryPolicyBuilder`, `BackoffStrategy`, `RetryCondition`
- `ComputationGraphBuilder`, `@cloaca.node`
- The accumulator decorators: `passthrough_accumulator`, `stream_accumulator`,
  `polling_accumulator`, `batch_accumulator`, `state_accumulator`
- `cloaca.var`, `cloaca.var_or`

**Host surface (pip wheel only, never in a packaged workflow):**

| Symbol | Notes |
|--------|-------|
| `DefaultRunner` | The runner that you embed in your process |
| `WorkflowResult` | The return value of `DefaultRunner.execute()` |
| `DefaultRunnerConfig` | The runner configuration |
| `_shutdown_all_runners` | Internal. The module registers it with `atexit`, so the runner threads stop before the interpreter shuts down |
| `DatabaseAdmin`, `TenantConfig`, `TenantCredentials` | Tenant administration. The wheel has these classes only when its `postgres` feature is on. The published PyPI wheel turns it on |

The server or the agent loads each packaged workflow.
The server is the runner, so the host surface is not there.

`@cloaca.boundary_schema` is a decorator for Python only.
It declares the typed shape of the boundary of a Python accumulator.
In Rust, you derive `schemars::JsonSchema` on the boundary type for the same result.
Rust has no `boundary_schema` macro.

- [Context](context/)
- [DefaultRunner](runner/)
- [WorkflowBuilder](workflow-builder/)
- [Database Admin](database-admin/)
- [Task Decorator](task/)
- [Computation Graphs](computation-graphs/)
- [Trigger Decorator](trigger/)
- [Workflow](workflow/)
- [Configuration](configuration/)
- [WorkflowResult](pipeline-result/)
- [Exceptions](exceptions/)
