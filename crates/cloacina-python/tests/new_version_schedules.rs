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

//! CLOACINA-T-1631: a new version of a Python package keeps the schedules of
//! its triggers. The reconciler unloads the old version and imports the new
//! one in the same runtime. Each version here goes through the registry and
//! one `reconcile()`, as an upload does. SQLite, in memory.
//!
//! CLOACINA-T-1642: a version whose load fails leaves nothing in the runtime.
//!
//! CLOACINA-T-1756: no run starts on a version before the end of its load.
//!
//! CLOACINA-T-1664: when the load of a new version fails, the same pass goes
//! back to the version before it.

#![cfg(feature = "sqlite")]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use cloacina::dal::unified::workflow_registry_storage::UnifiedRegistryStorage;
use cloacina::models::schedule::{NewScheduleExecution, Schedule};
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use cloacina::registry::{
    CronWorkflowRegistrar, PackageLoadMode, ReconcilerConfig, RegistryReconciler,
};
use cloacina::runner::DalReactorSubscriptionRegistrar;

type Registry = WorkflowRegistryImpl<UnifiedRegistryStorage>;

const WORKFLOW: &str = "t1631_py";

const TASK: &str = r#"import cloaca

@cloaca.task(id="count", dependencies=[])
def count(context):
    return context
"#;

const POLL_TRIGGER: &str = r#"
@cloaca.trigger(name="t1631_poll", on="t1631_py", poll_interval="30s")
def t1631_poll():
    return cloaca.TriggerResult.skip()
"#;

/// The module text of a cron trigger with this expression.
fn cron_trigger(expression: &str) -> String {
    format!(
        "\n@cloaca.trigger(on=\"t1631_py\", cron=\"{expression}\")\ndef t1631_cron():\n    pass\n"
    )
}

/// The schedules that exist now, as `DalCronRegistrar` keeps them in the
/// database: what a schedule fires, by its id.
#[derive(Default)]
struct Schedules {
    live: Mutex<BTreeMap<String, String>>,
}

impl Schedules {
    fn add(&self, what: String) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        self.live.lock().unwrap().insert(id.clone(), what);
        id
    }

    /// What each schedule fires, in order.
    fn now(&self) -> Vec<String> {
        let mut live: Vec<String> = self.live.lock().unwrap().values().cloned().collect();
        live.sort();
        live
    }
}

#[async_trait::async_trait]
impl CronWorkflowRegistrar for Schedules {
    async fn register_cron_workflow(
        &self,
        workflow_name: &str,
        cron_expression: &str,
        _timezone: &str,
    ) -> Result<String, String> {
        Ok(self.add(format!("cron {workflow_name} {cron_expression}")))
    }

    async fn unregister_cron_workflow(&self, schedule_id: &str) -> Result<(), String> {
        self.live.lock().unwrap().remove(schedule_id);
        Ok(())
    }

    async fn register_poll_trigger(
        &self,
        trigger_name: &str,
        workflow_name: &str,
        _poll_interval_ms: i32,
        _allow_concurrent: bool,
    ) -> Result<String, String> {
        Ok(self.add(format!("poll {workflow_name} {trigger_name}")))
    }
}

/// Packs a Python package of this version whose module is `module`.
fn pack(tmp: &Path, version: &str, module: &str) -> Vec<u8> {
    pack_package(
        tmp,
        "t1631-py",
        version,
        &format!("workflow_name = \"{WORKFLOW}\""),
        WORKFLOW,
        module,
    )
}

/// Packs a Python package. `subject` is the manifest line that names its
/// workflow or its graph. The entry module is `<top_level>.tasks`.
fn pack_package(
    tmp: &Path,
    name: &str,
    version: &str,
    subject: &str,
    top_level: &str,
    module: &str,
) -> Vec<u8> {
    let source = tmp.join(format!("{name}-{version}"));
    let module_dir = source.join("workflow").join(top_level);
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::create_dir_all(source.join("vendor")).unwrap();
    std::fs::write(
        source.join("package.toml"),
        format!(
            r#"[package]
name = "{name}"
version = "{version}"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
{subject}
language = "python"
description = "A package of the new version tests"
entry_module = "{top_level}.tasks"
"#
        ),
    )
    .unwrap();
    std::fs::write(module_dir.join("__init__.py"), "").unwrap();
    std::fs::write(module_dir.join("tasks.py"), module).unwrap();
    let archive = tmp.join(format!("{name}-{version}.cloacina"));
    fidius_core::package::pack_package(&source, Some(&archive)).unwrap();
    std::fs::read(&archive).unwrap()
}

/// A reconciler that loads the packages of `db` in the process, and the
/// sender that keeps it from a stop.
fn reconciler(
    db: &cloacina::database::Database,
    runtime: Arc<cloacina::Runtime>,
    schedules: Arc<dyn CronWorkflowRegistrar>,
) -> (RegistryReconciler, tokio::sync::watch::Sender<bool>) {
    let registry: Arc<Registry> = Arc::new(
        WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db.clone())
            .expect("registry"),
    );
    let config = ReconcilerConfig {
        default_tenant_id: "public".to_string(),
        package_load_mode: PackageLoadMode::InProcess,
        ..ReconcilerConfig::default()
    };
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let reconciler = RegistryReconciler::new(registry, config, stopped)
        .expect("reconciler")
        .with_runtime(runtime)
        .with_cron_registrar(schedules)
        .with_subscription_registrar(Arc::new(DalReactorSubscriptionRegistrar::new(db.clone())));
    (reconciler, stop)
}

/// A registry, a reconciler that loads in the process, and its schedules.
struct Server {
    db: cloacina::database::Database,
    reconciler: RegistryReconciler,
    runtime: Arc<cloacina::Runtime>,
    schedules: Arc<Schedules>,
    _stop: tokio::sync::watch::Sender<bool>,
}

impl Server {
    async fn start() -> Self {
        pyo3::Python::initialize();
        cloacina::python_runtime::register_python_runtime(Arc::new(
            cloacina_python::CloacinaPythonRuntime,
        ));
        let db = cloacina::database::test_database().await;
        let runtime = Arc::new(cloacina::Runtime::empty());
        let schedules = Arc::new(Schedules::default());
        let (reconciler, stop) = reconciler(&db, runtime.clone(), schedules.clone());
        Self {
            db,
            reconciler,
            runtime,
            schedules,
            _stop: stop,
        }
    }

    fn registry(&self) -> Registry {
        WorkflowRegistryImpl::new(
            UnifiedRegistryStorage::new(self.db.clone()),
            self.db.clone(),
        )
        .expect("registry")
    }

    /// Starts the server again on its database: it knows nothing of the
    /// packages that it had loaded.
    fn restart(&mut self, schedules: Arc<dyn CronWorkflowRegistrar>) {
        self.runtime = Arc::new(cloacina::Runtime::empty());
        (self.reconciler, self._stop) = reconciler(&self.db, self.runtime.clone(), schedules);
    }

    /// Moves the server to the database of `runner`. Its triggers become
    /// schedules of that runner.
    fn use_runner(&mut self, runner: &cloacina::runner::DefaultRunner) {
        self.db = runner.database().clone();
        (self.reconciler, self._stop) =
            reconciler(&self.db, self.runtime.clone(), runner.cron_registrar());
    }

