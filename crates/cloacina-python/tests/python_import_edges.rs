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

//! CLOACINA-T-0919: edge cases of the import of Python packages.
//!
//! One test binary covers two faults:
//!
//! 1. An infinite loop at module scope left a thread that held the GIL. That
//!    stopped the one embedded interpreter for the whole process. Now the
//!    loader puts an async exception into the hung thread. Only when that
//!    fails does it mark the runtime as wedged.
//! 2. The namespace source of `@task` was a process-wide stack. Thus two
//!    parallel package loads could put tasks in the namespace of the other
//!    load, with no error. Now it is thread-local, like the registration
//!    target.
//!
//! **This file cannot test** a *true C-level* hang: a native extension that
//! never returns to the eval loop. The wedged path is for that case. A test
//! has no portable way to make such a hang. It needs a hostile native module
//! for each platform, and a failure stops the test binary forever.
//!
//! Two other tests cover the wedged path: the flag unit test in
//! `cloacina::python_runtime`, and the `/ready` test in `cloacina-server`.
//! This file tests the interrupt steps, the path of a pure-Python hang.

use std::sync::Arc;
use tempfile::TempDir;

use cloacina_python::loader::import_and_register_python_workflow_named;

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

const GOOD_MODULE: &str = r#"
import cloaca

@cloaca.task(id="ok_task", dependencies=[])
def ok_task(context):
    return context
"#;

/// A hostile package: the module body never returns.
///
/// It is a PURE-PYTHON loop, the important case. The eval breaker of CPython
/// still passes the GIL every few milliseconds. Thus
/// `PyThreadState_SetAsyncExc` can arrive and unwind the loop.
const HOSTILE_MODULE: &str = r#"
import cloaca

while True:
    pass

@cloaca.task(id="never_registered", dependencies=[])
def never_registered(context):
    return context
"#;

/// The purpose of the interrupt steps: a hostile package fails ITS OWN load
/// through the interrupt path, and the interpreter stays usable after it.
#[test]
#[serial_test::serial(python_import)]
fn hostile_module_scope_loop_is_interrupted_and_subsystem_survives() {
    pyo3::Python::initialize();

    // Shorten the deadline — the 60s default is not a test-shaped number.
    // SAFETY: the tests that load Python packages are `#[serial(python_import)]`.
    unsafe { std::env::set_var(cloacina_python::import_guard::IMPORT_TIMEOUT_ENV, "2") };

    let dir = TempDir::new().unwrap();
    let (hostile_src, hostile_vendor) = stage_package(&dir, "hostile_pkg", HOSTILE_MODULE);

    let started = std::time::Instant::now();
    let rt = Arc::new(cloacina::Runtime::empty());
    let result = import_and_register_python_workflow_named(
        &hostile_src,
        &hostile_vendor,
        "hostile_pkg",
        "hostile-pkg",
        "hostile_wf",
        "public",
        rt,
    );

    let err = result.expect_err("a module-scope infinite loop must fail the load");
    let message = err.to_string();
    assert!(
        message.contains("interrupted"),
        "the load must fail via the INTERRUPT path, not by abandoning the thread \
         (got: {message})"
    );
    assert!(
        !cloacina::python_runtime::is_python_runtime_wedged(),
        "a successfully interrupted import must NOT wedge the runtime — \
         reason: {:?}",
        cloacina::python_runtime::python_runtime_wedged_reason()
    );
    // 2s deadline + one 5s grace window; anything near the 60s default would
    // mean the env knob was ignored.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(30),
        "the configurable deadline was not honoured (took {:?})",
        started.elapsed()
    );

    // The floor requirement: the interpreter is healthy, so the NEXT package
    // loads normally. Before CLOACINA-T-0919 this hung forever.
    let good_dir = TempDir::new().unwrap();
    let (good_src, good_vendor) = stage_package(&good_dir, "after_hostile_pkg", GOOD_MODULE);
    let rt2 = Arc::new(cloacina::Runtime::empty());
    let namespaces = import_and_register_python_workflow_named(
        &good_src,
        &good_vendor,
        "after_hostile_pkg",
        "after-hostile-pkg",
        "after_hostile_wf",
        "public",
        rt2,
    )
    .expect("the Python subsystem must still work after an interrupted import");

    assert!(
        namespaces.iter().any(|ns| ns.task_id == "ok_task"),
        "the follow-up package must register its task (got {:?})",
        namespaces.iter().map(|n| n.to_string()).collect::<Vec<_>>()
    );

    // SAFETY: the tests that load Python packages are `#[serial(python_import)]`.
    unsafe { std::env::remove_var(cloacina_python::import_guard::IMPORT_TIMEOUT_ENV) };
}

