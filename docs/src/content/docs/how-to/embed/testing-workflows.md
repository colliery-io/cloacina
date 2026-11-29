---
title: "Testing Workflows"
description: "How to unit test Cloacina workflow logic without a database"
sidebar:
  order: 10
---

This guide shows how to use `cloacina-testing` to unit test the logic of your tasks. The tests need no database, no scheduler and no background threads.

## Prerequisites

- Cloacina added to your project
- Knowledge of the `Task` trait and `Context`

## Setup

Add `cloacina-testing` as a dev dependency:

```toml
[dev-dependencies]
cloacina-testing = "0.12"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

## Test a Simple Workflow

Register your tasks with `TestRunner` and call `run()`. The runner runs the tasks one at a time, in dependency order. Each task gets the context that the task before it returned.

```rust
use cloacina_testing::TestRunner;
use cloacina::Context;
use std::sync::Arc;

#[tokio::test]
async fn test_my_workflow() {
    let result = TestRunner::new()
        .register(Arc::new(FetchDataTask))
        .register(Arc::new(TransformTask))
        .register(Arc::new(LoadTask))
        .run(Context::new())
        .await
        .unwrap();

    result.assert_all_completed();
}
```

## Verify the Context Output

The `TestResult` contains the final context after all tasks have run. Use it to make sure that your tasks wrote the expected data.

```rust
use serde_json::json;

#[tokio::test]
async fn test_task_produces_expected_output() {
    let result = TestRunner::new()
        .register(Arc::new(ComputeMetricsTask))
        .run(Context::new())
        .await
        .unwrap();

    result.assert_all_completed();
    assert_eq!(result.context.get("total_count"), Some(&json!(42)));
}
```

## Test a Failure and Its Dependents

When a task fails, the runner skips all the tasks that depend on it, directly or through other tasks. Tasks on independent branches continue to run.

```rust
#[tokio::test]
async fn test_failure_skips_dependents_but_not_siblings() {
    // Workflow:  fetch (fails) -> transform (skipped)
    //            validate (independent, succeeds)
    let result = TestRunner::new()
        .register(Arc::new(FailingFetchTask))
        .register(Arc::new(TransformTask))       // depends on fetch
        .register(Arc::new(ValidateConfigTask))   // independent
        .run(Context::new())
        .await
        .unwrap();

    result.assert_task_failed("fetch");
    result.assert_task_skipped("transform");
    result.assert_task_completed("validate_config");
}
```

## Test the Dependency Order

The runner sorts the tasks by their dependencies (a topological sort). You can test diamond-shaped and other complex dependency graphs.

```rust
#[tokio::test]
async fn test_diamond_dependency() {
    // A -> B, A -> C, B+C -> D
    let result = TestRunner::new()
        .register(Arc::new(TaskA))
        .register(Arc::new(TaskB))  // depends on A
        .register(Arc::new(TaskC))  // depends on A
        .register(Arc::new(TaskD))  // depends on B and C
        .run(Context::new())
        .await
        .unwrap();

    result.assert_all_completed();
}
```

## Cycle Detection

If your dependency graph has a cycle, `run()` returns `TestRunnerError::CyclicDependency`. The error gives the task IDs of the cycle.

```rust
#[tokio::test]
async fn test_cycle_is_rejected() {
    let result = TestRunner::new()
        .register(Arc::new(TaskX))  // depends on Y
        .register(Arc::new(TaskY))  // depends on X
        .run(Context::new())
        .await;

    assert!(result.is_err());
}
```

## Test Part of a Workflow

You do not have to register each task of a workflow. The runner ignores a dependency on a task that you did not register. Thus you can test one task or a part of the graph alone.

```rust
#[tokio::test]
async fn test_single_task_in_isolation() {
    // TransformTask depends on FetchTask, but we can test it alone
    // by providing the expected context directly
    let mut ctx = Context::new();
    let _ = ctx.insert("raw_data", json!({"rows": [1, 2, 3]}));

    let result = TestRunner::new()
        .register(Arc::new(TransformTask))
        .run(ctx)
        .await
        .unwrap();

    result.assert_all_completed();
    assert!(result.context.get("transformed_data").is_some());
}
```

## Examine the Outcome of One Task

Use index access or the `task_outcomes` map to examine a task. `task_outcomes` keeps the order in which the tasks ran. Index access with an unknown task ID panics.

```rust
#[tokio::test]
async fn test_inspect_outcomes() {
    let result = TestRunner::new()
        .register(Arc::new(MyTask))
        .run(Context::new())
        .await
        .unwrap();

    // Index access
    assert!(result["my_task"].is_completed());

    // Or iterate
    for (task_id, outcome) in &result.task_outcomes {
        println!("{}: {}", task_id, outcome);
    }
}
```

## Test with BoundaryEmitter

`BoundaryEmitter` makes a context with boundaries, for tasks that process slices of data. It writes the boundaries as a list under the context key `__boundaries`. Use `emit_time_range` for a time range and `emit_offset_range` for an offset range. `BoundaryEmitter` needs no feature flag.

```rust
use cloacina_testing::BoundaryEmitter;
use chrono::Utc;

#[tokio::test]
async fn test_continuous_task_with_boundaries() {
    let ctx = BoundaryEmitter::new()
        .emit_time_range(
            Utc::now() - chrono::Duration::hours(1),
            Utc::now(),
        )
        .into_context();

    let result = TestRunner::new()
        .register(Arc::new(ProcessBoundaryTask))
        .run(ctx)
        .await
        .unwrap();

    result.assert_all_completed();
}
```

## Summary

| Want to... | Use |
|---|---|
| Run tasks in dependency order | `TestRunner::new().register(...).run(ctx)` |
| Assert all tasks passed | `result.assert_all_completed()` |
| Check a specific task | `result.assert_task_completed("id")` / `result["id"].is_completed()` |
| Verify output data | `result.context.get("key")` |
| Test a failure and its dependents | `assert_task_failed` + `assert_task_skipped` |
| Test in isolation | Provide pre-built context, register only the task under test |
| Simulate continuous boundaries | `BoundaryEmitter::new().emit_time_range(...).into_context()` |
