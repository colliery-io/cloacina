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

//! CLOACINA-T-1724: an import inside a task function gets the modules of the
//! package version of the task, also after another version loads. The files of
//! each version stay on the disk, as in the work folder of an agent.

use std::path::Path;
use std::sync::Arc;

use cloacina::{Context, Runtime};
use cloacina_python::loader::import_and_register_python_workflow;
use serde_json::{Value, json};

/// One version of the package `name`, loaded into a runtime of its own.
struct Version {
    runtime: Arc<Runtime>,
    _files: tempfile::TempDir,
}

/// Loads a version. `modules` are the modules of the package: a name and its
/// text. `tasks` is the entry module.
fn load(name: &str, modules: &[(&str, &str)]) -> Version {
    load_package(name, name, modules)
}

/// Loads the package `package`, whose modules are in the folder `name`.
fn load_package(package: &str, name: &str, modules: &[(&str, &str)]) -> Version {
    pyo3::Python::initialize();
    let files = tempfile::TempDir::new().unwrap();
    let folder = files.path().join("workflow").join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("__init__.py"), "").unwrap();
    for (module, text) in modules {
        std::fs::write(folder.join(format!("{module}.py")), text).unwrap();
    }
    let runtime = Arc::new(Runtime::empty());
    import_and_register_python_workflow(
        &files.path().join("workflow"),
        &files.path().join("vendor"),
        &format!("{name}.tasks"),
        package,
        "public",
        runtime.clone(),
    )
    .expect("the load");
    Version {
        runtime,
        _files: files,
    }
}

impl Version {
    /// Runs the task `id` with `input` as the key `input` of its context.
    /// Gives the key `out`.
    async fn run(&self, id: &str, input: Value) -> Value {
        let namespace = self
            .runtime
            .task_namespaces()
            .into_iter()
            .find(|n| n.task_id == id)
            .expect("the task");
        let mut context = Context::new();
        context.insert("input", input).unwrap();
        self.runtime
            .get_task(&namespace)
            .unwrap()
            .execute(context)
            .await
            .expect("the run of the task")
            .get("out")
            .cloned()
            .expect("the key `out`")
    }
}

/// The entry module: each form of an import, inside a task function.
fn tasks(name: &str, version: &str) -> String {
    format!(
        r#"
import cloaca
from . import loaded

VERSION = "{version}"

@cloaca.task(id="forms", dependencies=[])
def forms(context):
    import {name}
    import {name}.loaded
    import {name}.loaded as renamed
    from {name} import loaded as from_package
    from {name}.loaded import VERSION as value
    from . import loaded as relative
    from .loaded import VERSION as relative_value
    by_call = __import__("{name}.loaded")
    context.set("out", [
        {name}.tasks.VERSION, {name}.loaded.VERSION, renamed.VERSION,
        from_package.VERSION, value, relative.VERSION, relative_value,
        by_call.loaded.VERSION,
    ])
    return context

@cloaca.task(id="first_import", dependencies=[])
def first_import(context):
    from {name}.unloaded import VERSION as value, again
    from . import unloaded
    context.set("out", [value, again(), unloaded.COUNT])
    return context

@cloaca.task(id="missing", dependencies=[])
def missing(context):
    out = []
    for statement in (
        "from {name} import added",
        "import {name}.added",
        "from {name}.loaded import ADDED",
    ):
        try:
            exec(statement, globals(), {{}})
            out.append("found")
        except ImportError as error:
            out.append(type(error).__name__)
    context.set("out", out)
    return context

@cloaca.task(id="shared", dependencies=[])
def shared(context):
    import importlib, json, pickle, sys
    import os.path as path
    from . import unloaded
    out = [json is sys.modules["json"], path is sys.modules["os.path"]]
    if context.get("input"):
        same = importlib.import_module("{name}.unloaded")
        out.append(same is unloaded)
        out.append(type(pickle.loads(pickle.dumps(unloaded.Thing()))) is unloaded.Thing)
    context.set("out", out)
    return context

@cloaca.task(id="waits", dependencies=[])
def waits(context):
    import os, time
    gate = context.get("input")
    open(gate + ".started", "w").close()
    seen = set()
    while not os.path.exists(gate):
        from {name}.loaded import VERSION as value
        seen.add(value)
        time.sleep(0.005)
    context.set("out", sorted(seen))
    return context
"#
    )
}

fn version(name: &str, version: &str) -> Version {
    version_of(name, name, version)
}

fn version_of(package: &str, name: &str, version: &str) -> Version {
    let loaded = format!("VERSION = '{version}'\n");
    // `COUNT` is the number of times that this version ran the module.
    let unloaded = "from . import loaded\n\
         from .loaded import VERSION\n\n\
         loaded.RUNS = getattr(loaded, 'RUNS', 0) + 1\n\
         COUNT = loaded.RUNS\n\n\
         class Thing:\n    pass\n\n\
         def again():\n    \
             from . import loaded\n    \
             return loaded.VERSION\n"
        .to_string();
    let mut modules = vec![
        ("tasks", tasks(name, version)),
        ("loaded", loaded),
        ("unloaded", unloaded),
    ];
    if version != "1" {
        // A module and a name that version 1 does not have.
        modules.push(("added", "import cloaca\n".to_string()));
        modules[1].1.push_str("ADDED = True\n");
        modules[0].1.push_str("\nfrom . import added\n");
    }
    let modules: Vec<(&str, &str)> = modules.iter().map(|(n, t)| (*n, t.as_str())).collect();
    load_package(package, name, &modules)
}