/// CLOACINA-T-0919 item 2: the namespace source of `@task` is thread-local.
/// Thus two packages that load AT THE SAME TIME each use their own namespace.
/// With the old process-wide stack, the pushes of the two imports could mix.
/// Then a task went under the tenant and package of the other import, with no
/// error.
#[test]
#[serial_test::serial(python_import)]
fn concurrent_loads_from_two_threads_namespace_their_own_tasks() {
    pyo3::Python::initialize();

    let dir_a = TempDir::new().unwrap();
    let dir_b = TempDir::new().unwrap();
    let (src_a, vendor_a) = stage_package(&dir_a, "concurrent_pkg_a", GOOD_MODULE);
    let (src_b, vendor_b) = stage_package(&dir_b, "concurrent_pkg_b", GOOD_MODULE);

    let rt_a = Arc::new(cloacina::Runtime::empty());
    let rt_b = Arc::new(cloacina::Runtime::empty());

    let a = {
        let rt_a = rt_a.clone();
        std::thread::spawn(move || {
            import_and_register_python_workflow_named(
                &src_a,
                &vendor_a,
                "concurrent_pkg_a",
                "pkg-a",
                "wf_a",
                "tenant_a",
                rt_a,
            )
        })
    };
    let b = {
        let rt_b = rt_b.clone();
        std::thread::spawn(move || {
            import_and_register_python_workflow_named(
                &src_b,
                &vendor_b,
                "concurrent_pkg_b",
                "pkg-b",
                "wf_b",
                "tenant_b",
                rt_b,
            )
        })
    };

    let ns_a = a.join().unwrap().expect("package A must load");
    let ns_b = b.join().unwrap().expect("package B must load");

    for ns in &ns_a {
        assert_eq!(ns.tenant_id, "tenant_a", "A's task leaked a foreign tenant");
        assert_eq!(
            ns.package_name, "pkg-a",
            "A's task leaked a foreign package"
        );
        assert_eq!(ns.workflow_id, "wf_a");
    }
    for ns in &ns_b {
        assert_eq!(ns.tenant_id, "tenant_b", "B's task leaked a foreign tenant");
        assert_eq!(
            ns.package_name, "pkg-b",
            "B's task leaked a foreign package"
        );
        assert_eq!(ns.workflow_id, "wf_b");
    }
    assert_eq!(ns_a.len(), 1, "A registered exactly its own task");
    assert_eq!(ns_b.len(), 1, "B registered exactly its own task");

    // And the runtimes only ever saw their own tasks.
    assert!(
        rt_a.get_task(&cloacina::TaskNamespace::new(
            "tenant_a", "pkg-a", "wf_a", "ok_task"
        ))
        .is_some()
    );
    assert!(
        rt_b.get_task(&cloacina::TaskNamespace::new(
            "tenant_b", "pkg-b", "wf_b", "ok_task"
        ))
        .is_some()
    );
}

/// A module with one task and one poll trigger. `at_end` is module code
/// after the decorators.
fn module_with_trigger(workflow: &str, trigger: &str, at_end: &str) -> String {
    format!(
        r#"
import cloaca

@cloaca.task(id="ok_task", dependencies=[])
def ok_task(context):
    return context

@cloaca.trigger(name="{trigger}", on="{workflow}", poll_interval="30s")
def {trigger}():
    return cloaca.TriggerResult.skip()

{at_end}
"#
    )
}

