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

//! CLOACINA-T-1639: a run that is in flight when a new version of its Rust
//! package loads ends on the version that it started with.
//!
//! The fixture `examples/fixtures/run-versions-rust` is built here one time
//! for each version. Each task writes the version of its code. The task
//! `first` waits for a file, so a test holds the run open while a new version
//! loads. A runner on SQLite loads the packages with its own reconciler and
//! runs the tasks in the process.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use cloacina::dal::{DAL, UnifiedRegistryStorage};
use cloacina::executor::{WorkflowExecution, WorkflowExecutor, WorkflowStatus};
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::{Context, Database};

const PACKAGE: &str = "run-versions-rust";
const WORKFLOW: &str = "run_versions_workflow";
const LIMIT: Duration = Duration::from_secs(60);

/// The library of the fixture for each of the versions 0.1.0 and 0.2.0.
fn library(version: &str) -> Vec<u8> {
    static BUILT: OnceLock<Vec<(&str, Vec<u8>)>> = OnceLock::new();
    let built = BUILT.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/fixtures")
            .join(PACKAGE);
        let target = dir.join("target");
        let ext = if cfg!(target_os = "macos") {
            "dylib"
        } else {
            "so"
        };
        ["0.1.0", "0.2.0"]
            .into_iter()
            .map(|version| {
                let status = std::process::Command::new(env!("CARGO"))
                    .arg("build")
                    .current_dir(&dir)
                    .env("CARGO_TARGET_DIR", &target)
                    .env("FIXTURE_VERSION", version)
                    .status()
                    .expect("start cargo build of the fixture");
                assert!(status.success(), "the fixture builds at {version}");
                let library = target
                    .join("debug")
                    .join(format!("librun_versions_rust.{ext}"));
                (version, std::fs::read(library).expect("read the library"))
            })
            .collect()
    });
    built
        .iter()
        .find(|(v, _)| *v == version)
        .map(|(_, bytes)| bytes.clone())
        .expect("a version of the fixture")
}

/// The source package of the fixture at this version, as an upload sends it.
fn archive(version: &str) -> Vec<u8> {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/fixtures")
        .join(PACKAGE);
    let temp = tempfile::TempDir::new().expect("tempdir");
    let source = temp.path().join(PACKAGE);
    std::fs::create_dir_all(source.join("src")).expect("source folder");
    for file in ["Cargo.toml", "src/lib.rs"] {
        std::fs::copy(fixture.join(file), source.join(file)).expect("copy a source file");
    }
    let manifest = std::fs::read_to_string(fixture.join("package.toml")).expect("the manifest");
    std::fs::write(
        source.join("package.toml"),
        manifest.replace("version = \"0.1.0\"", &format!("version = \"{version}\"")),
    )
    .expect("package.toml");
    let archive = temp.path().join("fixture.cloacina");
    fidius_core::package::pack_package(&source, Some(&archive)).expect("pack the fixture");
    std::fs::read(&archive).expect("read the archive")
}

/// Stores a version as built, as after an upload and its build.
async fn publish(db: &Database, version: &str) {
    let mut registry =
        WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db.clone())
            .expect("registry");
    let id = registry
        .register_workflow_package(archive(version))
        .await
        .expect("register the package");
    registry.claim_next_build().await.expect("claim the build");
    registry
        .mark_build_success(id, library(version))
        .await
        .expect("mark the package built");
}

async fn runner(url: &str) -> DefaultRunner {
    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(false)
        .enable_trigger_scheduling(false)
        .registry_reconcile_interval(Duration::from_millis(200))
        .registry_storage_backend("sqlite")
        .build()
        .expect("runner config");
    DefaultRunner::builder()
        .database_url(url)
        .with_config(config)
        .build()
        .await
        .expect("runner")
}

