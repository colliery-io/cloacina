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

//! CLOACINA-T-1641: a poll trigger is not polled before its workflow is in
//! the runtime, so a fire in the load window of a package is not lost.
//!
//! The load of a Rust package writes the schedule row of a poll trigger and
//! registers the trigger before it registers the workflow. The first test
//! holds that window open: the trigger and its row are there, the workflow
//! comes later. The second test loads the fixture
//! `examples/fixtures/demo-poll-rust`, whose trigger fires on each poll,
//! through the reconciler of a runner.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use cloacina::dal::{DAL, UnifiedRegistryStorage};
use cloacina::models::schedule::NewSchedule;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::*;
use serde_json::Value;

const WORKFLOW: &str = "t1641_wf";
const TRIGGER: &str = "t1641_once";

/// Counts its runs.
struct CountTask {
    runs: Arc<AtomicU32>,
}

#[async_trait]
impl Task for CountTask {
    async fn execute(&self, context: Context<Value>) -> Result<Context<Value>, TaskError> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        Ok(context)
    }

    fn id(&self) -> &str {
        "count"
    }

    fn dependencies(&self) -> &[TaskNamespace] {
        &[]
    }
}

/// Fires on its first poll only, and counts its polls.
#[derive(Debug)]
struct OnceTrigger {
    polls: Arc<AtomicU32>,
}

#[async_trait]
impl Trigger for OnceTrigger {
    fn name(&self) -> &str {
        TRIGGER
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    fn allow_concurrent(&self) -> bool {
        false
    }

    async fn poll(&self) -> Result<TriggerResult, cloacina_workflow::TriggerError> {
        if self.polls.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(TriggerResult::Fire(None))
        } else {
            Ok(TriggerResult::Skip)
        }
    }
}

/// Registers the workflow of the trigger, with one task that counts its runs.
fn register_workflow(runtime: &Runtime, runs: &Arc<AtomicU32>) {
    let workflow = Workflow::builder(WORKFLOW)
        .add_task(Arc::new(CountTask { runs: runs.clone() }))
        .unwrap()
        .build()
        .unwrap();
    runtime.register_task(
        TaskNamespace::new(
            workflow.tenant(),
            workflow.package(),
            workflow.name(),
            "count",
        ),
        {
            let runs = runs.clone();
            move || Arc::new(CountTask { runs: runs.clone() }) as Arc<dyn Task>
        },
    );
    runtime.register_workflow(WORKFLOW.to_string(), move || workflow.clone());
}

/// Waits until `done` is true, at most `limit`.
async fn wait_for(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    done()
}

#[tokio::test]
async fn sqlite_a_poll_trigger_waits_for_its_workflow_and_keeps_its_fire() {
    let dir = tempfile::TempDir::new().unwrap();
    let url = format!("sqlite://{}", dir.path().join("window.db").display());
    let runtime = Arc::new(Runtime::empty());
    let runner = DefaultRunner::builder()
        .database_url(&url)
        .runtime_arc(runtime.clone())
        .build()
        .await
        .expect("runner");
    let dal = DAL::new(runner.database().clone());

    // The trigger and its schedule row, as the load writes them first.
    let polls = Arc::new(AtomicU32::new(0));
    let trigger: Arc<dyn Trigger> = Arc::new(OnceTrigger {
        polls: polls.clone(),
    });
    runtime.register_trigger(TRIGGER.to_string(), move || trigger.clone());
    let schedule = dal
        .schedule()
        .upsert_trigger(NewSchedule::trigger(
            TRIGGER,
            WORKFLOW,
            Duration::from_secs(60),
        ))
        .await
        .expect("trigger schedule");

    // The scheduler looks at the trigger each second. The workflow is not
    // there: no poll, so the one fire of the trigger is still to come.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(
        polls.load(Ordering::SeqCst),
        0,
        "the trigger is not polled while its workflow is not loaded"
    );

    // The workflow arrives, as at the end of the load.
    let runs = Arc::new(AtomicU32::new(0));
    register_workflow(&runtime, &runs);

    let ran = wait_for(Duration::from_secs(20), || runs.load(Ordering::SeqCst) > 0).await;
    let row = dal.schedule().get_by_id(schedule.id).await.expect("row");
    runner.shutdown().await.expect("runner shutdown");

    assert!(ran, "the fire of the trigger starts a run of its workflow");
    assert_eq!(
        polls.load(Ordering::SeqCst),
        1,
        "one poll, the one that fired"
    );
    assert_eq!(row.last_poll_error, None);
}