const NONE: Value = Value::Null;

#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(python_import)]
async fn each_form_of_a_late_import_gets_the_version_of_its_task() {
    let old = version("t1724_forms", "1");
    let new = version("t1724_forms", "2");
    assert_eq!(old.run("forms", NONE).await, json!(vec!["1"; 8]));
    assert_eq!(new.run("forms", NONE).await, json!(vec!["2"; 8]));
}

/// Two packages whose modules have the same top-level name. Each task gets the
/// modules of its own package, also at a first import.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(python_import)]
async fn two_packages_with_one_module_name_get_their_own_modules() {
    let first = version_of("t1740-first", "t1740_common", "1");
    let second = version_of("t1740-second", "t1740_common", "2");
    assert_eq!(first.run("forms", NONE).await, json!(vec!["1"; 8]));
    assert_eq!(second.run("forms", NONE).await, json!(vec!["2"; 8]));
    assert_eq!(first.run("first_import", NONE).await, json!(["1", "1", 1]));
    assert_eq!(second.run("first_import", NONE).await, json!(["2", "2", 1]));
}

/// A module that no import of the load needed: the function that imports it is
/// the first. Its own late imports get the same version, and it runs one time.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(python_import)]
async fn a_first_import_in_a_function_loads_the_module_of_its_version() {
    let old = version("t1724_first", "1");
    let new = version("t1724_first", "2");
    for _ in 0..2 {
        assert_eq!(old.run("first_import", NONE).await, json!(["1", "1", 1]));
        assert_eq!(new.run("first_import", NONE).await, json!(["2", "2", 1]));
    }
}

/// The old version does not have the module or the name: the import fails as
/// Python does it, and does not take that of the new version.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(python_import)]
async fn a_name_of_the_new_version_only_is_missing_in_the_old_one() {
    let old = version("t1724_missing", "1");
    let new = version("t1724_missing", "2");
    assert_eq!(
        old.run("missing", NONE).await,
        json!(["ImportError", "ModuleNotFoundError", "ImportError"])
    );
    assert_eq!(
        new.run("missing", NONE).await,
        json!(["found", "found", "found"])
    );
}

/// A shared library is the one of the process. In the version in service,
/// `import_module` and `pickle` find the module that a function imported.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(python_import)]
async fn a_shared_library_is_not_changed() {
    let old = version("t1724_shared", "1");
    let new = version("t1724_shared", "2");
    assert_eq!(old.run("shared", json!(false)).await, json!([true, true]));
    assert_eq!(
        new.run("shared", json!(true)).await,
        json!([true, true, true, true])
    );
}

/// A task of the old version imports again and again while the new version
/// loads and its tasks run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn two_versions_import_at_the_same_time() {
    let tmp = tempfile::TempDir::new().unwrap();
    let gate = |name: &str| tmp.path().join(name).display().to_string();
    let started = |gate: &str| {
        let file = format!("{gate}.started");
        async move {
            while !Path::new(&file).exists() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
    };

    let old = version("t1724_same_time", "1");
    let old_gate = gate("old");
    let old_run = tokio::spawn({
        let input = json!(old_gate);
        async move { old.run("waits", input).await }
    });
    started(&old_gate).await;

    let new = tokio::task::spawn_blocking(|| version("t1724_same_time", "2"))
        .await
        .unwrap();
    let new_gate = gate("new");
    let opener = async {
        started(&new_gate).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        std::fs::write(&new_gate, "").unwrap();
    };
    let (seen, ()) = tokio::join!(new.run("waits", json!(new_gate)), opener);
    assert_eq!(seen, json!(["2"]));
    std::fs::write(&old_gate, "").unwrap();
    assert_eq!(old_run.await.unwrap(), json!(["1"]));
}

/// A module that adds a name to `builtins`, as `gettext.install` does: the
/// functions of the package find it.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(python_import)]
async fn a_name_that_a_module_adds_to_builtins_is_found() {
    let package = load(
        "t1724_builtins",
        &[
            ("setup", "import builtins\nbuiltins.t1724_name = 'added'\n"),
            ("reader", "AT_IMPORT = t1724_name\n"),
            (
                "tasks",
                "import cloaca\nfrom . import setup, reader\n\n\
                 @cloaca.task(id=\"read\", dependencies=[])\n\
                 def read(context):\n    \
                     context.set(\"out\", [t1724_name, reader.AT_IMPORT])\n    \
                     return context\n",
            ),
        ],
    );
    assert_eq!(package.run("read", NONE).await, json!(["added", "added"]));
}
