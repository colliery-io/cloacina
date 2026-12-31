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

//! CLOACINA-T-1639: a run that is in flight when a new version of its Python
//! package loads ends on the version that it started with.
//!
//! A runner on SQLite loads the packages with its own reconciler and runs the
//! tasks in the process. The task `first` of each package waits for a file, so
//! a test holds the run open while a new version loads.

#![cfg(feature = "sqlite")]

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cloacina::Context;
use cloacina::dal::DAL;
use cloacina::dal::unified::workflow_registry_storage::UnifiedRegistryStorage;
use cloacina::executor::{WorkflowExecutor, WorkflowStatus};
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use serde_json::{Value, json};
use uuid::Uuid;

const LIMIT: Duration = Duration::from_secs(60);

/// A module whose tasks write `version`. `first` waits for the file `gate`.
/// `second` fails its first attempt, and invokes a graph on its retry.
fn module(version: &str) -> String {
    format!(
        r#"
import os
import time

import cloaca

VERSION = "{version}"

with cloaca.ComputationGraphBuilder(
    "stamp", graph={{"mark": {{}}}}
) as stamp:

    @cloaca.node
    def mark(context):
        return {{"version": VERSION}}


@cloaca.task(id="first", dependencies=[], retry_attempts=0)
def first(context):
    while not os.path.exists(context.get("gate")):
        time.sleep(0.02)
    context.set("first", VERSION)
    return context


@cloaca.task(
    id="second", dependencies=["first"], retry_attempts=2, retry_delay_ms=10, invokes=stamp
)
def second(context):
    attempt = context.get("gate") + ".second"
    if not os.path.exists(attempt):
        open(attempt, "w").close()
        raise RuntimeError("the first attempt fails")
    context.set("second", VERSION)
    return context
"#
    )
}

/// The runner of a test, and the name of its package. One interpreter runs
/// each test of this file, so each test has a package of its own.
struct Server {
    runner: DefaultRunner,
    name: &'static str,
    dir: tempfile::TempDir,
}

impl Server {
    async fn start(name: &'static str) -> Self {
        pyo3::Python::initialize();
        cloacina::python_runtime::register_python_runtime(Arc::new(
            cloacina_python::CloacinaPythonRuntime,
        ));
        let dir = tempfile::TempDir::new().unwrap();
        Self {
            runner: Self::runner(dir.path()).await,
            name,
            dir,
        }
    }

    async fn runner(dir: &Path) -> DefaultRunner {
        let config = DefaultRunnerConfig::builder()
            .enable_cron_scheduling(false)
            .enable_trigger_scheduling(false)
            .registry_reconcile_interval(Duration::from_millis(200))
            .registry_storage_backend("sqlite")
            .build()
            .expect("runner config");
        DefaultRunner::builder()
            .database_url(&format!("sqlite://{}", dir.join("runs.db").display()))
            .with_config(config)
            .build()
            .await
            .expect("runner")
    }

    async fn restart(&mut self) {
        self.runner.shutdown().await.expect("shutdown");
        self.runner = Self::runner(self.dir.path()).await;
    }

    /// Stores a version as built, as after an upload and its build. The
    /// workflow has the name of the package.
    async fn publish(&self, version: &str, module: &str) {
        self.publish_with(version, module, &[]).await;
    }

