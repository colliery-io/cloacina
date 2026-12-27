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

//! The trait of a backend that stores the package archives.

use async_trait::async_trait;

use crate::models::workflow_packages::StorageType;
use crate::registry::error::StorageError;

/// The trait of the binary storage backends.
///
/// `RegistryStorage` gives a simple key-value interface for workflow binary
/// data. A registry can use any backend that implements it: the database
/// (PostgreSQL or SQLite) or the filesystem.
///
/// # Implementation Notes
///
/// - Address the storage by content where possible.
/// - Verify the integrity of the binary data.
/// - Delete the data in the same atomic step as the metadata.
///
/// # Examples
///
/// ```rust,no_run
/// use cloacina::registry::RegistryStorage;
///
/// # async fn example(mut storage: impl RegistryStorage) -> Result<(), Box<dyn std::error::Error>> {
/// // Store binary data
/// let data = std::fs::read("workflow.so")?;
/// let id = storage.store_binary(data).await?;
///
/// // Retrieve binary data
/// if let Some(data) = storage.retrieve_binary(&id).await? {
///     println!("Retrieved {} bytes", data.len());
/// }
///
/// // Delete when no longer needed
/// storage.delete_binary(&id).await?;
/// # Ok(())
/// # }
/// ```
#[async_trait]
pub trait RegistryStorage: Send + Sync {
    /// Stores binary workflow data in the storage backend.
    ///
    /// # Arguments
    ///
    /// * `data` - The raw binary data, for example a `.cloacina` source archive
    ///
    /// # Returns
    ///
    /// * `Ok(String)` - The unique identifier that gets the data back
    /// * `Err(StorageError)` - The store failed
    ///
    /// # Implementation Note
    ///
    /// The returned ID must work as a foreign key in the
    /// `workflow_packages` table.
    async fn store_binary(&mut self, data: Vec<u8>) -> Result<String, StorageError>;

    /// Gets binary workflow data from the storage.
    ///
    /// # Arguments
    ///
    /// * `id` - The unique identifier from `store_binary`
    ///
    /// # Returns
    ///
    /// * `Ok(Some(Vec<u8>))` - The binary data
    /// * `Ok(None)` - No data exists for the given ID
    /// * `Err(StorageError)` - The read failed
    async fn retrieve_binary(&self, id: &str) -> Result<Option<Vec<u8>>, StorageError>;

    /// Deletes binary workflow data from the storage.
    ///
    /// # Arguments
    ///
    /// * `id` - The unique identifier from `store_binary`
    ///
    /// # Returns
    ///
    /// * `Ok(())` - The delete succeeded, or the data did not exist
    /// * `Err(StorageError)` - The delete failed
    ///
    /// # Note
    ///
    /// An implementation must be idempotent. A delete of data that does not
    /// exist succeeds with no error.
    async fn delete_binary(&mut self, id: &str) -> Result<(), StorageError>;

    /// Returns the storage type of this backend.
    ///
    /// The registry records it in the `workflow_packages` metadata table. It
    /// tells where the binary data is.
    ///
    /// # Returns
    ///
    /// * `StorageType::Database` - Storage in the database (PostgreSQL, SQLite)
    /// * `StorageType::Filesystem` - Storage on the filesystem
    fn storage_type(&self) -> StorageType;
}
