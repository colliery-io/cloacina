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

//! Where a registry keeps the package archives.

use fidius_catalog::{BlobStore, FileBlobStore};

use crate::dal::unified::package_catalog::PackageBlobStore;
use crate::models::workflow_packages::StorageType;

/// A blob store that a registry can keep its package archives in, by digest:
/// [`PackageBlobStore`] for the database, or [`FileBlobStore`] for a folder.
pub trait RegistryStorage: BlobStore + Clone + 'static {
    /// What the row of a package says about the place of its archive.
    fn storage_type(&self) -> StorageType;
}

impl RegistryStorage for PackageBlobStore {
    fn storage_type(&self) -> StorageType {
        StorageType::Database
    }
}

impl RegistryStorage for FileBlobStore {
    fn storage_type(&self) -> StorageType {
        StorageType::Filesystem
    }
}
