---
title: "Python API Reference"
description: "Complete Python API reference for the cloaca package"
sidebar:
  order: 40
  label: "API Reference"
---

The `cloaca` module has two forms. One is the pip wheel (`pip install cloaca`).
The other is the module that the server or the agent makes for a packaged
Python workflow. One registration function (`register_authoring`) gives each author
symbol to both. The wheel also has a **host surface**, to run workflows in
your own process.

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
| `DefaultRunner`, `WorkflowResult`, `TaskResult`, `DefaultRunnerConfig` | The [runner](runner/) that you embed in your process, its results and its [configuration](configuration/) |
| `_shutdown_all_runners` | Internal. The module registers it with `atexit`, so the runner threads stop before the interpreter shuts down |
| `DatabaseAdmin`, `TenantConfig`, `TenantCredentials` | Tenant administration. The wheel has these classes only when its `postgres` feature is on. The published PyPI wheel turns it on |

In a packaged workflow the server is the runner, so the host surface is not there.

## Type stubs

The wheel has the type stubs `cloaca/__init__.pyi` and the marker
`cloaca/py.typed`. Thus mypy, pyright and editors see the types of each
symbol above. The stubs give the classes of the host surface also for a
wheel without the `postgres` feature. The Python test suite compares the
stubs with the built module (mypy `stubtest`).

`@cloaca.boundary_schema` is for Python only. It declares the typed shape of
the boundary of a Python accumulator. In Rust, derive `schemars::JsonSchema`
on the boundary type.

