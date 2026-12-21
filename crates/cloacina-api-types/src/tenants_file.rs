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

//! The state of the tenants file: `GET /tenants-file` (CLOACINA-T-1515).

use serde::{Deserialize, Serialize};

/// The state of the tenants file, and what it declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TenantsFileStatus {
    /// True when this server runs with `--tenants-file`.
    pub configured: bool,
    /// The path of the file on the server that answers. Absent when the
    /// server has no tenants file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Seconds between two reads of the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_seconds: Option<u64>,
    /// The SHA-256 digest (hex) of the file at the last read of the server
    /// that answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_read_digest: Option<String>,
    /// The digest of the last applied file. Absent: the server applied no
    /// file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_digest: Option<String>,
    /// When the server applied that file (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_at: Option<String>,
    /// `applied`: the server applied the last file with no error.
    /// `refused`: the last file is not valid, and the last good file stays
    /// in force. `failed`: the server applied the last file, but some
    /// tenants failed; the server tries them again at the next read.
    /// `none`: the server read no file.
    pub outcome: String,
    /// The errors of a refused file, or the tenants that failed to apply.
    #[serde(default)]
    pub errors: Vec<String>,
    /// The digest of the file of `errors`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errors_digest: Option<String>,
    /// Each tenant and pool that a file declares or declared.
    #[serde(default)]
    pub declarations: Vec<TenantDeclarationInfo>,
}

/// A tenant or a pool that a tenants file declares or declared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TenantDeclarationInfo {
    /// The tenant.
    pub tenant_id: String,
    /// The pool. Absent: the row of the tenant itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// `declared`: the last applied file lists it. `undeclared`: the file
    /// does not list it. The server removes no undeclared tenant or pool.
    pub status: String,
    /// The digest of the file that last declared it. Absent for a pool that
    /// no file declared: a pool of a declared tenant that the file does not
    /// list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_digest: Option<String>,
    /// When a file first declared it (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_at: Option<String>,
    /// When its status last changed (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}
