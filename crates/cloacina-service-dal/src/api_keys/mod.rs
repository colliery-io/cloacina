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

//! API key DAL — Postgres only.
//!
//! The server uses API keys for authentication. The table holds each key as
//! a SHA-256 hash, never as plaintext. This module gives the CRUD operations
//! of the `api_keys` table.

#[cfg(feature = "postgres")]
mod crud;

use super::DAL;
use cloacina::error::ValidationError;

/// Information about an API key (never includes the hash).
#[derive(Debug, Clone)]
pub struct ApiKeyInfo {
    pub id: uuid::Uuid,
    pub name: String,
    pub permissions: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub revoked: bool,
    pub tenant_id: Option<String>,
    pub is_admin: bool,
    /// CLOACINA-T-0792: minted-key expiry (`None` for manual keys = no expiry).
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    /// CLOACINA-T-0792: minted-key provenance (e.g. `oidc:<issuer>:<sub>` /
    /// `local:<account_id>`; `None` for manual keys).
    pub issued_via: Option<String>,
    /// CLOACINA-T-1123: the highest priority the key may set, 0 (the
    /// highest) to 10. `None`: the default of its role.
    pub max_priority: Option<u8>,
}

impl ApiKeyInfo {
    /// True when nobody has revoked the key and its expiry, if any, has not
    /// passed.
    pub fn is_live(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        !self.revoked && self.expires_at.is_none_or(|at| at > now)
    }

    /// The first key of the line of a renewed agent key (CLOACINA-T-1488): the
    /// key that the agent started with. `None` for each other key. Only
    /// [`ApiKeyDAL::renew_agent_key`] writes the origin that it reads.
    pub fn renewed_from(&self) -> Option<uuid::Uuid> {
        self.issued_via
            .as_deref()
            .and_then(|via| via.strip_prefix(RENEWED_AGENT_KEY))
            .and_then(|id| uuid::Uuid::parse_str(id).ok())
    }
}

/// The answer of [`ApiKeyDAL::revoke_key_keeping_platform_admin`]
/// (CLOACINA-T-1065).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevokeOutcome {
    /// The key was live, and the call revoked it.
    Revoked,
    /// No such key, or an earlier call revoked it.
    NotFound,
    /// The key is the last live platform admin key: the call does not revoke it.
    LastPlatformAdmin,
}

/// The start of `issued_via` of a renewed agent key (CLOACINA-T-1488). The id
/// of the first key of the line follows.
const RENEWED_AGENT_KEY: &str = "agent_key:";

/// The role of the key of an agent.
pub(crate) const AGENT_ROLE: &str = "agent";

/// Refuse a key of role `agent` with no tenant (CLOACINA-T-1118). An agent
/// registers in the tenant of its key. An agent with no tenant serves no
/// tenant's work. The only code that writes an `api_keys` row calls it,
/// through [`ApiKeyDAL::create_key`] and [`ApiKeyDAL::mint_key`]. So no route
/// can make such a key.
pub(crate) fn check_key_scope(tenant_id: Option<&str>, role: &str) -> Result<(), ValidationError> {
    if role == AGENT_ROLE && tenant_id.is_none() {
        return Err(ValidationError::ExecutionFailed {
            message: "a key of role `agent` needs a tenant".to_string(),
        });
    }
    Ok(())
}

/// DAL for API key operations. Postgres only.
#[derive(Clone)]
pub struct ApiKeyDAL<'a> {
    dal: &'a DAL,
}

