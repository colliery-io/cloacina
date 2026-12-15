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

//! API key management types.

use serde::{Deserialize, Serialize};

/// The role of an API key: a named set of permissions, fixed in the server.
///
/// - `read`: list and inspect.
/// - `write`: `read`, plus upload, run and operate.
/// - `admin`: `write`, plus keys, accounts, secrets, the audit record and the
///   fleet size of its tenant.
/// - `agent`: act as an agent, and nothing else.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum KeyRole {
    /// All of `write`, plus keys, accounts, secrets, the audit record and the
    /// fleet size of its tenant.
    Admin,
    /// All of `read`, plus upload, run and operate.
    Write,
    /// List and inspect.
    Read,
    /// Act as an agent, and nothing else.
    Agent,
}

impl KeyRole {
    /// The role as the server writes it: `admin`, `write`, `read` or `agent`.
    pub fn as_str(&self) -> &'static str {
        match self {
            KeyRole::Admin => "admin",
            KeyRole::Write => "write",
            KeyRole::Read => "read",
            KeyRole::Agent => "agent",
        }
    }
}

/// Request body for `POST /auth/keys` and `POST /tenants/{tenant_id}/keys`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreateKeyRequest {
    /// The name of the key. It helps a person to find the key in the key list
    /// and in the audit record.
    pub name: String,
    /// Required. The server refuses a request with no role with 400: it does
    /// not choose a role for the caller.
    pub role: KeyRole,
    /// `POST /auth/keys` only: make a platform admin key (no tenant, role
    /// `admin`, the platform admin flag). Needs `role: admin`. The tenant
    /// route refuses `true` with 400.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub platform_admin: bool,
    /// Optional. When the key expires, as an RFC 3339 timestamp in the
    /// future (for example `2027-01-31T00:00:00Z`). After that time, the
    /// server refuses the key with 401 `key_expired`. Not set: the key does
    /// not expire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Optional. The highest priority the key may set, 0 (the highest) to 10.
    /// Not set: the default of its role (`write` 5, `admin` 0). It cannot be
    /// better than the limit of the caller (403). The server refuses it on a
    /// `read` or `agent` key (400).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_priority: Option<u8>,
}

/// Request body for `PATCH /tenants/{tenant_id}/keys/{key_id}`:
/// the highest priority the key may set.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct UpdateKeyRequest {
    /// 0 (the highest) to 10; `null` clears it, and the key has the default
    /// of its role again. It cannot be better than the limit of the caller
    /// (403). The server refuses it on a `read` or `agent` key (400).
    pub max_priority: Option<u8>,
}

/// `201 Created` body for a new API key. The server returns the plaintext
/// `key` exactly once; a client cannot get it again.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct KeyCreatedResponse {
    /// Key UUID.
    pub id: String,
    /// The name of the key.
    pub name: String,
    /// One-time plaintext API key.
    pub key: String,
    /// Role string: `read` | `write` | `admin` | `agent`.
    pub permissions: String,
    /// Tenant scope; `null` for global keys.
    pub tenant_id: Option<String>,
    /// Platform admin flag. Only `POST /auth/keys` with
    /// `platform_admin: true`, and the bootstrap, set it.
    pub is_admin: bool,
    /// RFC 3339 timestamp.
    pub created_at: String,
    /// When the key expires (RFC 3339); `null`: it does not expire.
    #[serde(default)]
    pub expires_at: Option<String>,
    /// The highest priority the key may set; `null`: the default of its
    /// role.
    #[serde(default)]
    pub max_priority: Option<u8>,
}

/// One row in the key list (`GET /auth/keys`). No hashes or plaintext.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct KeyInfo {
    /// Key UUID.
    pub id: String,
    /// The name of the key.
    pub name: String,
    /// Role string: `read` | `write` | `admin` | `agent`.
    pub permissions: String,
    /// Tenant scope; `null` for global keys.
    pub tenant_id: Option<String>,
    /// `true` for a platform admin key.
    pub is_admin: bool,
    /// RFC 3339 timestamp.
    pub created_at: String,
    /// `true` after a revoke of the key. The server refuses a revoked key.
    pub revoked: bool,
    /// When the key expires (RFC 3339); `null`: it does not expire. The
    /// keys the Kubernetes actuator mints for agents expire.
    #[serde(default)]
    pub expires_at: Option<String>,
    /// The highest priority the key may set; `null`: the default of its
    /// role.
    #[serde(default)]
    pub max_priority: Option<u8>,
}

/// `DELETE /auth/keys/{key_id}` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct KeyRevokedResponse {
    /// Always `"revoked"`.
    pub status: String,
    /// UUID of the revoked key.
    pub id: String,
}

/// `POST /auth/ws-ticket` response: a single-use, short-lived ticket for the
/// auth of a WebSocket upgrade. It keeps long-lived API keys out of URLs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct WsTicketResponse {
    /// The single-use ticket. Give it as the `token` query parameter of the
    /// WebSocket upgrade.
    pub ticket: String,
    /// How many seconds the ticket stays valid. The server gives 60.
    pub expires_in_seconds: u64,
}