/// CLOACINA-T-1697: the schedule row and the workflow are there, the trigger
/// comes later, as when a new version of the package of the trigger loads and
/// the workflow is in another package. The trigger is polled when it is there,
/// not one poll interval later.
#[tokio::test]
async fn sqlite_a_poll_trigger_that_is_not_loaded_stays_due() {
    let dir = tempfile::TempDir::new().unwrap();
    let url = format!("sqlite://{}", dir.path().join("trigger.db").display());
    let runtime = Arc::new(Runtime::empty());
    let runner = DefaultRunner::builder()
        .database_url(&url)
        .runtime_arc(runtime.clone())
        .build()
        .await
        .expect("runner");
    let dal = DAL::new(runner.database().clone());
    let runs = Arc::new(AtomicU32::new(0));
    register_workflow(&runtime, &runs);
    let schedule = dal
        .schedule()
        .upsert_trigger(NewSchedule::trigger(
            TRIGGER,
            WORKFLOW,
            Duration::from_secs(60),
        ))
        .await
        .expect("trigger schedule");

    tokio::time::sleep(Duration::from_secs(4)).await;
    let waiting = dal.schedule().get_by_id(schedule.id).await.expect("row");
    let trigger: Arc<dyn Trigger> = Arc::new(OnceTrigger {
        polls: Arc::new(AtomicU32::new(0)),
    });
    runtime.register_trigger(TRIGGER.to_string(), move || trigger.clone());
    let ran = wait_for(Duration::from_secs(20), || runs.load(Ordering::SeqCst) > 0).await;
    runner.shutdown().await.expect("runner shutdown");

    assert_eq!(waiting.last_poll_error, None);
    assert!(waiting.last_poll_at.is_none(), "no poll was taken");
    assert!(ran, "the trigger is polled when it is loaded");
}

/// A trigger whose workflow does not come is not polled, and after the limit
/// of the wait its schedule row says why.
#[tokio::test]
async fn sqlite_a_poll_trigger_with_no_workflow_reports_its_wait() {
    let dir = tempfile::TempDir::new().unwrap();
    let url = format!("sqlite://{}", dir.path().join("wait.db").display());
    let runtime = Arc::new(Runtime::empty());
    let config = DefaultRunnerConfig::builder()
        .trigger_poll_timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let runner = DefaultRunner::builder()
        .database_url(&url)
        .with_config(config)
        .runtime_arc(runtime.clone())
        .build()
        .await
        .expect("runner");
    let dal = DAL::new(runner.database().clone());

    let polls = Arc::new(AtomicU32::new(0));
    let trigger: Arc<dyn Trigger> = Arc::new(OnceTrigger {
        polls: polls.clone(),
    });
    runtime.register_trigger(TRIGGER.to_string(), move || trigger.clone());
    let schedule = dal
        .schedule()
        .upsert_trigger(NewSchedule::trigger(
            TRIGGER,
            WORKFLOW,
            Duration::from_secs(60),
        ))
        .await
        .expect("trigger schedule");

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut reason = None;
    while reason.is_none() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
        reason = dal
            .schedule()
            .get_by_id(schedule.id)
            .await
            .expect("row")
            .last_poll_error;
    }
    runner.shutdown().await.expect("runner shutdown");

    assert_eq!(
        reason.as_deref(),
        Some("workflow 't1641_wf' is not loaded; the trigger is not polled")
    );
    assert_eq!(polls.load(Ordering::SeqCst), 0, "the trigger is not polled");
}

