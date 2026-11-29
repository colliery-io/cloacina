---
title: "08 — Task Deferral"
description: "Release concurrency slots while waiting for external conditions with TaskHandle and defer_until"
sidebar:
  order: 18
---

Sometimes a task waits for a long time, for example for I/O, an external service or a file.
While it waits, the task must not hold a concurrency slot.
A `#[task]` function can accept a `TaskHandle` and call `defer_until`.
`defer_until` releases the slot and polls a condition. When the condition is true,
it claims a slot again. While the task waits, the executor can run other tasks.

This tutorial uses Rust. The [Python section](#python) at the end shows the same call in Python.

## Prerequisites

- You completed [Tutorial 01 — First Workflow](../01-first-workflow/).
- You know the `#[task]` and `#[workflow]` macros and Rust async/await.

## Step 1 — Write a task that defers, and a downstream task

`wait_for_data` has a second parameter, `handle: &mut TaskHandle`. If the second parameter
has the name `handle` or `task_handle`, the executor gives the task a `TaskHandle` at runtime.
In the task, `defer_until` releases the slot and polls until the condition returns `true`.
`process_data` is a usual task. It runs after the deferred task completes.

The example uses `tracing`, `tracing-subscriber` and `chrono`. Add them to your dependencies.

```rust
use cloacina::executor::WorkflowExecutor; // brings `execute` into scope
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::{task, workflow, Context, TaskError, TaskHandle};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tracing::info;

#[workflow(
    name = "deferred_pipeline",
    description = "Pipeline demonstrating deferred task execution"
)]
pub mod deferred_pipeline {
    use super::*;

    #[task]
    pub async fn wait_for_data(
        context: &mut Context<serde_json::Value>,
        handle: &mut TaskHandle,
    ) -> Result<(), TaskError> {
        info!("wait_for_data: Starting — will defer until data is ready");

        // Simulate an external readiness check.
        // In production this would call an API, check a file, etc.
        let poll_count = Arc::new(AtomicUsize::new(0));
        let pc = poll_count.clone();

        handle
            .defer_until(
                move || {
                    let pc = pc.clone();
                    async move {
                        let n = pc.fetch_add(1, Ordering::SeqCst);
                        info!("wait_for_data: polling external source (attempt {})", n + 1);
                        // Simulate: data becomes ready after 3 polls
                        n >= 2
                    }
                },
                Duration::from_millis(500),
            )
            .await
            .map_err(|e| TaskError::ExecutionFailed {
                message: format!("defer_until failed: {e}"),
                task_id: "wait_for_data".into(),
                timestamp: chrono::Utc::now(),
            })?;

        info!(
            "wait_for_data: Data is ready after {} polls — slot reclaimed",
            poll_count.load(Ordering::SeqCst)
        );

        // Write the "received" data into context for downstream tasks
        context.insert("external_data", json!({"status": "ready", "records": 42}))?;
        Ok(())
    }

    #[task(dependencies = ["wait_for_data"])]
    pub async fn process_data(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        let data = context
            .get("external_data")
            .ok_or_else(|| TaskError::ExecutionFailed {
                message: "external_data not found in context".into(),
                task_id: "process_data".into(),
                timestamp: chrono::Utc::now(),
            })?
            .clone();

        let records = data.get("records").and_then(|v| v.as_u64()).unwrap_or(0);
        context.insert("processed_count", json!(records))?;
        context.insert("processing_complete", json!(true))?;

        info!("process_data: Processed {} records", records);
        Ok(())
    }
}
```

`defer_until` takes a condition closure and a poll interval. The closure returns
`impl Future<Output = bool>`, and `defer_until` calls it one time in each poll interval.
`defer_until` returns `Result<(), ExecutorError>`. The example changes the error into a `TaskError`.

`defer_until` releases the slot when it starts. It claims a slot again when the condition first returns `true`.
In this example, that occurs after three polls.

## Step 2 — Run the workflow

```rust
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("deferred_tasks=info,cloacina=info")
        .init();

    let _ = std::fs::remove_file("deferred-tasks.db");

    let runner =
        DefaultRunner::with_config("sqlite://deferred-tasks.db", DefaultRunnerConfig::default())
            .await?;

    // Workflow is auto-registered by the #[workflow] macro.
    let result = runner.execute("deferred_pipeline", Context::new()).await?;

    info!("Status: {:?}", result.status);
    if let Some(count) = result.final_context.get("processed_count") {
        info!("Processed {} records", count);
    }

    runner.shutdown().await?;
    Ok(())
}
```

The executor sees that `wait_for_data` needs a handle, and gives it one at
runtime. The output is similar to this:

```text
wait_for_data: Starting — will defer until data is ready
wait_for_data: polling external source (attempt 1)
wait_for_data: polling external source (attempt 2)
wait_for_data: polling external source (attempt 3)
wait_for_data: Data is ready after 3 polls — slot reclaimed
process_data: Processed 42 records
Status: Completed
Processed 42 records
```

The three poll lines show that the task deferred and then continued.
`Status: Completed` and the 42 records show that the task claimed a slot again
and that the downstream task ran. The full source is in
`examples/features/workflows/deferred-tasks/`.

## Python

In Python, if the second parameter of a task has the name `handle` or `task_handle`,
the executor gives the task a `TaskHandle`. The condition is a function that returns a `bool`:

```python
import cloaca

polls = {"n": 0}

def data_ready():
    polls["n"] += 1
    return polls["n"] >= 3

with cloaca.WorkflowBuilder("deferred_pipeline") as builder:
    builder.description("Workflow with a deferred task")

    @cloaca.task()
    def wait_for_data(context, handle):
        handle.defer_until(data_ready, poll_interval_ms=500)
        context.set("external_data", {"status": "ready", "records": 42})
        return context
```

The default of `poll_interval_ms` is 1000.

## More information

[Task Deferral](../../../explanation/engine/task-deferral/) tells how slots and the
`defer_until` lifecycle work. It also tells when deferral is useful, and gives patterns for real conditions.

## Prev / Next

- Prev: [07 — Event Triggers](../07-event-triggers/)
- Next: [09 — Working with the Workflow Registry](../09-workflow-registry/)
