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

//! Database models for workflow package metadata.
//!
//! This module defines domain structures for workflow package metadata.
//! These are API-level types. The DAL models in `dal::unified::models` do the
//! database storage on both backends.

#[cfg(any(test, feature = "test-support"))]
use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use serde::{Deserialize, Serialize};

/// Storage type for workflow binary data.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum StorageType {
    /// Binary stored in workflow_registry database table
    Database,
    /// Binary stored on filesystem at {storage_dir}/{registry_id}.so
    Filesystem,
}

impl StorageType {
    /// Returns the text form of the storage type: `database` or `filesystem`.
    pub fn as_str(&self) -> &'static str {
        match self {
            StorageType::Database => "database",
            StorageType::Filesystem => "filesystem",
        }
    }
}

impl std::str::FromStr for StorageType {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_lowercase().as_str() {
            "filesystem" => StorageType::Filesystem,
            _ => StorageType::Database, // Default to database for backward compatibility
        })
    }
}

impl std::fmt::Display for StorageType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// Domain model for workflow package metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg(any(test, feature = "test-support"))]
pub struct WorkflowPackage {
    /// The id of the package row.
    pub id: UniversalUuid,
    /// The id of the registry entry of the package binary.
    pub registry_id: UniversalUuid,
    /// The name of the package.
    pub package_name: String,
    /// The version of the package.
    pub version: String,
    /// The description of the package, when it has one.
    pub description: Option<String>,
    /// The author of the package, when it has one.
    pub author: Option<String>,
    /// The metadata of the package, as text.
    pub metadata: String,
    /// Where the package binary is: in the database or on the file system.
    pub storage_type: StorageType,
    /// The time of the creation of the row.
    pub created_at: UniversalTimestamp,
    /// The time of the last update of the row.
    pub updated_at: UniversalTimestamp,
    /// The tenant id of the package, or `None` when it has no tenant.
    pub tenant_id: Option<String>,
    /// The digest of the package content.
    pub content_hash: String,
    /// The `superseded` flag. An active package has `false` here and
    /// `build_status` `success`.
    pub superseded: bool,
    /// The bytes of the compiled package, when the row holds them.
    pub compiled_data: Option<Vec<u8>>,
    /// The compile status as text: `pending`, `building`, `success` or `failed`.
    pub build_status: String,
    /// The error of the last compile, when it failed.
    pub build_error: Option<String>,
    /// The time at which a compiler claimed the compile, when one did.
    pub build_claimed_at: Option<UniversalTimestamp>,
    /// The time at which the compile ended, when it did.
    pub compiled_at: Option<UniversalTimestamp>,
}
