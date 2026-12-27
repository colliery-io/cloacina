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

//! The unit tests of `thread_task_executor`.

use super::*;
use crate::executor::result_handler::failure_reason;
use serde_json::json;

// -----------------------------------------------------------------------
// failure_reason — bounded reason label for cloacina_tasks_total
// -----------------------------------------------------------------------

#[test]
fn failure_reason_covers_every_variant_with_bounded_values() {
    use crate::error::TaskError;

    let cases: Vec<(ExecutorError, &str)> = vec![
        (ExecutorError::TaskTimeout, "timeout"),
        (
            ExecutorError::TaskExecution(TaskError::ExecutionFailed {
                message: "boom".into(),
                task_id: "t".into(),
                timestamp: chrono::Utc::now(),
            }),
            "task_error",
        ),
        (
            ExecutorError::Validation(crate::error::ValidationError::InvalidTaskName("x".into())),
            "validation_failed",
        ),
        (
            ExecutorError::ConnectionPool("pool exhausted".into()),
            "infrastructure",
        ),
        (
            // COR-11: ContextLoadFailed now surfaces under its own
            // bounded reason value, distinct from the generic
            // `infrastructure` bucket.
            ExecutorError::ContextLoadFailed("bad".into()),
            "context_load_failed",
        ),
        (
            ExecutorError::TaskNotFound("missing".into()),
            "task_not_found",
        ),
        (ExecutorError::ClaimLost, "claim_lost"),
        (ExecutorError::InvalidScope("scope".into()), "unknown"),
    ];

    let allowed: std::collections::HashSet<&'static str> = [
        "timeout",
        "task_error",
        "validation_failed",
        "infrastructure",
        "context_load_failed",
        "task_not_found",
        "claim_lost",
        "unknown",
    ]
    .into_iter()
    .collect();

    for (err, expected) in cases {
        let got = failure_reason(&err);
        assert_eq!(got, expected, "wrong reason for {:?}", err);
        assert!(
            allowed.contains(got),
            "reason {} is not in the bounded set",
            got
        );
    }
}

// -----------------------------------------------------------------------
// merge_context_values tests
// -----------------------------------------------------------------------

#[test]
fn test_merge_primitives_latest_wins() {
    let existing = json!(42);
    let new = json!(99);
    let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
    assert_eq!(merged, json!(99));
}

#[test]
fn test_merge_string_latest_wins() {
    let existing = json!("old");
    let new = json!("new");
    let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
    assert_eq!(merged, json!("new"));
}

#[test]
fn test_merge_different_types_latest_wins() {
    let existing = json!(42);
    let new = json!("now_a_string");
    let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
    assert_eq!(merged, json!("now_a_string"));
}

#[test]
fn test_merge_arrays_deduplicates() {
    let existing = json!([1, 2, 3]);
    let new = json!([2, 3, 4, 5]);
    let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
    assert_eq!(merged, json!([1, 2, 3, 4, 5]));
}

#[test]
fn test_merge_arrays_no_overlap() {
    let existing = json!(["a", "b"]);
    let new = json!(["c", "d"]);
    let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
    assert_eq!(merged, json!(["a", "b", "c", "d"]));
}

#[test]
fn test_merge_arrays_complete_overlap() {
    let existing = json!([1, 2, 3]);
    let new = json!([1, 2, 3]);
    let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
    assert_eq!(merged, json!([1, 2, 3]));
}

#[test]
fn test_merge_objects_no_conflict() {
    let existing = json!({"a": 1, "b": 2});
    let new = json!({"c": 3, "d": 4});
    let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
    assert_eq!(merged, json!({"a": 1, "b": 2, "c": 3, "d": 4}));
}

#[test]
fn test_merge_objects_conflicting_keys() {
    let existing = json!({"a": 1, "b": "old"});
    let new = json!({"b": "new", "c": 3});
    let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
    assert_eq!(merged, json!({"a": 1, "b": "new", "c": 3}));
}

#[test]
fn test_merge_objects_recursive() {
    let existing = json!({"nested": {"x": 1, "y": 2}});
    let new = json!({"nested": {"y": 99, "z": 3}});
    let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
    assert_eq!(merged, json!({"nested": {"x": 1, "y": 99, "z": 3}}));
}

#[test]
fn test_merge_nested_arrays_in_objects() {
    let existing = json!({"items": [1, 2]});
    let new = json!({"items": [2, 3]});
    let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
    assert_eq!(merged, json!({"items": [1, 2, 3]}));
}

#[test]
fn test_merge_null_latest_wins() {
    let existing = json!(42);
    let new = json!(null);
    let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
    assert_eq!(merged, json!(null));
}

#[test]
fn test_merge_bool_latest_wins() {
    let existing = json!(true);
    let new = json!(false);
    let merged = ThreadTaskExecutor::merge_context_values(&existing, &new);
    assert_eq!(merged, json!(false));
}

// -----------------------------------------------------------------------
// Tests requiring SQLite (executor construction uses in-memory SQLite)
// -----------------------------------------------------------------------
#[cfg(feature = "sqlite")]
mod sqlite_tests {
    use super::*;

    fn test_executor() -> ThreadTaskExecutor {
        let db = Database::new("sqlite://:memory:", "", 1);
        let registry = Arc::new(TaskRegistry::new());
        let config = ExecutorConfig::default();
        ThreadTaskExecutor::new(db, registry, config)
    }