    /// [`Self::publish`], with more files: a path in the package and a text.
    async fn publish_with(&self, version: &str, module: &str, files: &[(&str, &str)]) {
        let name = self.name;
        let source = self.dir.path().join(format!("{name}-{version}"));
        let module_dir = source.join("workflow").join(name);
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
workflow_name = "{name}"
language = "python"
description = "A package of the run version tests"
entry_module = "{name}.tasks"
"#
            ),
        )
        .unwrap();
        std::fs::write(module_dir.join("__init__.py"), "").unwrap();
        std::fs::write(module_dir.join("tasks.py"), module).unwrap();
        for (path, text) in files {
            let path = source.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let archive = self.dir.path().join(format!("{name}-{version}.cloacina"));
        fidius_core::package::pack_package(&source, Some(&archive)).unwrap();

        let db = self.runner.database();
        let mut registry =
            WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db.clone())
                .expect("registry");
        let id = registry
            .register_workflow_package(std::fs::read(&archive).unwrap())
            .await
            .expect("register the package");
        registry.claim_next_build().await.expect("claim");
        registry
            .mark_build_success(id, Vec::new())
            .await
            .expect("record the build");
    }

    /// Waits until `version` is in service.
    async fn loaded(&self, version: &str) {
        let runtime = self.runner.runtime();
        wait_until(&format!("version {version} in service"), async || {
            runtime
                .get_workflow(self.name)
                .and_then(|w| w.topological_sort().ok())
                .and_then(|tasks| runtime.task_version(&tasks[0]))
                .is_some_and(|v| v.version == version)
        })
        .await;
    }

    /// Starts a run. Its task `first` waits until [`Self::open`].
    async fn run(&self) -> Uuid {
        let mut context = Context::new();
        let gate = self.dir.path().join(Uuid::new_v4().to_string());
        context
            .insert("gate", json!(gate.display().to_string()))
            .unwrap();
        let run = self
            .runner
            .execute_async(self.name, context)
            .await
            .expect("start a run")
            .execution_id;
        std::fs::write(
            self.dir.path().join(run.to_string()),
            gate.display().to_string(),
        )
        .unwrap();
        run
    }

    /// Starts a run and waits until its task `first` runs.
    async fn run_in_flight(&self) -> Uuid {
        let run = self.run().await;
        wait_until("running task", async || self.first(run).await.1).await;
        run
    }

    /// Lets the task `first` of the run end.
    fn open(&self, run: Uuid) {
        let gate = std::fs::read_to_string(self.dir.path().join(run.to_string())).unwrap();
        std::fs::write(gate, "").unwrap();
    }

    /// The status of the task `first` of the run, and whether it started.
    async fn first(&self, run: Uuid) -> (String, bool) {
        DAL::new(self.runner.database().clone())
            .task_execution()
            .get_all_tasks_for_workflow(run.into())
            .await
            .expect("the tasks of the run")
            .into_iter()
            .find(|t| t.task_name.ends_with("::first"))
            .map(|t| (t.status, t.started_at.is_some()))
            .expect("the task `first`")
    }

    /// Waits for the end of the run. Returns the keys `keys` of its context.
    async fn ends_with<const N: usize>(&self, run: Uuid, keys: [&str; N]) -> [Value; N] {
        wait_until("end of the run", async || {
            self.runner
                .get_execution_status(run)
                .await
                .expect("status")
                .is_terminal()
        })
        .await;
        let result = self.runner.get_execution_result(run).await.expect("result");
        assert_eq!(
            result.status,
            WorkflowStatus::Completed,
            "{:?}: {:?}",
            result.error_message,
            result.task_results
        );
        keys.map(|key| {
            result
                .final_context
                .get(key)
                .cloned()
                .unwrap_or(Value::Null)
        })
    }

    /// Waits until the reconciler keeps no earlier version.
    async fn keeps_no_earlier_version(&self) {
        wait_until("unload of the earlier versions", async || {
            self.runner.earlier_versions().is_empty()
        })
        .await;
    }
}