    /// Stores a version as built, as after an upload and its build. Returns
    /// the id of its row.
    async fn publish(&self, archive: Vec<u8>) -> uuid::Uuid {
        let mut writer: Registry = WorkflowRegistryImpl::new(
            UnifiedRegistryStorage::new(self.db.clone()),
            self.db.clone(),
        )
        .expect("registry");
        let id = writer
            .register_workflow_package(archive)
            .await
            .expect("register the package");
        writer.claim_next_build().await.expect("claim");
        // A Python package has no library.
        writer
            .mark_build_success(id, Vec::new())
            .await
            .expect("record the build");
        id
    }

    /// Uploads a version and runs one pass of the reconciler. Returns the
    /// reason when the load of the version failed.
    async fn upload(&self, archive: Vec<u8>) -> Option<String> {
        let id = self.publish(archive).await;
        let result = self.reconciler.reconcile().await.expect("reconcile");
        result
            .packages_failed
            .into_iter()
            .find(|(failed, _)| *failed == id)
            .map(|(_, reason)| reason)
    }

    fn trigger_names(&self) -> Vec<String> {
        let mut names = self.runtime.trigger_names();
        names.sort();
        names
    }

    /// The id of each task in the runtime, in order.
    fn task_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .runtime
            .task_namespaces()
            .into_iter()
            .map(|ns| ns.task_id)
            .collect();
        ids.sort();
        ids
    }

    /// The id of each task of the workflow `name`, in order. `None` when the
    /// runtime has no such workflow: a run of it cannot start.
    fn workflow_tasks(&self, name: &str) -> Option<Vec<String>> {
        let workflow = self.runtime.get_workflow(name)?;
        let mut ids: Vec<String> = workflow
            .topological_sort()
            .expect("the workflow has an order")
            .into_iter()
            .map(|ns| ns.task_id)
            .collect();
        ids.sort();
        Some(ids)
    }

    /// Runs the task `count` of the runtime. Returns the version it writes.
    async fn count_version(&self) -> Option<serde_json::Value> {
        let ns = self
            .runtime
            .task_namespaces()
            .into_iter()
            .find(|ns| ns.task_id == "count")?;
        let out = self
            .runtime
            .get_task(&ns)?
            .execute(cloacina::Context::new())
            .await
            .expect("the task runs");
        out.get("version").cloned()
    }

    /// The loaded packages, as `name version`.
    async fn loaded(&self) -> Vec<String> {
        let status = self.reconciler.get_status().await;
        status
            .package_details
            .iter()
            .map(|d| format!("{} {}", d.package_name, d.version))
            .collect()
    }

    /// Each stored version of the package `t1631-py`, oldest first: its
    /// version, its state and the reason on its row.
    async fn versions(&self) -> Vec<(String, &'static str, Option<String>)> {
        let registry: Registry = WorkflowRegistryImpl::new(
            UnifiedRegistryStorage::new(self.db.clone()),
            self.db.clone(),
        )
        .expect("registry");
        let mut versions = registry
            .list_package_versions("t1631-py")
            .await
            .expect("list the versions");
        versions.reverse();
        versions
            .into_iter()
            .map(|v| {
                let state = if v.active {
                    "active"
                } else if v.superseded {
                    "superseded"
                } else {
                    "live"
                };
                (v.version, state, v.load.load_error)
            })
            .collect()
    }

    /// Asserts that `version` is the one loaded version: its code runs, its
    /// workflow has its task only, and its triggers and schedules are there.
    async fn assert_in_service(&self, version: &str, schedules: &[String], when: &str) {
        assert_eq!(
            self.loaded().await,
            vec![format!("t1631-py {version}")],
            "packages {when}"
        );
        assert_eq!(
            self.count_version().await,
            Some(version.into()),
            "the code that runs {when}"
        );
        assert_eq!(self.task_ids(), vec!["count".to_string()], "tasks {when}");
        assert_eq!(
            self.workflow_tasks(WORKFLOW),
            Some(vec!["count".to_string()]),
            "the workflow {when}"
        );
        assert_eq!(
            self.trigger_names(),
            vec!["t1631_cron".to_string(), "t1631_poll".to_string()],
            "triggers {when}"
        );
        assert_eq!(self.schedules.now(), schedules, "schedules {when}");
    }

    /// Asserts that the runtime holds no task, no workflow, no trigger and no
    /// schedule, and that no package is loaded.
    async fn assert_empty(&self, when: &str) {
        assert_eq!(self.task_ids(), Vec::<String>::new(), "tasks {when}");
        assert_eq!(
            self.runtime.workflow_names(),
            Vec::<String>::new(),
            "workflows {when}"
        );
        assert_eq!(
            self.trigger_names(),
            Vec::<String>::new(),
            "triggers {when}"
        );
        assert_eq!(
            self.schedules.now(),
            Vec::<String>::new(),
            "schedules {when}"
        );
        assert_eq!(self.loaded().await, Vec::<String>::new(), "packages {when}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_new_version_of_a_python_package_keeps_its_schedules() {
    let tmp = tempfile::TempDir::new().unwrap();
    let server = Server::start().await;
    let poll = "poll t1631_py t1631_poll".to_string();

    let first = format!("{TASK}{}{POLL_TRIGGER}", cron_trigger("0 * * * *"));
    assert_eq!(server.upload(pack(tmp.path(), "1.0.0", &first)).await, None);
    assert_eq!(
        server.schedules.now(),
        vec!["cron t1631_py 0 * * * *".to_string(), poll.clone()]
    );

    // The same triggers in a new version: both schedules exist again.
    assert_eq!(server.upload(pack(tmp.path(), "1.1.0", &first)).await, None);
    assert_eq!(
        server.schedules.now(),
        vec!["cron t1631_py 0 * * * *".to_string(), poll.clone()],
        "the schedules of version 1.1.0"
    );

    // A new cron expression: the schedule has the new one only.
    let other_time = format!("{TASK}{}{POLL_TRIGGER}", cron_trigger("30 6 * * *"));
    assert_eq!(
        server.upload(pack(tmp.path(), "1.2.0", &other_time)).await,
        None
    );
    assert_eq!(
        server.schedules.now(),
        vec!["cron t1631_py 30 6 * * *".to_string(), poll.clone()],
        "the schedules of version 1.2.0"
    );

    // No cron trigger: its schedule and its runtime entry are gone.
    let poll_only = format!("{TASK}{POLL_TRIGGER}");
    assert_eq!(
        server.upload(pack(tmp.path(), "1.3.0", &poll_only)).await,
        None
    );
    assert_eq!(server.schedules.now(), vec![poll.clone()]);
    assert_eq!(server.trigger_names(), vec!["t1631_poll".to_string()]);

    // The cron trigger again: its schedule is back.
    assert_eq!(server.upload(pack(tmp.path(), "1.4.0", &first)).await, None);
    assert_eq!(
        server.schedules.now(),
        vec!["cron t1631_py 0 * * * *".to_string(), poll],
        "the schedules of version 1.4.0"
    );
}

/// A version whose load fails after the import leaves no trigger in the
/// runtime, so the next version gets its schedules.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_version_that_fails_to_load_does_not_take_the_schedules_of_the_next() {
    let tmp = tempfile::TempDir::new().unwrap();
    let server = Server::start().await;
    let triggers = format!("{}{POLL_TRIGGER}", cron_trigger("0 * * * *"));

    // The condition of the subscription is not an expression, so the write of
    // the subscription fails the load.
    let broken = format!(
        "{TASK}{triggers}\ncloaca.workflow(triggers=[cloaca.reactor(\"pricing\", when=\"payload.price >\")])\n"
    );
    let reason = server.upload(pack(tmp.path(), "1.0.0", &broken)).await;
    assert!(
        reason
            .as_deref()
            .is_some_and(|r| r.contains("the reactor subscriptions")),
        "the load of version 1.0.0 fails: {reason:?}"
    );
    assert_eq!(server.schedules.now(), Vec::<String>::new());
    assert_eq!(server.trigger_names(), Vec::<String>::new());
    // CLOACINA-T-1664: a first version has no version to go back to. It
    // stays the active version of the registry, and no version is loaded.
    assert_eq!(server.loaded().await, Vec::<String>::new());
    // CLOACINA-T-1665: its row has the reason.
    let versions = server.versions().await;
    assert_eq!((versions[0].0.as_str(), versions[0].1), ("1.0.0", "active"));
    assert_eq!(
        versions[0]
            .2
            .as_deref()
            .map(|r| r.contains("the reactor subscriptions")),
        Some(true)
    );

    let good = format!("{TASK}{triggers}");
    assert_eq!(server.upload(pack(tmp.path(), "1.1.0", &good)).await, None);
    assert_eq!(
        server.schedules.now(),
        vec![
            "cron t1631_py 0 * * * *".to_string(),
            "poll t1631_py t1631_poll".to_string()
        ]
    );
}

