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

//! The implementation of `cloacina::python_runtime::PythonRuntime` in
//! `cloacina-python`.
//!
//! A process that needs Python support, such as the server, calls
//! [`install`] at startup. The function registers this runtime in the
//! dispatch slot of the `cloacina` crate. After that, the runtime loads the
//! uploaded Python packages, as fidius loads the Rust packages.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use cloacina::computation_graph::scheduler::ComputationGraphDeclaration;
use cloacina::python_runtime::{LoadedPythonWorkflow, PythonRuntime, register_python_runtime};
use cloacina::runtime::Runtime;

use crate::registration_scope::{ImportedPackage, RegistrationScope, ScopedRegistration};

/// A runtime with no state. Each method is a thin wrapper of a helper of
/// this crate.
pub struct CloacinaPythonRuntime;

impl PythonRuntime for CloacinaPythonRuntime {
    fn python_version(&self) -> Option<String> {
        Some(crate::interpreter_version())
    }

    fn package_folder(&self) -> Result<Option<PathBuf>, String> {
        crate::package_files::make()
            .map(Some)
            .map_err(|e| format!("Failed to create a folder for the package files: {e}"))
    }

    fn load_workflow_package(
        &self,
        archive_data: &[u8],
        vendored_set: Option<&[u8]>,
        staging_dir: &Path,
        tenant_id: &str,
        runtime: &Arc<Runtime>,
    ) -> Result<LoadedPythonWorkflow, String> {
        load_workflow(
            archive_data,
            vendored_set,
            staging_dir,
            tenant_id,
            runtime,
            false,
        )
    }

    fn load_earlier_workflow_package(
        &self,
        archive_data: &[u8],
        vendored_set: Option<&[u8]>,
        staging_dir: &Path,
        tenant_id: &str,
        runtime: &Arc<Runtime>,
    ) -> Result<LoadedPythonWorkflow, String> {
        load_workflow(
            archive_data,
            vendored_set,
            staging_dir,
            tenant_id,
            runtime,
            true,
        )
    }

    fn load_cg_package(
        &self,
        archive_data: &[u8],
        vendored_set: Option<&[u8]>,
        staging_dir: &Path,
        tenant_id: &str,
        graph_name: &str,
        entry_module: &str,
        accumulator_overrides: &[cloacina_workflow_plugin::types::AccumulatorConfig],
        runtime: &Arc<Runtime>,
    ) -> Result<Option<ComputationGraphDeclaration>, String> {
        let files = crate::package_files::take(staging_dir);
        std::fs::create_dir_all(staging_dir)
            .map_err(|e| format!("Failed to create Python CG staging dir: {}", e))?;

        let extracted =
            crate::package_loader::extract_python_package(archive_data, vendored_set, staging_dir)
                .map_err(|e| format!("Failed to extract Python CG package: {}", e))?;
        if let Some(files) = &files {
            files.unpacked(&extracted.workflow_dir, &extracted.vendor_dir);
        }

        pyo3::Python::initialize();
        // CLOACINA-T-0921: the packaged loader knows tenant + package at import
        // time; the Python package identity is the entry module's top-level name.
        let package_name = entry_module.split('.').next().unwrap_or(entry_module);
        let scope = RegistrationScope::new(Some(tenant_id), Some(package_name));
        crate::loader::GraphImport {
            workflow_dir: extracted.workflow_dir,
            vendor_dir: extracted.vendor_dir,
            entry_module: entry_module.to_string(),
            graph_name: graph_name.to_string(),
            registration_scope: scope.clone(),
            package: Some(ImportedPackage {
                tenant_id: tenant_id.to_string(),
                package: extracted.package_name,
                workflow: None,
            }),
            files,
        }
        .start(runtime.clone())
        .map_err(|e| format!("Python CG import failed: {}", e))?;

        // CLOACINA-T-1738: the graph of this import. With no scope, the graph
        // of the same name in another tenant makes the name ambiguous.
        let _scope = ScopedRegistration::new(scope);
        Ok(crate::computation_graph::build_python_graph_declaration(
            graph_name,
            Some(tenant_id.to_string()),
            accumulator_overrides,
        ))
    }
}

/// Extracts a Python workflow package and imports it into `runtime`.
/// `earlier_version`: another version of the package is in service.
fn load_workflow(
    archive_data: &[u8],
    vendored_set: Option<&[u8]>,
    staging_dir: &Path,
    tenant_id: &str,
    runtime: &Arc<Runtime>,
    earlier_version: bool,
) -> Result<LoadedPythonWorkflow, String> {
    let files = crate::package_files::take(staging_dir);
    std::fs::create_dir_all(staging_dir)
        .map_err(|e| format!("Failed to create Python staging dir: {}", e))?;

    let extracted =
        crate::package_loader::extract_python_package(archive_data, vendored_set, staging_dir)
            .map_err(|e| format!("Failed to extract Python package: {}", e))?;
    if let Some(files) = &files {
        files.unpacked(&extracted.workflow_dir, &extracted.vendor_dir);
    }

    pyo3::Python::initialize();
    let task_namespaces = crate::loader::WorkflowImport {
        workflow_dir: extracted.workflow_dir,
        vendor_dir: extracted.vendor_dir,
        entry_module: extracted.entry_module,
        package_name: extracted.package_name,
        workflow_name: extracted.workflow_name.clone(),
        tenant_id: tenant_id.to_string(),
        earlier_version,
        files,
    }
    .start(runtime.clone())
    .map_err(|e| format!("Python workflow import failed: {}", e))?;

    // Capture each task's dependency edges from the scoped Runtime while it
    // is still alive — Python tasks live on the Runtime, not in a cdylib, so
    // this is the only place the dependency graph is reachable host-side.
    // We strip namespaces down to local task ids so the shape matches the
    // Rust path's persisted task list. (CLOACINA-T-0672)
    let tasks = task_namespaces
        .iter()
        .map(|ns| {
            let dependencies = runtime
                .get_task(ns)
                .map(|task| {
                    task.dependencies()
                        .iter()
                        .map(|dep| dep.task_id.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            cloacina::python_runtime::PythonTaskNode {
                id: ns.task_id.clone(),
                dependencies,
            }
        })
        .collect();

    Ok(LoadedPythonWorkflow {
        task_namespaces,
        tasks,
        workflow_name: extracted.workflow_name,
    })
}

/// Installs [`CloacinaPythonRuntime`] as the Python runtime of this process.
///
/// A second call has no effect. Call it once at startup, in each binary that
/// loads Python packages. It also removes the package files that an earlier
/// process left in the temporary folder after a kill (CLOACINA-T-1740).
pub fn install() {
    crate::package_files::remove_left_folders();
    register_python_runtime(Arc::new(CloacinaPythonRuntime));
}
