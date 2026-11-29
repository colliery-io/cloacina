---
title: "cloacina-testing API Reference"
description: "API documentation for the cloacina-testing crate — no-database test utilities for Cloacina workflows"
sidebar:
  order: 30
---

The `cloacina-testing` crate gives a small test runner that runs in your test process. It runs tasks in dependency order. It needs no database, no scheduler, and no background threads. Use it for unit tests of task logic.

## Overview

```rust
use cloacina_testing::{TestRunner, TestResult, TaskOutcome};
use cloacina_workflow::Context;
```

Add the crate to your `Cargo.toml`:

```toml
[dev-dependencies]
cloacina-testing = "0.12"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

In the cloacina repository, the workspace members use a `path` dependency.

## TestRunner

`TestRunner` runs tasks one after the other in topological (dependency) order. It needs no database.

```rust
pub struct TestRunner { /* private */ }

impl TestRunner {
    /// Create a new empty test runner.
    pub fn new() -> Self;

    /// Register a task. Returns `self` for chaining.
    pub fn register(self, task: Arc<dyn Task>) -> Self;

    /// Execute all registered tasks in dependency order.
    /// Context propagates from each task to the next.
    /// If a task fails, its transitive dependents are skipped.
    pub async fn run(
        &self,
        initial_context: Context<serde_json::Value>,
    ) -> Result<TestResult, TestRunnerError>;
}
```

`TestRunner` also implements `Default`.

### Behavior

- The runner executes the tasks **one at a time**, in topological order.
- **Context propagation:** each task gets the context of the last task that completed. If a task fails, the runner keeps the context from before that task.
- **Failure cascade:** if a task fails, the runner marks each transitive dependent `Skipped` and does not execute it.
- **Unregistered dependencies:** the runner ignores a dependency that you did not register. Thus you can test a subset of a workflow.
- **Cycle detection:** if the dependencies make a cycle, `run` returns `TestRunnerError::CyclicDependency`.
- **Task IDs:** the runner uses the ID of the task as the key. If you register two tasks with the same ID, the second replaces the first.
- **No tasks:** if you register no tasks, `run` returns the initial context and no outcomes.

## TestResult

`TestResult` is the result of a `TestRunner::run` call.

```rust
pub struct TestResult {
    /// The final context after all tasks have executed.
    pub context: Context<serde_json::Value>,
    /// Per-task outcomes in execution order.
    pub task_outcomes: IndexMap<String, TaskOutcome>,
}
```

### Index Access

You can index a `TestResult` by task ID:

```rust
assert!(result["my_task"].is_completed());
```

If the task ID is not in the result, the index panics.

## TaskOutcome

`TaskOutcome` is the outcome of one task.

```rust
pub enum TaskOutcome {
    Completed,
    Failed(TaskError),
    Skipped,
}

impl TaskOutcome {
    pub fn is_completed(&self) -> bool;
    pub fn is_failed(&self) -> bool;
    pub fn is_skipped(&self) -> bool;

    /// Returns the error if Failed, panics otherwise.
    pub fn unwrap_error(&self) -> &TaskError;
}
```

`TaskError` comes from `cloacina_workflow`.

## Assertion Helpers

These methods on `TestResult` make test assertions shorter. If an assertion fails, the method panics with a message that names the task and its outcome.

```rust
impl TestResult {
    /// Assert all tasks completed successfully.
    pub fn assert_all_completed(&self);

    /// Assert a specific task completed.
    pub fn assert_task_completed(&self, task_id: &str);

    /// Assert a specific task failed.
    pub fn assert_task_failed(&self, task_id: &str);

    /// Assert a specific task was skipped.
    pub fn assert_task_skipped(&self, task_id: &str);
}
```

## TestRunnerError

```rust
pub enum TestRunnerError {
    /// The dependency graph contains a cycle.
    CyclicDependency { cycle: Vec<String> },
}
```

## Boundary and Mock Utilities

The crate has no cargo features, thus these types are always available. The crate root re-exports `BoundaryEmitter` and `MockDataConnection`. `ComputationBoundary` is at `cloacina_testing::boundary::ComputationBoundary`. `ConnectionDescriptor` is at `cloacina_testing::mock::ConnectionDescriptor`.

### BoundaryEmitter

`BoundaryEmitter` simulates detector output for tests of event-driven tasks. It makes a `Context` in the format that the `drain()` of an accumulator makes.

```rust
pub struct BoundaryEmitter { /* private */ }

impl BoundaryEmitter {
    pub fn new() -> Self;

    /// Emit a time-range boundary.
    pub fn emit_time_range(self, start: DateTime<Utc>, end: DateTime<Utc>) -> Self;

    /// Emit an offset-range boundary.
    pub fn emit_offset_range(self, start: i64, end: i64) -> Self;

    /// Emit a raw ComputationBoundary.
    pub fn emit(self, boundary: ComputationBoundary) -> Self;

    /// Convert emitted boundaries into a Context.
    pub fn into_context(self) -> Context<serde_json::Value>;
}
```

`into_context` writes one key, `__boundaries`. Its value is a JSON array with one object for each boundary, in the order of the calls:

- A time range is `{"type": "time_range", "start": "<RFC 3339>", "end": "<RFC 3339>"}`.
- An offset range is `{"type": "offset_range", "start": <i64>, "end": <i64>}`.

### ComputationBoundary

`ComputationBoundary` is a placeholder type for a slice of data to process.

```rust
pub enum ComputationBoundary {
    TimeRange { start: DateTime<Utc>, end: DateTime<Utc> },
    OffsetRange { start: i64, end: i64 },
}
```

### MockDataConnection

`MockDataConnection` is a mock connection for tests of tasks that read from external data sources.

```rust
pub struct MockDataConnection<T: Any + Send + Sync + Clone> { /* private */ }

impl<T: Any + Send + Sync + Clone> MockDataConnection<T> {
    pub fn new(handle: T, descriptor: ConnectionDescriptor) -> Self;

    /// Get a clone of the underlying handle.
    pub fn connect(&self) -> T;

    /// Get the connection descriptor.
    pub fn descriptor(&self) -> &ConnectionDescriptor;

    /// Returns empty JSON object for mocks.
    pub fn system_metadata(&self) -> Value;
}
```

### ConnectionDescriptor

```rust
pub struct ConnectionDescriptor {
    pub system_type: String,
    pub location: String,
}
```