/// The module text of a task `count` that writes `version` into the context.
fn count_task(version: &str) -> String {
    format!(
        "import cloaca\n\n@cloaca.task(id=\"count\", dependencies=[])\ndef count(context):\n    context.set(\"version\", \"{version}\")\n    return context\n"
    )
}

/// The module text of one more task, `id`.
fn more_task(id: &str) -> String {
    format!(
        "\n@cloaca.task(id=\"{id}\", dependencies=[])\ndef {id}(context):\n    return context\n"
    )
}

/// CLOACINA-T-1642, CLOACINA-T-1664: a failed load between two good
/// versions. The failed version leaves no task, workflow or trigger, so no
/// run starts on its code and the next good version does not take in its
/// tasks. The pass that fails the load goes back to the version before it:
/// its code, its workflow, its triggers and its schedules are in service
/// again, and the registry has it active.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_failed_load_between_two_good_versions_goes_back_to_the_earlier_one() {
    let tmp = tempfile::TempDir::new().unwrap();
    let server = Server::start().await;
    let triggers = format!("{}{POLL_TRIGGER}", cron_trigger("0 * * * *"));
    let schedules = vec![
        "cron t1631_py 0 * * * *".to_string(),
        "poll t1631_py t1631_poll".to_string(),
    ];
    let good = |version: &str| format!("{}{triggers}", count_task(version));

    assert_eq!(
        server
            .upload(pack(tmp.path(), "1.0.0", &good("1.0.0")))
            .await,
        None
    );
    assert_eq!(server.loaded().await, vec!["t1631-py 1.0.0".to_string()]);
    assert_eq!(server.count_version().await, Some("1.0.0".into()));

    // The load fails after the import: the write of the subscription fails.
    // The registry retired 1.0.0 when 1.1.0 was built, so the pass unloaded
    // 1.0.0 first. Nothing of 1.1.0 stays, and 1.0.0 is in service again.
    let after_import = format!(
        "{}{triggers}{}\ncloaca.workflow(triggers=[cloaca.reactor(\"pricing\", when=\"payload.price >\")])\n",
        count_task("1.1.0"),
        more_task("extra")
    );
    let reason = server
        .upload(pack(tmp.path(), "1.1.0", &after_import))
        .await;
    assert!(
        reason
            .as_deref()
            .is_some_and(|r| r.contains("the reactor subscriptions")),
        "the load of version 1.1.0 fails: {reason:?}"
    );
    server
        .assert_in_service("1.0.0", &schedules, "after the failed load of 1.1.0")
        .await;
    let versions = server.versions().await;
    assert_eq!(
        versions
            .iter()
            .map(|(v, state, _)| (v.as_str(), *state))
            .collect::<Vec<_>>(),
        vec![("1.0.0", "active"), ("1.1.0", "superseded")]
    );
    let reason = versions[1].2.clone().expect("the reason on 1.1.0");
    assert!(
        reason.starts_with("version 1.1.0 did not load: ")
            && reason.contains("the reactor subscriptions")
            && reason.ends_with("; the server went back to version 1.0.0"),
        "{reason}"
    );
    assert_eq!(versions[0].2, None);

    // The import raises after its decorators ran.
    let raises = format!(
        "{}{triggers}{}\nraise RuntimeError(\"no\")\n",
        count_task("1.2.0"),
        more_task("late")
    );
    let reason = server.upload(pack(tmp.path(), "1.2.0", &raises)).await;
    assert!(
        reason
            .as_deref()
            .is_some_and(|r| r.contains("RuntimeError: no")),
        "the import of version 1.2.0 fails: {reason:?}"
    );
    server
        .assert_in_service("1.0.0", &schedules, "after the failed import of 1.2.0")
        .await;
    assert_eq!(
        server
            .versions()
            .await
            .iter()
            .map(|(v, state, _)| (v.as_str(), *state))
            .collect::<Vec<_>>(),
        vec![
            ("1.0.0", "active"),
            ("1.1.0", "superseded"),
            ("1.2.0", "superseded")
        ]
    );

    // The next good version loads, with its own task only, and runs its code.
    assert_eq!(
        server
            .upload(pack(tmp.path(), "1.3.0", &good("1.3.0")))
            .await,
        None
    );
    assert_eq!(server.loaded().await, vec!["t1631-py 1.3.0".to_string()]);
    assert_eq!(
        server.workflow_tasks(WORKFLOW),
        Some(vec!["count".to_string()])
    );
    assert_eq!(server.task_ids(), vec!["count".to_string()]);
    assert_eq!(server.count_version().await, Some("1.3.0".into()));
    assert_eq!(server.schedules.now(), schedules);
}

/// CLOACINA-T-1665: the load of a first version that fails is not tried again
/// at the next pass. It is tried at once after an activation of the version,
/// and after the load of another package.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_failed_load_is_tried_again_by_its_rule() {
    let tmp = tempfile::TempDir::new().unwrap();
    let server = Server::start().await;
    let gate = tmp.path().join("gate");
    let module = format!(
        "import os\nif not os.path.exists({:?}):\n    raise RuntimeError('the gate is shut')\n{TASK}",
        gate.display().to_string()
    );
    let id = server.publish(pack(tmp.path(), "1.0.0", &module)).await;
    let pass = async || {
        let result = server.reconciler.reconcile().await.expect("reconcile");
        (result.packages_loaded, result.packages_failed.len())
    };
    let status =
        async || server.registry().load_states().await.expect("load states")[&id].status(true);
    assert_eq!(status().await, Some("waiting"));

    assert_eq!(pass().await, (vec![], 1));
    assert_eq!(status().await, Some("failed"));
    assert_eq!(pass().await, (vec![], 0), "the next try is not due");

    server
        .registry()
        .activate_package_version("t1631-py", "1.0.0")
        .await
        .expect("activate");
    assert_eq!(pass().await, (vec![], 1), "tried after the activation");
    assert_eq!(pass().await, (vec![], 0));

    // Another package loads: the failed one is due at the next pass.
    let other = pack_package(
        tmp.path(),
        "t1665-other",
        "1.0.0",
        "workflow_name = \"t1665_other\"",
        "t1665_other",
        TASK,
    );
    assert_eq!(server.upload(other).await, None);
    std::fs::write(&gate, "").unwrap();
    assert_eq!(pass().await, (vec![id], 0));
    assert_eq!(status().await, Some("loaded"));
}

