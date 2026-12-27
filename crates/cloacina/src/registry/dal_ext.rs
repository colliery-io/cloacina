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

//! The methods of the data access layer that need the package registry, as
//! extension traits.

use async_trait::async_trait;
use uuid::Uuid;

use crate::dal::DAL;
use crate::dal::unified::workflow_packages::WorkflowPackagesDAL;
use crate::registry::error::RegistryError;
use crate::registry::package_description::PackageDescription;
use crate::registry::traits::RegistryStorage;
use crate::registry::workflow_registry::WorkflowRegistryImpl;

/// Makes a workflow registry from a [`DAL`].
pub trait RegistryDal {
    /// Creates a workflow registry implementation with the given storage backend.
    ///
    /// # Arguments
    ///
    /// * `storage` - A storage backend implementing `RegistryStorage`
    ///
    /// # Panics
    ///
    /// Panics if the function cannot create the workflow registry.
    /// Use [`try_workflow_registry`](Self::try_workflow_registry) for fallible construction.
    fn workflow_registry<S: RegistryStorage + 'static>(
        &self,
        storage: S,
    ) -> WorkflowRegistryImpl<S>;

    /// Creates a workflow registry implementation with the given storage backend.
    ///
    /// This is the fallible version of [`workflow_registry`](Self::workflow_registry).
    ///
    /// # Arguments
    ///
    /// * `storage` - A storage backend implementing `RegistryStorage`
    ///
    /// # Errors
    ///
    /// Returns an error if the function cannot initialize the workflow registry.
    fn try_workflow_registry<S: RegistryStorage + 'static>(
        &self,
        storage: S,
    ) -> Result<WorkflowRegistryImpl<S>, RegistryError>;
}

impl RegistryDal for DAL {
    fn workflow_registry<S: RegistryStorage + 'static>(
        &self,
        storage: S,
    ) -> WorkflowRegistryImpl<S> {
        self.try_workflow_registry(storage)
            .expect("Failed to create workflow registry")
    }

    fn try_workflow_registry<S: RegistryStorage + 'static>(
        &self,
        storage: S,
    ) -> Result<WorkflowRegistryImpl<S>, RegistryError> {
        WorkflowRegistryImpl::new(storage, self.database.clone())
    }
}

/// What fleet dispatch reads from the task of one package version
/// (CLOACINA-T-1146).
#[derive(Debug, Clone, PartialEq)]
pub struct VersionTaskSettings {
    /// The task's retry policy.
    pub retry_policy: cloacina_workflow::RetryPolicy,
    /// The task's own time limit. `None`: the executor's limit.
    pub timeout: Option<std::time::Duration>,
    /// The task's pool, requests, inline mark and priorities.
    pub placement: cloacina_workflow::TaskPlacement,
}

/// Reads the settings of a task from the package row of its version.
#[async_trait]
pub trait PackageTaskSettings {
    /// The retry policy, time limit and placement of the task `task_id` in
    /// the package row `package_id`, from the metadata document on the row
    /// (CLOACINA-T-1146). Fleet dispatch reads them for the pinned version of
    /// an execution.
    ///
    /// Returns `Ok(None)` in three cases: the row has no document, the document
    /// does not parse, or the document does not list the task. The caller then
    /// uses the loaded task. Returns an error when the row does not exist.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    /// Returns `RegistryError::Internal` when no row has the id `package_id`.
    async fn task_settings_in_version(
        &self,
        package_id: Uuid,
        task_id: &str,
    ) -> Result<Option<VersionTaskSettings>, RegistryError>;
}

#[async_trait]
impl PackageTaskSettings for WorkflowPackagesDAL<'_> {
    async fn task_settings_in_version(
        &self,
        package_id: Uuid,
        task_id: &str,
    ) -> Result<Option<VersionTaskSettings>, RegistryError> {
        let Some(document) = self
            .metadata_document(package_id)
            .await?
            .and_then(|json| serde_json::from_str::<PackageDescription>(&json).ok())
        else {
            return Ok(None);
        };
        Ok(document
            .tasks
            .into_iter()
            .find(|t| t.id == task_id)
            .map(|t| VersionTaskSettings {
                placement: t.placement(),
                timeout: t.timeout_seconds.map(std::time::Duration::from_secs),
                retry_policy: t.retry_policy,
            }))
    }
}
