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

//! The versions that a release before 0.16.0 stored (CLOACINA-T-1782).
//!
//! Such a version has no entry in the package catalog, and it does not run. The
//! reconciler does not load it, and cancels its executions that have not ended.
//! Its rows stay in the registry.

use std::collections::HashSet;

use tracing::warn;

use super::RegistryReconciler;
use crate::registry::error::RegistryError;
use crate::registry::traits::VersionBeforeCatalog;
use crate::registry::types::{WorkflowMetadata, WorkflowPackageId};

impl RegistryReconciler {
    /// Cancels the executions of each replaced version with no catalog entry.
    /// Gives the versions in service that have none.
    pub(super) async fn end_replaced_before_catalog(
        &self,
    ) -> Result<HashSet<WorkflowPackageId>, RegistryError> {
        let (replaced, live): (Vec<_>, Vec<_>) = self
            .registry
            .versions_before_catalog()
            .await?
            .into_iter()
            .partition(|version| version.replaced);
        for version in &replaced {
            self.cancel_runs_before_catalog(version, None).await;
        }
        Ok(live.into_iter().map(|version| version.id).collect())
    }

    /// Cancels the executions of a version in service with no catalog entry.
    /// Gives the error of its load. The next try of the load cancels again, so a
    /// cancel that failed is done then.
    pub(super) async fn refuse_before_catalog(&self, package: &WorkflowMetadata) -> RegistryError {
        let version = VersionBeforeCatalog {
            id: package.id,
            package_name: package.package_name.clone(),
            version: package.version.clone(),
            replaced: false,
        };
        // The name from the code of the package decides, as at a load.
        let described = match self.registry.get_package_description(package.id).await {
            Ok(stored) => stored.and_then(|stored| stored.document),
            Err(_) => None,
        };
        let workflow = described
            .map(|document| document.workflow_name)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| package.workflow_name.clone());
        self.cancel_runs_before_catalog(&version, Some(&workflow))
            .await;
        version.error()
    }

    async fn cancel_runs_before_catalog(
        &self,
        version: &VersionBeforeCatalog,
        workflow: Option<&str>,
    ) {
        let (name, number) = (&version.package_name, &version.version);
        let reason = format!("cancelled: {}", version.error());
        match self
            .registry
            .cancel_package_runs(name, number, workflow, &reason)
            .await
        {
            Ok(0) => {}
            Ok(cancelled) => warn!(
                package_name = %name,
                package_version = %number,
                cancelled_runs = cancelled,
                "cancelled the executions of a version from a release before 0.16.0"
            ),
            Err(e) => warn!(
                package_name = %name,
                package_version = %number,
                "could not cancel the executions of a version from a release before 0.16.0; \
                 it is tried again: {e}"
            ),
        }
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests;