/// CLOACINA-T-1665: a new version whose first load comes after a restart fails.
/// The server goes back to the version that was in service before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_failed_first_load_after_a_restart_goes_back_to_the_earlier_version() {
    let tmp = tempfile::TempDir::new().unwrap();
    let mut server = Server::start().await;
    assert_eq!(
        server
            .upload(pack(tmp.path(), "1.0.0", &count_task("1.0.0")))
            .await,
        None
    );
    server
        .publish(pack(tmp.path(), "1.1.0", "raise RuntimeError('no')\n"))
        .await;
    server.restart(Arc::new(Schedules::default()));

    let pass = server.reconciler.reconcile().await.expect("reconcile");
    assert_eq!(pass.packages_failed.len(), 1);
    assert_eq!(server.loaded().await, vec!["t1631-py 1.0.0".to_string()]);
    assert_eq!(server.count_version().await, Some("1.0.0".into()));
    let versions = server.versions().await;
    assert_eq!(
        versions
            .iter()
            .map(|(v, state, _)| (v.as_str(), *state))
            .collect::<Vec<_>>(),
        vec![("1.0.0", "active"), ("1.1.0", "superseded")]
    );
    assert!(
        versions[1]
            .2
            .as_deref()
            .is_some_and(|r| r.contains("RuntimeError: no"))
    );

    // A restart after a good load does not go back.
    server
        .upload(pack(tmp.path(), "1.2.0", &count_task("1.2.0")))
        .await;
    server.restart(Arc::new(Schedules::default()));
    server.reconciler.reconcile().await.expect("reconcile");
    assert_eq!(server.loaded().await, vec!["t1631-py 1.2.0".to_string()]);
}

/// CLOACINA-T-1642: a trigger that an import declared before it raised does
/// not become a trigger of the package that loads next.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_trigger_of_a_failed_import_does_not_go_to_the_next_package() {
    let tmp = tempfile::TempDir::new().unwrap();
    let server = Server::start().await;

    let raises = format!(
        "{TASK}{}\nraise RuntimeError(\"no\")\n",
        cron_trigger("0 * * * *")
    );
    let reason = server.upload(pack(tmp.path(), "1.0.0", &raises)).await;
    assert!(reason.is_some(), "the import of t1631-py fails");
    server.assert_empty("after the failed import").await;

    // Another package, with no trigger.
    let other = pack_package(
        tmp.path(),
        "t1642-other",
        "1.0.0",
        "workflow_name = \"t1642_other\"",
        "t1642_other",
        TASK,
    );
    assert_eq!(server.upload(other).await, None);
    assert_eq!(server.trigger_names(), Vec::<String>::new());
    assert_eq!(server.schedules.now(), Vec::<String>::new());
}

/// The module of a Python computation graph `t1642_graph` whose one node is
/// `node`, with the text `more` at its end.
fn graph_module(node: &str, more: &str) -> String {
    format!(
        r#"import cloaca

@cloaca.passthrough_accumulator
def ticks(event):
    return event

@cloaca.reactor(name="t1642_reactor", accumulators=["ticks"], mode="when_any")
class TickReactor:
    pass

with cloaca.ComputationGraphBuilder("t1642_graph", reactor=TickReactor, graph={{
    "{node}": {{"inputs": ["ticks"]}},
}}) as builder:

    @cloaca.node
    def {node}(ticks):
        return {{"seen": True}}
{more}"#
    )
}

/// A cron trigger and a poll trigger of a graph module. They fire the
/// workflow of another package.
const GRAPH_TRIGGERS: &str = r#"
@cloaca.trigger(on="t1642_other", cron="0 * * * *")
def graph_cron():
    pass

@cloaca.trigger(on="t1642_other", poll_interval="30s")
def graph_poll():
    return cloaca.TriggerResult.skip()
"#;

/// Packs a version of the graph package `t1642-graph`.
fn pack_graph(tmp: &Path, version: &str, module: &str) -> Vec<u8> {
    pack_package(
        tmp,
        "t1642-graph",
        version,
        "graph_name = \"t1642_graph\"",
        "t1642_graph",
        module,
    )
}

/// The nodes and edges of the graph `t1642_graph` that the last import
/// registered, as JSON.
fn graph_topology() -> String {
    let _package = cloacina_python::registration_scope::ScopedRegistration::for_package(
        Some("public"),
        Some("t1642_graph"),
    );
    cloacina_python::computation_graph::build_python_graph_declaration("t1642_graph", None, &[])
        .and_then(|graph| graph.topology)
        .expect("the graph")
}

/// CLOACINA-T-1645: the triggers of a computation graph module get their
/// schedules at the load. A new version replaces them, and the unload takes
/// them away. They do not go to the package that loads next.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn the_triggers_of_a_graph_module_follow_its_package() {
    let tmp = tempfile::TempDir::new().unwrap();
    let server = Server::start().await;

    let module = graph_module("entry", GRAPH_TRIGGERS);
    let first = pack_graph(tmp.path(), "1.0.0", &module);
    assert_eq!(server.upload(first).await, None);
    assert_eq!(server.loaded().await, vec!["t1642-graph 1.0.0".to_string()]);
    assert_eq!(server.trigger_names(), vec!["graph_cron", "graph_poll"]);
    let schedules = vec![
        "cron t1642_other 0 * * * *".to_string(),
        "poll t1642_other graph_poll".to_string(),
    ];
    assert_eq!(server.schedules.now(), schedules);

    // The workflow that the triggers name, in another package.
    let other = pack_package(
        tmp.path(),
        "t1642-other",
        "1.0.0",
        "workflow_name = \"t1642_other\"",
        "t1642_other",
        TASK,
    );
    assert_eq!(server.upload(other).await, None);
    assert_eq!(server.trigger_names(), vec!["graph_cron", "graph_poll"]);
    assert_eq!(server.schedules.now(), schedules);

    // The same triggers in a new version, with another node in the graph.
    let module = graph_module("second", GRAPH_TRIGGERS);
    let second = pack_graph(tmp.path(), "1.1.0", &module);
    assert_eq!(server.upload(second).await, None);
    assert_eq!(server.trigger_names(), vec!["graph_cron", "graph_poll"]);
    assert_eq!(server.schedules.now(), schedules);
    let topology = graph_topology();
    assert!(topology.contains("second"), "version 1.1.0: {topology}");
    assert!(!topology.contains("entry"), "version 1.1.0: {topology}");

    // A version with no trigger: the unload of the version before it took
    // the triggers and the schedules away.
    let third = pack_graph(tmp.path(), "1.2.0", &graph_module("entry", ""));
    assert_eq!(server.upload(third).await, None);
    assert_eq!(server.trigger_names(), Vec::<String>::new());
    assert_eq!(server.schedules.now(), Vec::<String>::new());
}

