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
//! CLOACINA-T-1664: when the load of a new version fails, the same pass goes
//! back to the version before it.

#![cfg(feature = "sqlite")]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use cloacina::dal::unified::workflow_registry_storage::UnifiedRegistryStorage;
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

    async fn existing_schedule_ids(&self) -> Result<std::collections::HashSet<String>, String> {
        Ok(self.live.lock().unwrap().keys().cloned().collect())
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
        let url = format!(
            "file:t1631_py_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = cloacina::database::Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");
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
        let runtime = Arc::new(cloacina::Runtime::empty());
        let schedules = Arc::new(Schedules::default());
        let reconciler = RegistryReconciler::new(registry, config, stopped)
            .expect("reconciler")
            .with_runtime(runtime.clone())
            .with_cron_registrar(schedules.clone())
            .with_subscription_registrar(Arc::new(DalReactorSubscriptionRegistrar::new(
                db.clone(),
            )));
        Self {
            db,
            reconciler,
            runtime,
            schedules,
            _stop: stop,
        }
    }

    /// Uploads a version and runs one pass of the reconciler. Returns the
    /// reason when the load of the version failed.
    async fn upload(&self, archive: Vec<u8>) -> Option<String> {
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
                (v.version, state, v.build_error)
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
    assert_eq!(
        server.versions().await,
        vec![("1.0.0".to_string(), "active", None)]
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

/// The module of a Python computation graph with one `@cloaca.trigger`.
const GRAPH_WITH_TRIGGER: &str = r#"import cloaca

@cloaca.passthrough_accumulator
def ticks(event):
    return event

@cloaca.reactor(name="t1642_reactor", accumulators=["ticks"], mode="when_any")
class TickReactor:
    pass

with cloaca.ComputationGraphBuilder("t1642_graph", reactor=TickReactor, graph={
    "entry": {"inputs": ["ticks"]},
}) as builder:

    @cloaca.node
    def entry(ticks):
        return {"seen": True}

@cloaca.trigger(on="t1642_other", cron="0 * * * *")
def graph_cron():
    pass
"#;

/// CLOACINA-T-1642: `@cloaca.trigger` in the module of a computation graph
/// package registers nothing: the load of a graph takes no trigger from its
/// import. The trigger does not go to the package that loads next.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_trigger_in_a_graph_module_registers_nothing() {
    let tmp = tempfile::TempDir::new().unwrap();
    let server = Server::start().await;

    let graph = pack_package(
        tmp.path(),
        "t1642-graph",
        "1.0.0",
        "graph_name = \"t1642_graph\"",
        "t1642_graph",
        GRAPH_WITH_TRIGGER,
    );
    assert_eq!(server.upload(graph).await, None);
    assert_eq!(server.loaded().await, vec!["t1642-graph 1.0.0".to_string()]);
    assert_eq!(server.trigger_names(), Vec::<String>::new());
    assert_eq!(server.schedules.now(), Vec::<String>::new());

    // The workflow that the trigger names, in another package.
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
