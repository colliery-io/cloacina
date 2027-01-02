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

//! The types of the tenants file, `apiVersion: cloacina.io/v1`,
//! `kind: Tenants` (CLOACINA-T-1512).
//!
//! Each type refuses an unknown field. A pool body is
//! [`AgentPoolSettings`], the body of `PUT /v1/tenants/{tenant_id}/pools/{pool}`
//! and of `cloacinactl tenant pool set --file`. Thus one pool body works in
//! the three places.
//!
//! The types derive `utoipa::ToSchema`. Thus a test can make the JSON
//! schema of the file from them, and compare it with the chart's schema.

use std::collections::BTreeMap;

use cloacina_api_types::AgentPoolSettings;
use serde::{Deserialize, Serialize};

/// The value of `apiVersion` that this server reads.
pub const API_VERSION: &str = "cloacina.io/v1";

/// The value of `kind`.
pub const KIND: &str = "Tenants";

/// The tenants file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TenantsFile {
    /// Always [`API_VERSION`].
    #[serde(rename = "apiVersion")]
    pub api_version: String,
    /// Always [`KIND`].
    pub kind: String,
    /// A file with no tenant is valid only with `allow_empty: true`. Thus a
    /// file that lost its tenants by mistake does not mark every tenant as
    /// not declared.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_empty: bool,
    /// The tenants. A name appears once.
    #[serde(default)]
    pub tenants: Vec<TenantEntry>,
}

/// One tenant of the file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TenantEntry {
    /// The tenant name: its schema, its database user, the suffix of its
    /// Kubernetes namespace. The rules of `POST /v1/tenants` apply.
    pub name: String,
    /// The tenant's agent limit: the max of the pool `default`
    /// (`POST /v1/tenants/{tenant_id}/limits`). Absent: the server-wide
    /// default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_agents: Option<u32>,
    /// Refuse at upload a package whose source is dirty
    /// (`PATCH /v1/tenants/{tenant_id}/settings`). Absent: `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refuse_dirty_packages: Option<bool>,
    /// The best priority that the work of the tenant can have, 0 to 10
    /// (`PUT /v1/tenants/{tenant_id}/limits/priority`). 0, or absent: no
    /// limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_priority: Option<u8>,
    /// The pools, by name. The body of each is the body of
    /// `PUT /v1/tenants/{tenant_id}/pools/{pool}`. `default` may be absent:
    /// then it runs on the server-wide defaults.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pools: BTreeMap<String, AgentPoolSettings>,
    /// The Kubernetes Secrets that named packages of the tenant get.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflow_secrets: Vec<WorkflowSecret>,
    /// The people of the tenant, by email (design CLOACINA-D-0023, note
    /// n-3). An email appears once per tenant.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<TenantMember>,
}

/// A person of a tenant. A sign-in through the IdP with this email, and
/// `email_verified` true, gets the role in the tenant.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TenantMember {
    /// The email address. Compared without case.
    pub email: String,
    /// `read`, `write` or `admin`: the roles of an OIDC rule.
    pub role: String,
    /// The highest priority the person may set, 0 to 10, as the third field
    /// of an OIDC rule. Absent: no limit of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_priority: Option<u8>,
}

/// A workflow secret: a Kubernetes Secret of the tenant namespace, handed
/// to the tasks of the named packages. It holds no value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowSecret {
    /// The name that tasks read with `ctx.secret(name)`. A DNS-1123 label,
    /// once per tenant.
    pub name: String,
    /// The name of the Kubernetes Secret in the tenant namespace.
    pub secret: String,
    /// The packages whose tasks get the secret. At least one.
    pub packages: Vec<String>,
}
