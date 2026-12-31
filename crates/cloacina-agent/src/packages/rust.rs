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

//! The load of a Rust package: the library that the agent fetched, and the
//! `constructor!` nodes that it declares.

use std::sync::Arc;

use cloacina_fleet_protocol::{RefusalReason, WorkPacket};
use tracing::debug;

use super::providers::use_providers;
use crate::worker;

/// Loads a Rust cdylib package into `runtime` from the library file that the
/// agent fetched. Registers its tasks with the fidius-backed `TaskRegistrar`.
/// The load reads the library from its file, with no copy of its bytes in
/// memory: it runs under the task's memory limit (CLOACINA-T-1505).
pub(crate) async fn load_rust_cdylib(
    packet: &WorkPacket,
    package: &worker::PreparedPackage,
    runtime: &Arc<cloacina::Runtime>,
) -> std::result::Result<(), cloacina_fleet_protocol::AgentOutcome> {
    let artifact_path =
        package
            .library
            .as_ref()
            .ok_or_else(|| cloacina_fleet_protocol::AgentOutcome::Refused {
                reason: RefusalReason::ArtifactFetchFailed,
                message: "the package has no fetched library".to_string(),
            })?;
    if let Err(e) = std::fs::metadata(artifact_path) {
        return Err(cloacina_fleet_protocol::AgentOutcome::Refused {
            reason: RefusalReason::ArtifactFetchFailed,
            message: format!("read cached artifact {:?}: {}", artifact_path, e),
        });
    }
    let loader = cloacina::registry::loader::package_loader::PackageLoader::new().map_err(|e| {
        cloacina_fleet_protocol::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: format!("package loader init: {}", e),
        }
    })?;
    // The registrar and the loader open the library one time (CLOACINA-T-1758).
    let registrar =
        cloacina::registry::loader::TaskRegistrar::with_handle_cache(loader.handle_cache())
            .map_err(|e| cloacina_fleet_protocol::AgentOutcome::Refused {
                reason: RefusalReason::RuntimeLoadFailed,
                message: format!("task registrar init: {}", e),
            })?;
    let package_id = format!("agent_pkg_{}", packet.artifact.digest);
    let registered = registrar
        .register_package_tasks_from_file(
            &package_id,
            artifact_path,
            packet.tenant_id.as_deref(),
            runtime,
        )
        .await
        .map_err(|e| cloacina_fleet_protocol::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: format!("register_package_tasks: {}", e),
        })?;
    debug!(
        package_id = %package_id,
        registered = ?registered.iter().map(|n| n.to_string()).collect::<Vec<_>>(),
        "cdylib registered"
    );

    // CLOACINA-T-0838: resolve the package's `constructor!` node declarations —
    // the agent twin of the reconciler's Step 5b. Fail closed both ways: decls
    // with no bundled providers refuse the load (hermetic guarantee), and a
    // node that can't resolve refuses rather than surfacing later as a mystery
    // "task not registered".
    let decls = loader
        .extract_constructor_metadata_from_file(artifact_path)
        .await
        .map_err(|e| cloacina_fleet_protocol::AgentOutcome::Refused {
            reason: RefusalReason::RuntimeLoadFailed,
            message: format!("extract constructor metadata: {}", e),
        })?;
    if !decls.is_empty() {
        let staged = use_providers(&package.providers).map_err(|e| {
            cloacina_fleet_protocol::AgentOutcome::Refused {
                reason: RefusalReason::RuntimeLoadFailed,
                message: e,
            }
        })?;
        if staged == 0 {
            return Err(cloacina_fleet_protocol::AgentOutcome::Refused {
                reason: RefusalReason::RuntimeLoadFailed,
                message: format!(
                    "package declares {} constructor node(s) but the server has NO bundled \
                     providers for it — rebuild the package so the compiler bundles each \
                     `from` provider (CLOACI-T-0836)",
                    decls.len()
                ),
            });
        }
        // Namespace components come from the dispatched task's namespace so the
        // registered nodes match what the scheduler will look up.
        let ns = cloacina::parse_namespace(&packet.task_name).map_err(|e| {
            cloacina_fleet_protocol::AgentOutcome::Failure {
                message: format!("parse_namespace({}): {}", packet.task_name, e),
                classification: cloacina_fleet_protocol::FailureClassification::Validation,
                retry_hint: None,
            }
        })?;
        resolve_agent_constructor_nodes(decls, &ns.tenant_id, &ns.package_name, runtime)
            .await
            .map_err(|e| cloacina_fleet_protocol::AgentOutcome::Refused {
                reason: RefusalReason::RuntimeLoadFailed,
                message: e,
            })?;
    }
    Ok(())
}

/// CLOACINA-T-0838: resolves each declared `constructor!` node against the
/// staged providers, and registers it into the runtime of the package. This
/// is the agent twin of the reconciler's `step_load_constructor_nodes`. The
/// namespace parts (tenant/package/workflow) come from the declaration and
/// the namespace of the dispatched task, as the scheduler dispatches them.
async fn resolve_agent_constructor_nodes(
    decls: Vec<cloacina::cloacina_workflow_plugin::ConstructorPackageMetadata>,
    tenant: &str,
    package_name: &str,
    runtime: &Arc<cloacina::Runtime>,
) -> std::result::Result<(), String> {
    use cloacina::TaskNamespace;
    use cloacina::registry::loader::grants::GrantSpec;
    use cloacina::registry::loader::load_constructor_node;

    for decl in decls {
        let namespace = TaskNamespace::new(tenant, package_name, &decl.workflow, &decl.id);
        let dependencies: Vec<TaskNamespace> = decl
            .dependencies
            .iter()
            .map(|dep| TaskNamespace::new(tenant, package_name, &decl.workflow, dep))
            .collect();
        let grants = GrantSpec::from_pairs(decl.grants.clone());
        // Config values crossed the FFI wire JSON-encoded (bincode can't carry
        // `serde_json::Value`); parse each back before binding.
        let config: Vec<(String, serde_json::Value)> = decl
            .config
            .iter()
            .map(|(k, raw)| {
                serde_json::from_str(raw)
                    .map(|v| (k.clone(), v))
                    .map_err(|e| {
                        format!(
                            "constructor node '{}': config value for '{}' is not valid JSON \
                         ({raw}): {e}",
                            decl.id, k
                        )
                    })
            })
            .collect::<Result<_, _>>()?;

        let (node_id, from, constructor) = (decl.id.clone(), decl.from.clone(), decl.constructor);
        // wasmtime compilation is blocking work; hop off the async executor.
        let node = tokio::task::spawn_blocking(move || {
            load_constructor_node(&node_id, &from, &constructor, config, dependencies, grants)
        })
        .await
        .map_err(|e| format!("constructor node '{}' load join: {}", decl.id, e))?
        .map_err(|e| {
            format!(
                "resolve constructor node '{}' (from = '{}'): {}",
                decl.id, decl.from, e
            )
        })?;

        runtime.register_task(namespace.clone(), move || node.clone());
        debug!(namespace = %namespace, "registered packaged constructor node (agent)");
    }
    Ok(())
}
