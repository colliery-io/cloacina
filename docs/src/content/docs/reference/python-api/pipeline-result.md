---
title: "WorkflowResult"
description: "The result object that DefaultRunner.execute() returns"
sidebar:
  order: 80
---

`DefaultRunner.execute()` returns a `WorkflowResult`: the outcome of one
execution. The class name is `WorkflowResult`. The `cloaca` package has no
`PipelineResult` class (`crates/cloacina-python/src/bindings/runner.rs`,
`#[pyclass(name = "WorkflowResult")]`).

`WorkflowResult` is only in the pip-installed `cloaca` wheel, with
`DefaultRunner`. A packaged workflow cannot use it, because there the server
is the runner.

## Properties

You can only read the properties. You cannot set them.

| Property | Type | Meaning |
|----------|------|---------|
| `status` | `str` | The last status of the execution (see the values below) |
| `start_time` | `str` | The start of the execution, as an RFC 3339 timestamp string |
| `end_time` | `str` or `None` | The end of the execution, as an RFC 3339 timestamp string; `None` if the engine did not record it |
| `final_context` | `Context` | The context at the end of the execution |
| `error_message` | `str` or `None` | The failure message if the workflow did not complete; `None` on success |

The timestamps are strings, not `datetime` objects. To calculate with them,
parse them with `datetime.fromisoformat()`. The class has no `duration`,
`workflow_name` or `execution_id` property.

`repr(result)` gives `WorkflowResult(status=<status>, error=<message or None>)`.

## Status values

`status` is the name of a value of the engine's `WorkflowStatus` enum
(`crates/cloacina/src/executor/workflow_executor.rs`):

- `"Completed"`: all tasks completed.
- `"Failed"`: the workflow failed.
- `"Pending"`, `"Running"`, `"Cancelled"`, `"Paused"`: the other values of the
  enum.

## Usage

```python
import cloaca
from datetime import datetime

runner = cloaca.DefaultRunner("sqlite://:memory:")
result = runner.execute("my_workflow", cloaca.Context({"input": 42}))

print(result)  # WorkflowResult(status=Completed, error=None)

if result.status == "Completed":
    output = result.final_context.get("output_data")
    print(f"Output: {output}")
else:
    print(f"Workflow failed: {result.error_message}")

# Timing (the timestamps are RFC 3339 strings)
started = datetime.fromisoformat(result.start_time)
if result.end_time is not None:
    finished = datetime.fromisoformat(result.end_time)
    print(f"Took {(finished - started).total_seconds():.2f}s")
```

## Read the final context

`final_context` is a usual [`Context`](../context/). Use `get()`,
`to_dict()` and the dictionary operations on it:

```python
final = result.final_context

records = final.get("records_processed", 0)
everything = final.to_dict()
```

## Examine a failure

If `status` is not `"Completed"`, `error_message` holds the failure message
of the engine. The result object does not tell which task failed or why. The
execution records in the database hold that data. `final_context` still holds
the values that the tasks wrote before the failure.

```python
if result.status == "Failed":
    print(f"Error: {result.error_message}")
    partial = result.final_context.to_dict()
```

## See Also

- **[DefaultRunner](../runner/)**: `execute()` returns this object
- **[Context](../context/)**: the type of `final_context`
- **[Exceptions](../exceptions/)**: a task failure is a result; a binding error is an exception
