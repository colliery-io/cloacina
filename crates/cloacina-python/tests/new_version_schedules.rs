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
    let source = tmp.join(format!("t1631-py-{version}"));
    let module_dir = source.join("workflow").join(WORKFLOW);
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::create_dir_all(source.join("vendor")).unwrap();
    std::fs::write(
        source.join("package.toml"),
        format!(
            r#"[package]
name = "t1631-py"
version = "{version}"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
workflow_name = "{WORKFLOW}"
language = "python"
description = "A workflow with a cron trigger and a poll trigger"
entry_module = "{WORKFLOW}.tasks"
"#
        ),
    )
    .unwrap();
    std::fs::write(module_dir.join("__init__.py"), "").unwrap();
    std::fs::write(module_dir.join("tasks.py"), module).unwrap();
    let archive = tmp.join(format!("t1631-py-{version}.cloacina"));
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