/// Polls `done` until it is true.
async fn wait_until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done().await {
        assert!(Instant::now() < deadline, "no {what} in {LIMIT:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

const WRITTEN: [&str; 3] = ["first", "second", "mark"];

fn each_of(version: &str) -> [Value; 3] {
    [
        json!(version),
        json!(version),
        json!({ "version": version }),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_in_flight_ends_on_its_version_when_a_new_one_loads() {
    let server = Server::start("t1639_flight").await;
    server.publish("0.1.0", &module("0.1.0")).await;
    server.loaded("0.1.0").await;
    let old = server.run_in_flight().await;

    server.publish("0.2.0", &module("0.2.0")).await;
    server.loaded("0.2.0").await;
    assert_eq!(server.runner.earlier_versions(), ["t1639_flight 0.1.0"]);
    // A new run uses the new version while the old run is open. On SQLite the
    // scheduler runs one task at a time, so the old run is paused for it.
    server
        .runner
        .pause_execution(old, None)
        .await
        .expect("pause");
    server.open(old);
    let new = server.run().await;
    server.open(new);
    assert_eq!(server.ends_with(new, WRITTEN).await, each_of("0.2.0"));

    // The second task fails one time: the retry too is on 0.1.0.
    server.runner.resume_execution(old).await.expect("resume");
    assert_eq!(server.ends_with(old, WRITTEN).await, each_of("0.1.0"));
    server.keeps_no_earlier_version().await;
    server.runner.shutdown().await.expect("shutdown");
}

/// CLOACINA-T-1724: a task imports its own package when it runs. The run in
/// flight gets the modules of its version, also in a retry, and also from a
/// version that loads again after a restart. A new run gets the new ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_import_in_a_task_of_a_run_in_flight_gets_its_version() {
    let mut server = Server::start("t1724_flight").await;
    let late = |version: &str| {
        module(version)
            .replace(
                "context.set(\"first\", VERSION)",
                "from t1724_flight import tasks\n    context.set(\"first\", tasks.VERSION)",
            )
            .replace(
                "context.set(\"second\", VERSION)",
                "from .tasks import VERSION as late\n    context.set(\"second\", late)",
            )
    };
    server.publish("0.1.0", &late("0.1.0")).await;
    server.loaded("0.1.0").await;
    let old = server.run_in_flight().await;
    let paused = server.run().await;
    server
        .runner
        .pause_execution(paused, None)
        .await
        .expect("pause");

    server.publish("0.2.0", &late("0.2.0")).await;
    server.loaded("0.2.0").await;
    server.open(old);
    assert_eq!(server.ends_with(old, WRITTEN).await, each_of("0.1.0"));
    let new = server.run().await;
    server.open(new);
    assert_eq!(server.ends_with(new, WRITTEN).await, each_of("0.2.0"));

    server.restart().await;
    server.loaded("0.2.0").await;
    server.open(paused);
    server
        .runner
        .resume_execution(paused)
        .await
        .expect("resume");
    assert_eq!(server.ends_with(paused, WRITTEN).await, each_of("0.1.0"));
    server.runner.shutdown().await.expect("shutdown");
}

/// CLOACINA-T-1740: the files of a version stay while its code can run. A
/// function is the first to import a module of the package, a module next to
/// the package folder and a vendored library, and it reads a data file. The
/// run in flight gets those of its version, also from a version that loads
/// again after a restart. The files of a version go when its last run ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_files_of_a_version_stay_while_a_run_needs_them() {
    let mut server = Server::start("t1740_files").await;
    let late = |version: &str| {
        module(version)
            .replace(
                "context.set(\"first\", VERSION)",
                "from t1740_files import more\n    \
                 import t1740_beside\n    \
                 import t1740_library.late\n    \
                 here = os.path.dirname(__file__)\n    \
                 with open(os.path.join(here, \"data.txt\")) as data:\n        \
                     read = data.read()\n    \
                 context.set(\"first\", [\n        \
                     more.VERSION, t1740_beside.VERSION, read, t1740_library.late.read()\n    \
                 ])\n    \
                 context.set(\"files\", here)",
            )
            .replace(
                "context.set(\"second\", VERSION)",
                "from . import again\n    context.set(\"second\", again.VERSION)",
            )
    };
    let publish = async |server: &Server, version: &str| {
        let text = format!("VERSION = '{version}'\n");
        server
            .publish_with(
                version,
                &late(version),
                &[
                    ("workflow/t1740_files/more.py", &text),
                    ("workflow/t1740_files/again.py", &text),
                    ("workflow/t1740_files/data.txt", version),
                    ("workflow/t1740_beside.py", &text),
                    ("vendor/t1740_library/__init__.py", ""),
                    (
                        "vendor/t1740_library/late.py",
                        "import os\n\ndef read():\n    \
                         here = os.path.dirname(__file__)\n    \
                         return open(os.path.join(here, 'data.txt')).read()\n",
                    ),
                    ("vendor/t1740_library/data.txt", "library"),
                ],
            )
            .await;
        server.loaded(version).await;
    };
    let ends = async |server: &Server, run, version: &str| -> std::path::PathBuf {
        let [first, second, files] = server.ends_with(run, ["first", "second", "files"]).await;
        assert_eq!(first, json!([version, version, version, "library"]));
        assert_eq!(second, json!(version));
        files.as_str().unwrap().into()
    };

    publish(&server, "0.1.0").await;
    let old = server.run_in_flight().await;
    let paused = server.run().await;
    server
        .runner
        .pause_execution(paused, None)
        .await
        .expect("pause");

    publish(&server, "0.2.0").await;
    server.open(old);
    let first_files = ends(&server, old, "0.1.0").await;
    let new = server.run().await;
    server.open(new);
    let second_files = ends(&server, new, "0.2.0").await;
    assert!(first_files.exists(), "the paused run needs its files");
    assert!(second_files.exists(), "the version is in service");

    // The runner stops: no code of the package can run.
    server.restart().await;
    server.loaded("0.2.0").await;
    wait_until("removal of the files at the stop", async || {
        !first_files.exists() && !second_files.exists()
    })
    .await;
    server.open(paused);
    server
        .runner
        .resume_execution(paused)
        .await
        .expect("resume");
    let first_files = ends(&server, paused, "0.1.0").await;
    server.keeps_no_earlier_version().await;
    wait_until("removal of the files of 0.1.0", async || {
        !first_files.exists()
    })
    .await;

    let new = server.run().await;
    server.open(new);
    let second_files = ends(&server, new, "0.2.0").await;
    publish(&server, "0.3.0").await;
    wait_until("removal of the files of 0.2.0", async || {
        !second_files.exists()
    })
    .await;
    server.runner.shutdown().await.expect("shutdown");
}

/// The new version has other tasks and other edges. The run in flight has the
/// tasks and the edges of its version, and a rule on a context value reads the
/// context of the dependencies in that version.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_in_flight_keeps_the_edges_of_its_version() {
    let server = Server::start("t1639_edges").await;
    let third = r#"

@cloaca.task(
    id="third",
    dependencies=["second"],
    trigger_rules=cloaca.context_value("second", "equals", "0.1.0"),
)
def third(context):
    context.set("third", VERSION)
    return context
"#;
    server
        .publish("0.1.0", &format!("{}{third}", module("0.1.0")))
        .await;
    server.loaded("0.1.0").await;
    let old = server.run_in_flight().await;

    // `first` has another name, `second` is gone, and `third` has no edge.
    let changed = module("0.2.0")
        .replace("id=\"first\"", "id=\"begin\"")
        .replace(
            "id=\"second\", dependencies=[\"first\"]",
            "id=\"end\", dependencies=[]",
        );
    let third = third.replace("dependencies=[\"second\"]", "dependencies=[]");
    server.publish("0.2.0", &format!("{changed}{third}")).await;
    server.loaded("0.2.0").await;

    server.open(old);
    assert_eq!(
        server.ends_with(old, ["first", "second", "third"]).await,
        [json!("0.1.0"), json!("0.1.0"), json!("0.1.0")]
    );
    server.runner.shutdown().await.expect("shutdown");
}

/// A paused run is open for a long time, and the server restarts with a newer
/// version in service. After the resume the run ends on its version. The
/// version in service keeps its modules.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paused_run_ends_on_its_version_after_a_restart() {
    let mut server = Server::start("t1639_restart").await;
    server.publish("0.1.0", &module("0.1.0")).await;
    server.loaded("0.1.0").await;
    let old = server.run_in_flight().await;
    server
        .runner
        .pause_execution(old, None)
        .await
        .expect("pause");
    server.open(old);
    wait_until("end of the first task", async || {
        server.first(old).await.0 == "Completed"
    })
    .await;

    // A task that imports its own module when it runs.
    let late_import = module("0.2.0").replace(
        "context.set(\"first\", VERSION)",
        "from t1639_restart import tasks\n    context.set(\"first\", tasks.VERSION)",
    );
    server.publish("0.2.0", &late_import).await;
    server.loaded("0.2.0").await;
    server.restart().await;
    server.loaded("0.2.0").await;
    assert!(server.runner.earlier_versions().is_empty());

    server.runner.resume_execution(old).await.expect("resume");
    assert_eq!(server.ends_with(old, WRITTEN).await, each_of("0.1.0"));
    let new = server.run().await;
    server.open(new);
    assert_eq!(server.ends_with(new, WRITTEN).await, each_of("0.2.0"));
    server.runner.shutdown().await.expect("shutdown");
}

