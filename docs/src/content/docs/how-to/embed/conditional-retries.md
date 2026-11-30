---
title: "Conditional Retries"
description: "Use retry_condition to retry transient failures but skip non-recoverable ones"
sidebar:
  order: 25
---

By default, a task tries again after each failure, up to the limit that
`retry_attempts` sets. This is correct for a transient error, for example a
network error or lock contention. It is not correct for a permanent error,
for example a validation error or a permission error. Use the
`retry_condition` attribute to select the errors that cause a retry.

## Values

`retry_condition` accepts a string. The Rust `#[task]` macro accepts four
forms:

| value | meaning |
|-------|---------|
| `"all"` (or no value) | Retry after each error. This is the default. |
| `"never"` | Do not retry. The value of `retry_attempts` has no effect. |
| `"transient"` | Retry only after a transient error (see below). |
| `"foo,bar"` (comma list) | Retry only when the error message contains one of the listed substrings. The match is not case-sensitive. |

The runner treats these errors as transient:

- a task timeout, a database error, or a connection pool error
- a task error whose message contains `connection`, `network`, `timeout`,
  `temporary`, `unavailable`, `busy`, `overloaded` or `rate limit` (not
  case-sensitive)

The list is `cloacina_workflow::retry::TRANSIENT_ERROR_PATTERNS`.
`RetryPolicy::should_retry` reads the same list.

The runner tests the error message only, not the details of the failure.
For example, it does not test a Python traceback.

A `RetryPolicy` that you build in Rust can hold more than one condition
(`retry_conditions`). The task retries when any one of them allows it. The
runner and `RetryPolicy::should_retry` use this one rule
(`RetryPolicy::conditions_allow`). The macro and the Python decorator make a
policy with one condition.

The Python `@cloaca.task` decorator accepts `"all"`, `"never"` and
`"transient"` only. It has no substring form.

## Warning: the Rust macro accepts an unknown string

The Rust `#[task]` macro does not reject an unknown string at compile time:

- **`retry_condition`**: If the value is not `"all"`, `"never"` or
  `"transient"`, the macro reads it as a list of substrings. Thus a typo is
  not an error. `retry_condition = "transiant"` matches only errors that
  contain the text "transiant". In practice, the task never retries.
- **`retry_backoff`**: The macro knows only `"fixed"`, `"linear"` and
  `"exponential"`. It changes each other string (for example
  `"exponental"`) to `"exponential"`, with no error and no warning.

The Python decorator is different. If `retry_condition` or `retry_backoff`
has an unknown value, `@cloaca.task` raises `ValueError`.

If retries do not behave as you expect, examine these two strings first.
The Rust behaviour is in
[`generate_retry_policy_code`](https://github.com/colliery-io/cloacina/blob/main/crates/cloacina-macros/src/tasks.rs).

## Rust

```rust
#[task(
    retry_attempts = 3,
    retry_delay_ms = 100,
    retry_condition = "transient",
)]
async fn flaky_api_call(context: &mut Context<Value>) -> Result<(), TaskError> {
    // The runner retries an error whose message contains
    // "connection refused". It does not retry "validation failed".
}

#[task(
    retry_attempts = 3,
    retry_condition = "never",
)]
async fn validation_check(context: &mut Context<Value>) -> Result<(), TaskError> {
    // This task fails after one attempt, whatever the error.
    // `retry_attempts = 3` has no effect here.
}
```

For a full example that you can run, see
[`examples/features/workflows/conditional-retries`](https://github.com/colliery-io/cloacina/tree/main/examples/features/workflows/conditional-retries).

## Python

```python
import cloaca

with cloaca.WorkflowBuilder("flaky_workflow") as builder:
    @cloaca.task(
        retry_attempts=3,
        retry_delay_ms=100,
        retry_condition="transient",
    )
    def flaky_api_call(context):
        raise RuntimeError("connection refused (simulated)")  # retried

    @cloaca.task(
        retry_attempts=3,
        retry_condition="never",
    )
    def validation_check(context):
        raise RuntimeError("invalid input")  # not retried
```

For a full test, see
[`tests/python/test_scenario_33_retry_condition.py`](https://github.com/colliery-io/cloacina/blob/main/tests/python/test_scenario_33_retry_condition.py).

## Custom substring patterns

If the standard values are not sufficient, use a comma-separated list of
substrings. This form is for the Rust macro only:

```rust
#[task(
    id = "scrape_endpoint",
    retry_attempts = 5,
    retry_condition = "rate limit,5xx,deadline exceeded",
)]
```

The runner compares each substring with the error message. The comparison
is not case-sensitive. If one substring matches, the task retries.

## How retry_condition and retry_attempts work together

`retry_attempts` is the maximum number of attempts, the first attempt
included. The runner numbers attempts from 1. `retry_condition` decides only
if the runner schedules the next attempt in that limit.

```text
attempt failed
  │
  ├── attempt < retry_attempts? ── no ──► Failed
  │
  └── yes
        │
        └── retry_condition.should_retry(error)? ── no ──► Failed
                │
                └── yes ──► schedule retry with backoff
```

Thus `retry_attempts = 3, retry_condition = "never"` fails after the first
error. `retry_attempts = 1` also fails after the first error, with each
condition. `retry_attempts = 2, retry_condition = "all"` retries one time
after each error.

## Read the attempt number in a task

A task reads which attempt it is from its context: `1` for the first run, `2`
for the first retry. The executor writes it under the key `task_attempt` for
each attempt. It removes the key from the context that the task returns. So
the executor does not save it, and a later task does not see it. A retry on
another agent reads the next number.

```rust
#[task(retry_attempts = 3)]
async fn load(context: &mut Context<Value>) -> Result<(), TaskError> {
    if context.attempt() == Some(1) {
        // The first run.
    }
    Ok(())
}
```

```python
@cloaca.task(dependencies=[], retry_attempts=3)
def load(context):
    if context.attempt == 1:
        pass  # The first run.
    return context
```

## Packaged workflows and the agent fleet

The policy goes with the task. A packaged workflow keeps the retry policy
of each task in its task metadata. The server applies it as it does for an
embedded task. On an
[agent fleet](../../../explanation/service/execution-agent-fleet/#time-limits-and-retries),
the server also applies the policy of the task. The condition tests the
error text that the agent reports. If a package is older than this
metadata, compile the package again.

## See also

- [`retry_attempts`, `retry_delay_ms`, `retry_backoff` reference](../../../reference/macros/) — the other retry policy attributes
- [`cloacina_workflow::RetryPolicy`](https://docs.rs/cloacina-workflow) — the policy struct
- Source: [`crates/cloacina-workflow/src/retry.rs`](https://github.com/colliery-io/cloacina/blob/main/crates/cloacina-workflow/src/retry.rs)
