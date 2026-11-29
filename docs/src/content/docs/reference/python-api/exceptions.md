---
title: "Exceptions"
description: "How cloaca reports errors: built-in Python exceptions, with one import deadline exception"
sidebar:
  order: 90
---

The `cloaca` module exports **no exception classes**.
It has no `CloacaException`, `WorkflowError`, `TaskError` or `DatabaseError`.
The bindings raise the built-in Python exceptions, one for each error category.
Catch `ValueError`, `KeyError`, `RuntimeError` and the other built-ins directly.

The `CloacinaApiError` class is part of the **`cloacina-client`** service SDK
(`pip install cloacina-client`), not of `cloaca`.
See the [Python SDK](../../sdks/python/) reference.

## Which built-in exception the bindings raise

| Exception | Raised by |
|-----------|-----------|
| `ValueError` | Most validation and operation failures: incorrect decorator arguments (`@cloaca.task`, `@cloaca.trigger`, `@cloaca.constructor`), failures in `WorkflowBuilder.add_task`, `build()` and `__exit__` (unknown task, cycle, validation), incorrect `DefaultRunnerConfig` values, `DefaultRunner.with_schema` with a URL that is not PostgreSQL or an incorrect schema name, and each `DefaultRunner` operation that the runtime refuses. Examples: `execute()` on an unknown workflow, an incorrect cron expression in `register_cron_workflow`, an unknown schedule ID or trigger ID. Also `ComputationGraphBuilder` exit when a `@cloaca.node` function is not in the topology |
| `KeyError` | `cloaca.var(name)` when `CLOACINA_VAR_<name>` is not set. `Context.update()`, `context[key]` and `del context[key]` on a missing key. `Context.secret()` and `secret_field()` when the secret or the field does not exist |
| `RuntimeError` | `DefaultRunner` and `DatabaseAdmin` construction failures (incorrect URL, connection or migration failure, runtime thread stopped). `DatabaseAdmin.create_tenant` and `remove_tenant` failures. `Context.secret()` when no secret resolver is configured (`CLOACINA_SECRET_KEK` is not set) or when the secrets backend fails |
| `PermissionError` | `Context.secret()` and `secret_field()` when the secret exists but the workflow has no grant for it |
| `TypeError` | Arguments of the wrong type, for example an object that is not a dict where the function needs a dict |
| `AttributeError` | `ComputationGraphBuilder` exit when the topology names a node that has no `@cloaca.node` function |

Source: `crates/cloacina-python/src`, in particular `context.rs`, `bindings/runner.rs`,
`bindings/admin.rs`, `computation_graph.rs` and `loader.rs`.

## The import deadline exception

The crate defines one exception of its own: `cloaca.ImportTimeout`
(`crates/cloacina-python/src/import_guard.rs`).
It is a subclass of `BaseException`, not of `Exception`.
The module does not export it, so you cannot import it or catch it by name.

When the server or the agent imports a packaged Python workflow, it sets a deadline.
If the module-level code of the package runs past the deadline, the loader raises `ImportTimeout` in the import thread.
The default deadline is 60 seconds.
To change it, set `CLOACINA_PYTHON_IMPORT_TIMEOUT_SECS` to a positive integer.
Because `ImportTimeout` is a `BaseException`, an `except Exception` block in your module does not stop it.

## A task failure is a result, not an exception

An exception inside a task body makes that task fail.
The runner records the failure and applies the retry policy of the task.
The runner does not raise the exception to the caller of `runner.execute()`.
Examine the [`WorkflowResult`](../pipeline-result/) that `execute()` returns:

```python
import cloaca

runner = cloaca.DefaultRunner("sqlite:///app.db")
result = runner.execute("my_workflow", cloaca.Context())

if result.status != "Completed":
    print(f"Workflow failed: {result.error_message}")
```

## Catch errors

```python
import cloaca

# Construction errors: RuntimeError
try:
    runner = cloaca.DefaultRunner("postgresql://user:pass@nonexistent:5432/db")
except RuntimeError as e:
    print(f"Could not start runner: {e}")

# Operation errors: ValueError
try:
    result = runner.execute("nonexistent_workflow", cloaca.Context())
except ValueError as e:
    print(f"Execution rejected: {e}")

try:
    runner.register_cron_workflow("daily_report", "not a cron expr", "UTC")
except ValueError as e:
    print(f"Invalid cron expression: {e}")

# Variable registry: KeyError
try:
    url = cloaca.var("DATABASE_URL")   # reads CLOACINA_VAR_DATABASE_URL
except KeyError:
    url = "sqlite:///default.db"
```

Each category is a built-in exception, so the usual Python patterns apply.
No package base class exists.
To catch all errors from a `cloaca` call, catch `Exception` and read the message.

## Service client errors (`cloacina-client`, not `cloaca`)

Code that calls a `cloacina-server` over HTTP uses the `cloacina-client` SDK.
That SDK has a typed error:

```python
from cloacina_client import Client, CloacinaApiError

client = Client("http://localhost:8080", api_key="...")
try:
    client.get_workflow("missing")
except CloacinaApiError as e:
    print(e.status, e.code, e.message)   # 404 workflow_not_found ...
```

`CloacinaApiError` holds the fields of the standard `{error, code}` error body
(`clients/python/src/cloacina_client/_client.py`).
`cloaca` never raises it.

## See Also

- **[DefaultRunner](../runner/)**: runner construction and operation errors
- **[Context](../context/)**: key and secret access errors
- **[WorkflowResult](../pipeline-result/)**: examine a failed execution
- **[Python SDK](../../sdks/python/)**: `CloacinaApiError` and the service client