    // is_transient_* tests moved to result_handler.rs in CLOACINA-T-0630 (the
    // function lives on `TaskResultHandler` now).

    // -----------------------------------------------------------------------
    // ThreadTaskExecutor construction and metrics tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_executor_has_capacity_initially() {
        let exec = test_executor();
        assert!(exec.has_capacity());
    }

    #[test]
    fn test_executor_metrics_initial() {
        let exec = test_executor();
        let metrics = exec.metrics();
        assert_eq!(metrics.active_tasks, 0);
        assert_eq!(metrics.max_concurrent, 4);
        assert_eq!(metrics.total_executed, 0);
        assert_eq!(metrics.total_failed, 0);
    }

    #[test]
    fn test_executor_name() {
        let exec = test_executor();
        assert_eq!(exec.name(), "ThreadTaskExecutor");
    }

    #[test]
    fn test_executor_clone_shares_semaphore() {
        let exec = test_executor();
        let cloned = exec.clone();
        // Both should share the same semaphore, so available permits should match
        assert_eq!(
            exec.semaphore().available_permits(),
            cloned.semaphore().available_permits()
        );
    }

    #[test]
    fn test_executor_custom_config() {
        let db = Database::new("sqlite://:memory:", "", 1);
        let registry = Arc::new(TaskRegistry::new());
        let config = ExecutorConfig {
            max_concurrent_tasks: 8,
            task_timeout: std::time::Duration::from_secs(60),
            enable_claiming: false,
            heartbeat_interval: std::time::Duration::from_secs(5),
            ..ExecutorConfig::default()
        };
        let exec = ThreadTaskExecutor::new(db, registry, config);
        let metrics = exec.metrics();
        assert_eq!(metrics.max_concurrent, 8);
        assert_eq!(exec.semaphore().available_permits(), 8);
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1014: a task's own time limit replaces `task_timeout`
    // -----------------------------------------------------------------------

    /// A task that sleeps, with an optional time limit of its own.
    struct SleepTask {
        sleep: std::time::Duration,
        own_limit: Option<std::time::Duration>,
    }

    #[async_trait]
    impl Task for SleepTask {
        async fn execute(
            &self,
            context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, crate::error::TaskError> {
            tokio::time::sleep(self.sleep).await;
            Ok(context)
        }
        fn id(&self) -> &str {
            "sleep_task"
        }
        fn dependencies(&self) -> &[crate::task::TaskNamespace] {
            &[]
        }
        fn timeout(&self) -> Option<std::time::Duration> {
            self.own_limit
        }
    }

    fn executor_with_task_timeout(task_timeout: std::time::Duration) -> ThreadTaskExecutor {
        let db = Database::new("sqlite://:memory:", "", 1);
        let registry = Arc::new(TaskRegistry::new());
        let config = ExecutorConfig {
            task_timeout,
            ..ExecutorConfig::default()
        };
        ThreadTaskExecutor::new(db, registry, config)
    }

    // Real time with short durations: the limits here are milliseconds
    // where a deployment has minutes. The rule under test is which limit
    // applies, not its size.
    const MS: fn(u64) -> std::time::Duration = std::time::Duration::from_millis;

    #[tokio::test]
    async fn a_task_limit_longer_than_the_configured_one_is_honoured() {
        // Configured limit 50 ms; the task asks for 5 s and runs 300 ms.
        let exec = executor_with_task_timeout(MS(50));
        let task = SleepTask {
            sleep: MS(300),
            own_limit: Some(MS(5000)),
        };
        let result = exec.execute_with_timeout(&task, Context::new()).await;
        assert!(result.is_ok(), "the task's own limit applies: {result:?}");
    }

    #[tokio::test]
    async fn a_task_limit_shorter_than_the_configured_one_is_honoured() {
        let exec = executor_with_task_timeout(MS(5000));
        let task = SleepTask {
            sleep: MS(2000),
            own_limit: Some(MS(50)),
        };
        let result = exec.execute_with_timeout(&task, Context::new()).await;
        assert!(matches!(result, Err(ExecutorError::TaskTimeout)));
    }

    #[tokio::test]
    async fn a_task_with_no_limit_gets_the_configured_one() {
        let exec = executor_with_task_timeout(MS(50));
        let task = SleepTask {
            sleep: MS(2000),
            own_limit: None,
        };
        let result = exec.execute_with_timeout(&task, Context::new()).await;
        assert!(matches!(result, Err(ExecutorError::TaskTimeout)));
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1261: a context error from `?` names the task
    // -----------------------------------------------------------------------

    /// A hand-written task whose body turns a context error into a task
    /// error with `?`, as task code does.
    struct ContextErrorTask;

    #[async_trait]
    impl Task for ContextErrorTask {
        async fn execute(
            &self,
            mut context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, crate::error::TaskError> {
            context.insert("key", json!(1))?;
            context.insert("key", json!(2))?;
            Ok(context)
        }
        fn id(&self) -> &str {
            "context_error_task"
        }
        fn dependencies(&self) -> &[crate::task::TaskNamespace] {
            &[]
        }
    }

    #[tokio::test]
    async fn a_context_error_from_question_mark_carries_the_task_id() {
        let exec = executor_with_task_timeout(MS(5000));
        let result = exec
            .execute_with_timeout(&ContextErrorTask, Context::new())
            .await;
        let Err(ExecutorError::TaskExecution(crate::error::TaskError::ContextError {
            task_id,
            ..
        })) = result
        else {
            panic!("expected a context error: {result:?}");
        };
        assert_eq!(task_id, "context_error_task");
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1024: the span around the task call
    // -----------------------------------------------------------------------

    /// A task that writes one log line.
    struct LoggingTask;

    #[async_trait]
    impl Task for LoggingTask {
        async fn execute(
            &self,
            context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, crate::error::TaskError> {
            tracing::warn!("line from the task body");
            Ok(context)
        }
        fn id(&self) -> &str {
            "log_task"
        }
        fn dependencies(&self) -> &[crate::task::TaskNamespace] {
            &[]
        }
    }

    #[tokio::test]
    async fn a_line_logged_by_a_task_carries_the_ids_of_the_attempt() {
        use crate::models::task_execution::NewTaskExecution;
        use crate::models::workflow_execution::NewWorkflowExecution;
        use crate::task_logs::test_support::LogCapture;

        let url = format!(
            "file:executor_span_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");
        let dal = DAL::new(db.clone());

        let task_name = "public::embedded::span_wf::log_task";
        let runtime = Arc::new(Runtime::empty());
        runtime.register_task(parse_namespace(task_name).unwrap(), || {
            Arc::new(LoggingTask)
        });
        let exec = ThreadTaskExecutor::with_runtime_and_registry(
            db,
            Arc::new(TaskRegistry::new()),
            runtime,
            ExecutorConfig {
                enable_claiming: false,
                ..ExecutorConfig::default()
            },
        );

        let run = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "span_wf".into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap();
        let task = dal
            .task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: run.id,
                task_name: task_name.into(),
                status: "Ready".into(),
                attempt: 2,
                max_attempts: 3,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .unwrap();

        // The test runs on one thread, so the subscriber of this thread
        // sees what the task future logs.
        let capture = LogCapture::default();
        let guard = tracing::subscriber::set_default(capture.subscriber(tracing::Level::WARN));
        let result = TaskExecutor::execute(
            &exec,
            TaskReadyEvent::new(task.id, run.id, task_name.to_string(), 2),
        )
        .await
        .unwrap();
        drop(guard);

        assert_eq!(result.status, crate::dispatcher::ExecutionStatus::Completed);
        let out = capture.text();
        let line = out
            .lines()
            .find(|l| l.contains("line from the task body"))
            .unwrap_or_else(|| panic!("the task's line is in the log: {out}"));
        let ids = format!(
            "task{{tenant=public workflow=span_wf execution_id={} \
             task=public::embedded::span_wf::log_task attempt=2}}: ",
            run.id
        );
        assert!(line.contains(&ids), "{line}");
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1174: a task reads its attempt number
    // -----------------------------------------------------------------------

    /// A task that fails on attempt 1 and passes after. It records each
    /// attempt that it read. It also writes the attempt key, which the handler must drop.
    struct AttemptTask {
        seen: Arc<std::sync::Mutex<Vec<Option<u32>>>>,
    }

    #[async_trait]
    impl Task for AttemptTask {
        async fn execute(
            &self,
            mut context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, crate::error::TaskError> {
            let attempt = context.attempt();
            self.seen.lock().unwrap().push(attempt);
            if attempt == Some(1) {
                return Err(crate::error::TaskError::ExecutionFailed {
                    message: "planned failure of attempt 1".into(),
                    task_id: "attempt_task".into(),
                    timestamp: chrono::Utc::now(),
                });
            }
            context.insert_as("ran_on", attempt).unwrap();
            context
                .insert_as(cloacina_workflow::TASK_ATTEMPT_KEY, 99)
                .unwrap();
            Ok(context)
        }
        fn id(&self) -> &str {
            "attempt_task"
        }
        fn dependencies(&self) -> &[crate::task::TaskNamespace] {
            &[]
        }
        fn retry_policy(&self) -> crate::retry::RetryPolicy {
            crate::retry::RetryPolicy::builder()
                .max_attempts(3)
                .initial_delay(std::time::Duration::from_millis(1))
                .build()
        }
    }

    /// Attempt 1 reads 1 and fails, the retry reads 2 and passes, and the
    /// saved context of the task has no attempt number.
    #[tokio::test]
    async fn a_task_reads_its_attempt_and_the_saved_context_does_not_keep_it() {
        use crate::models::task_execution::NewTaskExecution;
        use crate::models::workflow_execution::NewWorkflowExecution;

        let url = format!(
            "file:executor_attempt_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");
        let dal = DAL::new(db.clone());

        let task_name = "public::embedded::attempt_wf::attempt_task";
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let runtime = Arc::new(Runtime::empty());
        let task_seen = seen.clone();
        runtime.register_task(parse_namespace(task_name).unwrap(), move || {
            Arc::new(AttemptTask {
                seen: task_seen.clone(),
            })
        });
        let exec = ThreadTaskExecutor::with_runtime_and_registry(
            db,
            Arc::new(TaskRegistry::new()),
            runtime,
            ExecutorConfig {
                enable_claiming: false,
                ..ExecutorConfig::default()
            },
        );

        let run = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "attempt_wf".into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap();
        let task = dal
            .task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: run.id,
                task_name: task_name.into(),
                status: "Ready".into(),
                attempt: 1,
                max_attempts: 3,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .unwrap();

        let first = TaskExecutor::execute(
            &exec,
            TaskReadyEvent::new(task.id, run.id, task_name.to_string(), 1),
        )
        .await
        .unwrap();
        assert_eq!(first.status, crate::dispatcher::ExecutionStatus::Retry);
        let row = dal.task_execution().get_by_id(task.id).await.unwrap();
        assert_eq!(row.attempt, 2, "the retry is attempt 2");

        let second = TaskExecutor::execute(
            &exec,
            TaskReadyEvent::new(task.id, run.id, task_name.to_string(), row.attempt),
        )
        .await
        .unwrap();
        assert_eq!(second.status, crate::dispatcher::ExecutionStatus::Completed);
        assert_eq!(seen.lock().unwrap().clone(), vec![Some(1), Some(2)]);

        let metadata = dal
            .task_execution_metadata()
            .get_by_task_execution(task.id)
            .await
            .unwrap();
        let saved = dal
            .context()
            .read::<serde_json::Value>(metadata.context_id.expect("a saved context"))
            .await
            .unwrap();
        assert_eq!(saved.get("ran_on"), Some(&serde_json::json!(2)));
        assert!(
            saved.get(cloacina_workflow::TASK_ATTEMPT_KEY).is_none(),
            "the saved context keeps the attempt: {:?}",
            saved.data()
        );
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1633: the start of a task does not undo a pause
    // -----------------------------------------------------------------------

    /// A task that passes.
    struct DoneTask;

    #[async_trait]
    impl Task for DoneTask {
        async fn execute(
            &self,
            context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, crate::error::TaskError> {
            Ok(context)
        }
        fn id(&self) -> &str {
            "done_task"
        }
        fn dependencies(&self) -> &[crate::task::TaskNamespace] {
            &[]
        }
    }

    /// The scheduler chooses a task of an active execution. A pause that
    /// comes before the executor starts the task stays: the execution is
    /// `Paused` after the task ran. Before the fix the executor wrote
    /// `Running` over each status, and a resume failed with "Cannot resume
    /// workflow with status 'Running'". An execution that is `Pending`
    /// becomes `Running`, as before.
    #[tokio::test]
    async fn the_start_of_a_task_does_not_undo_a_pause() {
        use crate::models::task_execution::NewTaskExecution;
        use crate::models::workflow_execution::NewWorkflowExecution;

        let url = format!(
            "file:executor_pause_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");
        let dal = DAL::new(db.clone());

        let task_name = "public::embedded::pause_wf::done_task";
        let runtime = Arc::new(Runtime::empty());
        runtime.register_task(parse_namespace(task_name).unwrap(), || Arc::new(DoneTask));
        let exec = ThreadTaskExecutor::with_runtime_and_registry(
            db,
            Arc::new(TaskRegistry::new()),
            runtime,
            ExecutorConfig {
                enable_claiming: false,
                ..ExecutorConfig::default()
            },
        );

        let mut status_after = Vec::new();
        for pause in [true, false] {
            let run = dal
                .workflow_execution()
                .create(NewWorkflowExecution {
                    workflow_name: "pause_wf".into(),
                    workflow_version: "1.0".into(),
                    status: "Pending".into(),
                    context_id: None,
                })
                .await
                .unwrap();
            let task = dal
                .task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: run.id,
                    task_name: task_name.into(),
                    status: "Ready".into(),
                    attempt: 1,
                    max_attempts: 1,
                    trigger_rules: r#"{"type":"Always"}"#.into(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap();
            // The scheduler has chosen the task. The pause comes now.
            if pause {
                dal.workflow_execution().pause(run.id, None).await.unwrap();
            }
            TaskExecutor::execute(
                &exec,
                TaskReadyEvent::new(task.id, run.id, task_name.to_string(), 1),
            )
            .await
            .unwrap();
            let row = dal.workflow_execution().get_by_id(run.id).await.unwrap();
            status_after.push(row.status);
        }
        assert_eq!(status_after, ["Paused", "Running"]);
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1474: the mean duration of the finished tasks
    // -----------------------------------------------------------------------

    /// Two tasks that run 100 ms and 300 ms: the mean is 200 ms, plus the
    /// time of the state writes. 0 before the first task finishes.
    #[tokio::test]
    async fn avg_duration_ms_is_the_mean_of_the_finished_tasks() {
        use crate::models::task_execution::NewTaskExecution;
        use crate::models::workflow_execution::NewWorkflowExecution;

        let url = format!(
            "file:executor_avg_duration_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");
        let dal = DAL::new(db.clone());

        let runtime = Arc::new(Runtime::empty());
        let tasks = [
            ("public::embedded::avg_wf::short_task", 100),
            ("public::embedded::avg_wf::long_task", 300),
        ];
        for (name, sleep_ms) in tasks {
            runtime.register_task(parse_namespace(name).unwrap(), move || {
                Arc::new(SleepTask {
                    sleep: MS(sleep_ms),
                    own_limit: None,
                })
            });
        }
        let exec = ThreadTaskExecutor::with_runtime_and_registry(
            db,
            Arc::new(TaskRegistry::new()),
            runtime,
            ExecutorConfig {
                enable_claiming: false,
                ..ExecutorConfig::default()
            },
        );
        assert_eq!(exec.metrics().avg_duration_ms, 0);

        let run = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "avg_wf".into(),
                workflow_version: "1.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap();
        for (name, _) in tasks {
            let task = dal
                .task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: run.id,
                    task_name: name.into(),
                    status: "Ready".into(),
                    attempt: 1,
                    max_attempts: 1,
                    trigger_rules: r#"{"type":"Always"}"#.into(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap();
            let result = TaskExecutor::execute(
                &exec,
                TaskReadyEvent::new(task.id, run.id, name.to_string(), 1),
            )
            .await
            .unwrap();
            assert_eq!(result.status, crate::dispatcher::ExecutionStatus::Completed);
        }

        let avg = exec.metrics().avg_duration_ms;
        assert!((200..400).contains(&avg), "avg_duration_ms = {avg}");
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1137: an in-process execution and an upload
    // -----------------------------------------------------------------------

    /// A task that records which version of its package ran it.
    struct VersionedTask {
        id: &'static str,
        version: &'static str,
        ran: Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Task for VersionedTask {
        async fn execute(
            &self,
            context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, crate::error::TaskError> {
            self.ran
                .lock()
                .unwrap()
                .push(format!("{}@{}", self.id, self.version));
            Ok(context)
        }
        fn id(&self) -> &str {
            self.id
        }
        fn dependencies(&self) -> &[crate::task::TaskNamespace] {
            &[]
        }
    }

    /// A built row of package `inproc` at `version`.
    async fn built_row(dal: &DAL, version: &str, digest: &str) -> uuid::Uuid {
        use crate::database::schema::unified::workflow_packages;
        use diesel::prelude::*;
        let metadata = serde_json::from_value(serde_json::json!({
            "package_name": "inproc",
            "workflow_name": "inproc_wf",
            "version": version,
            "description": null,
            "author": null,
            "tasks": [],
            "graph_data": null,
            "architecture": "any",
            "symbols": [],
        }))
        .unwrap();
        let id = dal
            .workflow_packages()
            .store_package_metadata(
                &uuid::Uuid::new_v4().to_string(),
                &metadata,
                crate::models::workflow_packages::StorageType::Database,
                None,
            )
            .await
            .unwrap();
        let (pid, digest) = (UniversalUuid(id), digest.to_string());
        crate::interact_on_backend!(dal, |conn| {
            diesel::update(workflow_packages::table.find(pid))
                .set((
                    workflow_packages::build_status.eq("success"),
                    workflow_packages::content_hash.eq(digest),
                ))
                .execute(conn)
        })
        .unwrap();
        id
    }

    /// An execution whose first task ran on version 1.0.0 does not run a
    /// task of version 2.0.0 after an upload. The runtime holds one loaded
    /// version for each package, so the task fails with a reason that names
    /// both versions. A new execution runs on 2.0.0.
    #[tokio::test]
    async fn an_in_process_execution_does_not_run_a_task_of_a_newer_version() {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalBool;
        use crate::models::task_execution::NewTaskExecution;
        use crate::models::workflow_execution::NewWorkflowExecution;
        use diesel::prelude::*;

        let url = format!(
            "file:executor_pin_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");
        let dal = DAL::new(db.clone());
        let v1 = built_row(&dal, "1.0.0", "digest-1").await;

        let first = "public::inproc::inproc_wf::first";
        let second = "public::inproc::inproc_wf::second";
        let ran = Arc::new(std::sync::Mutex::new(Vec::new()));
        let runtime = Arc::new(Runtime::empty());
        // The reconciler registers each task of a package it loads and
        // records the version the task belongs to.
        let register = |name: &str, id: &'static str, version: &'static str, row: uuid::Uuid| {
            let ran = ran.clone();
            let ns = parse_namespace(name).unwrap();
            runtime.register_task(ns.clone(), move || {
                Arc::new(VersionedTask {
                    id,
                    version,
                    ran: ran.clone(),
                })
            });
            runtime.set_task_version(
                ns,
                crate::runtime::LoadedTaskVersion {
                    package_id: row,
                    version: version.to_string(),
                },
            );
        };
        register(first, "first", "1.0.0", v1);
        register(second, "second", "1.0.0", v1);
        let exec = ThreadTaskExecutor::with_runtime_and_registry(
            db,
            Arc::new(TaskRegistry::new()),
            runtime.clone(),
            ExecutorConfig {
                enable_claiming: false,
                ..ExecutorConfig::default()
            },
        );

        let run = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "inproc_wf".into(),
                workflow_version: "1.0.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap();
        let ready = |name: &str| NewTaskExecution {
            workflow_execution_id: run.id,
            task_name: name.into(),
            status: "Ready".into(),
            attempt: 1,
            max_attempts: 1,
            trigger_rules: r#"{"type":"Always"}"#.into(),
            task_configuration: "{}".into(),
        };

        // The first task runs on version 1.0.0.
        let task = dal.task_execution().create(ready(first)).await.unwrap();
        TaskExecutor::execute(
            &exec,
            TaskReadyEvent::new(task.id, run.id, first.to_string(), 1),
        )
        .await
        .unwrap();

        // Version 2.0.0 is uploaded and built; the reconciler swaps the
        // loaded tasks.
        let pid = UniversalUuid(v1);
        crate::interact_on_backend!(dal, |conn| {
            diesel::update(workflow_packages::table.find(pid))
                .set(workflow_packages::superseded.eq(UniversalBool(true)))
                .execute(conn)
        })
        .unwrap();
        let v2 = built_row(&dal, "2.0.0", "digest-2").await;
        runtime.unregister_task(&parse_namespace(first).unwrap());
        runtime.unregister_task(&parse_namespace(second).unwrap());
        register(first, "first", "2.0.0", v2);
        register(second, "second", "2.0.0", v2);

        // The second task of the same execution fails: its execution is
        // pinned to 1.0.0 and 2.0.0 is loaded.
        let task = dal.task_execution().create(ready(second)).await.unwrap();
        TaskExecutor::execute(
            &exec,
            TaskReadyEvent::new(task.id, run.id, second.to_string(), 1),
        )
        .await
        .unwrap();

        assert_eq!(
            ran.lock().unwrap().clone(),
            vec!["first@1.0.0".to_string()],
            "the execution started on 1.0.0 ran a task of another version"
        );
        let row = dal.task_execution().get_by_id(task.id).await.unwrap();
        assert_eq!(row.status, "Failed");
        let reason = row.last_error.unwrap_or_default();
        assert!(
            reason.contains("pinned to version 1.0.0") && reason.contains("version 2.0.0"),
            "the reason names both versions: {reason}"
        );

        // A new execution starts on the loaded version, 2.0.0.
        let run2 = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "inproc_wf".into(),
                workflow_version: "2.0.0".into(),
                status: "Running".into(),
                context_id: None,
            })
            .await
            .unwrap();
        let task = dal
            .task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: run2.id,
                ..ready(first)
            })
            .await
            .unwrap();
        TaskExecutor::execute(
            &exec,
            TaskReadyEvent::new(task.id, run2.id, first.to_string(), 1),
        )
        .await
        .unwrap();
        assert_eq!(
            ran.lock().unwrap().clone(),
            vec!["first@1.0.0".to_string(), "first@2.0.0".to_string()]
        );
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1442: each exit of `execute`
    // -----------------------------------------------------------------------

    /// A task that counts its runs. With `handle`, it asks for a
    /// `TaskHandle` and records whether the handle holds the slot.
    struct CountingTask {
        runs: Arc<std::sync::atomic::AtomicUsize>,
        handle: bool,
        slot_held: Arc<std::sync::Mutex<Vec<bool>>>,
    }

    #[async_trait]
    impl Task for CountingTask {
        async fn execute(
            &self,
            context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, crate::error::TaskError> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            if self.handle {
                let handle = crate::executor::task_handle::take_task_handle();
                self.slot_held.lock().unwrap().push(handle.is_slot_held());
                crate::executor::task_handle::return_task_handle(handle);
            }
            Ok(context)
        }
        fn id(&self) -> &str {
            "counting_task"
        }
        fn dependencies(&self) -> &[crate::task::TaskNamespace] {
            &[]
        }
        fn requires_handle(&self) -> bool {
            self.handle
        }
    }

    /// A migrated SQLite database, a Pending workflow execution and one
    /// Ready task row named `task_name`.
    struct Fixture {
        db: Database,
        dal: DAL,
        run_id: UniversalUuid,
        task_id: UniversalUuid,
        task_name: String,
    }

    async fn fixture(label: &str, task_name: &str) -> Fixture {
        use crate::models::task_execution::NewTaskExecution;
        use crate::models::workflow_execution::NewWorkflowExecution;

        let url = format!(
            "file:executor_{label}_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");
        let dal = DAL::new(db.clone());
        let run = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "exit_wf".into(),
                workflow_version: "1.0".into(),
                status: "Pending".into(),
                context_id: None,
            })
            .await
            .unwrap();
        let task = dal
            .task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: run.id,
                task_name: task_name.into(),
                status: "Ready".into(),
                attempt: 1,
                max_attempts: 1,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .unwrap();
        Fixture {
            db,
            dal,
            run_id: run.id,
            task_id: task.id,
            task_name: task_name.to_string(),
        }
    }

    const COUNTED: &str = "public::embedded::exit_wf::counting_task";

    /// A runtime with `CountingTask` under `COUNTED`.
    fn counting_runtime(
        handle: bool,
    ) -> (
        Arc<Runtime>,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<std::sync::Mutex<Vec<bool>>>,
    ) {
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let slot_held = Arc::new(std::sync::Mutex::new(Vec::new()));
        let runtime = Arc::new(Runtime::empty());
        let (r, s) = (runs.clone(), slot_held.clone());
        runtime.register_task(parse_namespace(COUNTED).unwrap(), move || {
            Arc::new(CountingTask {
                runs: r.clone(),
                handle,
                slot_held: s.clone(),
            })
        });
        (runtime, runs, slot_held)
    }

    fn executor_on(
        f: &Fixture,
        runtime: Arc<Runtime>,
        config: ExecutorConfig,
    ) -> ThreadTaskExecutor {
        ThreadTaskExecutor::with_runtime_and_registry(
            f.db.clone(),
            Arc::new(TaskRegistry::new()),
            runtime,
            config,
        )
    }

    fn event_for(f: &Fixture) -> TaskReadyEvent {
        TaskReadyEvent::new(f.task_id, f.run_id, f.task_name.clone(), 1)
    }

    /// With no free slot, the executor releases the turn and gives
    /// `NoCapacity`. The task stays Ready, with no claim.
    #[tokio::test]
    async fn with_no_free_slot_the_task_is_not_claimed() {
        let f = fixture("no_slot", COUNTED).await;
        let (runtime, runs, _) = counting_runtime(false);
        let exec = executor_on(
            &f,
            runtime,
            ExecutorConfig {
                max_concurrent_tasks: 1,
                ..ExecutorConfig::default()
            },
        );
        let _held = exec.semaphore().clone().try_acquire_owned().unwrap();
        let (admission, released) = crate::dispatcher::Admission::new();

        let result = TaskExecutor::execute(&exec, event_for(&f).with_admission(admission)).await;

        assert!(
            matches!(result, Err(DispatchError::NoCapacity(_))),
            "{result:?}"
        );
        assert!(released.await.is_ok(), "the turn is released");
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        let row = f.dal.task_execution().get_by_id(f.task_id).await.unwrap();
        assert_eq!(row.status, "Ready");
        assert_eq!(row.claimed_by, None);
    }

    /// When `enable_claiming` is true, the executor claims the task and
    /// sets the status of the workflow execution. Then it stamps
    /// `started_at`, runs the task, and releases the claim and the slot.
    #[tokio::test]
    async fn with_claiming_the_task_is_claimed_run_and_released() {
        let f = fixture("claim", COUNTED).await;
        let (runtime, runs, _) = counting_runtime(false);
        let exec = executor_on(&f, runtime, ExecutorConfig::default());
        let (admission, released) = crate::dispatcher::Admission::new();

        let result = TaskExecutor::execute(&exec, event_for(&f).with_admission(admission))
            .await
            .unwrap();

        assert_eq!(result.status, crate::dispatcher::ExecutionStatus::Completed);
        assert!(released.await.is_ok(), "the turn is released");
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        let row = f.dal.task_execution().get_by_id(f.task_id).await.unwrap();
        assert_eq!(row.status, "Completed");
        assert!(row.started_at.is_some(), "started_at is stamped");
        assert_eq!(row.claimed_by, None, "the claim is released");
        let run = f
            .dal
            .workflow_execution()
            .get_by_id(f.run_id)
            .await
            .unwrap();
        assert_eq!(run.status, "Running");
        assert_eq!(exec.semaphore().available_permits(), 4);
        assert_eq!(exec.metrics().total_executed, 1);
    }

    /// The executor skips a task that another runner claimed: the task
    /// does not run, and the claim of the other runner stays.
    #[tokio::test]
    async fn a_task_claimed_by_another_runner_is_skipped() {
        let f = fixture("contended", COUNTED).await;
        let other = UniversalUuid::new_v4();
        f.dal
            .task_execution()
            .claim_for_runner(f.task_id, other)
            .await
            .unwrap();
        let (runtime, runs, _) = counting_runtime(false);
        let exec = executor_on(&f, runtime, ExecutorConfig::default());

        let result = TaskExecutor::execute(&exec, event_for(&f)).await.unwrap();

        assert_eq!(result.status, crate::dispatcher::ExecutionStatus::Skipped);
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        let row = f.dal.task_execution().get_by_id(f.task_id).await.unwrap();
        assert_eq!(row.status, "Ready");
        assert_eq!(row.claimed_by, Some(other));
        assert_eq!(exec.semaphore().available_permits(), 4);
    }

    /// Runs `execute` once with claiming off and checks a failure before
    /// the task runs: the result, the row and the failure counter.
    async fn assert_fails_before_the_run(
        f: &Fixture,
        exec: &ThreadTaskExecutor,
        expected_prefix: &str,
    ) {
        let result = TaskExecutor::execute(exec, event_for(f)).await.unwrap();
        assert_eq!(result.status, crate::dispatcher::ExecutionStatus::Failed);
        let error = result.error.unwrap_or_default();
        assert!(error.starts_with(expected_prefix), "{error}");
        let row = f.dal.task_execution().get_by_id(f.task_id).await.unwrap();
        assert_eq!(row.status, "Failed");
        assert_eq!(row.last_error.as_deref(), Some(error.as_str()));
        assert_eq!(exec.metrics().total_failed, 1);
        assert_eq!(exec.semaphore().available_permits(), 4);
    }

    fn no_claiming() -> ExecutorConfig {
        ExecutorConfig {
            enable_claiming: false,
            ..ExecutorConfig::default()
        }
    }

    #[tokio::test]
    async fn a_task_name_that_is_not_a_namespace_fails_the_task() {
        let f = fixture("bad_name", "not_a_namespace").await;
        let (runtime, runs, _) = counting_runtime(false);
        let exec = executor_on(&f, runtime, no_claiming());
        assert_fails_before_the_run(&f, &exec, "Invalid namespace: ").await;
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_task_that_the_runtime_does_not_have_fails_the_task() {
        let f = fixture("not_found", "public::embedded::exit_wf::missing").await;
        let (runtime, runs, _) = counting_runtime(false);
        let exec = executor_on(&f, runtime, no_claiming());
        assert_fails_before_the_run(
            &f,
            &exec,
            "Task not found: public::embedded::exit_wf::missing",
        )
        .await;
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn an_input_context_over_the_limit_fails_the_task() {
        let f = fixture("too_large", COUNTED).await;
        let (runtime, runs, _) = counting_runtime(false);
        let exec = executor_on(
            &f,
            runtime,
            ExecutorConfig {
                context_limits: crate::executor::context_size::ContextSizeLimits {
                    warn_bytes: 0,
                    max_bytes: 1,
                },
                ..no_claiming()
            },
        );
        assert_fails_before_the_run(&f, &exec, "Context build failed: ").await;
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }

    /// CLOACINA-T-1529: with claiming on, a failure before the run stops the
    /// heartbeat and releases the claim. The heartbeat writes `heartbeat_at`
    /// only while this runner has the claim, so a value that does not change
    /// after `execute` shows that no heartbeat runs.
    async fn assert_fails_before_the_run_and_lets_go(f: &Fixture, exec: &ThreadTaskExecutor) {
        let result = TaskExecutor::execute(exec, event_for(f)).await.unwrap();
        assert_eq!(result.status, crate::dispatcher::ExecutionStatus::Failed);
        let row = f.dal.task_execution().get_by_id(f.task_id).await.unwrap();
        assert_eq!(row.status, "Failed");
        assert_eq!(row.claimed_by, None, "the claim is released");
        let beat = row.heartbeat_at;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let later = f.dal.task_execution().get_by_id(f.task_id).await.unwrap();
        assert_eq!(later.heartbeat_at, beat, "the heartbeat has stopped");
        assert_eq!(later.claimed_by, None, "the claim stays released");
    }

    fn fast_heartbeat() -> ExecutorConfig {
        ExecutorConfig {
            heartbeat_interval: std::time::Duration::from_millis(10),
            ..ExecutorConfig::default()
        }
    }

    #[tokio::test]
    async fn with_claiming_a_bad_task_name_stops_the_heartbeat_and_releases_the_claim() {
        let f = fixture("claim_bad_name", "not_a_namespace").await;
        let (runtime, _, _) = counting_runtime(false);
        let exec = executor_on(&f, runtime, fast_heartbeat());
        assert_fails_before_the_run_and_lets_go(&f, &exec).await;
    }

    #[tokio::test]
    async fn with_claiming_a_missing_task_stops_the_heartbeat_and_releases_the_claim() {
        let f = fixture("claim_not_found", "public::embedded::exit_wf::missing").await;
        let (runtime, _, _) = counting_runtime(false);
        let exec = executor_on(&f, runtime, fast_heartbeat());
        assert_fails_before_the_run_and_lets_go(&f, &exec).await;
    }

    #[tokio::test]
    async fn with_claiming_a_context_failure_stops_the_heartbeat_and_releases_the_claim() {
        let f = fixture("claim_too_large", COUNTED).await;
        let (runtime, runs, _) = counting_runtime(false);
        let exec = executor_on(
            &f,
            runtime,
            ExecutorConfig {
                context_limits: crate::executor::context_size::ContextSizeLimits {
                    warn_bytes: 0,
                    max_bytes: 1,
                },
                ..fast_heartbeat()
            },
        );
        assert_fails_before_the_run_and_lets_go(&f, &exec).await;
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }

    /// A task that asks for a handle gets one that holds the slot. After
    /// the run, `sub_status` is clear and the slot is free.
    #[tokio::test]
    async fn a_task_with_a_handle_holds_the_slot_and_ends_with_no_sub_status() {
        let f = fixture("handle", COUNTED).await;
        let (runtime, runs, slot_held) = counting_runtime(true);
        let exec = executor_on(&f, runtime, no_claiming());

        let result = TaskExecutor::execute(&exec, event_for(&f)).await.unwrap();

        assert_eq!(result.status, crate::dispatcher::ExecutionStatus::Completed);
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(slot_held.lock().unwrap().clone(), vec![true]);
        let row = f.dal.task_execution().get_by_id(f.task_id).await.unwrap();
        assert_eq!(row.sub_status, None);
        assert_eq!(exec.semaphore().available_permits(), 4);
    }
} // mod sqlite_tests

// -----------------------------------------------------------------------
// Runtime isolation tests (deadlock prevention)
// -----------------------------------------------------------------------

#[cfg(feature = "sqlite")]
#[test]
fn test_new_uses_empty_runtime_not_from_global() {
    // ThreadTaskExecutor::new() must NOT call Runtime::from_global() — that
    // was the cause of the deadlock when #[ctor] constructors blocked.
    // Verify the runtime is empty (use_globals = false, no workflows).
    let db = Database::new("sqlite://:memory:", "test", 1);
    let config = ExecutorConfig::default();
    let exec = ThreadTaskExecutor::new(db, Arc::new(TaskRegistry::new()), config);

    // The runtime should be isolated (Runtime::new(), not from_global())
    assert!(
        exec.runtime.workflow_names().is_empty(),
        "new() executor should have an empty runtime with no workflows"
    );
}

#[cfg(feature = "sqlite")]
#[test]
fn test_with_runtime_and_registry_uses_provided_runtime() {
    let db = Database::new("sqlite://:memory:", "test", 1);
    let config = ExecutorConfig::default();

    // Create a runtime with a workflow
    let runtime = Arc::new(Runtime::new());
    let wf = crate::workflow::Workflow::new("test_wf");
    runtime.register_workflow("test_wf".to_string(), move || wf.clone());

    let exec = ThreadTaskExecutor::with_runtime_and_registry(
        db,
        Arc::new(TaskRegistry::new()),
        runtime,
        config,
    );

    // Executor should see the workflow via the provided runtime
    assert!(
        exec.runtime.get_workflow("test_wf").is_some(),
        "Executor should use the provided runtime"
    );
}
