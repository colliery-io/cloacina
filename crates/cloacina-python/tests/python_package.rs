/*
 *  Copyright 2025-2026 Colliery Software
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

//! Integration tests for the load of Python workflow packages.
//!
//! These tests build fidius source packages (a bzip2 tar and a
//! `package.toml`) in a temporary directory. Then they run the Python loader
//! of the server through the full cycle: pack, detect, extract, validate.

use tempfile::TempDir;

use cloacina_python::package_loader::{PackageKind, detect_package_kind, extract_python_package};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Creates a fidius source package directory for a Python workflow.
fn create_python_source_dir(
    dir: &std::path::Path,
    name: &str,
    version: &str,
    entry_module: &str,
    include_workflow: bool,
) {
    // package.toml
    let package_toml = format!(
        r#"[package]
name = "{name}"
version = "{version}"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
workflow_name = "{name}"
language = "python"
description = "Test Python workflow"
requires_python = ">=3.10"
entry_module = "{entry_module}"
"#
    );
    std::fs::write(dir.join("package.toml"), package_toml).unwrap();

    if include_workflow {
        std::fs::create_dir_all(dir.join("workflow")).unwrap();
        std::fs::write(dir.join("workflow/__init__.py"), "# workflow init\n").unwrap();
        std::fs::write(
            dir.join("workflow/tasks.py"),
            "def process(ctx): return ctx\n",
        )
        .unwrap();
    }

    std::fs::create_dir_all(dir.join("vendor")).unwrap();
}

/// Creates a fidius source package directory for a Rust workflow.
fn create_rust_source_dir(dir: &std::path::Path, name: &str, version: &str) {
    let package_toml = format!(
        r#"[package]
name = "{name}"
version = "{version}"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
workflow_name = "{name}"
language = "rust"
"#
    );
    std::fs::write(dir.join("package.toml"), package_toml).unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/lib.rs"), "// placeholder\n").unwrap();
}

/// Packs a source directory into a `.cloacina` archive and gives the bytes.
fn pack_to_bytes(source_dir: &std::path::Path, output_dir: &std::path::Path) -> Vec<u8> {
    let output = output_dir.join(format!(
        "{}.cloacina",
        source_dir.file_name().unwrap().to_str().unwrap()
    ));
    fidius_core::package::pack_package(source_dir, Some(&output)).unwrap();
    std::fs::read(&output).unwrap()
}

// ---------------------------------------------------------------------------
// Tests — detect_package_kind
// ---------------------------------------------------------------------------

#[test]
fn detect_package_kind_identifies_python() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("data-pipeline");
    std::fs::create_dir_all(&src).unwrap();
    create_python_source_dir(&src, "data-pipeline", "1.0.0", "workflow.tasks", true);
    let archive = pack_to_bytes(&src, tmp.path());

    let kind = detect_package_kind(&archive).unwrap();
    assert!(matches!(kind, PackageKind::Python { .. }));
}

#[test]
fn detect_package_kind_identifies_rust() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("rust-workflow");
    std::fs::create_dir_all(&src).unwrap();
    create_rust_source_dir(&src, "rust-workflow", "0.1.0");
    let archive = pack_to_bytes(&src, tmp.path());

    let kind = detect_package_kind(&archive).unwrap();
    assert!(matches!(kind, PackageKind::Rust { .. }));
}

// ---------------------------------------------------------------------------
// Tests — extract_python_package
// ---------------------------------------------------------------------------

#[test]
fn extract_python_package_full_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("data-pipeline");
    std::fs::create_dir_all(&src).unwrap();
    create_python_source_dir(&src, "data-pipeline", "1.0.0", "workflow.tasks", true);
    let archive = pack_to_bytes(&src, tmp.path());

    let staging = TempDir::new().unwrap();
    let extracted = extract_python_package(&archive, None, staging.path()).unwrap();

    // Verify directory structure
    assert!(extracted.root_dir.exists());
    assert!(extracted.workflow_dir.exists());

    // Verify metadata was parsed correctly
    assert_eq!(extracted.package_name, "data-pipeline");
    assert_eq!(extracted.version, "1.0.0");
    assert_eq!(extracted.entry_module, "workflow.tasks");
    assert_eq!(extracted.workflow_name, "data-pipeline");

    // Verify files were extracted
    assert!(extracted.workflow_dir.join("tasks.py").exists());
}

#[test]
fn extract_rejects_rust_archive() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("rust-pkg");
    std::fs::create_dir_all(&src).unwrap();
    create_rust_source_dir(&src, "rust-pkg", "0.1.0");
    let archive = pack_to_bytes(&src, tmp.path());

    let staging = TempDir::new().unwrap();
    let err = extract_python_package(&archive, None, staging.path()).unwrap_err();
    assert!(
        format!("{:?}", err).contains("WrongLanguage"),
        "Expected WrongLanguage error, got: {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Tests — Python e2e: pack → extract → load → register → execute
// ---------------------------------------------------------------------------

/// Creates a Python workflow source directory with a task that sets a
/// context key.
fn create_python_e2e_source_dir(dir: &std::path::Path, name: &str) {
    let safe_name = name.replace('-', "_");
    let package_toml = format!(
        r#"[package]
name = "{name}"
version = "1.0.0"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
workflow_name = "{safe_name}"
language = "python"
description = "E2E test Python workflow"
entry_module = "{safe_name}.tasks"
"#
    );
    std::fs::write(dir.join("package.toml"), package_toml).unwrap();

    let workflow_dir = dir.join("workflow").join(&safe_name);
    std::fs::create_dir_all(&workflow_dir).unwrap();
    std::fs::write(workflow_dir.join("__init__.py"), "").unwrap();
    std::fs::write(
        workflow_dir.join("tasks.py"),
        format!(
            r#"from __future__ import annotations
import cloaca

@cloaca.task(id="e2e-task", dependencies=[])
def e2e_task(context):
    context.set("e2e_result", "success")
    context.set("package_name", "{name}")
    return context
"#
        ),
    )
    .unwrap();

    std::fs::create_dir_all(dir.join("vendor")).unwrap();
}

#[test]
#[serial_test::serial(python_import)]
fn python_e2e_pack_extract_load_register() {
    // 1. Create source dir and pack to archive
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("e2e-python-pkg");
    std::fs::create_dir_all(&src).unwrap();
    create_python_e2e_source_dir(&src, "e2e-python-pkg");
    let archive = pack_to_bytes(&src, tmp.path());

    // 2. Extract the archive
    let staging = TempDir::new().unwrap();
    let extracted = extract_python_package(&archive, None, staging.path()).unwrap();

    assert_eq!(extracted.package_name, "e2e-python-pkg");
    assert_eq!(extracted.workflow_name, "e2e_python_pkg");
    assert_eq!(extracted.entry_module, "e2e_python_pkg.tasks");
    assert!(extracted.workflow_dir.exists());
    assert!(
        extracted
            .workflow_dir
            .join("e2e_python_pkg/tasks.py")
            .exists()
    );

    // 3. Load and register the Python workflow
    pyo3::Python::initialize();

    let runtime = std::sync::Arc::new(cloacina::Runtime::empty());
    let task_namespaces = cloacina_python::import_and_register_python_workflow(
        &extracted.workflow_dir,
        &extracted.vendor_dir,
        &extracted.entry_module,
        &extracted.package_name,
        "public",
        runtime.clone(),
    )
    .expect("Failed to import and register Python workflow");

    // 4. Verify tasks were registered
    assert!(
        !task_namespaces.is_empty(),
        "Should register at least one task"
    );

    let e2e_ns = task_namespaces
        .iter()
        .find(|ns| ns.to_string().contains("e2e-task"))
        .expect("Should have registered e2e-task");

    // 5. Verify the task is visible via the scoped Runtime
    let task_instance = runtime
        .get_task(e2e_ns)
        .expect("Task should be visible in runtime");
    assert_eq!(task_instance.id(), "e2e-task");
    assert!(task_instance.dependencies().is_empty());
}

// ---------------------------------------------------------------------------
// Tests — PyDefaultRunner + PyDatabaseAdmin with real Postgres
// ---------------------------------------------------------------------------

#[cfg(feature = "postgres")]
mod postgres_bindings {
    use cloacina_python::bindings::admin::PyDatabaseAdmin;
    use cloacina_python::bindings::runner::PyDefaultRunner;
    use pyo3::prelude::*;
    use serial_test::serial;

    /// Gives the database of these tests (CLOACINA-T-1266). This is
    /// `CLOACINA_PYTHON_TEST_DATABASE_URL` when it has a value, for example a
    /// temporary database for one run. Else it is the dev database.
    fn test_pg_url() -> String {
        std::env::var("CLOACINA_PYTHON_TEST_DATABASE_URL")
            .ok()
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| "postgres://cloacina:cloacina@localhost:15432/cloacina".to_string())
    }

    #[test]
    #[serial]
    fn test_runner_postgres_construction_and_shutdown() {
        pyo3::Python::initialize();
        let runner = Python::attach(|py| PyDefaultRunner::new(py, &test_pg_url()))
            .expect("Failed to create runner");
        Python::attach(|py| {
            runner.shutdown(py).expect("Shutdown should succeed");
        });
    }

    #[test]
    #[serial]
    fn test_with_schema_postgres_creates_and_shuts_down() {
        pyo3::Python::initialize();
        let schema = format!(
            "test_{}",
            uuid::Uuid::new_v4().to_string().replace('-', "_")
        );
        let runner = Python::attach(|py| PyDefaultRunner::with_schema(py, &test_pg_url(), &schema))
            .expect("with_schema should succeed");
        Python::attach(|py| {
            let schedules = runner
                .list_cron_schedules(None, None, None, py)
                .expect("list should work");
            assert!(schedules.is_empty());
            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_with_schema_register_and_list_cron() {
        pyo3::Python::initialize();
        let schema = format!(
            "test_{}",
            uuid::Uuid::new_v4().to_string().replace('-', "_")
        );
        let runner = Python::attach(|py| PyDefaultRunner::with_schema(py, &test_pg_url(), &schema))
            .expect("with_schema should succeed");
        Python::attach(|py| {
            let id = runner
                .register_cron_workflow(
                    "schema-cron-test".to_string(),
                    "0 0 * * *".to_string(),
                    "UTC".to_string(),
                    None,
                    None,
                    py,
                )
                .unwrap();
            assert!(!id.is_empty());

            let schedules = runner.list_cron_schedules(None, None, None, py).unwrap();
            assert_eq!(schedules.len(), 1);

            runner.shutdown(py).unwrap();
        });
    }

    #[test]
    #[serial]
    fn test_database_admin_creates_with_postgres_url() {
        let result = PyDatabaseAdmin::new(test_pg_url());
        assert!(result.is_ok());
        assert_eq!(result.unwrap().__repr__(), "DatabaseAdmin()");
    }
}

/// CLOACINA-T-0840: an upgrade of a Python package IN PLACE (the same module
/// name, a new staging directory) must run the module again.
///
/// A bare import again does nothing, because of `sys.modules`, and registers
/// NOTHING. In production, an upgrade gave an empty workflow until a server
/// restart. Now, before the import, the loader removes the cached modules of
/// the package and the old `sys.path` roots.
#[test]
#[serial_test::serial(python_import)]
fn python_reimport_after_upgrade_registers_new_tasks() {
    pyo3::Python::initialize();

    let make_version = |task_id: &str| -> TempDir {
        let staging = TempDir::new().unwrap();
        let module_dir = staging.path().join("workflow").join("upgrade_pkg");
        std::fs::create_dir_all(&module_dir).unwrap();
        std::fs::write(module_dir.join("__init__.py"), "").unwrap();
        std::fs::write(
            module_dir.join("tasks.py"),
            format!(
                r#"import cloaca

@cloaca.task(id="{task_id}", dependencies=[])
def {task_id}(context):
    return context
"#
            ),
        )
        .unwrap();
        std::fs::create_dir_all(staging.path().join("vendor")).unwrap();
        staging
    };

    // v1: task "v1_task".
    let v1 = make_version("v1_task");
    let rt1 = std::sync::Arc::new(cloacina::Runtime::empty());
    let ns1 = cloacina_python::import_and_register_python_workflow(
        &v1.path().join("workflow"),
        &v1.path().join("vendor"),
        "upgrade_pkg.tasks",
        "upgrade-pkg",
        "public",
        rt1.clone(),
    )
    .expect("v1 load");
    assert!(
        ns1.iter().any(|n| n.to_string().contains("v1_task")),
        "v1 task registered"
    );

    // v2: SAME module path, DIFFERENT task — the upgrade. Without the
    // CLOACINA-T-0840 eviction this registers zero tasks (module cached from v1).
    let v2 = make_version("v2_task");
    let rt2 = std::sync::Arc::new(cloacina::Runtime::empty());
    let ns2 = cloacina_python::import_and_register_python_workflow(
        &v2.path().join("workflow"),
        &v2.path().join("vendor"),
        "upgrade_pkg.tasks",
        "upgrade-pkg",
        "public",
        rt2.clone(),
    )
    .expect("v2 load must not be a silent no-op");
    assert!(
        ns2.iter().any(|n| n.to_string().contains("v2_task")),
        "v2's task must register after the upgrade (got: {:?})",
        ns2.iter().map(|n| n.to_string()).collect::<Vec<_>>()
    );
    assert!(
        !ns2.iter().any(|n| n.to_string().contains("v1_task")),
        "v1's task must NOT leak into the v2 load"
    );
}