/// CLOACINA-T-1645: a graph package whose load fails after the import leaves
/// no trigger and no schedule. The manifest names a graph that the module
/// does not declare.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_failed_graph_load_leaves_no_trigger() {
    let tmp = tempfile::TempDir::new().unwrap();
    let server = Server::start().await;

    // An import that raises after the triggers.
    let raises = graph_module(
        "entry",
        &format!("{GRAPH_TRIGGERS}\nraise RuntimeError(\"no\")\n"),
    );
    let reason = server
        .upload(pack_graph(tmp.path(), "1.0.0", &raises))
        .await;
    assert!(reason.is_some(), "the import fails");
    server.assert_empty("after the import that raises").await;

    // A trigger-less graph: the import passes, and the load refuses it.
    let module = format!(
        r#"import cloaca

with cloaca.ComputationGraphBuilder("t1642_graph", graph={{"entry": {{}}}}) as builder:

    @cloaca.node
    def entry(context):
        return {{"seen": True}}
{GRAPH_TRIGGERS}"#
    );
    let reason = server
        .upload(pack_graph(tmp.path(), "1.1.0", &module))
        .await;
    assert!(reason.is_some(), "the load refuses a graph with no reactor");
    server.assert_empty("after the refused load").await;

    // The module declares no graph of the manifest's name. The graph that an
    // earlier version declared does not take its place.
    let good = graph_module("entry", "");
    assert_eq!(
        server.upload(pack_graph(tmp.path(), "1.2.0", &good)).await,
        None
    );
    let renamed = good.replace(
        "ComputationGraphBuilder(\"t1642_graph\"",
        "ComputationGraphBuilder(\"other\"",
    );
    let reason = server
        .upload(pack_graph(tmp.path(), "1.3.0", &renamed))
        .await
        .expect("the load fails");
    assert!(
        reason.contains("'t1642_graph' was not registered"),
        "{reason}"
    );
    assert_eq!(server.loaded().await, vec!["t1642-graph 1.2.0".to_string()]);
}

/// CLOACINA-T-1645: `cloaca.workflow(triggers=[...])` subscribes the workflow
/// of a package. A graph module has none, so its load fails, and the message
/// names the reactor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_graph_module_cannot_subscribe_a_workflow() {
    let tmp = tempfile::TempDir::new().unwrap();
    let server = Server::start().await;

    let module = graph_module(
        "entry",
        "\ncloaca.workflow(triggers=[cloaca.reactor(\"pricing\")])\n",
    );
    let reason = server
        .upload(pack_graph(tmp.path(), "1.0.0", &module))
        .await
        .expect("the load fails");
    assert!(reason.contains("reactor 'pricing'"), "{reason}");
    assert!(reason.contains("workflow_name"), "{reason}");
    server.assert_empty("after the refused load").await;
}

/// A cron trigger with the catch-up policy `skip`, each 3 s from second 0.
const SKIP_CRON: &str = "*/3 * * * * *";
/// A cron trigger with the catch-up policy `run_all`, each 3 s from second 1.
const RUN_ALL_CRON: &str = "1-59/3 * * * * *";

/// The module text of the triggers of the tests that run a schedule.
fn window_triggers() -> String {
    format!(
        r#"
@cloaca.trigger(on="t1631_py", cron="{SKIP_CRON}")
def t1697_skip():
    pass

@cloaca.trigger(on="t1631_py", cron="{RUN_ALL_CRON}", catchup="run_all")
def t1697_run_all():
    pass
"#
    )
}

/// One run that a cron schedule started.
struct CronRun {
    /// The time of its fire.
    fire: chrono::DateTime<chrono::Utc>,
    /// The time of its start.
    started: chrono::DateTime<chrono::Utc>,
}

/// A server whose schedules are rows of the database of a runner. When its
/// scheduler runs, each fire starts a run.
struct RunningServer {
    server: Server,
    runner: cloacina::runner::DefaultRunner,
    _db_dir: tempfile::TempDir,
}

impl RunningServer {
    async fn start(scheduler: bool) -> Self {
        let db_dir = tempfile::TempDir::new().expect("tempdir");
        let url = format!("sqlite://{}", db_dir.path().join("window.db").display());
        let config = cloacina::runner::DefaultRunnerConfig::builder()
            .enable_registry_reconciler(false)
            .enable_cron_scheduling(scheduler)
            .enable_trigger_scheduling(scheduler)
            .build()
            .expect("config");
        let mut server = Server::start().await;
        let runner = cloacina::runner::DefaultRunner::builder()
            .database_url(&url)
            .with_config(config)
            .runtime_arc(server.runtime.clone())
            .build()
            .await
            .expect("runner");
        server.use_runner(&runner);
        Self {
            server,
            runner,
            _db_dir: db_dir,
        }
    }

    fn dal(&self) -> cloacina::dal::DAL {
        cloacina::dal::DAL::new(self.server.db.clone())
    }

    /// The schedule rows, by the name of their trigger.
    async fn rows(&self) -> BTreeMap<String, Schedule> {
        let rows = self
            .dal()
            .schedule()
            .list(None, false, 100, 0)
            .await
            .expect("list the schedules");
        let count = rows.len();
        let rows: BTreeMap<String, Schedule> = rows
            .into_iter()
            .map(|row| (row.trigger_name.clone().unwrap_or_default(), row))
            .collect();
        assert_eq!(rows.len(), count, "each schedule has a name of its own");
        rows
    }

    /// What each schedule row fires, by the name of its trigger.
    async fn fires(&self) -> Vec<(String, String)> {
        self.rows()
            .await
            .into_iter()
            .map(|(name, row)| (name, row.cron_expression.unwrap_or("poll".to_string())))
            .collect()
    }

    /// The runs of the schedule with this cron expression, by fire time.
    async fn runs(&self, expression: &str) -> Vec<CronRun> {
        let dal = self.dal();
        let mut runs = Vec::new();
        for run in dal
            .workflow_execution()
            .list_recent(1000)
            .await
            .expect("list the runs")
        {
            let context = dal
                .context()
                .read::<serde_json::Value>(run.context_id.expect("the context of a cron run"))
                .await
                .expect("read the context");
            if context.get("schedule_expression") == Some(&expression.into()) {
                let fire = context
                    .get("scheduled_time")
                    .and_then(|time| time.as_str())
                    .expect("the fire time of a cron run");
                runs.push(CronRun {
                    fire: fire.parse().expect("a time"),
                    started: run.created_at.0,
                });
            }
        }
        runs.sort_by_key(|run| run.fire);
        runs
    }

    /// Waits until both schedules have a run for a fire after `time`.
    async fn wait_for_fires_after(&self, time: chrono::DateTime<chrono::Utc>) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        for expression in [SKIP_CRON, RUN_ALL_CRON] {
            while !self.runs(expression).await.iter().any(|r| r.fire > time) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "no run of '{expression}' for a fire after {time}"
                );
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        }
    }

    /// Asserts that no fire was lost or ran twice while no version was
    /// loaded. `loaded` is the time just after the load, which took 8 s or more.
    async fn assert_kept_fires(&self, loaded: chrono::DateTime<chrono::Utc>) {
        // A time when no version was loaded, some seconds after the unload.
        let waiting = loaded - chrono::Duration::seconds(2);
        let skip = self.runs(SKIP_CRON).await;
        assert!(
            skip.windows(2).all(|pair| pair[0].fire < pair[1].fire),
            "a fire of the skip schedule ran twice"
        );
        assert_eq!(
            skip.iter()
                .filter(|run| run.fire < waiting && run.started >= waiting)
                .count(),
            1,
            "skip: one run for the fires while no version was loaded"
        );

        // The schedule takes each fire, in order: 3 s from one to the next.
        let run_all: Vec<_> = self.runs(RUN_ALL_CRON).await;
        for pair in run_all.windows(2) {
            assert_eq!(
                pair[1].fire - pair[0].fire,
                chrono::Duration::seconds(3),
                "run_all: the fire after {}",
                pair[0].fire
            );
        }
    }
}

