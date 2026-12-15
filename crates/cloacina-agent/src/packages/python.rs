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

//! The load of a Python package: the source archive that the agent fetched,
//! with its vendored dependencies, imported with the embedded interpreter.

use std::sync::Arc;

use cloacina_fleet_protocol::{RefusalReason, WorkPacket};
use tracing::debug;

use super::providers::use_providers;
use crate::worker;

/// Loads a Python package into `runtime`. Unpacks the source archive, and
/// imports the `workflow/` and `vendor/` tree with the installed
/// `PythonRuntime` (PyO3). The staging directory is under `cache_dir`, and
/// the function leaves it in place. The `sys.path` entries of the imported
/// module point into it for the life of the process (CLOACINA-T-0716).
pub(crate) async fn load_python_package(
    packet: &WorkPacket,
    package: &worker::PreparedPackage,
    staging: &std::path::Path,
    runtime: &Arc<cloacina::Runtime>,
) -> std::result::Result<(), cloacina_fleet_protocol::AgentOutcome> {
    let digest = package.digest.as_str();
    let read_failed = |what: &str, path: &std::path::Path, e: std::io::Error| {
        cloacina_fleet_protocol::AgentOutcome::Refused {
            reason: RefusalReason::ArtifactFetchFailed,
            message: format!("read the cached {what} {path:?}: {e}"),
        }
    };
    let archive_path = package.source_archive.as_ref().ok_or_else(|| {
        cloacina_fleet_protocol::AgentOutcome::Refused {
            reason: RefusalReason::ArtifactFetchFailed,
            message: "the package has no fetched source archive".to_string(),
        }
    })?;
    let archive = std::fs::read(archive_path)
        .map_err(|e| read_failed("python source archive", archive_path, e))?;

    // CLOACINA-T-0838: stage the package's bundled constructor providers BEFORE
    // the module import, so `cloaca.constructor(...)` calls resolve against
    // them during load (the agent twin of the reconciler's Python branch).
    // Zero providers clears the search path — an undeclared ref then fails the
    // import with a clear "no such provider" instead of leaking to a
    // previously-loaded package's bundle.
    use_providers(&package.providers).map_err(|e| {
        cloacina_fleet_protocol::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: e,
        }
    })?;

    // CLOACINA-T-1073: the dependencies the compiler vendored for this
    // platform, when the server holds a set.
    let vendored_set = match &package.vendored_set {
        Some(path) => Some(
            std::fs::read(path)
                .map_err(|e| read_failed("python vendored dependencies", path, e))?,
        ),
        None => None,
    };

    let staging = staging.to_path_buf();
    std::fs::create_dir_all(&staging).map_err(|e| {
        cloacina_fleet_protocol::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: format!("create python staging dir {:?}: {}", staging, e),
        }
    })?;

    let py = cloacina::python_runtime::python_runtime().ok_or_else(|| {
        cloacina_fleet_protocol::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: "no Python runtime installed in agent".to_string(),
        }
    })?;

    // The tenant must match what the task lookup uses, which is the tenant
    // component of the packet's namespaced task_name (e.g. `public::pkg::wf::t`).
    // The public tenant rides as `tenant_id = None` in the packet, so deriving
    // from task_name (rather than `tenant_id.unwrap_or_default()` → "") is what
    // makes the Python tasks register under `public::…` instead of `::…`.
    let tenant = cloacina::parse_namespace(&packet.task_name)
        .map(|ns| ns.tenant_id)
        .unwrap_or_else(|_| packet.tenant_id.clone().unwrap_or_default());
    let runtime_for_load = runtime.clone();
    // load_workflow_package is synchronous + holds the GIL → run off the async
    // worker. We discard the LoadedPythonWorkflow (it may hold non-Send PyObjects)
    // and only care that the tasks registered into `runtime`.
    let result = tokio::task::spawn_blocking(move || {
        py.load_workflow_package(
            &archive,
            vendored_set.as_deref(),
            &staging,
            &tenant,
            &runtime_for_load,
        )
        .map(|_| ())
    })
    .await;

    match result {
        Ok(Ok(())) => {
            debug!(digest = %digest, "python package imported");
            Ok(())
        }
        Ok(Err(e)) => Err(cloacina_fleet_protocol::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: format!("python load: {}", e),
        }),
        Err(e) => Err(cloacina_fleet_protocol::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: format!("python load task panicked: {}", e),
        }),
    }
}