/// The source of the fixture, with the workspace path of its manifest
/// filled in. The manifest of the fixture is a template.
fn fixture_source() -> &'static Path {
    static SOURCE: OnceLock<PathBuf> = OnceLock::new();
    SOURCE.get_or_init(|| {
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let fixture = workspace.join("examples/fixtures/demo-poll-rust");
        let source = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("t1641-demo-poll-rust");
        std::fs::create_dir_all(source.join("src")).expect("source folder");
        let manifest = std::fs::read_to_string(fixture.join("Cargo.toml")).expect("manifest");
        let workspace = workspace.canonicalize().expect("workspace path");
        std::fs::write(
            source.join("Cargo.toml"),
            manifest.replace("__WORKSPACE__", &workspace.display().to_string()),
        )
        .expect("write the manifest");
        for file in ["package.toml", "src/lib.rs"] {
            std::fs::copy(fixture.join(file), source.join(file)).expect("copy");
        }
        source
    })
}

/// Build the fixture once per test process and give the path of its library.
fn fixture_library() -> &'static Path {
    static LIBRARY: OnceLock<PathBuf> = OnceLock::new();
    LIBRARY.get_or_init(|| {
        let target = fixture_source().join("target");
        let status = std::process::Command::new(env!("CARGO"))
            .arg("build")
            .current_dir(fixture_source())
            .env("CARGO_TARGET_DIR", &target)
            .status()
            .expect("start cargo build of the demo-poll-rust fixture");
        assert!(status.success(), "the demo-poll-rust fixture builds");
        let ext = if cfg!(target_os = "macos") {
            "dylib"
        } else {
            "so"
        };
        let path = target
            .join("debug")
            .join(format!("libdemo_poll_rust.{ext}"));
        assert!(path.exists(), "built library at {}", path.display());
        path
    })
}

/// The source package of the fixture, as an upload sends it.
fn fixture_archive() -> Vec<u8> {
    let temp_dir = tempfile::TempDir::new().expect("tempdir");
    let source = temp_dir.path().join("demo-poll-rust");
    std::fs::create_dir_all(source.join("src")).expect("source folder");
    for file in ["Cargo.toml", "package.toml", "src/lib.rs"] {
        std::fs::copy(fixture_source().join(file), source.join(file)).expect("copy");
    }
    let archive = temp_dir.path().join("demo-poll-rust.cloacina");
    fidius_core::package::pack_package(&source, Some(&archive)).expect("pack the fixture");
    std::fs::read(&archive).expect("read the archive")
}

/// The trigger of the fixture fires on each poll, each 30 s. Its first fire,
/// at the load, starts a run: the test does not wait for a second poll.
#[tokio::test]
async fn sqlite_a_package_whose_poll_trigger_fires_at_once_gets_its_run() {
    let dylib = std::fs::read(fixture_library()).expect("read the library");
    let dir = tempfile::TempDir::new().unwrap();
    let url = format!("sqlite://{}", dir.path().join("package.db").display());
    let config = DefaultRunnerConfig::builder()
        .enable_registry_reconciler(true)
        .registry_storage_backend("sqlite")
        .registry_reconcile_interval(Duration::from_millis(500))
        .build()
        .unwrap();
    let runner = DefaultRunner::builder()
        .database_url(&url)
        .with_config(config)
        .runtime_arc(Arc::new(Runtime::empty()))
        .build()
        .await
        .expect("runner");
    let db = runner.database().clone();
    let dal = DAL::new(db.clone());

    let mut writer = WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db.clone())
        .expect("registry");
    let package_id = writer
        .register_workflow_package(fixture_archive())
        .await
        .expect("register the package");
    writer.claim_next_build().await.expect("claim the build");
    writer
        .mark_build_success(package_id, dylib)
        .await
        .expect("mark the package built");

    let deadline = Instant::now() + Duration::from_secs(25);
    let mut runs = Vec::new();
    while runs.is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
        runs = dal.workflow_execution().list_recent(10).await.unwrap();
    }
    let schedule = dal
        .schedule()
        .get_by_trigger_name("demo_poll_trigger")
        .await
        .expect("read the schedule");
    runner.shutdown().await.expect("runner shutdown");

    assert_eq!(runs.len(), 1, "the first fire of the trigger starts a run");
    assert_eq!(runs[0].workflow_name, "demo_poll_workflow");
    let schedule = schedule.expect("the schedule of the trigger");
    assert_eq!(schedule.last_poll_error, None);
}
