/*
 *  Copyright 2027 Colliery Software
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

//! The catalog index for one operation of the registry.
//!
//! The catalog of fidius checks and stores the bytes, and then calls its
//! index. The registry must change its own rows in the same transaction. So it
//! gives the catalog a [`StepIndex`]. The steps of the operation take the place
//! of some calls. Each other call goes to the plain index.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use fidius_catalog::{
    Build, CatalogError, CatalogIndex, Digest, Entry, Listed, Name, Package, PackageId, Published,
    Versioning,
};
use parking_lot::Mutex;

use crate::dal::unified::package_catalog::PackageIndex;
use crate::database::Database;
use crate::registry::error::RegistryError;

/// The error of an operation that a [`CatalogError`] cannot carry.
#[derive(Clone, Default)]
pub(super) struct Failure(Arc<Mutex<Option<RegistryError>>>);

impl Failure {
    /// Keeps `error` for the caller, and gives an error for the catalog.
    pub(super) fn set(&self, error: RegistryError) -> CatalogError {
        let text = error.to_string();
        *self.0.lock() = Some(error);
        CatalogError::storage("change the registry", std::io::Error::other(text))
    }

    pub(super) fn take(&self) -> Option<RegistryError> {
        self.0.lock().take()
    }
}

/// What an operation does in the place of the plain index.
#[async_trait]
pub(super) trait IndexSteps: Send + Sync {
    async fn publish(
        &self,
        plain: &PackageIndex,
        entry: &Entry,
    ) -> Result<Published, CatalogError> {
        plain.publish(entry).await
    }

    async fn resolve(
        &self,
        plain: &PackageIndex,
        namespace: &Name,
        name: &Name,
        version: Option<&Name>,
    ) -> Result<Entry, CatalogError> {
        plain.resolve(namespace, name, version).await
    }

    async fn add_build(
        &self,
        plain: &PackageIndex,
        id: &PackageId,
        build: &Build,
    ) -> Result<(), CatalogError> {
        plain.add_build(id, build).await
    }
}

/// A [`PackageIndex`] with the steps of one operation.
pub(super) struct StepIndex<S> {
    plain: PackageIndex,
    steps: S,
}

impl<S: IndexSteps> StepIndex<S> {
    pub(super) fn new(database: &Database, steps: S) -> Self {
        Self {
            plain: PackageIndex::new(database.clone()),
            steps,
        }
    }
}

#[async_trait]
impl<S: IndexSteps> CatalogIndex for StepIndex<S> {
    async fn publish(&self, entry: &Entry) -> Result<Published, CatalogError> {
        self.steps.publish(&self.plain, entry).await
    }

    async fn add_build(&self, id: &PackageId, build: &Build) -> Result<(), CatalogError> {
        self.steps.add_build(&self.plain, id, build).await
    }

    async fn resolve(
        &self,
        namespace: &Name,
        name: &Name,
        version: Option<&Name>,
    ) -> Result<Entry, CatalogError> {
        self.steps
            .resolve(&self.plain, namespace, name, version)
            .await
    }

    async fn list(&self, namespace: &Name) -> Result<Vec<Listed>, CatalogError> {
        self.plain.list(namespace).await
    }

    async fn activate(&self, id: &PackageId) -> Result<(), CatalogError> {
        self.plain.activate(id).await
    }

    async fn deactivate(&self, namespace: &Name, name: &Name) -> Result<(), CatalogError> {
        self.plain.deactivate(namespace, name).await
    }

    async fn remove(&self, id: &PackageId) -> Result<(), CatalogError> {
        self.plain.remove(id).await
    }

    async fn package(&self, namespace: &Name, name: &Name) -> Result<Package, CatalogError> {
        self.plain.package(namespace, name).await
    }

    async fn set_versioning(
        &self,
        namespace: &Name,
        name: &Name,
        versioning: Versioning,
    ) -> Result<(), CatalogError> {
        self.plain.set_versioning(namespace, name, versioning).await
    }

    async fn blobs_in_use(&self) -> Result<BTreeSet<Digest>, CatalogError> {
        self.plain.blobs_in_use().await
    }
}
