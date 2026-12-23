---
title: "Testing Workflows"
description: "How to unit test Cloacina workflow logic without a database"
sidebar:
  order: 10
---

This guide shows how to use `cloacina-testing` to unit test the logic of your tasks. The tests need no database, no scheduler and no background threads. The [testing crate reference](../../../reference/testing-crate/) gives the full API.

## Setup

Add `cloacina-testing` as a dev dependency:

```toml
[dev-dependencies]
cloacina-testing = "0.14"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

## Test a workflow

Register your tasks with `TestRunner` and call `run()`. The runner sorts the tasks by their dependencies, also a diamond, and runs them one at a time. Each task gets the context that the task before it returned. The `TestResult` contains the final context:

```rust
use cloacina_testing::TestRunner;
use cloacina::Context;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn test_my_workflow() {
    let result = TestRunner::new()
        .register(Arc::new(FetchDataTask))
        .register(Arc::new(ComputeMetricsTask))
        .run(Context::new())
        .await
        .unwrap();

    result.assert_all_completed();
    assert_eq!(result.context.get("total_count"), Some(&json!(42)));
}
```

If the dependency graph has a cycle, `run()` returns `TestRunnerError::CyclicDependency` with the task IDs of the cycle.

To examine one task, use `result["my_task"].is_completed()`, or iterate over `result.task_outcomes` in the order in which the tasks ran. Index access with an unknown task ID panics.

## Test a failure and its dependents

When a task fails, `TestRunner` skips all the tasks that depend on it, directly or through other tasks. Tasks on independent branches continue to run:

```rust
// fetch (fails) -> transform (skipped); validate_config is independent
result.assert_task_failed("fetch");
result.assert_task_skipped("transform");
result.assert_task_completed("validate_config");
```

`TestRunner` does not read trigger rules. The `DefaultRunner` reads them, and a task with no `trigger_rules` gets `Always`: it runs after a dependency that failed. Thus in a real run, `transform` runs after `fetch` fails, unless it has `trigger_rules = task_success("fetch")`. See [trigger rules](../../../explanation/engine/trigger-rules/).

## Test part of a workflow

The runner ignores a dependency on a task that you did not register. Thus you can test one task alone. Give it the context that its upstream tasks would write:

```rust
let mut ctx = Context::new();
let _ = ctx.insert("raw_data", json!({"rows": [1, 2, 3]}));

let result = TestRunner::new()
    .register(Arc::new(TransformTask))   // depends on FetchTask
    .run(ctx)
    .await
    .unwrap();
```

## Test with BoundaryEmitter

`BoundaryEmitter` makes a context with boundaries, for tasks that process slices of data. It writes the boundaries as a list under the context key `__boundaries`. Use `emit_time_range` for a time range and `emit_offset_range` for an offset range. `BoundaryEmitter` needs no feature flag.

```rust
use cloacina_testing::BoundaryEmitter;
use chrono::Utc;

let ctx = BoundaryEmitter::new()
    .emit_time_range(Utc::now() - chrono::Duration::hours(1), Utc::now())
    .into_context();
```
