/*
 *  Copyright 2026 Colliery Software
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

//! Packaged Rust tasks run through fidius async calls (CLOACINA-T-1310).
//!
//! The fixture `examples/fixtures/async-tasks-rust` is built here with
//! `cargo build` and loaded through the task registrar: the loader the
//! agent (inline and in its worker processes), the server and the embedded
//! runner use. Some tests call the registered task directly, as the agent
//! does; the others run it in the in-process executor on SQLite.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use cloacina::dal::DAL;
use cloacina::dispatcher::{ExecutionResult, ExecutionStatus};
use cloacina::executor::{ExecutorConfig, ThreadTaskExecutor};
use cloacina::models::task_execution::NewTaskExecution;
use cloacina::models::workflow_execution::NewWorkflowExecution;
use cloacina::registry::loader::TaskRegistrar;
use cloacina::registry::loader::package_loader::PackageMetadata;
use cloacina::{Context, Database, Runtime, Task, TaskExecutor, TaskReadyEvent, TaskRegistry};

const PACKAGE: &str = "async-tasks-rust";
const WORKFLOW: &str = "async_tasks_workflow";

fn task_name(local: &str) -> String {
    format!("public::{PACKAGE}::{WORKFLOW}::{local}")
}

/// Text log lines, written by the host's subscriber.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Capture {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Build the fixture once per test process and give the path of its library.
fn fixture_library() -> &'static Path {
    static LIBRARY: OnceLock<PathBuf> = OnceLock::new();
    LIBRARY.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/fixtures/async-tasks-rust");
        let target = dir.join("target");
        let status = std::process::Command::new(env!("CARGO"))
            .arg("build")
            .current_dir(&dir)
            .env("CARGO_TARGET_DIR", &target)
            .status()
            .expect("start cargo build of the async-tasks-rust fixture");
        assert!(status.success(), "the async-tasks-rust fixture builds");
        let ext = if cfg!(target_os = "macos") {
            "dylib"
        } else {
            "so"
        };
        let path = target
            .join("debug")
            .join(format!("libasync_tasks_rust.{ext}"));
        assert!(path.exists(), "built library at {}", path.display());
        path
    })
}

fn metadata() -> PackageMetadata {
    PackageMetadata {
        package_name: PACKAGE.into(),
        workflow_name: WORKFLOW.into(),
        version: "0.1.0".into(),
        description: None,
        author: None,
        tasks: vec![],
        graph_data: None,
        architecture: String::new(),
        symbols: vec![],
        workflow_triggers: vec![],
        workflow_reactor_subscriptions: vec![],
        declared_params: vec![],
        declared_surfaces: vec![],
        task_docs: Default::default(),
        python_platforms: None,
        source: None,
    }
}

/// Register the fixture's tasks in a new runtime. The registrar is kept for
/// the process, and so the loaded library.
async fn register() -> Arc<Runtime> {
    let bytes = std::fs::read(fixture_library()).unwrap();
    let runtime = Arc::new(Runtime::empty());
    let registrar = TaskRegistrar::new().unwrap();
    registrar
        .register_package_tasks(PACKAGE, &bytes, &metadata(), Some("public"), &runtime)
        .await
        .expect("the package registers");
    std::mem::forget(registrar);
    runtime
}

fn task(runtime: &Runtime, local: &str) -> Arc<dyn Task> {
    let namespace = cloacina::parse_namespace(&task_name(local)).unwrap();
    runtime
        .get_task(&namespace)
        .unwrap_or_else(|| panic!("task {local} is registered"))
}

fn context(pairs: &[(&str, serde_json::Value)]) -> Context<serde_json::Value> {
    let mut context = Context::new();
    for (key, value) in pairs {
        context.insert(*key, value.clone()).unwrap();
    }
    context
}

/// The tests that drop calls read the process-wide count of dropped calls:
/// one at a time.
fn dropped_calls_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// 8 tasks that each wait 400 ms, on a runtime with 1 worker thread and 1
/// blocking thread, all run at once: none holds a thread while it waits.
/// Before CLOACINA-T-1310 each held a blocking thread, and the tasks of one
/// package took turns.
#[test]
fn eight_slow_packaged_tasks_run_at_once_on_two_threads() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let runtime = register().await;
        let nap = task(&runtime, "nap");
        let started = Instant::now();
        let runs = (0..8).map(|_| {
            let nap = nap.clone();
            tokio::spawn(async move { nap.execute(context(&[("ms", 400.into())])).await })
        });
        for run in futures::future::join_all(runs).await {
            let out = run.unwrap().expect("nap runs");
            assert_eq!(out.get("napped"), Some(&serde_json::json!(400)));
        }
        let took = started.elapsed();
        println!("8 naps of 400 ms took {took:?}");
        assert!(
            took < Duration::from_millis(1200),
            "the naps ran at once, not in turn (8 x 400 ms = 3.2 s): {took:?}"
        );
    });
    rt.shutdown_background();
}

/// The call of a task is dropped at its time limit: the task stops at its
/// next await (its marker file is never written), the host learns it
/// stopped, and the package runs the next task.
#[test]
fn a_dropped_task_call_stops_the_task_and_the_package_runs_on() {
    let _one = dropped_calls_lock();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let runtime = register().await;
        let nap = task(&runtime, "nap");
        let dir = tempfile::TempDir::new().unwrap();
        let marker = dir.path().join("nap-ended");

        let run = nap.execute(context(&[
            ("ms", 1500.into()),
            ("marker", marker.display().to_string().into()),
        ]));
        let limited = tokio::time::timeout(Duration::from_millis(300), run).await;
        assert!(limited.is_err(), "the time limit ends the call");
        assert!(
            cloacina::task_logs::wait_for_dropped_calls(Duration::from_secs(1)).await,
            "the task stopped at its await"
        );
        tokio::time::sleep(Duration::from_millis(1700)).await;
        assert!(
            !marker.exists(),
            "the task did not run past its await: no marker"
        );

        let out = nap
            .execute(context(&[("ms", 10.into())]))
            .await
            .expect("the package runs the next task");
        assert_eq!(out.get("napped"), Some(&serde_json::json!(10)));
    });
    rt.shutdown_background();
}

/// A task in code that does not await cannot be stopped by a dropped call:
/// the host sees that it still runs (an agent's worker is then not used
/// again, and the agent kills it, CLOACINA-A-0021), and sees it end.
#[test]
fn a_task_stuck_without_an_await_is_seen_running_after_its_call_is_dropped() {
    let _one = dropped_calls_lock();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let runtime = register().await;
        let block = task(&runtime, "block");
        let run = block.execute(context(&[("ms", 1500.into())]));
        let limited = tokio::time::timeout(Duration::from_millis(200), run).await;
        assert!(limited.is_err(), "the time limit ends the call");
        assert!(
            !cloacina::task_logs::wait_for_dropped_calls(Duration::from_millis(300)).await,
            "the blocked task still runs"
        );
        assert!(
            cloacina::task_logs::wait_for_dropped_calls(Duration::from_secs(5)).await,
            "the blocked task ends at the end of its block"
        );
    });
    rt.shutdown_background();
}

/// Run one task of the fixture in the in-process executor on SQLite, with a
/// text subscriber at INFO. Gives the result, the host's log and the id of
/// the run.
fn run_in_executor(local: &str) -> (ExecutionResult, String, String) {
    let capture = Capture::default();
    let dispatch = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(capture.clone())
            .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
            .finish(),
    );
    let thread_dispatch = dispatch.clone();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            std::mem::forget(tracing::dispatcher::set_default(&thread_dispatch));
        })
        .build()
        .unwrap();
    let name = task_name(local);
    let (result, run_id) = tracing::dispatcher::with_default(&dispatch, || {
        rt.block_on(async {
            let url = format!(
                "file:packaged_async_tasks_{}?mode=memory&cache=shared",
                uuid::Uuid::new_v4()
            );
            let db = Database::new(&url, "", 5);
            db.run_migrations().await.expect("migrations");
            let dal = DAL::new(db.clone());
            let runtime = register().await;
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
                    workflow_name: WORKFLOW.into(),
                    workflow_version: "0.1.0".into(),
                    status: "Running".into(),
                    context_id: None,
                })
                .await
                .unwrap();
            let task = dal
                .task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: run.id,
                    task_name: name.clone(),
                    status: "Ready".into(),
                    attempt: 1,
                    max_attempts: 1,
                    trigger_rules: r#"{"type":"Always"}"#.into(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap();
            let result =
                TaskExecutor::execute(&exec, TaskReadyEvent::new(task.id, run.id, name.clone(), 1))
                    .await
                    .unwrap();
            (result, run.id.to_string())
        })
    });
    rt.shutdown_background();
    (result, capture.text(), run_id)
}

/// D14: a line the task writes after an await, on a thread of the package's
/// runtime, carries the ids of the task's span.
#[test]
fn sqlite_a_packaged_tasks_line_after_an_await_carries_the_task_ids() {
    let (result, log, run_id) = run_in_executor("nap");
    assert_eq!(result.status, ExecutionStatus::Completed, "{result:?}");
    let line = log
        .lines()
        .find(|l| l.contains("nap line after the wait"))
        .unwrap_or_else(|| panic!("the task's line is in the host's log:\n{log}"));
    println!("{line}");
    let ids = format!(
        "task{{tenant=public workflow={WORKFLOW} execution_id={run_id} task={} attempt=1}}",
        task_name("nap")
    );
    assert!(line.contains(&ids), "the task's ids: {line}");
    assert!(line.contains(" INFO "), "level kept: {line}");
    assert!(line.contains("ms=400"), "field kept: {line}");
}

/// A packaged task past its own time limit fails with a time-limit error, at
/// the limit.
#[test]
fn sqlite_a_packaged_task_past_its_time_limit_fails_with_a_time_limit_error() {
    let _one = dropped_calls_lock();
    // Build the fixture before the clock starts: on a fresh target its cargo
    // build takes longer than the bound.
    fixture_library();
    let started = Instant::now();
    let (result, _log, _run) = run_in_executor("slow_limited");
    let took = started.elapsed();
    assert_eq!(result.status, ExecutionStatus::Failed, "{result:?}");
    let error = result.error.clone().unwrap_or_default();
    println!("error: {error}; took {took:?}");
    assert!(
        error.to_lowercase().contains("timeout"),
        "a time-limit error: {error}"
    );
    assert!(
        took < Duration::from_secs(10),
        "ended at its 1 s limit: {took:?}"
    );
}

/// `handle.defer_until` works in a packaged task that runs through the async
/// call: the slot is released and reclaimed through the host, from a thread
/// of the package.
#[test]
fn sqlite_defer_until_works_in_a_packaged_async_task() {
    let (result, log, _run) = run_in_executor("wait_then_work");
    assert_eq!(
        result.status,
        ExecutionStatus::Completed,
        "{result:?}\n{log}"
    );
}
