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

//! Tenant secrets API types.
//!
//! **Reads give metadata only (REQ-002 / NFR-001).** The plaintext field
//! *values* of a secret NEVER cross this wire on a read. Values show only in
//! the request body of create and rotate ([`CreateSecretRequest`] /
//! [`RotateSecretRequest`]). Each response ([`SecretMetadataResponse`])
//! carries only names and timestamps. The list gives a workflow secret of
//! the tenants file with `kind: "kubernetes"`, its Kubernetes Secret and its
//! packages: names only.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Request body for `POST /v1/tenants/{tenant_id}/secrets` — create a secret.
///
/// `fields` is the `{field_name: value}` map. The values are write-only: the
/// server encrypts them at rest, and no read endpoint returns them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreateSecretRequest {
    /// The name of the secret (unique in the tenant).
    pub name: String,
    /// The `{field: value}` map. Values are write-only.
    pub fields: BTreeMap<String, String>,
}

/// Request body to rotate a secret: `PUT /v1/tenants/{tenant_id}/secrets/{name}`.
///
/// Replaces the field map of the secret in place. Secrets have no versions.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RotateSecretRequest {
    /// The new `{field: value}` map. Values are write-only.
    pub fields: BTreeMap<String, String>,
}

/// Metadata view of a secret: the ONLY shape that a read returns. It carries
/// names and timestamps, and **never** a plaintext or ciphertext value.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SecretMetadataResponse {
    /// Secret UUID.
    pub id: String,
    /// The name of the secret.
    pub name: String,
    /// The declared field names (no values).
    pub field_names: Vec<String>,
    /// RFC 3339 timestamp.
    pub created_at: String,
    /// RFC 3339 timestamp.
    pub updated_at: String,
    /// Where the value is (CLOACINA-T-1518). `stored`: the tenant secret
    /// store, which this API writes. `kubernetes`: a workflow secret of the
    /// tenants file, a Kubernetes Secret that the agent reads from its
    /// mount. An answer of an older server has no field: `stored`.
    #[serde(default = "stored_kind")]
    pub kind: String,
    /// `kubernetes` only: the name of the Kubernetes Secret in the tenant
    /// namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub k8s_secret: Option<String>,
    /// `kubernetes` only: the packages whose tasks get the secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packages: Option<Vec<String>>,
}

/// The `kind` of a secret of the tenant secret store.
pub const SECRET_KIND_STORED: &str = "stored";
/// The `kind` of a workflow secret of the tenants file.
pub const SECRET_KIND_KUBERNETES: &str = "kubernetes";

fn stored_kind() -> String {
    SECRET_KIND_STORED.to_string()
}

/// `DELETE /v1/tenants/{tenant_id}/secrets/{name}` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SecretDeletedResponse {
    /// Always `"deleted"`.
    pub status: String,
    /// The name of the deleted secret.
    pub name: String,
}