/// CLOACINA-T-1697: a cron fire between the unload of the old version and the
/// load of the new one runs after the load, by the catch-up policy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_cron_fire_while_a_new_python_version_loads_runs_after_the_load() {
    let tmp = tempfile::TempDir::new().unwrap();
    let running = RunningServer::start(true).await;
    let module = format!("{TASK}{}", window_triggers());
    let start = chrono::Utc::now();
    let first = pack(tmp.path(), "1.0.0", &module);
    assert_eq!(running.server.upload(first).await, None);
    running.wait_for_fires_after(start).await;

    let slow = format!("import time\ntime.sleep(8)\n{module}");
    let second = pack(tmp.path(), "1.1.0", &slow);
    assert_eq!(running.server.upload(second).await, None);
    let loaded = chrono::Utc::now();
    running.wait_for_fires_after(loaded).await;

    running.assert_kept_fires(loaded).await;
    running.runner.shutdown().await.expect("shutdown");
}

/// CLOACINA-T-1697: the same when the new version fails to load and the
/// server goes back to the old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_cron_fire_while_a_python_version_fails_to_load_runs_after_the_return() {
    let tmp = tempfile::TempDir::new().unwrap();
    let running = RunningServer::start(true).await;
    let module = format!("{TASK}{}", window_triggers());
    let start = chrono::Utc::now();
    let first = pack(tmp.path(), "1.0.0", &module);
    assert_eq!(running.server.upload(first).await, None);
    running.wait_for_fires_after(start).await;

    let raises = format!("import time\ntime.sleep(8)\n{module}\nraise RuntimeError(\"no\")\n");
    let second = pack(tmp.path(), "1.1.0", &raises);
    assert!(running.server.upload(second).await.is_some());
    let loaded = chrono::Utc::now();
    assert_eq!(
        running.server.loaded().await,
        vec!["t1631-py 1.0.0".to_string()]
    );
    running.wait_for_fires_after(loaded).await;

    running.assert_kept_fires(loaded).await;
    running.runner.shutdown().await.expect("shutdown");
}

/// The module text of a cron trigger `name`, with more options of the
/// decorator.
fn named_cron(name: &str, expression: &str, options: &str) -> String {
    format!(
        "\n@cloaca.trigger(on=\"t1631_py\", cron=\"{expression}\"{options})\ndef {name}():\n    pass\n"
    )
}

/// The module text of a poll trigger `name`.
fn named_poll(name: &str) -> String {
    format!(
        "\n@cloaca.trigger(name=\"{name}\", on=\"t1631_py\", poll_interval=\"30s\")\ndef {name}():\n    return cloaca.TriggerResult.skip()\n"
    )
}

/// CLOACINA-T-1697, CLOACINA-T-1640: a trigger that both versions declare
/// keeps its schedule row, with its times, its pause, its cursor and the
/// link to its runs. The options are those of the new version.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_new_python_version_takes_the_schedule_rows_of_the_old_one() {
    let tmp = tempfile::TempDir::new().unwrap();
    let running = RunningServer::start(false).await;
    let first = format!(
        "{TASK}{}{}",
        named_cron(
            "hourly",
            "0 * * * *",
            ", catchup=\"run_all\", max_active_runs=2"
        ),
        named_poll("watch")
    );
    assert_eq!(
        running
            .server
            .upload(pack(tmp.path(), "1.0.0", &first))
            .await,
        None
    );

    let before = running.rows().await;
    let (hourly, watch) = (before["hourly"].id, before["watch"].id);
    assert_eq!(before["hourly"].catchup_policy.as_deref(), Some("run_all"));
    assert_eq!(before["hourly"].max_active_runs, Some(2));
    let dal = running.dal();
    let due = chrono::Utc::now() - chrono::Duration::minutes(5);
    let last_run = due - chrono::Duration::hours(1);
    dal.schedule()
        .update_schedule_times(hourly, last_run, due)
        .await
        .expect("the times");
    dal.schedule().pause(watch).await.expect("pause");
    dal.schedule()
        .set_trigger_cursor(watch, Some("7".to_string()))
        .await
        .expect("the cursor");
    dal.schedule_execution()
        .create(NewScheduleExecution {
            schedule_id: hourly,
            workflow_execution_id: None,
            scheduled_time: Some(last_run.into()),
            claimed_at: None,
            context_hash: None,
        })
        .await
        .expect("a fire of the old version");

    let second = format!(
        "{TASK}{}{}",
        named_cron("hourly", "0 * * * *", ""),
        named_poll("watch")
    );
    assert_eq!(
        running
            .server
            .upload(pack(tmp.path(), "1.1.0", &second))
            .await,
        None
    );

    let after = running.rows().await;
    assert_eq!(after.len(), 2);
    let row = &after["hourly"];
    assert_eq!(row.id, hourly);
    assert_eq!(
        row.last_run_at.map(|t| t.0.timestamp()),
        Some(last_run.timestamp())
    );
    assert_eq!(
        row.next_run_at.map(|t| t.0.timestamp()),
        Some(due.timestamp()),
        "the fire that was due stays due"
    );
    assert_eq!(row.catchup_policy.as_deref(), Some("skip"));
    assert_eq!(row.max_active_runs, None);
    let fires = dal
        .schedule_execution()
        .list_by_schedule(hourly, 10, 0)
        .await
        .expect("the fires of the schedule");
    assert_eq!(fires.len(), 1, "the fire of the old version has its origin");
    let row = &after["watch"];
    assert_eq!(row.id, watch);
    assert!(row.paused.0, "the pause holds");
    assert_eq!(row.trigger_cursor.as_deref(), Some("7"));
}

/// CLOACINA-T-1665: a new version loads for the first time after a restart. The
/// schedule row of a trigger that only the old version declares goes, and the
/// row of a trigger that both declare stays. The names come from the metadata
/// document of the old version. A row that no package declares stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_removed_trigger_loses_its_schedule_row_after_a_restart() {
    let tmp = tempfile::TempDir::new().unwrap();
    let mut running = RunningServer::start(false).await;
    let first = format!(
        "{TASK}{}{}{}",
        named_cron("hourly", "0 * * * *", ""),
        named_cron("daily", "0 1 * * *", ""),
        named_poll("watch")
    );
    let old = running
        .server
        .publish(pack(tmp.path(), "1.0.0", &first))
        .await;
    running
        .server
        .reconciler
        .reconcile()
        .await
        .expect("reconcile");
    let trigger = |name: &str| {
        serde_json::json!({
            "name": name, "workflow_name": WORKFLOW, "package_name": "t1631-py",
            "poll_interval": "60s", "cron_expression": null, "allow_concurrent": false,
        })
    };
    let document = serde_json::from_value(serde_json::json!({
        "format_version": cloacina::registry::PACKAGE_DESCRIPTION_VERSION,
        "language": "python",
        "described_by": "test",
        "package_name": "t1631-py",
        "workflow_name": WORKFLOW,
        "tasks": [],
        "triggers": [trigger("hourly"), trigger("daily"), trigger("watch")],
    }))
    .expect("a metadata document");
    running
        .server
        .registry()
        .store_package_description(old, &document)
        .await
        .expect("store the document");
    running
        .runner
        .cron_registrar()
        .register_cron_workflow(WORKFLOW, "0 5 * * *", "UTC")
        .await
        .expect("a schedule of a person");
    let hourly = running.rows().await["hourly"].id;

    let second = format!("{TASK}{}", named_cron("hourly", "0 * * * *", ""));
    running
        .server
        .publish(pack(tmp.path(), "1.1.0", &second))
        .await;
    running.server.restart(running.runner.cron_registrar());
    let pass = running
        .server
        .reconciler
        .reconcile()
        .await
        .expect("reconcile");
    assert_eq!(pass.packages_failed.len(), 0, "{:?}", pass.packages_failed);

    let rows = running.rows().await;
    assert_eq!(rows.keys().collect::<Vec<_>>(), ["", "hourly"]);
    assert_eq!(rows["hourly"].id, hourly);
}