/// Polls `done` until it is true.
async fn wait_until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done().await {
        assert!(Instant::now() < deadline, "no {what} in {LIMIT:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits until the new runs of the runner go to `version`: a run of the
/// workflow gets a pin to it.
async fn loaded(runner: &DefaultRunner, version: &str) {
    wait_until(&format!("version {version} in service"), async || {
        runner
            .runtime()
            .get_workflow(WORKFLOW)
            .and_then(|w| w.topological_sort().ok())
            .and_then(|tasks| runner.runtime().task_version(&tasks[0]))
            .is_some_and(|v| v.version == version)
    })
    .await;
}

async fn start(runner: &DefaultRunner, gate: &Path) -> WorkflowExecution {
    let mut context = Context::new();
    context
        .insert("gate", serde_json::json!(gate.display().to_string()))
        .unwrap();
    runner
        .execute_async(WORKFLOW, context)
        .await
        .expect("start a run")
}

/// Waits until the task `first` of the run is running.
async fn first_runs(runner: &DefaultRunner, run: uuid::Uuid) {
    wait_until("running task", async || {
        DAL::new(runner.database().clone())
            .task_execution()
            .get_all_tasks_for_workflow(run.into())
            .await
            .expect("the tasks of the run")
            .iter()
            .any(|t| t.task_name.ends_with("::first") && t.started_at.is_some())
    })
    .await;
}

/// Waits for the end of the run. Returns the versions that `first` and
/// `second` ran.
async fn versions(runner: &DefaultRunner, run: uuid::Uuid) -> [Option<String>; 2] {
    wait_until("end of the run", async || {
        runner
            .get_execution_status(run)
            .await
            .expect("status")
            .is_terminal()
    })
    .await;
    let result = runner.get_execution_result(run).await.expect("result");
    assert_eq!(
        result.status,
        WorkflowStatus::Completed,
        "{:?}: {:?}",
        result.error_message,
        result.task_results
    );
    ["first", "second"].map(|key| {
        result
            .final_context
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::to_string)
    })
}

fn both(version: &str) -> [Option<String>; 2] {
    [Some(version.to_string()), Some(version.to_string())]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_a_run_in_flight_ends_on_its_version_when_a_new_one_loads() {
    let dir = tempfile::TempDir::new().unwrap();
    let url = format!("sqlite://{}", dir.path().join("runs.db").display());
    let runner = runner(&url).await;
    publish(runner.database(), "0.1.0").await;
    loaded(&runner, "0.1.0").await;

    let gate = dir.path().join("old");
    let old = start(&runner, &gate).await.execution_id;
    first_runs(&runner, old).await;
    publish(runner.database(), "0.2.0").await;
    loaded(&runner, "0.2.0").await;
    assert_eq!(runner.earlier_versions(), ["run-versions-rust 0.1.0"]);

    // A new run uses the new version while the old run is open. On SQLite the
    // scheduler runs one task at a time, so the old run is paused for it.
    runner.pause_execution(old, None).await.expect("pause");
    std::fs::write(&gate, "").unwrap();
    let gate_of_new = dir.path().join("new");
    std::fs::write(&gate_of_new, "").unwrap();
    let new = start(&runner, &gate_of_new).await.execution_id;
    assert_eq!(versions(&runner, new).await, both("0.2.0"));

    // The second task of the old run fails one time: the retry too is on 0.1.0.
    runner.resume_execution(old).await.expect("resume");
    assert_eq!(versions(&runner, old).await, both("0.1.0"));

    wait_until("unload of 0.1.0", async || {
        runner.earlier_versions().is_empty()
    })
    .await;
    runner.shutdown().await.expect("shutdown");
}

/// A runner that starts holds no earlier version. It loads the version of the
/// run when the run needs it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_a_run_ends_on_its_version_after_a_restart() {
    let dir = tempfile::TempDir::new().unwrap();
    let url = format!("sqlite://{}", dir.path().join("runs.db").display());
    let first = runner(&url).await;
    publish(first.database(), "0.1.0").await;
    loaded(&first, "0.1.0").await;

    let gate = dir.path().join("old");
    let run = start(&first, &gate).await.execution_id;
    first_runs(&first, run).await;
    first.pause_execution(run, None).await.expect("pause");
    std::fs::write(&gate, "").unwrap();
    wait_until("end of the first task", async || {
        DAL::new(first.database().clone())
            .task_execution()
            .get_all_tasks_for_workflow(run.into())
            .await
            .expect("the tasks of the run")
            .iter()
            .any(|t| t.task_name.ends_with("::first") && t.status == "Completed")
    })
    .await;
    publish(first.database(), "0.2.0").await;
    loaded(&first, "0.2.0").await;
    first.shutdown().await.expect("shutdown");
    drop(first);

    let second = runner(&url).await;
    loaded(&second, "0.2.0").await;
    assert!(second.earlier_versions().is_empty());
    second.resume_execution(run).await.expect("resume");
    assert_eq!(versions(&second, run).await, both("0.1.0"));
    second.shutdown().await.expect("shutdown");
}
