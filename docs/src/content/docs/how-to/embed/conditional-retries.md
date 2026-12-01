---
title: "Conditional Retries"
description: "Use retry_condition to retry transient failures but skip non-recoverable ones"
sidebar:
  order: 25
---

By default, a task tries again after each failure, up to the limit that `retry_attempts` sets. This is correct for a transient error, for example a network error. It is not correct for a permanent error, for example a validation error. Use the `retry_condition` attribute to select the errors that cause a retry.

## Values

| value | meaning |
|-------|---------|
| `"all"` (or no value) | Retry after each error. This is the default. |
| `"never"` | Do not retry. The value of `retry_attempts` has no effect. |
| `"transient"` | Retry only after a transient error (see below). |

The Rust `#[task]` macro also accepts `retry_patterns`, a list of
substrings (see [Custom substring patterns](#custom-substring-patterns)).

The runner treats these errors as transient:

- a task timeout, a database error, or a connection pool error
- a task error whose message contains `connection`, `network`, `timeout`, `temporary`, `unavailable`, `busy`, `overloaded` or `rate limit` (not case-sensitive)

The list is `cloacina_workflow::retry::TRANSIENT_ERROR_PATTERNS`. The runner tests the error message only, not the details of the failure, such as a Python traceback.

A `RetryPolicy` that you build in Rust can hold more than one condition (`retry_conditions`). The task retries when any one of them allows it (`RetryPolicy::conditions_allow`). The macro and the Python decorator make a policy with one condition.

An unknown value is an error. The Rust `#[task]` macro gives a compile error for a `retry_condition` that is not `"all"`, `"never"` or `"transient"`; the error names `retry_patterns`. It also gives a compile error for a `retry_backoff` that is not `"fixed"`, `"linear"` or `"exponential"`. Each error lists the valid values. The Python `@cloaca.task` decorator raises `ValueError`.

## Examples

```rust
#[task(retry_attempts = 3, retry_delay_ms = 100, retry_condition = "transient")]
async fn flaky_api_call(context: &mut Context<Value>) -> Result<(), TaskError> {
    // Retries "connection refused". Does not retry "validation failed".
}

#[task(retry_attempts = 3, retry_condition = "never")]
async fn validation_check(context: &mut Context<Value>) -> Result<(), TaskError> {
    // Fails after one attempt, whatever the error.
}
```

```python
@cloaca.task(retry_attempts=3, retry_delay_ms=100, retry_condition="transient")
def flaky_api_call(context):
    raise RuntimeError("connection refused (simulated)")  # retried
```

The full example is [`examples/features/workflows/conditional-retries`](https://github.com/colliery-io/cloacina/tree/main/examples/features/workflows/conditional-retries).

## Custom substring patterns

If the standard values are not sufficient, give a list of substrings in
`retry_patterns`. This attribute is for the Rust macro only:

```rust
#[task(
    id = "scrape_endpoint",
    retry_attempts = 5,
    retry_patterns = ["rate limit", "5xx", "deadline exceeded"],
)]
```

The runner compares each substring with the error message. The comparison
is not case-sensitive. If one substring matches, the task retries. A
substring can contain a comma.

The list must have one or more strings. Do not use `retry_condition` and
`retry_patterns` on the same task: the macro gives a compile error.

## How retry_condition and retry_attempts work together

`retry_attempts` is the maximum number of attempts, the first attempt included. After a failed attempt, the runner schedules a retry with backoff only if the attempt number is less than `retry_attempts` and `retry_condition` allows the error. Thus `retry_attempts = 1` fails after the first error, with each condition. `retry_attempts = 2, retry_condition = "all"` retries one time.

## Read the attempt number in a task

A task reads its attempt number from its context: `1` for the first run, `2` for the first retry. The executor writes it under the key `task_attempt` for each attempt, and removes it from the context that the task returns. So a later task does not see it. A retry on another agent reads the next number.

```rust
if context.attempt() == Some(1) { /* the first run */ }
```

```python
if context.attempt == 1:
    pass  # the first run
```

## Packaged workflows and the agent fleet

A packaged workflow keeps the retry policy of each task in its task metadata. The server applies it as it does for an embedded task, also on an [agent fleet](../../../explanation/service/execution-agent-fleet/#time-limits-and-retries). There, the condition tests the error text that the agent reports. If a package is older than this metadata, compile the package again.

The other retry attributes (`retry_attempts`, `retry_delay_ms`, `retry_backoff`) are in the [macro reference](../../../reference/macros/).