/// CLOACINA-T-1746: the version is in a module next to the package folder. A
/// run that is open at the change ends on its module, also after a restart,
/// when its version loads after the new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_in_flight_keeps_the_module_next_to_its_package_folder() {
    let mut server = Server::start("t1746_beside").await;
    let tasks = module("").replace("VERSION = \"\"", "from t1746_version import VERSION");
    let publish = async |server: &Server, version: &str| {
        let text = format!("VERSION = '{version}'\n");
        server
            .publish_with(
                version,
                &tasks,
                &[("workflow/t1746_version.py", text.as_str())],
            )
            .await;
        server.loaded(version).await;
    };
    publish(&server, "0.1.0").await;
    let paused = server.run_in_flight().await;
    server
        .runner
        .pause_execution(paused, None)
        .await
        .expect("pause");
    server.open(paused);
    wait_until("end of the first task", async || {
        server.first(paused).await.0 == "Completed"
    })
    .await;
    let old = server.run_in_flight().await;
    publish(&server, "0.2.0").await;
    server.open(old);
    assert_eq!(server.ends_with(old, WRITTEN).await, each_of("0.1.0"));

    server.restart().await;
    server.loaded("0.2.0").await;
    server
        .runner
        .resume_execution(paused)
        .await
        .expect("resume");
    assert_eq!(server.ends_with(paused, WRITTEN).await, each_of("0.1.0"));
    let new = server.run().await;
    server.open(new);
    assert_eq!(server.ends_with(new, WRITTEN).await, each_of("0.2.0"));
    server.keeps_no_earlier_version().await;
    server.runner.shutdown().await.expect("shutdown");
}

