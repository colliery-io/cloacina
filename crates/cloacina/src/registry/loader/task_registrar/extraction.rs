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

use super::TaskRegistrar;
use super::types::{OwnedTaskMetadata, OwnedTaskMetadataCollection};
use crate::registry::error::LoaderError;
use crate::registry::loader::package_loader::LibrarySource;

impl TaskRegistrar {
    /// Extract task metadata from a library through the fidius-host plugin API.
    ///
    /// The handle cache opens the library and checks its plugin interface
    /// version. Then the function calls `get_task_metadata` (method index 0).
    ///
    /// It returns an `OwnedTaskMetadataCollection`. Its values own their data, so
    /// no raw pointer stays after the function returns.
    pub(super) async fn extract_task_metadata_from_library(
        &self,
        library: LibrarySource<'_>,
    ) -> Result<OwnedTaskMetadataCollection, LoaderError> {
        let handle = self
            .handle_cache
            .open(library, crate::fleet::PLUGIN_INTERFACE_VERSION)?;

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
