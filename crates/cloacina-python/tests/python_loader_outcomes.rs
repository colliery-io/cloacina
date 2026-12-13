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

//! The results of `import_and_register_python_workflow_named`: what it
//! registers, and the error for each kind of bad package.

use std::sync::Arc;
use tempfile::TempDir;

use cloacina_python::loader::{PythonLoaderError, import_and_register_python_workflow_named};

/// Makes a package with one module, as `extract_python_package` does:
/// `workflow_dir` holds the source directly, and `vendor_dir` is empty.
fn stage_package(
    dir: &TempDir,
    module: &str,
    source: &str,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let workflow_dir = dir.path().join(format!("{module}_src"));
    let vendor_dir = dir.path().join(format!("{module}_vendor"));
    std::fs::create_dir_all(&workflow_dir).unwrap();
    std::fs::create_dir_all(&vendor_dir).unwrap();
    std::fs::write(workflow_dir.join(format!("{module}.py")), source).unwrap();
    (workflow_dir, vendor_dir)
}

/// Loads `source` as the module `module` into a new runtime.
fn load(
    module: &str,
    source: &str,
) -> (
    Arc<cloacina::Runtime>,
    Result<Vec<cloacina::TaskNamespace>, PythonLoaderError>,
) {
    pyo3::Python::initialize();
    let dir = TempDir::new().unwrap();
    let (workflow_dir, vendor_dir) = stage_package(&dir, module, source);
    let rt = Arc::new(cloacina::Runtime::empty());
    let result = import_and_register_python_workflow_named(
        &workflow_dir,
        &vendor_dir,
        module,
        "outcome-pkg",
        "outcome_wf",
        "public",
        rt.clone(),
    );
    (rt, result)
}

/// A good package registers its tasks, its triggers and one workflow with
/// the given name and the tenant and package of the load.
#[test]
#[serial_test::serial(python_import)]
fn a_good_package_registers_its_tasks_triggers_and_workflow() {
    let (rt, result) = load(
        "outcome_good",
        r#"
import cloaca

@cloaca.task(id="first", dependencies=[])
def first(context):
    return context

@cloaca.task(id="second", dependencies=["first"])
def second(context):
    return context

@cloaca.trigger(name="outcome_trigger", poll_interval="10s")
def outcome_trigger():
    return cloaca.TriggerResult.skip()
"#,
    );
    let mut ids: Vec<String> = result
        .expect("the package loads")
        .into_iter()
        .map(|ns| {
            assert_eq!(ns.tenant_id, "public");
            assert_eq!(ns.package_name, "outcome-pkg");
            assert_eq!(ns.workflow_id, "outcome_wf");
            ns.task_id
        })
        .collect();
    ids.sort();
    assert_eq!(ids, vec!["first".to_string(), "second".to_string()]);

    let workflow = rt
        .get_workflow("outcome_wf")
        .expect("the workflow is registered under the given name");
    assert_eq!(workflow.tenant(), "public");
    assert_eq!(workflow.package(), "outcome-pkg");
    assert!(
        rt.trigger_names().contains(&"outcome_trigger".to_string()),
        "the trigger is registered (got {:?})",
        rt.trigger_names()
    );
}

/// A module that raises at import gives `ImportError`, with the module name.
#[test]
#[serial_test::serial(python_import)]
fn a_module_that_raises_gives_an_import_error() {
    let (_rt, result) = load(
        "outcome_raises",
        "import cloaca\nraise RuntimeError('broken at import')\n",
    );
    match result {
        Err(PythonLoaderError::ImportError(message)) => {
            assert!(
                message.contains("Failed to import 'outcome_raises'"),
                "got: {message}"
            );
            assert!(message.contains("broken at import"), "got: {message}");
        }
        other => panic!("expected ImportError, got {other:?}"),
    }

    // The failed import leaves no workflow context behind: the next load on
    // a new thread registers into its own namespace.
    let (_rt, next) = load(
        "outcome_after_raise",
        "import cloaca\n\n@cloaca.task(id='after', dependencies=[])\ndef after(context):\n    return context\n",
    );
    assert_eq!(next.expect("the next package loads").len(), 1);
}

/// A module with no task and no reactor gives `RegistrationError`.
#[test]
#[serial_test::serial(python_import)]
fn a_package_with_nothing_registered_is_refused() {
    let (_rt, result) = load("outcome_empty", "import cloaca\nVALUE = 1\n");
    match result {
        Err(PythonLoaderError::RegistrationError(message)) => assert!(
            message.contains("registered no tasks and no reactors"),
            "got: {message}"
        ),
        other => panic!("expected RegistrationError, got {other:?}"),
    }
}

/// A reactor subscription with no task gives `ValidationError`: a
/// subscription starts a workflow.
#[test]
#[serial_test::serial(python_import)]
fn a_subscription_without_a_task_is_refused() {
    let (_rt, result) = load(
        "outcome_sub_only",
        r#"
import cloaca

@cloaca.reactor(name="outcome_sub_rx", accumulators=["alpha"], mode="when_any")
class SubRx:
    pass

cloaca.workflow(triggers=[cloaca.reactor("outcome_sub_rx")])
"#,
    );
    match result {
        Err(PythonLoaderError::ValidationError(message)) => assert!(
            message.contains("has no @cloaca.task"),
            "got: {message}"
        ),
        other => panic!("expected ValidationError, got {other:?}"),
    }
}

/// A package that holds a module with the name of a stdlib module is refused
/// before the import.
#[test]
#[serial_test::serial(python_import)]
fn a_package_that_shadows_the_stdlib_is_refused() {
    pyo3::Python::initialize();
    let dir = TempDir::new().unwrap();
    let (workflow_dir, vendor_dir) = stage_package(&dir, "outcome_shadow", "import cloaca\n");
    std::fs::write(workflow_dir.join("json.py"), "").unwrap();
    let result = import_and_register_python_workflow_named(
        &workflow_dir,
        &vendor_dir,
        "outcome_shadow",
        "outcome-pkg",
        "outcome_wf",
        "public",
        Arc::new(cloacina::Runtime::empty()),
    );
    match result {
        Err(PythonLoaderError::ImportError(message)) => assert!(
            message.contains("shadows Python stdlib module 'json'"),
            "got: {message}"
        ),
        other => panic!("expected ImportError, got {other:?}"),
    }
}
