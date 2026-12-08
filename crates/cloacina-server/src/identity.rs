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

// CLOACINA-T-0792: the mint bridge has no caller until the producers land
// (OIDC callback CLOACINA-T-0790/mapping CLOACINA-T-0791, local login CLOACINA-T-0796). Allow the interim
// dead_code so the crate stays warning-clean until then.
#![allow(dead_code)]

//! The link from an identity to a minted key, for each provider (CLOACINA-T-0792).
//!
//! The OIDC mapping (CLOACINA-T-0791) and the local login (CLOACINA-T-0796) both resolve a human
//! login to a [`ResolvedPrincipal`]. Then [`mint_for_principal`] turns it into a
//! cloacina API key with a short TTL, through the `api_keys` DAL. The minted
//! key is a usual bearer key. The `guard` middleware and the authZ matcher
//! treat it as any other key. `validate_hash` refuses it after its TTL.
//!
//! This module does not depend on the provider, on purpose. It knows nothing
//! about OIDC or passwords. It knows only the resolved
//! `{tenant, role, provenance}` handoff.

use std::time::Duration;

use cloacina::dal::unified::api_keys::ApiKeyInfo;

use crate::AppState;
use crate::routes::error::ApiError;

/// The default lifetime of a minted key (OQ-3). It is short on purpose: the
/// delay of a revoke or an expiry has a limit. `/auth/refresh` (CLOACINA-T-0794) mints
/// a new key silently before this time ends. Thus the person stays logged in
/// without a long-lived credential.
pub const DEFAULT_MINTED_KEY_TTL: Duration = Duration::from_secs(15 * 60);

/// The result when a human login resolves to a cloacina principal, for each
/// provider. The OIDC mapping (CLOACINA-T-0791) or the local login (CLOACINA-T-0796) makes it.
/// Only [`mint_for_principal`] reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedPrincipal {
    /// The tenant of the minted key. `None`: global or public.
    pub tenant: Option<String>,
    /// The role of the minted key (`read`, `write` or `admin`).
    pub role: String,
    /// The provenance that the key records, for example `oidc:<issuer>:<sub>`
    /// or `local:<account_id>`. It is also the display name of the key.
    pub provenance: String,
    /// The highest priority that the minted key can set (CLOACINA-T-1123): the
    /// limit of the OIDC mapping rule that matched. `None`: the default of
    /// the role.
    pub max_priority: Option<u8>,
}

/// Mints a key with a short TTL for a resolved principal. Returns the
/// plaintext key (the caller sees it exactly once) and its stored
/// [`ApiKeyInfo`].
///
/// The minted key never has god mode. It has `principal.tenant` and
/// `principal.role`, exactly as the same key made by hand has.
pub async fn mint_for_principal(
    state: &AppState,
    principal: &ResolvedPrincipal,
    ttl: Duration,
) -> Result<(String, ApiKeyInfo), ApiError> {
    let (plaintext, hash) = cloacina::security::api_keys::generate_api_key();

    let expires_at = chrono::Utc::now()
        + chrono::Duration::from_std(ttl).unwrap_or_else(|_| chrono::Duration::minutes(15));

    let dal = cloacina::dal::DAL::new(state.database.clone());
    let info = dal
        .api_keys()
        .mint_key_limited(
            &hash,
            &principal.provenance,
            principal.tenant.as_deref(),
            &principal.role,
            expires_at,
            &principal.provenance,
            principal.max_priority,
        )
        .await
        .map_err(|e| ApiError::internal_logged("failed to mint key", &e))?;

    Ok((plaintext, info))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_minted_ttl_is_fifteen_minutes() {
        assert_eq!(DEFAULT_MINTED_KEY_TTL, Duration::from_secs(900));
    }

    #[test]
    fn resolved_principal_carries_scope_and_provenance() {
        let p = ResolvedPrincipal {
            tenant: Some("acme".into()),
            role: "write".into(),
            provenance: "oidc:https://idp.example:sub-123".into(),
            max_priority: None,
        };
        assert_eq!(p.tenant.as_deref(), Some("acme"));
        assert_eq!(p.role, "write");
        assert!(p.provenance.starts_with("oidc:"));

        // A global (no-tenant) principal is valid too.
        let g = ResolvedPrincipal {
            tenant: None,
            role: "read".into(),
            provenance: "local:42".into(),
            max_priority: None,
        };
        assert!(g.tenant.is_none());
        assert!(g.provenance.starts_with("local:"));
    }
}
