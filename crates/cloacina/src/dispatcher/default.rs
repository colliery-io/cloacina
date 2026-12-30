/*
 *  Copyright 2025-2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

//! Default dispatcher implementation.
//!
//! This module gives the standard dispatcher. It sends every task to the one
//! executor that the server configures. By design, the executor selects *which*
//! node or compute runs a task (CLOACINA-T-0640). The scheduler and the
//! dispatcher know only the one configured executor key.

use async_trait::async_trait;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;
use tracing::{debug, info, trace, warn};

use super::traits::{Dispatcher, TaskExecutor};
use super::types::{DispatchError, ExecutionStatus, TaskReadyEvent};
use crate::dal::DAL;
use crate::dal::unified::workflow_execution::StoppedDispatch;

/// Default dispatcher implementation.
///
/// The `DefaultDispatcher` keeps a registry of executor backends. It sends
/// every task to the one configured `default_executor_key`, and logs the result.
/// The executor owns the state transitions of the task.
///
/// # Example
///
/// ```rust,ignore
/// use cloacina::dispatcher::DefaultDispatcher;
///
/// // Every task runs on the "default" (thread) executor.
/// let dispatcher = DefaultDispatcher::new(dal, "default");
/// dispatcher.register_executor("default", Arc::new(thread_executor));
///
/// // Or send everything to the fleet:
/// let dispatcher = DefaultDispatcher::new(dal, "fleet");
/// dispatcher.register_executor("fleet", Arc::new(fleet_executor));
/// ```
pub struct DefaultDispatcher {
    /// The registered executor backends
    executors: RwLock<HashMap<String, Arc<dyn TaskExecutor>>>,
    /// The one executor key that gets every task.
    default_executor_key: String,
    /// The data access layer for state updates
    dal: DAL,
}

impl DefaultDispatcher {
    /// Creates a new `DefaultDispatcher` that dispatches every task to
    /// `default_executor` (e.g. `"default"` for the thread executor, `"fleet"`
    /// for the fleet of agents).
    pub fn new(dal: DAL, default_executor: impl Into<String>) -> Self {
        Self {
            executors: RwLock::new(HashMap::new()),
            default_executor_key: default_executor.into(),
            dal,
        }
    }

    /// Creates a dispatcher that sends every task to the `"default"` (thread)
    /// executor.
    pub fn with_defaults(dal: DAL) -> Self {
        Self::new(dal, "default")
    }

    /// The executor key that gets every task.
    pub fn default_executor_key(&self) -> &str {
        &self.default_executor_key
    }

    /// Gets a reference to the DAL.
    pub fn dal(&self) -> &DAL {
        &self.dal
    }

    /// Logs the execution result. The executor owns the state transitions
    /// (with `complete_task_transaction` / `mark_task_failed`). The dispatcher
    /// only sends the task and logs.
    async fn handle_result(
        &self,
        event: &TaskReadyEvent,
        result: super::types::ExecutionResult,
    ) -> Result<(), DispatchError> {
        log_result(event, &result);
        Ok(())
    }
}

/// The log lines of an execution result.
///
/// A failure's error message can hold task data. The warn line "Task failed"
/// holds it cut to [`crate::task_logs::MAX_LOGGED_ERROR_CHARS`] characters
/// (CLOACINA-T-1096). The full message is in a trace line, which an operator
/// must turn on, and on the task execution row.
// Cognitive complexity 37 (limit 25), 2 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
fn log_result(event: &TaskReadyEvent, result: &super::types::ExecutionResult) {
    match result.status {
        ExecutionStatus::Completed => {
            info!(
                task_id = %event.task_execution_id,
                task_name = %event.task_name,
                duration_ms = result.duration.as_millis(),
                "Task completed successfully"
            );
        }
        ExecutionStatus::Failed => {
            let error_msg = result.error.as_deref().unwrap_or("Unknown error");
            warn!(
                task_id = %event.task_execution_id,
                task_name = %event.task_name,
                error = crate::task_logs::error_for_log(error_msg).as_ref(),
                duration_ms = result.duration.as_millis(),
                "Task failed"
            );
            trace!(
                task_id = %event.task_execution_id,
                task_name = %event.task_name,
                error = error_msg,
                "Task failed: the full error message (task data)"
            );
        }
        ExecutionStatus::Retry => {
            // Retry handling is done by the executor - it schedules the retry
            debug!(
                task_id = %event.task_execution_id,
                task_name = %event.task_name,
                "Task will be retried"
            );
        }
        ExecutionStatus::Skipped => {
            // Task was claimed by another runner — no action needed
            debug!(
                task_id = %event.task_execution_id,
                task_name = %event.task_name,
                "Task skipped (claimed by another runner)"
            );
        }
    }
}

#[async_trait]
impl Dispatcher for DefaultDispatcher {
    async fn dispatch(&self, event: TaskReadyEvent) -> Result<(), DispatchError> {
        let executor_key = self.default_executor_key.as_str();

        let executor = {
            let executors = self.executors.read();
            executors
                .get(executor_key)
                .cloned()
                .ok_or_else(|| DispatchError::ExecutorNotFound(executor_key.to_string()))?
        };

        if !executor.has_capacity() {
            return Err(DispatchError::NoCapacity(executor_key.to_string()));
        }

        debug!(
            task_id = %event.task_execution_id,
            task_name = %event.task_name,
            executor = executor_key,
            "Dispatching task to executor"
        );

        // Execute the task - the executor is responsible for claiming (which marks as Running)
        // and handling execution. We handle the final state transition.
        //
        // CLOACINA-T-0897: install the task-execution id here, not in an
        // executor. This is the one choke point EVERY executor passes through,
        // so a packaged task can name itself when calling back for a deferral
        // regardless of which executor is running it. Installing it in
        // `ThreadTaskExecutor` (next to the TaskHandle) worked embedded and
        // silently produced an empty id on the server, which runs a
        // `FleetExecutor` — a gap only a live-server test exposed.
        let result = crate::executor::with_task_execution_id(
            event.task_execution_id,
            executor.execute(event.clone()),
        )
        .await?;
        self.handle_result(&event, result).await?;

        Ok(())
    }

    fn register_executor(&self, key: &str, executor: Arc<dyn TaskExecutor>) {
        let mut executors = self.executors.write();
        info!(
            executor_key = key,
            executor_name = executor.name(),
            "Registered executor"
        );
        executors.insert(key.to_string(), executor);
    }

    fn has_capacity(&self) -> bool {
        let executors = self.executors.read();
        executors.values().any(|e| e.has_capacity())
    }

    fn resolve_executor_key(&self, _task_name: &str) -> String {
        // Routing is gone (CLOACINA-T-0640): every task goes to the one configured
        // executor regardless of task name.
        self.default_executor_key.clone()
    }

    fn has_executor(&self, key: &str) -> bool {
        self.executors.read().contains_key(key)
    }

    async fn stop_dispatches(&self, stopped: &[StoppedDispatch], reason: &str) {
        let executor = self
            .executors
            .read()
            .get(&self.default_executor_key)
            .cloned();
        if let Some(executor) = executor {
            executor.stop_dispatches(stopped, reason).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::UniversalUuid;
    use crate::dispatcher::types::{ExecutionResult, ExecutorMetrics};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    /// A mock executor for the tests
    struct MockExecutor {
        name: String,
        has_capacity: AtomicBool,
        execute_count: AtomicUsize,
    }

    impl MockExecutor {
        fn new(name: &str) -> Self {
            Self {
                name: name.to_string(),
                has_capacity: AtomicBool::new(true),
                execute_count: AtomicUsize::new(0),
            }
        }

        fn execution_count(&self) -> usize {
            self.execute_count.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl TaskExecutor for MockExecutor {
        async fn execute(&self, event: TaskReadyEvent) -> Result<ExecutionResult, DispatchError> {
            self.execute_count.fetch_add(1, Ordering::SeqCst);
            Ok(ExecutionResult::success(
                event.task_execution_id,
                Duration::from_millis(100),
            ))
        }

        fn has_capacity(&self) -> bool {
            self.has_capacity.load(Ordering::SeqCst)
        }

        fn metrics(&self) -> ExecutorMetrics {
            ExecutorMetrics {
                active_tasks: 0,
                max_concurrent: 4,
                total_executed: self.execute_count.load(Ordering::SeqCst) as u64,
                total_failed: 0,
                avg_duration_ms: 100,
            }
        }

        fn name(&self) -> &str {
            &self.name
        }
    }

    fn create_test_event(task_name: &str) -> TaskReadyEvent {
        TaskReadyEvent::new(
            UniversalUuid::new_v4(),
            UniversalUuid::new_v4(),
            task_name.to_string(),
            1,
        )
    }

    #[test]
    fn test_register_executor() {
        // We can't easily test dispatch without a real DAL, but we can verify
        // the types work together.
        let _executor: Arc<dyn TaskExecutor> = Arc::new(MockExecutor::new("test"));
    }

    #[test]
    fn test_mock_executor_has_capacity() {
        let executor = MockExecutor::new("test");
        assert!(executor.has_capacity());

        executor.has_capacity.store(false, Ordering::SeqCst);
        assert!(!executor.has_capacity());
    }

    #[test]
    fn test_mock_executor_metrics() {
        let executor = MockExecutor::new("test");
        let metrics = executor.metrics();
        assert_eq!(metrics.active_tasks, 0);
        assert_eq!(metrics.total_executed, 0);
    }

    #[test]
    fn test_mock_executor_name() {
        let executor = MockExecutor::new("my_executor");
        assert_eq!(executor.name(), "my_executor");
    }

    #[tokio::test]
    async fn test_mock_executor_execute_increments_count() {
        let executor = MockExecutor::new("test");
        let event = create_test_event("task_a");

        let result = executor.execute(event).await;
        assert!(result.is_ok());
        assert_eq!(executor.execution_count(), 1);

        let event2 = create_test_event("task_b");
        let _ = executor.execute(event2).await;
        assert_eq!(executor.execution_count(), 2);
    }

    #[test]
    fn test_task_ready_event_creation() {
        let event = create_test_event("my_task");
        assert_eq!(event.task_name, "my_task");
        assert_eq!(event.attempt, 1);
    }

    #[test]
    fn test_execution_result_success() {
        let id = UniversalUuid::new_v4();
        let result = ExecutionResult::success(id, Duration::from_secs(1));
        assert_eq!(result.status, ExecutionStatus::Completed);
        assert!(result.error.is_none());
        assert_eq!(result.duration, Duration::from_secs(1));
    }

    #[test]
    fn test_execution_result_failure() {
        let id = UniversalUuid::new_v4();
        let result = ExecutionResult::failure(id, "boom".to_string(), Duration::from_millis(50));
        assert_eq!(result.status, ExecutionStatus::Failed);
        assert_eq!(result.error.as_deref(), Some("boom"));
    }

    #[test]
    fn test_execution_result_retry() {
        let id = UniversalUuid::new_v4();
        let result = ExecutionResult::retry(id, "transient", Duration::from_millis(10));
        assert_eq!(result.status, ExecutionStatus::Retry);
        assert_eq!(result.error.as_deref(), Some("transient"));
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1096: the "Task failed" line holds the error message cut to
    // a stated length; the full message is at trace.
    // -----------------------------------------------------------------------

    use crate::task_logs::MAX_LOGGED_ERROR_CHARS;
    use crate::task_logs::test_support::LogCapture;

    /// What `log_result` writes for `result` with the log at `max_level`.
    fn logged(max_level: tracing::Level, result: &ExecutionResult) -> String {
        let capture = LogCapture::default();
        let event = create_test_event("acme::pkg::etl::load");
        tracing::subscriber::with_default(capture.subscriber(max_level), || {
            log_result(&event, result)
        });
        capture.text()
    }

    fn failure(message: &str) -> ExecutionResult {
        ExecutionResult::failure(
            UniversalUuid::new_v4(),
            message.to_string(),
            Duration::from_millis(50),
        )
    }

    /// A message longer than the limit, with task data at its end.
    fn long_message() -> String {
        format!(
            "row for robin failed: {}END-OF-THE-MESSAGE",
            "x".repeat(MAX_LOGGED_ERROR_CHARS)
        )
    }

    #[test]
    fn the_warn_line_of_a_failure_holds_a_long_message_cut() {
        let message = long_message();
        let out = logged(tracing::Level::WARN, &failure(&message));
        assert_eq!(out.lines().count(), 1, "{out}");
        assert!(out.contains("Task failed"), "{out}");
        assert!(out.contains("acme::pkg::etl::load"), "{out}");
        assert!(out.contains("row for robin failed: xxx"), "{out}");
        assert!(
            !out.contains("END-OF-THE-MESSAGE"),
            "the warn line holds the whole error message: {out}"
        );
        // The line shows that it was cut, and how long the message is.
        assert!(
            out.contains(&format!(
                "... [cut: {MAX_LOGGED_ERROR_CHARS} of {} characters]",
                message.chars().count()
            )),
            "{out}"
        );
    }

    #[test]
    fn the_warn_line_of_a_failure_holds_a_short_message_whole() {
        let out = logged(tracing::Level::WARN, &failure("ValueError: no such row"));
        assert!(out.contains("ValueError: no such row"), "{out}");
        assert!(!out.contains("[cut:"), "{out}");
    }

    #[test]
    fn the_cut_does_not_split_a_character() {
        // Two bytes each, after one byte: a cut by bytes would be inside one.
        let message = format!("x{}", "é".repeat(MAX_LOGGED_ERROR_CHARS + 50));
        let out = logged(tracing::Level::WARN, &failure(&message));
        assert!(
            out.contains(&format!("x{}...", "é".repeat(MAX_LOGGED_ERROR_CHARS - 1))),
            "{out}"
        );
        assert!(!out.contains(&"é".repeat(MAX_LOGGED_ERROR_CHARS)), "{out}");
    }

    /// `--verbose` is debug: the full message is not there. Trace has it.
    #[test]
    fn the_full_message_of_a_failure_is_at_trace_only() {
        let message = long_message();
        let debug = logged(tracing::Level::DEBUG, &failure(&message));
        assert!(!debug.contains("END-OF-THE-MESSAGE"), "{debug}");
        let trace = logged(tracing::Level::TRACE, &failure(&message));
        assert!(trace.contains("END-OF-THE-MESSAGE"), "{trace}");
        // The warn line is still cut with trace on.
        assert_eq!(trace.matches("END-OF-THE-MESSAGE").count(), 1, "{trace}");
    }

    #[test]
    fn test_executor_metrics_available_capacity() {
        let metrics = ExecutorMetrics {
            active_tasks: 2,
            max_concurrent: 8,
            total_executed: 100,
            total_failed: 5,
            avg_duration_ms: 50,
        };
        assert_eq!(metrics.available_capacity(), 6);
    }

    #[test]
    fn test_executor_metrics_at_capacity() {
        let metrics = ExecutorMetrics {
            active_tasks: 4,
            max_concurrent: 4,
            ..Default::default()
        };
        assert_eq!(metrics.available_capacity(), 0);
    }
}
