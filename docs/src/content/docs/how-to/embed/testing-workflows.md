---
title: "Testing Workflows"
description: "How to test the tasks and the whole run of a workflow, in Rust and Python, embedded and packaged"
sidebar:
  order: 10
---

This guide shows how to write the first tests of a workflow. Go to the section for your case:

- [A Rust workflow in your application](#test-an-embedded-rust-workflow)
- [A Rust crate that you package for the server](#test-a-packaged-rust-crate)
- [A Python workflow](#test-a-python-workflow)

You can test at two levels:

| Level | Rust | Python | What it tests |
|---|---|---|---|
| Tasks | `TestRunner` of `cloacina-testing` | Call the task function | The logic of the tasks. It uses no database. |
| Whole run | `DefaultRunner` | `cloaca.DefaultRunner` | Also the retries, the trigger rules and the merge of the contexts. |

A whole run needs no database server. For the URL `sqlite://:memory:`, each runner makes a new SQLite database and removes it at the end.

## Test an embedded Rust workflow

The build needs [libpq](../../../tutorials/embed/01-first-workflow/#before-you-start). Add `cloacina-testing` as a development dependency:

```toml title="orders/Cargo.toml"
[package]
name = "orders"
version = "0.1.0"
edition = "2024"

[dependencies]
cloacina = "0.15"
cloacina-workflow = "0.15"
serde_json = "1"

[dev-dependencies]
cloacina-testing = "0.15"
chrono = "0.4"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

The examples test this workflow. `total_orders` and `count_orders` both depend on `fetch_orders`, and `write_report` depends on the two. The first attempt of `fetch_orders` fails, as a service that is not ready does:

```rust title="orders/src/lib.rs"
use cloacina::{Context, TaskError, task, workflow};
use serde_json::{Value, json};

#[workflow(name = "orders", description = "Report the orders of a day")]
pub mod orders {
    use super::*;

    #[task(retry_attempts = 3, retry_delay_ms = 10)]
    pub async fn fetch_orders(context: &mut Context<Value>) -> Result<(), TaskError> {
        if context.attempt() == Some(1) {
            return Err(TaskError::ValidationFailed {
                message: "the order service is not ready".to_string(),
            });
        }
        context.insert("orders", json!([40, 2]))?;
        Ok(())
    }

    #[task(dependencies = ["fetch_orders"])]
    pub async fn total_orders(context: &mut Context<Value>) -> Result<(), TaskError> {
        let orders: Vec<i64> = context.get_required("orders")?;
        context.insert("total", json!(orders.iter().sum::<i64>()))?;
        Ok(())
    }

    #[task(dependencies = ["fetch_orders"])]
    pub async fn count_orders(context: &mut Context<Value>) -> Result<(), TaskError> {
        let orders: Vec<i64> = context.get_required("orders")?;
        context.insert("count", json!(orders.len()))?;
        Ok(())
    }

    #[task(dependencies = ["total_orders", "count_orders"])]
    pub async fn write_report(context: &mut Context<Value>) -> Result<(), TaskError> {
        let total: i64 = context.get_required("total")?;
        let count: i64 = context.get_required("count")?;
        context.insert("report", json!(format!("{count} orders, total {total}")))?;
        Ok(())
    }
}
```

### Test the tasks in dependency order

`register_workflow` takes the name of the workflow. It registers each task with the dependencies that the workflow declares:

```rust title="orders/tests/orders.rs"
use std::sync::Arc;

use chrono::{Duration, Utc};
use cloacina::executor::{WorkflowExecutor, WorkflowStatus};
use cloacina::{Context, DefaultRunner, TASK_ATTEMPT_KEY};
use cloacina_testing::{BoundaryEmitter, TestRunner};
use orders::orders::{TotalOrdersTask, fetch_orders};
use serde_json::json;

#[tokio::test]
async fn the_report_has_the_count_and_the_total() {
    let result = TestRunner::new()
        .register_workflow("orders")
        .run(Context::new())
        .await
        .unwrap();

    result.assert_all_completed();
    assert_eq!(result.context.get("report"), Some(&json!("2 orders, total 42")));
}
```

The test finds the workflow by its name, because it imports the crate that declares it. If there is no workflow with that name, `register_workflow` panics and gives the names that it knows.

`TestRunner` sorts the tasks by their dependencies and runs them one at a time. Each task gets the context that the task before it returned. `result.task_outcomes` has the tasks in the order in which they ran. If the dependencies have a cycle, `run()` returns `TestRunnerError::CyclicDependency`.

Run the tests:

```bash title="orders"
cargo test
```

### Test one task

The macro keeps the task function. Call it with a context that has the values of the upstream tasks.

Or register one task. The `#[task]` macro makes a struct for each task function, in the module of the workflow. The name of the struct is the function name in camel case with `Task` at the end: `total_orders` gives `TotalOrdersTask`.

`TestRunner` ignores a dependency on a task that you did not register. If the task then fails, the error names that dependency. The usual cause is a value that the test did not put in the context.

```rust title="orders/tests/orders.rs"
#[tokio::test]
async fn fetch_orders_writes_the_orders() {
    let mut context = Context::new();
    fetch_orders(&mut context).await.unwrap();
    assert_eq!(context.get("orders"), Some(&json!([40, 2])));
}

#[tokio::test]
async fn total_orders_adds_the_orders() {
    let mut context = Context::new();
    context.insert("orders", json!([1, 2, 3])).unwrap();

    let result = TestRunner::new()
        .register(Arc::new(TotalOrdersTask::new()))
        .run(context)
        .await
        .unwrap();

    assert!(result["total_orders"].is_completed());
    assert_eq!(result.context.get("total"), Some(&json!(6)));
}

#[tokio::test]
async fn total_orders_needs_the_orders() {
    let result = TestRunner::new()
        .register(Arc::new(TotalOrdersTask::new()))
        .run(Context::new())
        .await
        .unwrap();

    let error = result["total_orders"].unwrap_error().to_string();
    assert!(error.contains("depends on [\"fetch_orders\"]"));
}
```

A task that you register after `register_workflow` takes the place of the workflow task with the same ID. Use this to replace a task that calls an external service.

### Test a failure

By default, `TestRunner` runs each task one time. It also writes no attempt number, so `context.attempt()` is `None`. To test the code for one attempt, write the number under `TASK_ATTEMPT_KEY`. Each task of that run then reads the same number.

When a task fails, `TestRunner` skips the tasks that depend on it, directly or through other tasks:

```rust title="orders/tests/orders.rs"
#[tokio::test]
async fn the_first_attempt_fails() {
    let mut context = Context::new();
    context.insert(TASK_ATTEMPT_KEY, json!(1)).unwrap();

    let result = TestRunner::new()
        .register_workflow("orders")
        .run(context)
        .await
        .unwrap();

    result.assert_task_failed("fetch_orders");
    result.assert_task_skipped("total_orders");
    result.assert_task_skipped("write_report");
}
```

`TestRunner` does not read trigger rules. `DefaultRunner` reads them, and a task with no `trigger_rules` gets `Always`: it runs after a dependency that failed. Thus in a real run, `total_orders` runs after `fetch_orders` fails, unless it has `trigger_rules = task_success("fetch_orders")`. See [trigger rules](../../../explanation/engine/trigger-rules/).

### Test a retry

With `with_retries`, `TestRunner` applies the retry policy of each task: the number of attempts and the retry conditions. It writes the attempt number, and it does not wait for the retry delay:

```rust title="orders/tests/orders.rs"
#[tokio::test]
async fn the_second_attempt_fetches_the_orders() {
    let result = TestRunner::new()
        .register_workflow("orders")
        .with_retries()
        .run(Context::new())
        .await
        .unwrap();

    result.assert_all_completed();
}
```

To see the number of attempts, run the workflow with a `DefaultRunner`:

```rust title="orders/tests/orders.rs"
#[tokio::test]
async fn the_run_completes_after_a_retry() {
    let runner = DefaultRunner::new("sqlite://:memory:").await.unwrap();
    let result = runner.execute("orders", Context::new()).await.unwrap();
    runner.shutdown().await.unwrap();

    assert_eq!(result.status, WorkflowStatus::Completed);
    let fetch = result
        .task_results
        .iter()
        .find(|task| task.task_name.ends_with("::fetch_orders"))
        .unwrap();
    assert_eq!(fetch.attempt_count, 2);
    assert_eq!(result.final_context.get("report"), Some(&json!("2 orders, total 42")));
}
```

Set a short `retry_delay_ms`, or the test waits for the delay: the default is one second.

### Test with BoundaryEmitter

`BoundaryEmitter` makes a context with boundaries, for tasks that process slices of data. It writes the boundaries as a list under the context key `__boundaries`. Use `emit_time_range` for a time range and `emit_offset_range` for an offset range.

```rust title="orders/tests/orders.rs"
#[test]
fn a_context_with_one_boundary() {
    let context = BoundaryEmitter::new()
        .emit_time_range(Utc::now() - Duration::hours(1), Utc::now())
        .into_context();

    let boundaries = context.get("__boundaries").unwrap();
    assert_eq!(boundaries.as_array().unwrap().len(), 1);
}
```

The [testing crate reference](../../../reference/testing-crate/) gives the full API.

## Test a packaged Rust crate

A crate for the server depends on `cloacina-workflow`, not on `cloacina`. Turn on the `packaged` feature by default, as `cloacinactl package new` does. The macros then make the code of a package in a local build too:

```toml title="orders-package/Cargo.toml"
[package]
name = "orders-package"
version = "0.1.0"
edition = "2024"

[features]
default = ["packaged"]
packaged = []

[dependencies]
cloacina-workflow = { version = "0.15", features = ["packaged", "macros"] }
cloacina-workflow-plugin = "0.15"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"

[dev-dependencies]
# For the test of a whole run only.
cloacina = { version = "0.15", features = ["macros", "sqlite"] }
cloacina-testing = "0.15"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

Put the tests in the library, in a test module:

```rust title="orders-package/src/lib.rs"
use cloacina_workflow::{Context, TaskError, task, workflow};

cloacina_workflow_plugin::package!();

#[workflow(name = "orders_package", description = "Fetch the orders of a day")]
pub mod orders_package {
    use super::*;

    #[task]
    pub async fn fetch_orders(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        context.insert("orders", serde_json::json!([40, 2]))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
```

```rust title="orders-package/src/tests.rs"
use cloacina_testing::TestRunner;
use cloacina_workflow::Context;
use serde_json::json;

#[tokio::test]
async fn fetch_orders_writes_the_orders() {
    let result = TestRunner::new()
        .register_workflow("orders_package")
        .run(Context::new())
        .await
        .unwrap();

    result.assert_all_completed();
    assert_eq!(result.context.get("orders"), Some(&json!([40, 2])));
}

/// The code of a package has no workflow for a `DefaultRunner`.
#[cfg(not(feature = "packaged"))]
#[tokio::test]
async fn the_run_completes() {
    use cloacina::DefaultRunner;
    use cloacina::executor::{WorkflowExecutor, WorkflowStatus};

    let runner = DefaultRunner::new("sqlite://:memory:").await.unwrap();
    let result = runner.execute("orders_package", Context::new()).await.unwrap();
    runner.shutdown().await.unwrap();

    assert_eq!(result.status, WorkflowStatus::Completed);
}
```

The first command runs the tests of the tasks. The second command also tests a whole run with a `DefaultRunner`:

```bash title="orders-package"
cargo test
cargo test --lib --no-default-features
```

The second command needs `cloacina` as a development dependency. Without the `packaged` feature, the macros make the code of an embedded workflow, and that code uses `cloacina`. Cargo gives a development dependency to the tests in the library only. For this reason, the command needs `--lib`.

If your `Cargo.toml` has no `packaged` feature, a plain `cargo test` fails with `cannot find module or crate cloacina`. Add the `[features]` table from this page. Do not run `cargo add cloacina`.

[Migrating from Library to Service Mode](../../service/migrating-to-service-mode/) gives the other steps from an embedded crate to a packaged crate.

## Test a Python workflow

Install `cloaca` and `pytest`. The examples test this workflow, which is the same as the Rust one:

```python title="orders-python/orders.py"
import cloaca

with cloaca.WorkflowBuilder("orders") as builder:
    builder.description("Report the orders of a day")

    @cloaca.task(retry_attempts=3, retry_delay_ms=10)
    def fetch_orders(context):
        if context.attempt == 1:
            raise ConnectionError("the order service is not ready")
        context.set("orders", [40, 2])
        return context

    @cloaca.task(dependencies=["fetch_orders"])
    def total_orders(context):
        context.set("total", sum(context.get("orders")))
        return context

    @cloaca.task(dependencies=["fetch_orders"])
    def count_orders(context):
        context.set("count", len(context.get("orders")))
        return context

    @cloaca.task(dependencies=["total_orders", "count_orders"])
    def write_report(context):
        context.set("report", f"{context.get('count')} orders, total {context.get('total')}")
        return context
```

### Test one Python task

The decorator gives the function back. Import it and call it with a `cloaca.Context`. In a context that you make, `context.attempt` is `None`. To test the code for one attempt, set the key `task_attempt`:

```python title="orders-python/test_orders.py"
import cloaca
import pytest

from orders import fetch_orders, total_orders


def test_total_orders_adds_the_orders():
    context = total_orders(cloaca.Context({"orders": [1, 2, 3]}))
    assert context.get("total") == 6


def test_the_first_attempt_fails():
    with pytest.raises(ConnectionError):
        fetch_orders(cloaca.Context({"task_attempt": 1}))


def test_the_second_attempt_fetches_the_orders():
    context = fetch_orders(cloaca.Context({"task_attempt": 2}))
    assert context.get("orders") == [40, 2]
```

### Test a whole run

The import of `orders` registers the workflow. A `DefaultRunner` runs the tasks in dependency order and applies the retry policy, so this run completes at the second attempt of `fetch_orders`:

```python title="orders-python/test_orders.py"
@pytest.fixture
def runner():
    runner = cloaca.DefaultRunner("sqlite://:memory:")
    yield runner
    runner.shutdown()


def test_the_run_completes_after_a_retry(runner):
    result = runner.execute("orders", cloaca.Context())
    assert result.status == "Completed"
    assert result.final_context.get("report") == "2 orders, total 42"
```

Run the tests in the folder of the two files:

```bash title="orders-python"
python -m pip install cloaca pytest
python -m pytest
```

A module of a Python package has no `WorkflowBuilder`. To test it, put the import in a `WorkflowBuilder`: see [Test Before You Make the Package](../packaging-python-workflows/#step-4-test-before-you-make-the-package).

## When two parallel tasks write the same key

Two tasks that run in parallel each get their own copy of the context. The next task gets the merge of the two copies. For a key that both copies have:

- Two lists join. An item that is in the two lists is there one time.
- Two objects merge key by key, with the same rules.
- For all other values, the task that is last in `dependencies` wins. The task that ends last has no effect on this.

A copy also has the keys that the task received and did not change. If the first task changes such a key and the last task does not, the old value wins. Thus let each parallel task write its own keys, and combine them in the next task.

This test shows the rules, which are the same in Rust:

```python title="orders-python/test_merge.py"
import cloaca

with cloaca.WorkflowBuilder("merge") as builder:
    builder.description("Two parallel tasks write the same keys")

    @cloaca.task()
    def load(context):
        context.set("state", "loaded")
        return context

    @cloaca.task(dependencies=["load"])
    def price(context):
        context.set("state", "priced")
        context.set("source", "price")
        context.set("checks", ["price"])
        return context

    @cloaca.task(dependencies=["load"])
    def stock(context):
        context.set("source", "stock")
        context.set("checks", ["stock"])
        return context

    @cloaca.task(dependencies=["price", "stock"])
    def decide(context):
        return context


def test_the_last_dependency_wins():
    runner = cloaca.DefaultRunner("sqlite://:memory:")
    try:
        context = runner.execute("merge", cloaca.Context()).final_context
    finally:
        runner.shutdown()

    assert context.get("checks") == ["price", "stock"]
    assert context.get("source") == "stock"
    # `stock` did not change `state`, and its copy has the old value.
    assert context.get("state") == "loaded"
```

The Rust `TestRunner` merges nothing: the second task gets the context of the first one. There, a second `context.insert` of the same key returns an error. Use a `DefaultRunner` to test a merge.

[How contexts merge](../../../explanation/engine/context-management/#how-contexts-merge) gives the full rule.
