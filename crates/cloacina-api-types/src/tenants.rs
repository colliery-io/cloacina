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

//! Tenant management types.

use serde::{Deserialize, Serialize};

/// Request body for `POST /tenants`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreateTenantRequest {
    /// Tenant name. It is also the schema name and the database username.
    /// Use only ASCII letters, digits and underscores.
    pub name: String,
    /// Optional operator-facing description.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional password (auto-generated if absent).
    #[serde(default)]
    pub password: Option<String>,
}

/// `201 Created` body for a new tenant. It does not contain the password or
/// the connection string, so that no credential leaks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TenantCreatedResponse {
    /// The name of the tenant. It is also the schema name.
    pub name: String,
    /// The database user of the tenant.
    pub username: String,
    /// The description from the request.
    pub description: Option<String>,
}

/// `DELETE /tenants/{schema_name}` response: the report of the teardown.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TenantRemovedResponse {
    /// Always `"removed"`.
    pub status: String,
    /// The name of the tenant that the call removed.
    pub schema_name: String,
    /// Number of active API keys that the teardown revoked.
    pub revoked_keys: usize,
    /// `true` when the server had a runner for the tenant and stopped it.
    pub runner_evicted: bool,
    /// `true` when the server had a database connection of the tenant in its
    /// cache and removed it.
    pub db_cache_evicted: bool,
}

/// Who owns the declared fields of a tenant or a pool (CLOACINA-T-1516).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum ManagedBy {
    /// The tenants file declares it. The API refuses writes to its declared
    /// fields with `409 declared_in_tenants_file`.
    File,
    /// The API manages it.
    #[default]
    Api,
}

/// One row in the tenant list (`GET /tenants`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TenantSummary {
    /// The name of the tenant.
    pub name: String,
    /// `file`: the tenants file declares the tenant. `api`: the API manages
    /// it. An answer of an older server has no such field: it decodes as
    /// `api`.
    #[serde(default)]
    pub managed_by: ManagedBy,
    /// When the tenants file stopped listing the tenant (RFC 3339). Absent
    /// when a file declares it now, or when no file ever declared it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undeclared_at: Option<String>,
}

/// The settings of a tenant: `GET` and `PATCH /tenants/{tenant_id}/settings`
/// (CLOACINA-T-1372).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TenantSettingsInfo {
    /// The tenant of the settings.
    pub tenant_id: String,
    /// Refuse at upload a package whose `[metadata] source` has
    /// `dirty = true` (`400 dirty_package`). Default false.
    pub refuse_dirty_packages: bool,
}

/// The priority limit of a tenant: `GET`, `PUT` and
/// `DELETE /tenants/{tenant_id}/limits/priority` (CLOACINA-T-1813).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TenantPriorityLimitInfo {
    /// The tenant of the limit.
    pub tenant_id: String,
    /// The best priority that the work of the tenant can have, 0 to 10. 0 is
    /// the best priority, so 0 is no limit.
    pub max_priority: u8,
}

/// Request body for `PUT /tenants/{tenant_id}/limits/priority`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct SetTenantPriorityLimitRequest {
    /// The best priority that the work of the tenant can have, 0 to 10. 0 is
    /// no limit.
    pub max_priority: u8,
}

/// Request body for `PATCH /tenants/{tenant_id}/settings`. A field that the
/// request does not give keeps its value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct UpdateTenantSettingsRequest {
    /// Refuse at upload a package whose `[metadata] source` has
    /// `dirty = true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refuse_dirty_packages: Option<bool>,
}
