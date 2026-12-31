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
    load_files("public", package, name, modules, &[])
}

/// Loads a package of `tenant`. `others` are the other files of the package,
/// such as `workflow/helpers.py`: a path and its text.
fn load_files(
    tenant: &str,
    package: &str,
    name: &str,
    modules: &[(&str, &str)],
    others: &[(&str, &str)],
) -> Version {
    pyo3::Python::initialize();
    let files = tempfile::TempDir::new().unwrap();
    for (path, text) in others {
        let path = files.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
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
        tenant,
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

/// The entry module of a package that uses the module `beside`, which is next
/// to its package folder. The task `read` gives the name `VALUE` of the module
/// by each form of an import.
fn tasks_with(beside: &str) -> String {
    format!(
        r#"
import cloaca
import {beside}
from {beside} import VALUE

@cloaca.task(id="read", dependencies=[])
def read(context):
    import {beside} as late
    from {beside} import VALUE as late_value
    context.set("out", [{beside}.VALUE, VALUE, late.VALUE, late_value])
    return context

@cloaca.task(id="same", dependencies=[])
def same(context):
    import importlib, pickle
    thing = {beside}.Thing()
    context.set("out", [
        importlib.import_module("{beside}") is {beside},
        type(pickle.loads(pickle.dumps(thing))) is {beside}.Thing,
    ])
    return context
"#
    )
}

fn value(value: &str) -> String {
    format!("VALUE = '{value}'\n\nclass Thing:\n    pass\n")
}

/// CLOACINA-T-1746: a module next to the package folder is of its version,
/// and so is the module that it imports.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(python_import)]
async fn a_module_next_to_the_package_folder_is_of_its_version() {
    let version = |value: &str| {
        load_files(
            "public",
            "t1746-version",
            "t1746_version",
            &[("tasks", &tasks_with("t1746_helpers"))],
            &[
                (
                    "workflow/t1746_helpers.py",
                    "from t1746_folder.values import VALUE\n\nclass Thing:\n    pass\n",
                ),
                (
                    "workflow/t1746_folder/values.py",
                    &format!("VALUE = '{value}'\n"),
                ),
            ],
        )
    };
    let old = version("1");
    let new = version("2");
    assert_eq!(new.run("read", NONE).await, json!(vec!["2"; 4]));
    assert_eq!(old.run("read", NONE).await, json!(vec!["1"; 4]));
    assert_eq!(new.run("same", NONE).await, json!([true, true]));
}

/// Two packages of two tenants with a module of one name.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(python_import)]
async fn a_module_next_to_the_package_folder_is_of_its_tenant() {
    let package = |tenant: &str, name: &str| {
        load_files(
            tenant,
            name,
            name,
            &[("tasks", &tasks_with("t1746_common"))],
            &[("workflow/t1746_common.py", &value(tenant))],
        )
    };
    let first = package("tenant_a", "t1746_first");
    let second = package("tenant_b", "t1746_second");
    assert_eq!(second.run("read", NONE).await, json!(vec!["tenant_b"; 4]));
    assert_eq!(first.run("read", NONE).await, json!(vec!["tenant_a"; 4]));
}

/// A new version that removed the module does not get that of the old version,
/// and no other package gets it.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(python_import)]
async fn a_module_next_to_the_package_folder_is_in_no_other_version_or_package() {
    let old = load_files(
        "public",
        "t1746_removed",
        "t1746_removed",
        &[("tasks", &tasks_with("t1746_gone"))],
        &[("workflow/t1746_gone.py", &value("1"))],
    );
    let import = "try:\n    import t1746_gone\n    AT_LOAD = t1746_gone.VALUE\n\
                  except ModuleNotFoundError as error:\n    AT_LOAD = error.name\n";
    let tasks = format!(
        "import cloaca\n{import}\n\
         @cloaca.task(id=\"late\", dependencies=[])\n\
         def late(context):\n    \
             {}    context.set(\"out\", [globals()[\"AT_LOAD\"], AT_LOAD])\n    \
             return context\n",
        import.replace('\n', "\n    ").trim_end_matches(' ')
    );
    for name in ["t1746_other", "t1746_removed"] {
        let new = load(name, &[("tasks", &tasks)]);
        assert_eq!(
            new.run("late", NONE).await,
            json!(["t1746_gone", "t1746_gone"]),
            "{name}"
        );
        assert_eq!(old.run("read", NONE).await, json!(vec!["1"; 4]));
    }
}

/// A failed load leaves the modules of the version in service in their place.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(python_import)]
async fn a_failed_load_leaves_the_modules_of_the_version_in_service() {
    let old = load_files(
        "public",
        "t1746_failed",
        "t1746_failed",
        &[("tasks", &tasks_with("t1746_kept"))],
        &[("workflow/t1746_kept.py", &value("1"))],
    );
    let files = tempfile::TempDir::new().unwrap();
    let folder = files.path().join("workflow/t1746_failed");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("__init__.py"), "").unwrap();
    std::fs::write(folder.join("tasks.py"), "import t1746_kept\n1 / 0\n").unwrap();
    std::fs::write(files.path().join("workflow/t1746_kept.py"), value("2")).unwrap();
    import_and_register_python_workflow(
        &files.path().join("workflow"),
        &files.path().join("vendor"),
        "t1746_failed.tasks",
        "t1746_failed",
        "public",
        Arc::new(Runtime::empty()),
    )
    .expect_err("a module that raises");
    assert_eq!(old.run("read", NONE).await, json!(vec!["1"; 4]));
    assert_eq!(old.run("same", NONE).await, json!([true, true]));
}

/// A library has one version for the process, and a module next to a package
/// folder with its name does not replace it for the other packages.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(python_import)]
async fn a_module_with_the_name_of_a_library_does_not_replace_it() {
    let library = |name: &str| {
        // The library `name` is there at the load, and `<name>_late` at the
        // first import in a function.
        load_files(
            "tenant_a",
            name,
            name,
            &[(
                "tasks",
                "import cloaca\nimport t1746_lib\n\n\
                 @cloaca.task(id=\"read\", dependencies=[])\n\
                 def read(context):\n    \
                     import colorsys, t1746_lib as late, t1746_lib_late\n    \
                     context.set(\"out\", [t1746_lib.VALUE, late.VALUE, \
                         t1746_lib_late.VALUE, hasattr(colorsys, \"VALUE\")])\n    \
                     return context\n",
            )],
            &[
                ("vendor/t1746_lib.py", &value("library")),
                ("vendor/t1746_lib_late.py", &value("library")),
            ],
        )
    };
    let own = |name: &str, beside: &str| {
        load_files(
            "tenant_b",
            name,
            name,
            &[("tasks", &tasks_with(beside))],
            &[(&format!("workflow/{beside}.py"), &value("own"))],
        )
    };
    let read = json!(["library", "library", "library", false]);

    // Each order of the two loads.
    let before = own("t1746_before", "t1746_lib");
    let user = library("t1746_user");
    let after = own("t1746_after", "t1746_lib");
    let late = own("t1746_late", "t1746_lib_late");
    assert_eq!(user.run("read", NONE).await, read);
    for package in [&before, &after, &late] {
        assert_eq!(package.run("read", NONE).await, json!(vec!["own"; 4]));
    }
    let second = library("t1746_second_user");
    assert_eq!(second.run("read", NONE).await, read);

    // A module of the standard library stays, as before.
    let shadow = load_files(
        "tenant_b",
        "t1746_shadow",
        "t1746_shadow",
        &[(
            "tasks",
            "import cloaca, colorsys\n\n\
             @cloaca.task(id=\"read\", dependencies=[])\n\
             def read(context):\n    \
                 context.set(\"out\", hasattr(colorsys, \"VALUE\"))\n    \
                 return context\n",
        )],
        &[("workflow/colorsys.py", &value("own"))],
    );
    assert_eq!(shadow.run("read", NONE).await, json!(false));
}

/// The entry module of a package that tries to import `name`, which it does
/// not have. The task `read` gives, for the import at the top and for the one
/// in the function, the `VALUE` of what it got or the name in the error.
fn tasks_that_try(name: &str) -> String {
    format!(
        r#"
import cloaca

try:
    from {name}.values import VALUE as AT_LOAD
except ModuleNotFoundError as error:
    AT_LOAD = error.name

@cloaca.task(id="read", dependencies=[])
def read(context):
    out = [AT_LOAD]
    for statement in ("import {name}.values as found", "from {name} import values as found"):
        try:
            names = {{}}
            exec(statement, globals(), names)
            out.append(names["found"].VALUE)
        except ModuleNotFoundError as error:
            out.append(error.name)
    context.set("out", out)
    return context
"#
    )
}

/// The entry module of a package that uses its own module `values`.
fn tasks_with_values(name: &str) -> String {
    tasks_that_try(name).replace("cloaca\n", "cloaca\nfrom . import values\n")
}

/// CLOACINA-T-1753: no other package gets the package folder of a package.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(python_import)]
async fn a_package_folder_is_in_no_other_package() {
    let owner = load_files(
        "tenant_a",
        "t1753_owner",
        "t1753_alpha",
        &[
            ("tasks", &tasks_with_values("t1753_alpha")),
            ("values", &value("tenant_a")),
        ],
        &[],
    );
    for tenant in ["tenant_b", "tenant_a"] {
        let other = load_files(
            tenant,
            "t1753_other",
            "t1753_beta",
            &[("tasks", &tasks_that_try("t1753_alpha"))],
            &[],
        );
        assert_eq!(
            other.run("read", NONE).await,
            json!(vec!["t1753_alpha"; 3]),
            "{tenant}"
        );
    }
    assert_eq!(owner.run("read", NONE).await, json!(vec!["tenant_a"; 3]));
}

/// A package that vendors a library with the name of the package folder of
/// another package gets its library, in each order of the two loads.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(python_import)]
async fn a_package_folder_does_not_replace_a_library_of_its_name() {
    let owner = |package: &str| {
        load_files(
            "tenant_a",
            package,
            "t1753_lib",
            &[
                ("tasks", &tasks_with_values("t1753_lib")),
                ("values", &value("own")),
            ],
            &[],
        )
    };
    let user = |name: &str| {
        load_files(
            "tenant_b",
            name,
            name,
            &[("tasks", &tasks_that_try("t1753_lib"))],
            &[
                ("vendor/t1753_lib/__init__.py", ""),
                ("vendor/t1753_lib/values.py", &value("library")),
            ],
        )
    };
    let before = owner("t1753_before");
    let first = user("t1753_first_user");
    let after = owner("t1753_after");
    let second = user("t1753_second_user");
    for package in [&before, &after] {
        assert_eq!(package.run("read", NONE).await, json!(vec!["own"; 3]));
    }
    for package in [&first, &second] {
        assert_eq!(package.run("read", NONE).await, json!(vec!["library"; 3]));
    }
}

/// A package folder with no `__init__.py` can be a part of a namespace that an
/// installed library is in too. The other packages keep the library.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(python_import)]
async fn a_package_folder_in_a_shared_namespace_keeps_the_library() {
    pyo3::Python::initialize();
    let installed = tempfile::TempDir::new().unwrap();
    std::fs::create_dir(installed.path().join("t1753_space")).unwrap();
    std::fs::write(
        installed.path().join("t1753_space/values.py"),
        value("library"),
    )
    .unwrap();
    pyo3::Python::attach(|py| {
        use pyo3::types::PyAnyMethods;
        py.import("sys")
            .unwrap()
            .getattr("path")
            .unwrap()
            .call_method1("insert", (0, installed.path().to_str().unwrap()))
            .unwrap();
    });
    let files = tempfile::TempDir::new().unwrap();
    let folder = files.path().join("workflow/t1753_space");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("t1753_tasks.py"),
        "import cloaca\n\n@cloaca.task(id=\"t1753\", dependencies=[])\n\
         def t1753(context):\n    return context\n",
    )
    .unwrap();
    import_and_register_python_workflow(
        &files.path().join("workflow"),
        &files.path().join("vendor"),
        "t1753_space.t1753_tasks",
        "t1753_part",
        "tenant_a",
        Arc::new(Runtime::empty()),
    )
    .expect("the load");
    let other = load(
        "t1753_space_user",
        &[("tasks", &tasks_that_try("t1753_space"))],
    );
    assert_eq!(other.run("read", NONE).await, json!(vec!["library"; 3]));
}