/// CLOACINA-T-1633: two packages that load at the same time each get their
/// own triggers. The decorator writes to a list of the whole process, and
/// each import clears the list at its start and takes it at its end. Package
/// A declares its trigger and then sleeps, which lets the import of package
/// B run. Before the fix the import of B cleared the trigger of A, and the
/// runtime of A had no trigger. Now one import runs at a time.
#[test]
#[serial_test::serial(python_import)]
fn concurrent_loads_from_two_threads_keep_their_own_triggers() {
    pyo3::Python::initialize();

    let dir_a = TempDir::new().unwrap();
    let dir_b = TempDir::new().unwrap();
    let module_a =
        module_with_trigger("t1633_wf_a", "t1633_poll_a", "import time\ntime.sleep(1.0)");
    let module_b = module_with_trigger("t1633_wf_b", "t1633_poll_b", "");
    let (src_a, vendor_a) = stage_package(&dir_a, "t1633_pkg_a", &module_a);
    let (src_b, vendor_b) = stage_package(&dir_b, "t1633_pkg_b", &module_b);

    let rt_a = Arc::new(cloacina::Runtime::empty());
    let rt_b = Arc::new(cloacina::Runtime::empty());

    let a = {
        let rt_a = rt_a.clone();
        std::thread::spawn(move || {
            import_and_register_python_workflow_named(
                &src_a,
                &vendor_a,
                "t1633_pkg_a",
                "t1633-pkg-a",
                "t1633_wf_a",
                "tenant_a",
                rt_a,
            )
        })
    };
    // The import of A is in its sleep when the import of B starts.
    std::thread::sleep(std::time::Duration::from_millis(400));
    let b = {
        let rt_b = rt_b.clone();
        std::thread::spawn(move || {
            import_and_register_python_workflow_named(
                &src_b,
                &vendor_b,
                "t1633_pkg_b",
                "t1633-pkg-b",
                "t1633_wf_b",
                "tenant_b",
                rt_b,
            )
        })
    };
    a.join().unwrap().expect("package A must load");
    b.join().unwrap().expect("package B must load");

    assert_eq!(rt_a.trigger_names(), ["t1633_poll_a"]);
    assert_eq!(rt_b.trigger_names(), ["t1633_poll_b"]);
}

/// The other half of the acceptance of item 2. A decorator on a thread with no
/// workflow scope ALWAYS raises an error that names the cross-thread cause. It
/// never registers the task, with no error, in the namespace of a different
/// thread.
#[test]
#[serial_test::serial(python_import)]
fn decorating_from_a_foreign_thread_hard_errors() {
    use cloacina_python::task::{
        current_workflow_context, pop_workflow_context, push_workflow_context,
    };
    use cloacina_python::workflow_context::PyWorkflowContext;

    pyo3::Python::initialize();

    // This thread enters a workflow scope...
    push_workflow_context(PyWorkflowContext::new("tenant_x", "pkg-x", "wf_x"));
    assert_eq!(
        current_workflow_context().unwrap().as_components().0,
        "tenant_x"
    );

    // ...and a DIFFERENT thread tries to register into it.
    let foreign = std::thread::spawn(|| {
        let err = current_workflow_context()
            .expect_err("a foreign thread must not inherit this thread's namespace");
        err.to_string()
    })
    .join()
    .unwrap();

    assert!(
        foreign.contains("DIFFERENT thread"),
        "the error must name the cross-thread cause (got: {foreign})"
    );

    pop_workflow_context();

    // With no context anywhere, the message goes back to the ordinary
    // "you forgot the context manager" guidance.
    let plain = std::thread::spawn(|| current_workflow_context().unwrap_err().to_string())
        .join()
        .unwrap();
    assert!(
        plain.contains("WorkflowBuilder context manager"),
        "without an active context the generic message applies (got: {plain})"
    );
}
