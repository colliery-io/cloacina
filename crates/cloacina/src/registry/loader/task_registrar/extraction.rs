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

//! Extraction of task metadata from dynamic libraries through fidius-host.

use tokio::fs;

use super::TaskRegistrar;
use super::types::{OwnedTaskMetadata, OwnedTaskMetadataCollection};
use crate::registry::error::LoaderError;
use crate::registry::loader::package_loader::get_library_extension;

impl TaskRegistrar {
    /// Extract task metadata from a library through the fidius-host plugin API.
    ///
    /// The function writes the package data to a temporary file and loads it
    /// with `load_native_library`. It checks the plugin interface version of the
    /// library. Then it calls `get_task_metadata` (method index 0) through a
    /// `PluginHandle`.
    ///
    /// It returns an `OwnedTaskMetadataCollection`. Its values own their data, so
    /// no raw pointer stays after the function returns.
    pub(super) async fn extract_task_metadata_from_library(
        &self,
        package_data: &[u8],
    ) -> Result<OwnedTaskMetadataCollection, LoaderError> {
        // Write package to temporary file with the correct platform extension
        let library_extension = get_library_extension();
        let temp_path = self.temp_dir.path().join(format!(
            "tasks_{}.{}",
            uuid::Uuid::new_v4(),
            library_extension
        ));
        fs::write(&temp_path, package_data)
            .await
            .map_err(|e| LoaderError::FileSystem {
                path: temp_path.to_string_lossy().to_string(),
                error: e.to_string(),
            })?;

        // Load via fidius-host — validates magic, ABI version, wire format, etc.
        let loaded = crate::registry::loader::load_native_library(&temp_path).map_err(
            |e: crate::registry::loader::NativeLoadError| LoaderError::LibraryLoad {
                path: temp_path.to_string_lossy().to_string(),
                error: e.to_string(),
            },
        )?;

        let plugin =
            loaded
                .plugins
                .into_iter()
                .next()
                .ok_or_else(|| LoaderError::MetadataExtraction {
                    reason: "Plugin library contains no plugins".to_string(),
                })?;
        // CLOACINA-T-1085: no call into a library of another interface.
        crate::registry::loader::package_loader::check_loaded_interface(&plugin, &temp_path)?;

        let handle = fidius_host::PluginHandle::from_loaded(plugin);

        let metadata: cloacina_workflow_plugin::PackageTasksMetadata = handle
            .call_method(cloacina_workflow_plugin::METHOD_GET_TASK_METADATA, &())
            .map_err(|e| LoaderError::MetadataExtraction {
                reason: format!("Failed to call get_task_metadata: {}", e),
            })?;

        // Convert PackageTasksMetadata → OwnedTaskMetadataCollection
        let task_count = metadata.tasks.len();
        let tasks: Vec<OwnedTaskMetadata> = metadata
            .tasks
            .into_iter()
            .map(|t| OwnedTaskMetadata {
                placement: t.placement(),
                local_id: t.id,
                dependencies_json: serde_json::to_string(&t.dependencies)
                    .unwrap_or_else(|_| "[]".to_string()),
                trigger_rules_json: t.trigger_rules,
                requires_handle: t.requires_handle,
                retry_policy_json: t.retry_policy,
                timeout_seconds: t.timeout_seconds,
            })
            .collect();

        // Keep handle alive to prevent dlclose — inventory linked-list corruption
        if let Ok(mut cache) = self.handle_cache.lock() {
            cache.push(handle);
        }

        tracing::debug!(
            "Extracted metadata via fidius: package={}, workflow={}, task_count={}",
            metadata.package_name,
            metadata.workflow_name,
            task_count
        );

        Ok(OwnedTaskMetadataCollection {
            workflow_name: metadata.workflow_name,
            package_name: metadata.package_name,
            tasks,
        })
    }
}