/// CLOACINA-T-1697: the schedule rows are those of the triggers that the new
/// version declares, each with the name of its trigger, also when a name goes
/// from one row to another. A failed load changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn the_schedule_rows_are_those_of_the_new_python_version() {
    let tmp = tempfile::TempDir::new().unwrap();
    let running = RunningServer::start(false).await;
    let expected = |rows: &[(&str, &str)]| -> Vec<(String, String)> {
        rows.iter()
            .map(|(name, fires)| (name.to_string(), fires.to_string()))
            .collect()
    };
    let upload = async |version: &str, triggers: String| {
        running
            .server
            .upload(pack(tmp.path(), version, &format!("{TASK}{triggers}")))
            .await
    };

    let one = named_cron("a", "0 * * * *", "") + &named_poll("p");
    assert_eq!(upload("1.0.0", one).await, None);
    let first = running.rows().await;

    // A new expression with the old name, and the old expression with a new
    // name.
    let two =
        named_cron("a", "30 * * * *", "") + &named_cron("b", "0 * * * *", "") + &named_poll("p");
    assert_eq!(upload("1.1.0", two).await, None);
    assert_eq!(
        running.fires().await,
        expected(&[("a", "30 * * * *"), ("b", "0 * * * *"), ("p", "poll")])
    );
    assert_eq!(running.rows().await["b"].id, first["a"].id);

    // Two triggers change their expressions with each other.
    let three =
        named_cron("a", "0 * * * *", "") + &named_cron("b", "30 * * * *", "") + &named_poll("p");
    assert_eq!(upload("1.2.0", three).await, None);
    assert_eq!(
        running.fires().await,
        expected(&[("a", "0 * * * *"), ("b", "30 * * * *"), ("p", "poll")])
    );

    // A cron trigger becomes a poll trigger, and the other way.
    let four = named_poll("a") + &named_cron("p", "15 * * * *", "");
    assert_eq!(upload("1.3.0", four).await, None);
    let good = expected(&[("a", "poll"), ("p", "15 * * * *")]);
    assert_eq!(running.fires().await, good);
    let ids = |rows: BTreeMap<String, Schedule>| -> Vec<_> {
        rows.into_values().map(|row| row.id).collect()
    };
    let good_ids = ids(running.rows().await);

    // A load that fails after it registered other schedules.
    let fails = named_poll("a")
        + &named_cron("p", "45 * * * *", "")
        + &named_cron("q", "15 * * * *", ", catchup=\"run_all\"")
        + "\ncloaca.workflow(triggers=[cloaca.reactor(\"pricing\", when=\"payload.price >\")])\n";
    assert!(upload("1.4.0", fails).await.is_some());
    assert_eq!(
        running.server.loaded().await,
        vec!["t1631-py 1.3.0".to_string()]
    );
    assert_eq!(running.fires().await, good);
    let rows = running.rows().await;
    assert_eq!(rows["p"].catchup_policy.as_deref(), Some("skip"));
    assert_eq!(ids(rows), good_ids);

    // No trigger: no schedule.
    assert_eq!(upload("1.5.0", String::new()).await, None);
    assert_eq!(running.fires().await, expected(&[]));
}

/// CLOACINA-T-1697: in one pass, a trigger goes from a package to another
/// one. The other package has the schedule after the pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_trigger_that_moves_to_another_package_keeps_its_schedule() {
    let tmp = tempfile::TempDir::new().unwrap();
    let running = RunningServer::start(false).await;
    let server = &running.server;
    let with_trigger = format!("{TASK}{}", named_poll("watch"));
    assert_eq!(
        server
            .upload(pack(tmp.path(), "1.0.0", &with_trigger))
            .await,
        None
    );
    let before = running.rows().await["watch"].id;

    // The other package loads first: it is the older upload.
    let other = pack_package(
        tmp.path(),
        "t1697-other",
        "1.0.0",
        "workflow_name = \"t1697_other\"",
        "t1697_other",
        &with_trigger,
    );
    server.publish(other).await;
    assert_eq!(server.upload(pack(tmp.path(), "1.1.0", TASK)).await, None);

    let rows = running.rows().await;
    assert_eq!(rows.keys().collect::<Vec<_>>(), vec!["watch"]);
    assert_eq!(rows["watch"].id, before);
}

/// The workflow of the package `t1755-gate`.
const GATE_WORKFLOW: &str = "t1755_gate";

/// A registrar that stops the load of the first package with a cron trigger
/// for `workflow`, until the test opens it. The versions that load after it in
/// the pass wait.
struct Gate {
    inner: Arc<dyn CronWorkflowRegistrar>,
    workflow: &'static str,
    shut: std::sync::atomic::AtomicBool,
    reached: tokio::sync::Notify,
    open: tokio::sync::Notify,
}

impl Gate {
    fn new(inner: Arc<dyn CronWorkflowRegistrar>, workflow: &'static str) -> Arc<Self> {
        Arc::new(Self {
            inner,
            workflow,
            shut: true.into(),
            reached: tokio::sync::Notify::new(),
            open: tokio::sync::Notify::new(),
        })
    }

    /// Runs `during` while the load waits.
    async fn while_shut(&self, during: impl Future<Output = ()>) {
        self.reached.notified().await;
        during.await;
        self.open.notify_one();
    }

    /// The package that a gate on [`GATE_WORKFLOW`] stops.
    fn package(tmp: &Path) -> Vec<u8> {
        let module = format!(
            "{TASK}\n@cloaca.trigger(name=\"gate\", on=\"{GATE_WORKFLOW}\", cron=\"0 2 * * *\")\ndef gate():\n    pass\n"
        );
        pack_package(
            tmp,
            "t1755-gate",
            "1.0.0",
            &format!("workflow_name = \"{GATE_WORKFLOW}\""),
            GATE_WORKFLOW,
            &module,
        )
    }
}

#[async_trait::async_trait]
impl CronWorkflowRegistrar for Gate {
    async fn register_cron_workflow(
        &self,
        workflow_name: &str,
        cron_expression: &str,
        timezone: &str,
    ) -> Result<String, String> {
        if workflow_name == self.workflow
            && self.shut.swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self.reached.notify_one();
            self.open.notified().await;
        }
        self.inner
            .register_cron_workflow(workflow_name, cron_expression, timezone)
            .await
    }

    async fn name_cron_schedule(&self, id: &str, trigger_name: &str) -> Result<(), String> {
        self.inner.name_cron_schedule(id, trigger_name).await
    }

    async fn unregister_cron_workflow(&self, id: &str) -> Result<(), String> {
        self.inner.unregister_cron_workflow(id).await
    }

    async fn unregister_replaced_schedule(
        &self,
        id: &str,
        package_name: &str,
        loaded: &[uuid::Uuid],
    ) -> Result<bool, String> {
        self.inner
            .unregister_replaced_schedule(id, package_name, loaded)
            .await
    }

    async fn register_poll_trigger(
        &self,
        trigger_name: &str,
        workflow_name: &str,
        poll_interval_ms: i32,
        allow_concurrent: bool,
    ) -> Result<String, String> {
        self.inner
            .register_poll_trigger(
                trigger_name,
                workflow_name,
                poll_interval_ms,
                allow_concurrent,
            )
            .await
    }
}

/// The id and the cursor of each schedule row of the package `t1631-py`, by
/// the name of its trigger.
async fn rows_in_use(running: &RunningServer) -> Vec<(String, String, Option<String>)> {
    running
        .rows()
        .await
        .into_iter()
        .filter(|(name, _)| name != "gate")
        .map(|(name, row)| (name, row.id.to_string(), row.trigger_cursor))
        .collect()
}