/// The load of the new version takes some time and then fails. A task of the
/// run becomes ready in that time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_in_flight_ends_on_its_version_when_a_new_one_fails_to_load() {
    let server = Server::start("t1639_failed").await;
    server.publish("0.1.0", &module("0.1.0")).await;
    server.loaded("0.1.0").await;
    let old = server.run_in_flight().await;

    server
        .publish(
            "0.2.0",
            "import time\ntime.sleep(2)\nraise RuntimeError('this version does not load')\n",
        )
        .await;
    wait_until("unload of 0.1.0", async || {
        server.runner.runtime().get_workflow(server.name).is_none()
    })
    .await;
    server.open(old);
    assert_eq!(server.ends_with(old, WRITTEN).await, each_of("0.1.0"));
    server.loaded("0.1.0").await;
    server.keeps_no_earlier_version().await;
    server.runner.shutdown().await.expect("shutdown");
}

/// More earlier versions with open runs than the reconciler keeps. Each run
/// ends on its version.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn more_versions_with_open_runs_than_the_reconciler_keeps() {
    const VERSIONS: usize = 19;
    let server = Server::start("t1639_many").await;
    let mut runs = Vec::new();
    for n in 1..=VERSIONS {
        let version = format!("0.{n}.0");
        server.publish(&version, &module(&version)).await;
        server.loaded(&version).await;
        let run = server.run_in_flight().await;
        server
            .runner
            .pause_execution(run, None)
            .await
            .expect("pause");
        server.open(run);
        runs.push((run, version));
    }
    // One of them is the version in service.
    assert_eq!(server.runner.earlier_versions().len(), 16);
    for (run, version) in runs {
        server.runner.resume_execution(run).await.expect("resume");
        assert_eq!(server.ends_with(run, WRITTEN).await, each_of(&version));
    }
    server.keeps_no_earlier_version().await;
    server.runner.shutdown().await.expect("shutdown");
}