impl<'a> ApiKeyDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// Create a new API key record.
    #[cfg(feature = "postgres")]
    pub async fn create_key(
        &self,
        key_hash: &str,
        name: &str,
        tenant_id: Option<&str>,
        is_admin: bool,
        role: &str,
    ) -> Result<ApiKeyInfo, ValidationError> {
        crud::create_key(
            self.dal, key_hash, name, tenant_id, is_admin, role, None, None,
        )
        .await
    }

    /// [`Self::create_key_expiring`] with the highest priority the key may
    /// set (CLOACINA-T-1123). `None`: the default of its role.
    #[cfg(feature = "postgres")]
    #[allow(clippy::too_many_arguments)]
    pub async fn create_key_limited(
        &self,
        key_hash: &str,
        name: &str,
        tenant_id: Option<&str>,
        is_admin: bool,
        role: &str,
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
        max_priority: Option<u8>,
    ) -> Result<ApiKeyInfo, ValidationError> {
        crud::create_key(
            self.dal,
            key_hash,
            name,
            tenant_id,
            is_admin,
            role,
            expires_at,
            max_priority,
        )
        .await
    }

    /// Set or clear the highest priority a key may set (CLOACINA-T-1123).
    /// False when no unrevoked key has the id.
    #[cfg(feature = "postgres")]
    pub async fn set_max_priority(
        &self,
        id: uuid::Uuid,
        max_priority: Option<u8>,
    ) -> Result<bool, ValidationError> {
        crud::set_max_priority(self.dal, id, max_priority).await
    }

    /// The keys minted for one login identity, newest first, revoked ones
    /// too (CLOACINA-T-1123).
    #[cfg(feature = "postgres")]
    pub async fn keys_issued_via(
        &self,
        issued_via: &str,
    ) -> Result<Vec<ApiKeyInfo>, ValidationError> {
        crud::keys_issued_via(self.dal, issued_via).await
    }

    /// [`Self::create_key`] with an expiry (CLOACINA-T-1083). `None`: the key
    /// does not expire. After `expires_at`, [`Self::validate_hash`] refuses
    /// the key.
    #[cfg(feature = "postgres")]
    pub async fn create_key_expiring(
        &self,
        key_hash: &str,
        name: &str,
        tenant_id: Option<&str>,
        is_admin: bool,
        role: &str,
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<ApiKeyInfo, ValidationError> {
        crud::create_key(
            self.dal, key_hash, name, tenant_id, is_admin, role, expires_at, None,
        )
        .await
    }

    /// True when the hash belongs to an unrevoked key whose expiry has passed
    /// (CLOACINA-T-1083). The caller asks it only after [`Self::validate_hash`]
    /// refuses the hash, to answer `key_expired` in place of `unauthorized`.
    #[cfg(feature = "postgres")]
    pub async fn is_expired_hash(&self, key_hash: &str) -> Result<bool, ValidationError> {
        crud::is_expired_hash(self.dal, key_hash).await
    }

    /// CLOACINA-T-0792: mint a short-TTL, provenance-tagged key (never god-mode).
    #[cfg(feature = "postgres")]
    #[allow(clippy::too_many_arguments)]
    pub async fn mint_key(
        &self,
        key_hash: &str,
        name: &str,
        tenant_id: Option<&str>,
        role: &str,
        expires_at: chrono::DateTime<chrono::Utc>,
        issued_via: &str,
    ) -> Result<ApiKeyInfo, ValidationError> {
        crud::mint_key(
            self.dal, key_hash, name, tenant_id, role, expires_at, issued_via, None,
        )
        .await
    }

    /// [`Self::mint_key`] with the highest priority the key may set
    /// (CLOACINA-T-1123): the limit of the OIDC mapping rule that matched.
    #[cfg(feature = "postgres")]
    #[allow(clippy::too_many_arguments)]
    pub async fn mint_key_limited(
        &self,
        key_hash: &str,
        name: &str,
        tenant_id: Option<&str>,
        role: &str,
        expires_at: chrono::DateTime<chrono::Utc>,
        issued_via: &str,
        max_priority: Option<u8>,
    ) -> Result<ApiKeyInfo, ValidationError> {
        crud::mint_key(
            self.dal,
            key_hash,
            name,
            tenant_id,
            role,
            expires_at,
            issued_via,
            max_priority,
        )
        .await
    }

    /// Makes the key that replaces the agent key `old` with no restart of the
    /// agent (CLOACINA-T-1488). It has the same tenant and role. Its origin
    /// names the first key of the line ([`ApiKeyInfo::renewed_from`]). The
    /// function does not change `old`. A revoke of the first key revokes the new key
    /// too.
    #[cfg(feature = "postgres")]
    pub async fn renew_agent_key(
        &self,
        key_hash: &str,
        name: &str,
        old: &ApiKeyInfo,
        expires_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<ApiKeyInfo, ValidationError> {
        self.mint_key(
            key_hash,
            name,
            old.tenant_id.as_deref(),
            AGENT_ROLE,
            expires_at,
            &format!(
                "{RENEWED_AGENT_KEY}{}",
                old.renewed_from().unwrap_or(old.id)
            ),
        )
        .await
    }

    /// Validate a key hash. Returns the key info when an unrevoked key that
    /// has not expired has the hash.
    #[cfg(feature = "postgres")]
    pub async fn validate_hash(
        &self,
        key_hash: &str,
    ) -> Result<Option<ApiKeyInfo>, ValidationError> {
        crud::validate_hash(self.dal, key_hash).await
    }

    /// List all API keys (no hashes).
    #[cfg(feature = "postgres")]
    pub async fn list_keys(&self) -> Result<Vec<ApiKeyInfo>, ValidationError> {
        crud::list_keys(self.dal).await
    }

    /// Soft-revoke a key, and each agent key renewed from it
    /// (CLOACINA-T-1488). Returns true if found and revoked.
    #[cfg(feature = "postgres")]
    pub async fn revoke_key(&self, id: uuid::Uuid) -> Result<bool, ValidationError> {
        crud::revoke_key(self.dal, id).await
    }

    /// Revoke a key, and each agent key renewed from it (CLOACINA-T-1488),
    /// unless it is the last live platform admin key (CLOACINA-T-1065).
    #[cfg(feature = "postgres")]
    pub async fn revoke_key_keeping_platform_admin(
        &self,
        id: uuid::Uuid,
    ) -> Result<RevokeOutcome, ValidationError> {
        crud::revoke_key_keeping_platform_admin(self.dal, id).await
    }

    /// True when a live platform admin key exists: the bootstrap runs when
    /// none does (CLOACINA-T-1065).
    #[cfg(feature = "postgres")]
    pub async fn has_live_platform_admin_key(&self) -> Result<bool, ValidationError> {
        crud::has_live_platform_admin_key(self.dal).await
    }

    /// CLOACINA-T-0784: list keys scoped to a single tenant (tenant-admin view).
    #[cfg(feature = "postgres")]
    pub async fn list_keys_for_tenant(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<ApiKeyInfo>, ValidationError> {
        crud::list_keys_for_tenant(self.dal, tenant_id).await
    }

    /// CLOACINA-T-0784: fetch one key's info by id (for revoke ownership checks).
    #[cfg(feature = "postgres")]
    pub async fn get_key(&self, id: uuid::Uuid) -> Result<Option<ApiKeyInfo>, ValidationError> {
        crud::get_key(self.dal, id).await
    }

    /// CLOACINA-T-0581: bulk-revoke every still-active key bound to the
    /// tenant. Returns the number of rows updated.
    #[cfg(feature = "postgres")]
    pub async fn revoke_keys_for_tenant(&self, tenant_id: &str) -> Result<usize, ValidationError> {
        crud::revoke_keys_for_tenant(self.dal, tenant_id).await
    }
}

#[cfg(feature = "test-support")]
impl<'a> ApiKeyDAL<'a> {
    /// Check if any non-revoked API keys exist.
    #[cfg(feature = "postgres")]
    pub async fn has_any_keys(&self) -> Result<bool, ValidationError> {
        crud::has_any_keys(self.dal).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t1118_an_agent_key_needs_a_tenant() {
        assert!(check_key_scope(None, AGENT_ROLE).is_err());
        assert!(check_key_scope(Some("acme"), AGENT_ROLE).is_ok());
        for role in ["read", "write", "admin"] {
            assert!(check_key_scope(None, role).is_ok(), "{role}");
            assert!(check_key_scope(Some("acme"), role).is_ok(), "{role}");
        }
    }
}