/// A runner database with the version 1.0.0 of `t1631-py`, which has a cron
/// trigger and a poll trigger with a cursor. Returns the module of the version.
async fn server_with_cursor(tmp: &Path) -> (RunningServer, String) {
    let running = RunningServer::start(false).await;
    let module = format!(
        "{TASK}{}{}",
        named_cron("hourly", "0 * * * *", ""),
        named_poll("watch")
    );
    assert_eq!(
        running.server.upload(pack(tmp, "1.0.0", &module)).await,
        None
    );
    let watch = running.rows().await["watch"].id;
    running
        .dal()
        .schedule()
        .set_trigger_cursor(watch, Some("7".to_string()))
        .await
        .expect("the cursor");
    (running, module)
}

/// CLOACINA-T-1755: a newer version supersedes a version that a pass is about
/// to load. The pass loads no version of the package. Its schedules and its
/// cursor stay, and the newer version takes them. A trigger that the newer
/// version does not declare loses its schedule.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_version_superseded_before_its_load_leaves_the_schedules() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (mut running, module) = server_with_cursor(tmp.path()).await;
    let before = rows_in_use(&running).await;
    assert_eq!(before.len(), 2);

    let gate = Gate::new(running.runner.cron_registrar(), GATE_WORKFLOW);
    running.server.restart(gate.clone());
    running.server.reconciler.reconcile().await.expect("load");
    let server = &running.server;
    server.publish(Gate::package(tmp.path())).await;
    server.publish(pack(tmp.path(), "1.1.0", &module)).await;
    let (pass, ()) = tokio::join!(
        server.reconciler.reconcile(),
        gate.while_shut(async {
            server.publish(pack(tmp.path(), "1.2.0", &module)).await;
        })
    );
    assert_eq!(pass.expect("reconcile").packages_failed.len(), 1);
    assert_eq!(server.loaded().await, vec!["t1755-gate 1.0.0".to_string()]);
    assert_eq!(rows_in_use(&running).await, before, "after the pass");

    server.reconciler.reconcile().await.expect("reconcile");
    assert_eq!(server.loaded().await.len(), 2);
    assert_eq!(rows_in_use(&running).await, before, "after the next pass");

    let one = format!("{TASK}{}", named_poll("watch"));
    assert_eq!(server.upload(pack(tmp.path(), "1.3.0", &one)).await, None);
    assert_eq!(rows_in_use(&running).await, before[1..], "one removed");
}

/// CLOACINA-T-1755: two servers on one database load a version that fails. One
/// goes back to the version before it. The other one finds that the registry
/// went back already, and must not delete the schedules of that version.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_failed_version_on_two_servers_leaves_the_schedules() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (running, _) = server_with_cursor(tmp.path()).await;
    let first = &running.server;
    let gate = Gate::new(running.runner.cron_registrar(), GATE_WORKFLOW);
    let runtime = Arc::new(cloacina::Runtime::empty());
    let (second, _stop) = reconciler(&first.db, runtime, gate.clone());
    second.reconcile().await.expect("load on the second server");
    let before = rows_in_use(&running).await;
    assert_eq!(before.len(), 2);

    first.publish(Gate::package(tmp.path())).await;
    first
        .publish(pack(tmp.path(), "1.1.0", "raise RuntimeError('no')\n"))
        .await;
    let (pass, ()) = tokio::join!(
        second.reconcile(),
        gate.while_shut(async {
            first.reconciler.reconcile().await.expect("reconcile");
            assert_eq!(first.versions().await[0].1, "active", "1.0.0 again");
        })
    );
    assert_eq!(pass.expect("reconcile").packages_failed.len(), 1);
    assert_eq!(rows_in_use(&running).await, before, "after the pass");

    second.reconcile().await.expect("reconcile");
    assert_eq!(second.get_status().await.packages_loaded, 2);
    assert_eq!(rows_in_use(&running).await, before, "after the next pass");
}

/// CLOACINA-T-1756: a load that a test stops at the end of the import, and at
/// the write of the schedule rows. No run starts while the version loads. No
/// run starts on a version whose load fails. After the load, a run has the
/// version as its pin, and runs its code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn no_run_starts_on_a_version_that_loads() {
    use cloacina::executor::WorkflowExecutor;

    const BUILDER: &str = "t1756_builder";
    let tmp = tempfile::TempDir::new().unwrap();
    let mut running = RunningServer::start(false).await;
    let gate = Gate::new(running.runner.cron_registrar(), WORKFLOW);
    (running.server.reconciler, running.server._stop) = reconciler(
        &running.server.db,
        running.server.runtime.clone(),
        gate.clone(),
    );
    let server = &running.server;
    let runner = &running.runner;
    let starts = async |when: &str| {
        for name in [WORKFLOW, BUILDER] {
            let run = runner.execute_async(name, cloacina::Context::new()).await;
            assert!(run.is_err(), "a run of {name} started {when}");
        }
    };
    let file = |name: &str| tmp.path().join(name);
    let module = |version: &str, end: &str| {
        let task = count_task(version);
        let body = task.lines().skip(2).map(|line| format!("    {line}\n"));
        format!(
            "{task}{}\nwith cloaca.WorkflowBuilder(\"{BUILDER}\"):\n{}\n\
             import os\nimport time\nopen({:?}, \"w\").close()\n\
             while not os.path.exists({:?}):\n    time.sleep(0.02)\n{end}\n",
            cron_trigger("0 * * * *"),
            body.collect::<String>(),
            file(&format!("reached-{version}")),
            file(&format!("open-{version}")),
        )
    };
    let imported = async |version: &str| {
        while !file(&format!("reached-{version}")).exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };

    server
        .publish(pack(
            tmp.path(),
            "1.0.0",
            &module("1.0.0", "raise RuntimeError(\"no\")"),
        ))
        .await;
    let (pass, ()) = tokio::join!(server.reconciler.reconcile(), async {
        imported("1.0.0").await;
        starts("at the end of the import of 1.0.0").await;
        std::fs::write(file("open-1.0.0"), "").unwrap();
    });
    assert_eq!(pass.expect("reconcile").packages_failed.len(), 1);
    starts("after the failed load of 1.0.0").await;
    server.assert_empty("after the failed load").await;

    server
        .publish(pack(tmp.path(), "1.1.0", &module("1.1.0", "")))
        .await;
    let (pass, (), ()) = tokio::join!(
        server.reconciler.reconcile(),
        async {
            imported("1.1.0").await;
            starts("at the end of the import of 1.1.0").await;
            std::fs::write(file("open-1.1.0"), "").unwrap();
        },
        gate.while_shut(async { starts("at the write of the schedules").await }),
    );
    assert_eq!(pass.expect("reconcile").packages_loaded.len(), 1);

    for name in [WORKFLOW, BUILDER] {
        let run = runner
            .execute(name, cloacina::Context::new())
            .await
            .expect("a run after the load");
        assert_eq!(
            run.final_context.get("version"),
            Some(&"1.1.0".into()),
            "{name}: {:?}",
            run.error_message
        );
        let pin = running
            .dal()
            .workflow_packages()
            .get_execution_pin(run.execution_id.into(), "t1631-py")
            .await
            .expect("read the pin")
            .map(|pin| pin.version);
        assert_eq!(pin.as_deref(), Some("1.1.0"), "{name}");
    }
    runner.shutdown().await.expect("shutdown");
}
