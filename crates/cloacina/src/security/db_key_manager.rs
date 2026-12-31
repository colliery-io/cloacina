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

//! The key manager that keeps its keys in the database.
//!
//! This module gives a [`KeyManager`] implementation that keeps keys in the
//! database through Diesel. It encrypts each private key at rest with
//! AES-256-GCM.

use super::audit;
use super::key_manager::{KeyError, KeyManager, PublicKeyExport, SigningKeyInfo, TrustedKeyInfo};
use crate::crypto::{
    compute_key_fingerprint, decrypt_private_key, encrypt_private_key, generate_signing_keypair,
};
use crate::dal::unified::DAL;
use crate::dal::unified::models::{
    NewUnifiedKeyTrustAcl, NewUnifiedSigningKey, NewUnifiedTrustedKey, UnifiedKeyTrustAcl,
    UnifiedSigningKey, UnifiedTrustedKey,
};
use crate::database::schema::unified::{key_trust_acls, signing_keys, trusted_keys};
use crate::database::universal_types::{UniversalBinary, UniversalTimestamp, UniversalUuid};
use async_trait::async_trait;
use diesel::prelude::*;

/// The PEM tag of an Ed25519 public key.
const ED25519_PEM_TAG: &str = "PUBLIC KEY";

/// The ASN.1 DER prefix of an Ed25519 public key (SubjectPublicKeyInfo).
/// This is the standard prefix of an Ed25519 key in PKIX format.
const ED25519_DER_PREFIX: [u8; 12] = [
    0x30, 0x2a, // SEQUENCE, 42 bytes
    0x30, 0x05, // SEQUENCE, 5 bytes (algorithm identifier)
    0x06, 0x03, // OID, 3 bytes
    0x2b, 0x65, 0x70, // 1.3.101.112 (Ed25519)
    0x03, 0x21, // BIT STRING, 33 bytes
    0x00, // unused bits
];

/// The [`KeyManager`] implementation that keeps its data in the database.
///
/// This implementation:
/// - keeps each signing key with its private key encrypted by AES-256-GCM;
/// - supports trust ACLs between owners (`org_id`);
/// - keeps NO data in a cache, so that a revocation has an immediate effect.
#[derive(Clone)]
pub struct DbKeyManager {
    dal: DAL,
}

impl DbKeyManager {
    /// Creates a key manager on the database of `dal`.
    pub fn new(dal: DAL) -> Self {
        Self { dal }
    }

    /// Encodes a raw Ed25519 public key as PEM.
    fn encode_public_key_pem(public_key: &[u8]) -> String {
        // Create DER-encoded SubjectPublicKeyInfo
        let mut der = Vec::with_capacity(ED25519_DER_PREFIX.len() + public_key.len());
        der.extend_from_slice(&ED25519_DER_PREFIX);
        der.extend_from_slice(public_key);

        // Encode as PEM
        let pem = pem::Pem::new(ED25519_PEM_TAG, der);
        pem::encode(&pem)
    }

    /// Decodes an Ed25519 public key from PEM to raw bytes.
    ///
    /// # Errors
    ///
    /// Returns `KeyError::InvalidPem` when the text is not PEM, or when the PEM tag
    /// is not `PUBLIC KEY`. It also returns it when the DER length or prefix is
    /// wrong.
    pub fn decode_public_key_pem(pem_str: &str) -> Result<Vec<u8>, KeyError> {
        let pem = pem::parse(pem_str).map_err(|e| KeyError::InvalidPem(e.to_string()))?;

        if pem.tag() != ED25519_PEM_TAG {
            return Err(KeyError::InvalidPem(format!(
                "Expected tag '{}', got '{}'",
                ED25519_PEM_TAG,
                pem.tag()
            )));
        }

        let der = pem.contents();

        // Verify the DER prefix
        if der.len() != ED25519_DER_PREFIX.len() + 32 {
            return Err(KeyError::InvalidPem(format!(
                "Invalid DER length: expected {}, got {}",
                ED25519_DER_PREFIX.len() + 32,
                der.len()
            )));
        }

        if der[..ED25519_DER_PREFIX.len()] != ED25519_DER_PREFIX {
            return Err(KeyError::InvalidPem(
                "Invalid DER prefix for Ed25519 key".to_string(),
            ));
        }

        // Extract the 32-byte public key
        Ok(der[ED25519_DER_PREFIX.len()..].to_vec())
    }

    /// Converts a database row to a `SigningKeyInfo`.
    fn to_signing_key_info(key: UnifiedSigningKey) -> SigningKeyInfo {
        SigningKeyInfo {
            id: key.id,
            org_id: key.org_id,
            key_name: key.key_name,
            fingerprint: key.key_fingerprint,
            public_key: key.public_key.into_inner(),
            created_at: key.created_at,
            revoked_at: key.revoked_at,
        }
    }

    /// Converts a database row to a `TrustedKeyInfo`.
    fn to_trusted_key_info(key: UnifiedTrustedKey) -> TrustedKeyInfo {
        TrustedKeyInfo {
            id: key.id,
            org_id: key.org_id,
            fingerprint: key.key_fingerprint,
            public_key: key.public_key.into_inner(),
            key_name: key.key_name,
            trusted_at: key.trusted_at,
            revoked_at: key.revoked_at,
        }
    }
}

/// The operations that write an audit event. Each one writes its event of
/// success, and [`KeyManager`] writes the event of a failure (CLOACINA-T-1567).
impl DbKeyManager {
    async fn create_signing_key_row(
        &self,
        org_id: UniversalUuid,
        name: &str,
        master_key: &[u8],
    ) -> Result<SigningKeyInfo, KeyError> {
        // Generate new keypair
        let keypair = generate_signing_keypair();

        // Encrypt private key
        let encrypted_private_key = encrypt_private_key(&keypair.private_key, master_key)
            .map_err(|e| KeyError::Encryption(e.to_string()))?;

        let id = UniversalUuid::new_v4();
        let now = UniversalTimestamp::now();
        let key_name = name.to_string();
        let fingerprint = keypair.fingerprint.clone();
        let public_key_bytes = keypair.public_key.clone();

        let new_key = NewUnifiedSigningKey {
            id,
            org_id,
            key_name: key_name.clone(),
            encrypted_private_key: UniversalBinary::new(encrypted_private_key),
            public_key: UniversalBinary::new(public_key_bytes.clone()),
            key_fingerprint: fingerprint.clone(),
            created_at: now,
        };

        let key_name_for_err = new_key.key_name.clone();
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::insert_into(signing_keys::table)
                .values(&new_key)
                .execute(conn)
        })
        .map_err(|e| {
            // Duplicate-name detection is backend-divergent in the raw string
            // (Postgres: "duplicate key…"; SQLite: "UNIQUE constraint…"). The OR
            // of both checks is a behavior-preserving superset for either backend.
            if e.to_string().contains("duplicate") || e.to_string().contains("UNIQUE") {
                KeyError::DuplicateName(key_name_for_err.clone())
            } else {
                KeyError::Database(e.to_string())
            }
        })?;

        // Audit log: signing key created
        audit::log_signing_key_created(org_id, id, &fingerprint, &key_name);

        Ok(SigningKeyInfo {
            id,
            org_id,
            key_name,
            fingerprint,
            public_key: public_key_bytes,
            created_at: now,
            revoked_at: None,
        })
    }

    async fn trust_public_key_row(
        &self,
        org_id: UniversalUuid,
        public_key: &[u8],
        name: Option<&str>,
    ) -> Result<TrustedKeyInfo, KeyError> {
        if public_key.len() != 32 {
            return Err(KeyError::InvalidFormat(format!(
                "Expected 32-byte Ed25519 public key, got {} bytes",
                public_key.len()
            )));
        }

        let fingerprint = compute_key_fingerprint(public_key);
        let id = UniversalUuid::new_v4();
        let now = UniversalTimestamp::now();

        let new_key = NewUnifiedTrustedKey {
            id,
            org_id,
            key_fingerprint: fingerprint.clone(),
            public_key: UniversalBinary::new(public_key.to_vec()),
            key_name: name.map(|s| s.to_string()),
            trusted_at: now,
        };

        crate::interact_on_backend!(self.dal, |conn| {
            diesel::insert_into(trusted_keys::table)
                .values(&new_key)
                .execute(conn)
        })
        .map_err(|e| KeyError::Database(e.to_string()))?;

        // Audit log: trusted key added
        audit::log_trusted_key_added(org_id, id, &fingerprint, name);

        Ok(TrustedKeyInfo {
            id,
            org_id,
            fingerprint,
            public_key: public_key.to_vec(),
            key_name: name.map(|s| s.to_string()),
            trusted_at: now,
            revoked_at: None,
        })
    }

    async fn revoke_signing_key_row(
        &self,
        org_id: UniversalUuid,
        key_id: UniversalUuid,
    ) -> Result<(), KeyError> {
        // Get key info before revoking for audit logging
        let key_info = self.get_signing_key_info(org_id, key_id).await?;

        let now = UniversalTimestamp::now();
        // The org is part of the filter (CLOACINA-T-1059): a key of another
        // org matches no row, and the caller gets `NotFound`.
        let updated = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                signing_keys::table
                    .filter(signing_keys::id.eq(key_id))
                    .filter(signing_keys::org_id.eq(org_id)),
            )
            .set(signing_keys::revoked_at.eq(Some(now)))
            .execute(conn)
        })
        .map_err(|e| KeyError::Database(e.to_string()))?;

        if updated == 0 {
            return Err(KeyError::NotFound(key_id));
        }

        // Audit log: signing key revoked
        audit::log_signing_key_revoked(
            key_info.org_id,
            key_id,
            &key_info.fingerprint,
            Some(&key_info.key_name),
        );

        Ok(())
    }

    async fn revoke_trusted_key_row(
        &self,
        org_id: UniversalUuid,
        key_id: UniversalUuid,
    ) -> Result<(), KeyError> {
        let now = UniversalTimestamp::now();
        // The org is part of the filter (CLOACINA-T-1037): a key that another
        // org trusts matches no row, and the caller gets `NotFound`.
        let updated = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                trusted_keys::table
                    .filter(trusted_keys::id.eq(key_id))
                    .filter(trusted_keys::org_id.eq(org_id)),
            )
            .set(trusted_keys::revoked_at.eq(Some(now)))
            .execute(conn)
        })
        .map_err(|e| KeyError::Database(e.to_string()))?;

        if updated == 0 {
            return Err(KeyError::NotFound(key_id));
        }

        // Audit log: trusted key revoked
        audit::log_trusted_key_revoked(key_id);

        Ok(())
    }

    async fn grant_trust_row(
        &self,
        parent_org: UniversalUuid,
        child_org: UniversalUuid,
    ) -> Result<(), KeyError> {
        let id = UniversalUuid::new_v4();
        let now = UniversalTimestamp::now();

        let new_acl = NewUnifiedKeyTrustAcl {
            id,
            parent_org_id: parent_org,
            child_org_id: child_org,
            granted_at: now,
        };

        crate::interact_on_backend!(self.dal, |conn| {
            diesel::insert_into(key_trust_acls::table)
                .values(&new_acl)
                .execute(conn)
        })
        .map_err(|e| {
            if e.to_string().contains("duplicate") || e.to_string().contains("UNIQUE") {
                KeyError::TrustAlreadyExists
            } else {
                KeyError::Database(e.to_string())
            }
        })?;

        // Audit log: trust ACL granted
        audit::log_trust_acl_granted(parent_org, child_org);

        Ok(())
    }

    async fn revoke_trust_row(
        &self,
        parent_org: UniversalUuid,
        child_org: UniversalUuid,
    ) -> Result<(), KeyError> {
        let now = UniversalTimestamp::now();
        let updated = crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                key_trust_acls::table
                    .filter(key_trust_acls::parent_org_id.eq(parent_org))
                    .filter(key_trust_acls::child_org_id.eq(child_org))
                    .filter(key_trust_acls::revoked_at.is_null()),
            )
            .set(key_trust_acls::revoked_at.eq(Some(now)))
            .execute(conn)
        })
        .map_err(|e| KeyError::Database(e.to_string()))?;

        if updated == 0 {
            return Err(KeyError::TrustNotFound);
        }

        // Audit log: trust ACL revoked
        audit::log_trust_acl_revoked(parent_org, child_org);

        Ok(())
    }
}

#[async_trait]
impl KeyManager for DbKeyManager {
    async fn create_signing_key(
        &self,
        org_id: UniversalUuid,
        name: &str,
        master_key: &[u8],
    ) -> Result<SigningKeyInfo, KeyError> {
        self.create_signing_key_row(org_id, name, master_key)
            .await
            .inspect_err(|e| {
                audit::log_key_operation_failed(
                    audit::events::KEY_SIGNING_CREATE_FAILED,
                    org_id,
                    None,
                    e,
                )
            })
    }

    async fn get_signing_key_info(
        &self,
        org_id: UniversalUuid,
        key_id: UniversalUuid,
    ) -> Result<SigningKeyInfo, KeyError> {
        // The org is part of the filter (CLOACINA-T-1060): a key of another
        // org matches no row, and the caller gets `NotFound`.
        let key: UnifiedSigningKey = crate::interact_on_backend!(self.dal, |conn| {
            signing_keys::table
                .filter(signing_keys::id.eq(key_id))
                .filter(signing_keys::org_id.eq(org_id))
                .first(conn)
        })
        .map_err(|e| {
            if matches!(e, diesel::result::Error::NotFound) {
                KeyError::NotFound(key_id)
            } else {
                KeyError::Database(e.to_string())
            }
        })?;

        Ok(Self::to_signing_key_info(key))
    }

    async fn get_signing_key(
        &self,
        org_id: UniversalUuid,
        key_id: UniversalUuid,
        master_key: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>), KeyError> {
        // The org is part of the filter (CLOACINA-T-1060): a key of another
        // org matches no row, and the caller gets `NotFound`.
        let key: UnifiedSigningKey = crate::interact_on_backend!(self.dal, |conn| {
            signing_keys::table
                .filter(signing_keys::id.eq(key_id))
                .filter(signing_keys::org_id.eq(org_id))
                .first(conn)
        })
        .map_err(|e| {
            if matches!(e, diesel::result::Error::NotFound) {
                KeyError::NotFound(key_id)
            } else {
                KeyError::Database(e.to_string())
            }
        })?;

        if key.revoked_at.is_some() {
            return Err(KeyError::Revoked(key_id));
        }

        // Decrypt private key
        let private_key = decrypt_private_key(&key.encrypted_private_key.into_inner(), master_key)
            .map_err(|e| KeyError::Decryption(e.to_string()))?;

        Ok((key.public_key.into_inner(), private_key))
    }

    async fn export_public_key(
        &self,
        org_id: UniversalUuid,
        key_id: UniversalUuid,
    ) -> Result<PublicKeyExport, KeyError> {
        let info = self.get_signing_key_info(org_id, key_id).await?;

        // Audit log: key exported
        audit::log_key_exported(key_id, &info.fingerprint);

        Ok(PublicKeyExport {
            fingerprint: info.fingerprint.clone(),
            public_key_pem: Self::encode_public_key_pem(&info.public_key),
            public_key_raw: info.public_key,
        })
    }

    async fn trust_public_key(
        &self,
        org_id: UniversalUuid,
        public_key: &[u8],
        name: Option<&str>,
    ) -> Result<TrustedKeyInfo, KeyError> {
        self.trust_public_key_row(org_id, public_key, name)
            .await
            .inspect_err(|e| {
                audit::log_key_operation_failed(
                    audit::events::KEY_TRUSTED_ADD_FAILED,
                    org_id,
                    None,
                    e,
                )
            })
    }

    async fn trust_public_key_pem(
        &self,
        org_id: UniversalUuid,
        pem: &str,
        name: Option<&str>,
    ) -> Result<TrustedKeyInfo, KeyError> {
        let public_key = Self::decode_public_key_pem(pem).inspect_err(|e| {
            audit::log_key_operation_failed(audit::events::KEY_TRUSTED_ADD_FAILED, org_id, None, e)
        })?;
        self.trust_public_key(org_id, &public_key, name).await
    }

    async fn revoke_signing_key(
        &self,
        org_id: UniversalUuid,
        key_id: UniversalUuid,
    ) -> Result<(), KeyError> {
        self.revoke_signing_key_row(org_id, key_id)
            .await
            .inspect_err(|e| {
                audit::log_key_operation_failed(
                    audit::events::KEY_SIGNING_REVOKE_FAILED,
                    org_id,
                    Some(key_id),
                    e,
                )
            })
    }

    async fn revoke_trusted_key(
        &self,
        org_id: UniversalUuid,
        key_id: UniversalUuid,
    ) -> Result<(), KeyError> {
        self.revoke_trusted_key_row(org_id, key_id)
            .await
            .inspect_err(|e| {
                audit::log_key_operation_failed(
                    audit::events::KEY_TRUSTED_REVOKE_FAILED,
                    org_id,
                    Some(key_id),
                    e,
                )
            })
    }

    async fn grant_trust(
        &self,
        parent_org: UniversalUuid,
        child_org: UniversalUuid,
    ) -> Result<(), KeyError> {
        self.grant_trust_row(parent_org, child_org)
            .await
            .inspect_err(|e| {
                audit::log_trust_acl_operation_failed(
                    audit::events::KEY_TRUST_ACL_GRANT_FAILED,
                    parent_org,
                    child_org,
                    e,
                )
            })
    }

    async fn revoke_trust(
        &self,
        parent_org: UniversalUuid,
        child_org: UniversalUuid,
    ) -> Result<(), KeyError> {
        self.revoke_trust_row(parent_org, child_org)
            .await
            .inspect_err(|e| {
                audit::log_trust_acl_operation_failed(
                    audit::events::KEY_TRUST_ACL_REVOKE_FAILED,
                    parent_org,
                    child_org,
                    e,
                )
            })
    }

    async fn list_signing_keys(
        &self,
        org_id: UniversalUuid,
    ) -> Result<Vec<SigningKeyInfo>, KeyError> {
        let keys: Vec<UnifiedSigningKey> = crate::interact_on_backend!(self.dal, |conn| {
            signing_keys::table
                .filter(signing_keys::org_id.eq(org_id))
                .load(conn)
        })
        .map_err(|e| KeyError::Database(e.to_string()))?;

        Ok(keys.into_iter().map(Self::to_signing_key_info).collect())
    }

    async fn list_trusted_keys(
        &self,
        org_id: UniversalUuid,
    ) -> Result<Vec<TrustedKeyInfo>, KeyError> {
        // Get directly trusted keys
        let direct_keys: Vec<TrustedKeyInfo> = self.list_direct_trusted_keys(org_id).await?;

        // Get trusted child orgs via ACL
        let trusted_children: Vec<UniversalUuid> = self.get_trusted_child_orgs(org_id).await?;

        // Get keys from trusted children
        let mut all_keys = direct_keys;
        for child_org in trusted_children {
            let child_keys: Vec<TrustedKeyInfo> = self.list_direct_trusted_keys(child_org).await?;

            // Add keys that aren't already present (by fingerprint)
            for key in child_keys {
                if !all_keys.iter().any(|k| k.fingerprint == key.fingerprint) {
                    all_keys.push(key);
                }
            }
        }

        Ok(all_keys)
    }

    async fn find_trusted_key(
        &self,
        org_id: UniversalUuid,
        fingerprint: &str,
    ) -> Result<Option<TrustedKeyInfo>, KeyError> {
        // First check direct trusted keys
        let direct_key: Option<TrustedKeyInfo> =
            self.find_direct_trusted_key(org_id, fingerprint).await?;

        if direct_key.is_some() {
            return Ok(direct_key);
        }

        // Check trusted child orgs
        let trusted_children: Vec<UniversalUuid> = self.get_trusted_child_orgs(org_id).await?;

        for child_org in trusted_children {
            let child_key: Option<TrustedKeyInfo> =
                self.find_direct_trusted_key(child_org, fingerprint).await?;

            if child_key.is_some() {
                return Ok(child_key);
            }
        }

        Ok(None)
    }
}

/// The answer of [`DbKeyManager::revoked_key_marker`] (CLOACINA-T-1151).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevokedKeyMarker {
    /// The count of revoked trusted keys of `org_ids` and of their child owners.
    pub revoked_keys: usize,
    /// The count of revoked trust ACLs whose parent is in `org_ids`.
    pub revoked_trust_acls: usize,
    /// The latest `revoked_at` of both.
    pub last_revoked_at: Option<UniversalTimestamp>,
}

// Backend-agnostic query helpers (COLLIERY-I-0134). These collapse the former
// `*_postgres`/`*_sqlite` twin pairs that were each called from more than one
// trait method; single-call twins were inlined directly into their trait method
// via `interact_on_backend!`.
impl DbKeyManager {
    /// Returns the keys that `org_id` trusts directly, the revoked ones
    /// included, oldest first. It gives no key from a trust ACL.
    ///
    /// [`KeyManager::list_trusted_keys`] gives the keys that a verification
    /// accepts: the live ones, with the keys from trust ACLs. This function
    /// gives the rows that the owner manages, so a revoked key stays visible.
    ///
    /// # Errors
    ///
    /// Returns `KeyError::Database` when the database query fails.
    pub async fn list_org_trusted_keys(
        &self,
        org_id: UniversalUuid,
    ) -> Result<Vec<TrustedKeyInfo>, KeyError> {
        let keys: Vec<UnifiedTrustedKey> = crate::interact_on_backend!(self.dal, |conn| {
            trusted_keys::table
                .filter(trusted_keys::org_id.eq(org_id))
                .order(trusted_keys::trusted_at.asc())
                .load(conn)
        })
        .map_err(|e| KeyError::Database(e.to_string()))?;

        Ok(keys.into_iter().map(Self::to_trusted_key_info).collect())
    }

    /// Returns the revokes that can take trust from a key of `org_ids`
    /// (CLOACINA-T-1119, CLOACINA-T-1151). The answer holds the count of
    /// revoked trusted keys, the count of revoked trust ACLs, and the latest
    /// `revoked_at` of both. A revoke for one of `org_ids` changes the answer,
    /// from any process. Thus each reconciler reads it on each pass to find a
    /// revoke.
    ///
    /// The function counts the keys of `org_ids`, and the keys of each child
    /// owner of a trust ACL whose parent is in `org_ids`. It counts the ACLs
    /// whose parent is in `org_ids`. A revoked ACL keeps its child owner in
    /// the count, so the counts only grow.
    ///
    /// # Errors
    ///
    /// Returns `KeyError::Database` when a database query fails.
    pub async fn revoked_key_marker(
        &self,
        org_ids: &[UniversalUuid],
    ) -> Result<RevokedKeyMarker, KeyError> {
        let (orgs, revoked_acls) = self.owners_of_trust(org_ids).await?;
        let revoked: Vec<Option<UniversalTimestamp>> =
            crate::interact_on_backend!(self.dal, |conn| {
                trusted_keys::table
                    .filter(trusted_keys::org_id.eq_any(orgs))
                    .filter(trusted_keys::revoked_at.is_not_null())
                    .select(trusted_keys::revoked_at)
                    .load(conn)
            })
            .map_err(|e| KeyError::Database(e.to_string()))?;
        let latest = revoked
            .iter()
            .flatten()
            .chain(revoked_acls.iter())
            .max_by_key(|t| t.0)
            .copied();
        Ok(RevokedKeyMarker {
            revoked_keys: revoked.len(),
            revoked_trust_acls: revoked_acls.len(),
            last_revoked_at: latest,
        })
    }

    /// Tells if the key `fingerprint` had the trust of `org_ids` at some time
    /// (CLOACINA-T-1745). One of them has a row of the key, or a child owner of
    /// one of their trust ACLs has it. Revoked rows and revoked ACLs count. So
    /// for a key with no trust now, `true` means that a revoke took the trust,
    /// and `false` means that nobody gave it.
    ///
    /// # Errors
    ///
    /// Returns `KeyError::Database` when a database query fails.
    pub(crate) async fn had_trust(
        &self,
        org_ids: &[UniversalUuid],
        fingerprint: &str,
    ) -> Result<bool, KeyError> {
        let (orgs, _) = self.owners_of_trust(org_ids).await?;
        let fingerprint = fingerprint.to_string();
        let rows: i64 = crate::interact_on_backend!(self.dal, |conn| {
            trusted_keys::table
                .filter(trusted_keys::org_id.eq_any(orgs))
                .filter(trusted_keys::key_fingerprint.eq(fingerprint))
                .count()
                .get_result(conn)
        })
        .map_err(|e| KeyError::Database(e.to_string()))?;
        Ok(rows > 0)
    }

    /// `org_ids` with the child owner of each of their trust ACLs, the revoked
    /// ACLs included, and the times of the revoked ACLs.
    async fn owners_of_trust(
        &self,
        org_ids: &[UniversalUuid],
    ) -> Result<(Vec<UniversalUuid>, Vec<UniversalTimestamp>), KeyError> {
        let parents = org_ids.to_vec();
        let acls: Vec<(UniversalUuid, Option<UniversalTimestamp>)> =
            crate::interact_on_backend!(self.dal, |conn| {
                key_trust_acls::table
                    .filter(key_trust_acls::parent_org_id.eq_any(parents))
                    .select((key_trust_acls::child_org_id, key_trust_acls::revoked_at))
                    .load(conn)
            })
            .map_err(|e| KeyError::Database(e.to_string()))?;
        let mut orgs = org_ids.to_vec();
        for (child, _) in &acls {
            if !orgs.contains(child) {
                orgs.push(*child);
            }
        }
        let revoked = acls.into_iter().filter_map(|(_, at)| at).collect();
        Ok((orgs, revoked))
    }

    async fn list_direct_trusted_keys(
        &self,
        org_id: UniversalUuid,
    ) -> Result<Vec<TrustedKeyInfo>, KeyError> {
        let keys: Vec<UnifiedTrustedKey> = crate::interact_on_backend!(self.dal, |conn| {
            trusted_keys::table
                .filter(trusted_keys::org_id.eq(org_id))
                .filter(trusted_keys::revoked_at.is_null())
                .load(conn)
        })
        .map_err(|e| KeyError::Database(e.to_string()))?;

        Ok(keys.into_iter().map(Self::to_trusted_key_info).collect())
    }

    async fn get_trusted_child_orgs(
        &self,
        org_id: UniversalUuid,
    ) -> Result<Vec<UniversalUuid>, KeyError> {
        let acls: Vec<UnifiedKeyTrustAcl> = crate::interact_on_backend!(self.dal, |conn| {
            key_trust_acls::table
                .filter(key_trust_acls::parent_org_id.eq(org_id))
                .filter(key_trust_acls::revoked_at.is_null())
                .load(conn)
        })
        .map_err(|e| KeyError::Database(e.to_string()))?;

        Ok(acls.into_iter().map(|acl| acl.child_org_id).collect())
    }

    async fn find_direct_trusted_key(
        &self,
        org_id: UniversalUuid,
        fingerprint: &str,
    ) -> Result<Option<TrustedKeyInfo>, KeyError> {
        let fingerprint = fingerprint.to_string();

        let key: Option<UnifiedTrustedKey> = crate::interact_on_backend!(self.dal, |conn| {
            trusted_keys::table
                .filter(trusted_keys::org_id.eq(org_id))
                .filter(trusted_keys::key_fingerprint.eq(&fingerprint))
                .filter(trusted_keys::revoked_at.is_null())
                .first(conn)
                .optional()
        })
        .map_err(|e| KeyError::Database(e.to_string()))?;

        Ok(key.map(Self::to_trusted_key_info))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Pure-function unit tests ──────────────────────────────────────

    /// A PEM public key in the form that earlier builds exported (CRLF line
    /// endings, pem 3). A pem upgrade must still accept the keys that users
    /// already have (CLOACINA-T-0963).
    #[test]
    fn test_pem_from_earlier_build_decodes() {
        let pem = "-----BEGIN PUBLIC KEY-----\r\n\
                   MCowBQYDK2VwAyEA/RckOFqgx1tk+3jNYC+h2ZH96/drE8WO1wLqyDXp9hg=\r\n\
                   -----END PUBLIC KEY-----\r\n";
        let key = DbKeyManager::decode_public_key_pem(pem).expect("decodes");
        assert_eq!(
            hex::encode(key),
            "fd1724385aa0c75b64fb78cd602fa1d991fdebf76b13c58ed702eac835e9f618"
        );
    }

    #[test]
    fn test_pem_roundtrip() {
        let public_key = [0x42u8; 32];

        let pem = DbKeyManager::encode_public_key_pem(&public_key);
        assert!(pem.contains("-----BEGIN PUBLIC KEY-----"));
        assert!(pem.contains("-----END PUBLIC KEY-----"));

        let decoded = DbKeyManager::decode_public_key_pem(&pem).unwrap();
        assert_eq!(decoded, public_key);
    }

    #[test]
    fn test_pem_roundtrip_all_zeros() {
        let public_key = [0u8; 32];
        let pem = DbKeyManager::encode_public_key_pem(&public_key);
        let decoded = DbKeyManager::decode_public_key_pem(&pem).unwrap();
        assert_eq!(decoded, public_key);
    }

    #[test]
    fn test_pem_roundtrip_all_ones() {
        let public_key = [0xFFu8; 32];
        let pem = DbKeyManager::encode_public_key_pem(&public_key);
        let decoded = DbKeyManager::decode_public_key_pem(&pem).unwrap();
        assert_eq!(decoded, public_key);
    }

    #[test]
    fn test_pem_roundtrip_random_key() {
        let keypair = crate::crypto::generate_signing_keypair();
        let pem = DbKeyManager::encode_public_key_pem(&keypair.public_key);
        let decoded = DbKeyManager::decode_public_key_pem(&pem).unwrap();
        assert_eq!(decoded, keypair.public_key);
    }

    #[test]
    fn test_invalid_pem() {
        let result = DbKeyManager::decode_public_key_pem("not a pem");
        assert!(result.is_err());

        let result = DbKeyManager::decode_public_key_pem(
            "-----BEGIN PRIVATE KEY-----\nYWJj\n-----END PRIVATE KEY-----",
        );
        assert!(matches!(result, Err(KeyError::InvalidPem(_))));
    }

    #[test]
    fn test_decode_pem_wrong_length() {
        // Valid PEM structure but wrong key size (16 bytes instead of 32)
        let short_key = [0x42u8; 16];
        let mut der = Vec::with_capacity(ED25519_DER_PREFIX.len() + short_key.len());
        der.extend_from_slice(&ED25519_DER_PREFIX);
        der.extend_from_slice(&short_key);
        let pem = pem::Pem::new(ED25519_PEM_TAG, der);
        let pem_str = pem::encode(&pem);
        let result = DbKeyManager::decode_public_key_pem(&pem_str);
        assert!(matches!(result, Err(KeyError::InvalidPem(_))));
    }

    #[test]
    fn test_decode_pem_wrong_der_prefix() {
        // Correct length but wrong DER prefix
        let mut der = vec![0x00u8; ED25519_DER_PREFIX.len() + 32];
        // Put garbage in prefix area
        for b in der[..ED25519_DER_PREFIX.len()].iter_mut() {
            *b = 0xFF;
        }
        let pem = pem::Pem::new(ED25519_PEM_TAG, der);
        let pem_str = pem::encode(&pem);
        let result = DbKeyManager::decode_public_key_pem(&pem_str);
        assert!(matches!(result, Err(KeyError::InvalidPem(_))));
    }

    #[test]
    fn test_encode_pem_contains_expected_header_footer() {
        let pem = DbKeyManager::encode_public_key_pem(&[0u8; 32]);
        assert!(pem.starts_with("-----BEGIN PUBLIC KEY-----"));
        assert!(pem.trim_end().ends_with("-----END PUBLIC KEY-----"));
    }

    // ── Helper to build a fresh DAL per test ─────────────────────────

    #[cfg(feature = "sqlite")]
    async fn unique_dal() -> DAL {
        let db = crate::database::test_database().await;
        DAL::new(db)
    }

    #[cfg(feature = "sqlite")]
    fn master_key() -> [u8; 32] {
        [0u8; 32]
    }

    // ── Database-backed KeyManager tests ─────────────────────────────

    /// CLOACINA-T-1151: two revokes move the marker. One is a revoke of a key
    /// of a child owner that a trust ACL trusts. The other is a revoke of the
    /// ACL. A revoke for an owner that the parent does not trust does not.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn the_revoke_marker_moves_on_a_trust_acl_key_and_on_the_acl() {
        let km = DbKeyManager::new(unique_dal().await);
        let parent = UniversalUuid::new_v4();
        let child = UniversalUuid::new_v4();
        let stranger = UniversalUuid::new_v4();
        km.grant_trust(parent, child).await.unwrap();
        let child_key = crate::crypto::generate_signing_keypair();
        let child_key = km
            .trust_public_key(child, &child_key.public_key, Some("child"))
            .await
            .unwrap();
        let other = crate::crypto::generate_signing_keypair();
        let other = km
            .trust_public_key(stranger, &other.public_key, Some("stranger"))
            .await
            .unwrap();
        let start = km.revoked_key_marker(&[parent]).await.unwrap();
        assert_eq!((start.revoked_keys, start.revoked_trust_acls), (0, 0));

        km.revoke_trusted_key(stranger, other.id).await.unwrap();
        assert_eq!(km.revoked_key_marker(&[parent]).await.unwrap(), start);

        km.revoke_trusted_key(child, child_key.id).await.unwrap();
        let after_key = km.revoked_key_marker(&[parent]).await.unwrap();
        assert_eq!(after_key.revoked_keys, 1);
        assert!(after_key.last_revoked_at.is_some());

        km.revoke_trust(parent, child).await.unwrap();
        let after_acl = km.revoked_key_marker(&[parent]).await.unwrap();
        assert_eq!(
            (after_acl.revoked_keys, after_acl.revoked_trust_acls),
            (1, 1)
        );
        assert_ne!(after_acl, after_key);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_create_signing_key() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let info = km
            .create_signing_key(org_id, "test-key-1", &master_key())
            .await
            .unwrap();

        assert_eq!(info.org_id, org_id);
        assert_eq!(info.key_name, "test-key-1");
        assert!(info.is_active());
        assert_eq!(info.public_key.len(), 32);
        assert!(!info.fingerprint.is_empty());
    }

    /// CLOACINA-T-1567: each failed key operation writes one audit event, with
    /// a fixed word as the reason. The event holds no text of the caller and
    /// no key material.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_failed_key_operation_writes_one_audit_event() {
        use super::audit::{capture, events};

        const NAME: &str = "name-with-a-pasted-token";
        let km = DbKeyManager::new(unique_dal().await);
        let org = UniversalUuid::new_v4();
        let child = UniversalUuid::new_v4();
        let unknown = UniversalUuid::new_v4();
        let public_key = crate::crypto::generate_signing_keypair().public_key;
        km.create_signing_key(org, NAME, &master_key())
            .await
            .unwrap();
        km.trust_public_key(org, &public_key, Some(NAME))
            .await
            .unwrap();
        km.grant_trust(org, child).await.unwrap();

        let (guard, log) = capture::start();
        // One line for each failure, in the order of `expected`.
        km.create_signing_key(org, NAME, &master_key())
            .await
            .unwrap_err();
        km.create_signing_key(org, "other", b"short-master-key")
            .await
            .unwrap_err();
        km.trust_public_key(org, &public_key, Some(NAME))
            .await
            .unwrap_err();
        km.trust_public_key(org, b"short-public-key", Some(NAME))
            .await
            .unwrap_err();
        km.trust_public_key_pem(org, "text-that-is-not-pem", Some(NAME))
            .await
            .unwrap_err();
        km.revoke_signing_key(org, unknown).await.unwrap_err();
        km.revoke_trusted_key(org, unknown).await.unwrap_err();
        km.grant_trust(org, child).await.unwrap_err();
        km.revoke_trust(org, unknown).await.unwrap_err();
        drop(guard);

        let expected = [
            (events::KEY_SIGNING_CREATE_FAILED, "already_exists"),
            (events::KEY_SIGNING_CREATE_FAILED, "encryption_error"),
            (events::KEY_TRUSTED_ADD_FAILED, "already_exists"),
            (events::KEY_TRUSTED_ADD_FAILED, "invalid_key"),
            (events::KEY_TRUSTED_ADD_FAILED, "invalid_key"),
            (events::KEY_SIGNING_REVOKE_FAILED, "not_found"),
            (events::KEY_TRUSTED_REVOKE_FAILED, "not_found"),
            (events::KEY_TRUST_ACL_GRANT_FAILED, "already_exists"),
            (events::KEY_TRUST_ACL_REVOKE_FAILED, "not_found"),
        ];
        let text = log.text();
        let lines: Vec<&str> = text.lines().filter(|l| l.contains("event_type")).collect();
        assert_eq!(lines.len(), expected.len(), "{text}");
        for (line, (event, reason)) in lines.iter().zip(expected) {
            assert!(line.contains(&format!("\"{event}\"")), "{event}: {line}");
            assert!(
                line.contains(&format!("failure_reason=\"{reason}\"")),
                "{reason}: {line}"
            );
            assert!(line.contains(&org.to_string()), "no owner: {line}");
        }
        assert!(lines[5].contains(&unknown.to_string()), "{}", lines[5]);
        for hidden in [
            NAME,
            "short-master-key",
            "short-public-key",
            "text-that-is-not-pem",
            hex::encode(&public_key).as_str(),
        ] {
            assert!(!text.contains(hidden), "{hidden} is in the log: {text}");
        }
    }

    /// CLOACINA-T-1567: a success writes its own event once, and no failure.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_created_key_writes_one_audit_event() {
        use super::audit::{capture, events};

        let km = DbKeyManager::new(unique_dal().await);
        let (guard, log) = capture::start();
        km.create_signing_key(UniversalUuid::new_v4(), "key", &master_key())
            .await
            .unwrap();
        drop(guard);
        let text = log.text();
        assert_eq!(
            text.matches(events::KEY_SIGNING_CREATED).count(),
            1,
            "{text}"
        );
        assert!(!text.contains("_failed"), "{text}");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_signing_key_info() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let created = km
            .create_signing_key(org_id, "lookup-key", &master_key())
            .await
            .unwrap();

        let fetched = km.get_signing_key_info(org_id, created.id).await.unwrap();
        assert_eq!(fetched.id, created.id);
        assert_eq!(fetched.key_name, "lookup-key");
        assert_eq!(fetched.fingerprint, created.fingerprint);
        assert_eq!(fetched.public_key, created.public_key);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_signing_key_info_not_found() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);

        let result = km
            .get_signing_key_info(UniversalUuid::new_v4(), UniversalUuid::new_v4())
            .await;
        assert!(matches!(result, Err(KeyError::NotFound(_))));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_signing_key_decrypt() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let info = km
            .create_signing_key(org_id, "decrypt-key", &master_key())
            .await
            .unwrap();

        let (pub_key, priv_key) = km
            .get_signing_key(org_id, info.id, &master_key())
            .await
            .unwrap();
        assert_eq!(pub_key, info.public_key);
        assert_eq!(priv_key.len(), 32);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_signing_key_wrong_master_key() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let info = km
            .create_signing_key(org_id, "wrong-mk-key", &master_key())
            .await
            .unwrap();

        let wrong_key = [1u8; 32];
        let result = km.get_signing_key(org_id, info.id, &wrong_key).await;
        assert!(matches!(result, Err(KeyError::Decryption(_))));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_signing_key_revoked_fails() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let info = km
            .create_signing_key(org_id, "revoke-me", &master_key())
            .await
            .unwrap();

        km.revoke_signing_key(org_id, info.id).await.unwrap();

        let result = km.get_signing_key(org_id, info.id, &master_key()).await;
        assert!(matches!(result, Err(KeyError::Revoked(_))));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_list_signing_keys() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();
        let other_org = UniversalUuid::new_v4();

        // Empty initially
        let keys = km.list_signing_keys(org_id).await.unwrap();
        assert!(keys.is_empty());

        km.create_signing_key(org_id, "key-a", &master_key())
            .await
            .unwrap();
        km.create_signing_key(org_id, "key-b", &master_key())
            .await
            .unwrap();
        km.create_signing_key(other_org, "key-other", &master_key())
            .await
            .unwrap();

        let keys = km.list_signing_keys(org_id).await.unwrap();
        assert_eq!(keys.len(), 2);

        let other_keys = km.list_signing_keys(other_org).await.unwrap();
        assert_eq!(other_keys.len(), 1);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_revoke_signing_key() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let info = km
            .create_signing_key(org_id, "revoke-test", &master_key())
            .await
            .unwrap();
        assert!(info.is_active());

        km.revoke_signing_key(org_id, info.id).await.unwrap();

        let fetched = km.get_signing_key_info(org_id, info.id).await.unwrap();
        assert!(!fetched.is_active());
        assert!(fetched.revoked_at.is_some());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_revoke_signing_key_not_found() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);

        let result = km
            .revoke_signing_key(UniversalUuid::new_v4(), UniversalUuid::new_v4())
            .await;
        assert!(matches!(result, Err(KeyError::NotFound(_))));
    }

    /// CLOACINA-T-1059: an owner cannot revoke a signing key of a different owner.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_revoke_signing_key_of_another_org_is_refused() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let owner_org = UniversalUuid::new_v4();
        let other_org = UniversalUuid::new_v4();

        let info = km
            .create_signing_key(owner_org, "owner-key", &master_key())
            .await
            .unwrap();

        let result = km.revoke_signing_key(other_org, info.id).await;
        assert!(
            matches!(result, Err(KeyError::NotFound(id)) if id == info.id),
            "another org revoked the key: {result:?}"
        );

        // The key is still active, and its own org can still sign with it.
        let fetched = km.get_signing_key_info(owner_org, info.id).await.unwrap();
        assert!(fetched.is_active(), "the key of the other org was revoked");
        km.get_signing_key(owner_org, info.id, &master_key())
            .await
            .unwrap();

        // Its own org can revoke it.
        km.revoke_signing_key(owner_org, info.id).await.unwrap();
        let fetched = km.get_signing_key_info(owner_org, info.id).await.unwrap();
        assert!(!fetched.is_active());
    }

    /// CLOACINA-T-1060: an owner cannot read the information of a signing
    /// key of a different owner.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_signing_key_info_of_another_org_is_refused() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let owner_org = UniversalUuid::new_v4();
        let other_org = UniversalUuid::new_v4();

        let info = km
            .create_signing_key(owner_org, "owner-key", &master_key())
            .await
            .unwrap();

        let result = km.get_signing_key_info(other_org, info.id).await;
        assert!(
            matches!(result, Err(KeyError::NotFound(id)) if id == info.id),
            "another org read the key info: {result:?}"
        );

        // Its own org still reads it.
        let fetched = km.get_signing_key_info(owner_org, info.id).await.unwrap();
        assert_eq!(fetched.id, info.id);
    }

    /// CLOACINA-T-1060: an owner cannot get the private key of a signing key
    /// of a different owner, even with the master key.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_signing_key_of_another_org_is_refused() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let owner_org = UniversalUuid::new_v4();
        let other_org = UniversalUuid::new_v4();

        let info = km
            .create_signing_key(owner_org, "owner-key", &master_key())
            .await
            .unwrap();

        let result = km
            .get_signing_key(other_org, info.id, &master_key())
            .await
            .map(|_| "the key pair");
        assert!(
            matches!(result, Err(KeyError::NotFound(id)) if id == info.id),
            "another org got the signing key: {result:?}"
        );

        // Its own org still gets it.
        let (pub_key, _) = km
            .get_signing_key(owner_org, info.id, &master_key())
            .await
            .unwrap();
        assert_eq!(pub_key, info.public_key);
    }

    /// CLOACINA-T-1060: an owner cannot export the public key of a signing
    /// key of a different owner.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_export_public_key_of_another_org_is_refused() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let owner_org = UniversalUuid::new_v4();
        let other_org = UniversalUuid::new_v4();

        let info = km
            .create_signing_key(owner_org, "owner-key", &master_key())
            .await
            .unwrap();

        let result = km
            .export_public_key(other_org, info.id)
            .await
            .map(|e| e.fingerprint);
        assert!(
            matches!(result, Err(KeyError::NotFound(id)) if id == info.id),
            "another org exported the public key: {result:?}"
        );

        // Its own org still exports it.
        let export = km.export_public_key(owner_org, info.id).await.unwrap();
        assert_eq!(export.fingerprint, info.fingerprint);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_export_public_key() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let info = km
            .create_signing_key(org_id, "export-key", &master_key())
            .await
            .unwrap();

        let export = km.export_public_key(org_id, info.id).await.unwrap();
        assert_eq!(export.fingerprint, info.fingerprint);
        assert_eq!(export.public_key_raw, info.public_key);
        assert!(export.public_key_pem.contains("-----BEGIN PUBLIC KEY-----"));

        // PEM should decode back to the same raw key
        let decoded = DbKeyManager::decode_public_key_pem(&export.public_key_pem).unwrap();
        assert_eq!(decoded, info.public_key);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_trust_public_key() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let keypair = crate::crypto::generate_signing_keypair();
        let trusted = km
            .trust_public_key(org_id, &keypair.public_key, Some("vendor-key"))
            .await
            .unwrap();

        assert_eq!(trusted.org_id, org_id);
        assert_eq!(trusted.public_key, keypair.public_key);
        assert_eq!(trusted.key_name.as_deref(), Some("vendor-key"));
        assert!(trusted.is_active());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_trust_public_key_invalid_length() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let result = km.trust_public_key(org_id, &[0u8; 16], Some("short")).await;
        assert!(matches!(result, Err(KeyError::InvalidFormat(_))));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_trust_public_key_pem() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let keypair = crate::crypto::generate_signing_keypair();
        let pem = DbKeyManager::encode_public_key_pem(&keypair.public_key);

        let trusted = km
            .trust_public_key_pem(org_id, &pem, Some("pem-key"))
            .await
            .unwrap();

        assert_eq!(trusted.public_key, keypair.public_key);
        assert_eq!(trusted.key_name.as_deref(), Some("pem-key"));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_trust_public_key_pem_invalid() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let result = km.trust_public_key_pem(org_id, "garbage pem", None).await;
        assert!(matches!(result, Err(KeyError::InvalidPem(_))));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_list_trusted_keys() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        // Empty initially
        let keys = km.list_trusted_keys(org_id).await.unwrap();
        assert!(keys.is_empty());

        let kp1 = crate::crypto::generate_signing_keypair();
        let kp2 = crate::crypto::generate_signing_keypair();

        km.trust_public_key(org_id, &kp1.public_key, Some("vendor-1"))
            .await
            .unwrap();
        km.trust_public_key(org_id, &kp2.public_key, None)
            .await
            .unwrap();

        let keys = km.list_trusted_keys(org_id).await.unwrap();
        assert_eq!(keys.len(), 2);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_revoke_trusted_key() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let kp = crate::crypto::generate_signing_keypair();
        let trusted = km
            .trust_public_key(org_id, &kp.public_key, Some("revoke-me"))
            .await
            .unwrap();

        km.revoke_trusted_key(org_id, trusted.id).await.unwrap();

        // Revoked keys should not appear in list (list filters revoked)
        let keys = km.list_trusted_keys(org_id).await.unwrap();
        assert!(keys.is_empty());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_revoke_trusted_key_not_found() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);

        let result = km
            .revoke_trusted_key(UniversalUuid::new_v4(), UniversalUuid::new_v4())
            .await;
        assert!(matches!(result, Err(KeyError::NotFound(_))));
    }

    /// CLOACINA-T-1061: the list that an owner manages holds only its own
    /// keys. It keeps a revoked key, with a mark.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_list_org_trusted_keys_keeps_revoked_and_leaves_other_orgs_out() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org = UniversalUuid::new_v4();
        let other_org = UniversalUuid::new_v4();

        let live = crate::crypto::generate_signing_keypair();
        let gone = crate::crypto::generate_signing_keypair();
        let foreign = crate::crypto::generate_signing_keypair();
        let live_key = km
            .trust_public_key(org, &live.public_key, Some("live"))
            .await
            .unwrap();
        let gone_key = km
            .trust_public_key(org, &gone.public_key, Some("gone"))
            .await
            .unwrap();
        km.trust_public_key(other_org, &foreign.public_key, None)
            .await
            .unwrap();
        // A trust ACL does not put the child's keys in the list.
        km.grant_trust(org, other_org).await.unwrap();
        km.revoke_trusted_key(org, gone_key.id).await.unwrap();

        let keys = km.list_org_trusted_keys(org).await.unwrap();
        assert_eq!(keys.len(), 2);
        let by_id = |id| keys.iter().find(|k| k.id == id).expect("key in the list");
        assert!(by_id(live_key.id).is_active());
        assert!(!by_id(gone_key.id).is_active());

        // The list a verification uses leaves the revoked key out.
        let accepted = km.list_trusted_keys(org).await.unwrap();
        assert!(accepted.iter().all(|k| k.id != gone_key.id));
    }

    /// CLOACINA-T-1037: an owner cannot revoke a key that a different owner trusts.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_revoke_trusted_key_of_another_org_is_refused() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let owner_org = UniversalUuid::new_v4();
        let other_org = UniversalUuid::new_v4();

        let kp = crate::crypto::generate_signing_keypair();
        let trusted = km
            .trust_public_key(owner_org, &kp.public_key, Some("owner-key"))
            .await
            .unwrap();

        let result = km.revoke_trusted_key(other_org, trusted.id).await;
        assert!(matches!(result, Err(KeyError::NotFound(id)) if id == trusted.id));

        // The key is still trusted by its own org.
        let found = km
            .find_trusted_key(owner_org, &trusted.fingerprint)
            .await
            .unwrap();
        assert!(found.is_some(), "the key of the other org was revoked");

        // Its own org can revoke it.
        km.revoke_trusted_key(owner_org, trusted.id).await.unwrap();
        let found = km
            .find_trusted_key(owner_org, &trusted.fingerprint)
            .await
            .unwrap();
        assert!(found.is_none());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_find_trusted_key_direct() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let kp = crate::crypto::generate_signing_keypair();
        let trusted = km
            .trust_public_key(org_id, &kp.public_key, Some("findable"))
            .await
            .unwrap();

        let found = km
            .find_trusted_key(org_id, &trusted.fingerprint)
            .await
            .unwrap();
        assert!(found.is_some());
        assert_eq!(found.unwrap().fingerprint, trusted.fingerprint);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_find_trusted_key_not_found() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let found = km
            .find_trusted_key(org_id, "nonexistent-fingerprint")
            .await
            .unwrap();
        assert!(found.is_none());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_find_trusted_key_revoked_not_found() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let kp = crate::crypto::generate_signing_keypair();
        let trusted = km
            .trust_public_key(org_id, &kp.public_key, None)
            .await
            .unwrap();

        km.revoke_trusted_key(org_id, trusted.id).await.unwrap();

        let found = km
            .find_trusted_key(org_id, &trusted.fingerprint)
            .await
            .unwrap();
        assert!(found.is_none());
    }

    // ── Trust ACL tests ──────────────────────────────────────────────

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_grant_trust() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let parent = UniversalUuid::new_v4();
        let child = UniversalUuid::new_v4();

        km.grant_trust(parent, child).await.unwrap();

        // Child's trusted keys should be visible to parent via ACL
        let kp = crate::crypto::generate_signing_keypair();
        km.trust_public_key(child, &kp.public_key, Some("child-key"))
            .await
            .unwrap();

        let parent_keys = km.list_trusted_keys(parent).await.unwrap();
        assert_eq!(parent_keys.len(), 1);
        assert_eq!(parent_keys[0].key_name.as_deref(), Some("child-key"));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_grant_trust_find_inherited_key() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let parent = UniversalUuid::new_v4();
        let child = UniversalUuid::new_v4();

        let kp = crate::crypto::generate_signing_keypair();
        km.trust_public_key(child, &kp.public_key, None)
            .await
            .unwrap();

        km.grant_trust(parent, child).await.unwrap();

        let fingerprint = crate::crypto::compute_key_fingerprint(&kp.public_key);
        let found = km.find_trusted_key(parent, &fingerprint).await.unwrap();
        assert!(found.is_some());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_revoke_trust() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let parent = UniversalUuid::new_v4();
        let child = UniversalUuid::new_v4();

        let kp = crate::crypto::generate_signing_keypair();
        km.trust_public_key(child, &kp.public_key, None)
            .await
            .unwrap();
        km.grant_trust(parent, child).await.unwrap();

        // Revoke the trust
        km.revoke_trust(parent, child).await.unwrap();

        // Parent should no longer see child's keys
        let parent_keys = km.list_trusted_keys(parent).await.unwrap();
        assert!(parent_keys.is_empty());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_revoke_trust_not_found() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let parent = UniversalUuid::new_v4();
        let child = UniversalUuid::new_v4();

        let result = km.revoke_trust(parent, child).await;
        assert!(matches!(result, Err(KeyError::TrustNotFound)));
    }

    // ── End-to-end sign/verify round-trip ────────────────────────────

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_create_key_sign_and_verify_roundtrip() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();
        let mk = master_key();

        // Create a signing key
        let info = km
            .create_signing_key(org_id, "sign-verify", &mk)
            .await
            .unwrap();

        // Decrypt the keypair
        let (pub_key, priv_key) = km.get_signing_key(org_id, info.id, &mk).await.unwrap();

        // Sign some data
        let data = b"important payload";
        let signature = crate::crypto::sign_package(data, &priv_key).unwrap();

        // Verify
        let result = crate::crypto::verify_signature(data, &signature, &pub_key);
        assert!(result.is_ok());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_export_and_import_roundtrip() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_a = UniversalUuid::new_v4();
        let org_b = UniversalUuid::new_v4();
        let mk = master_key();

        // Org A creates a key and exports it
        let info = km
            .create_signing_key(org_a, "exportable", &mk)
            .await
            .unwrap();
        let export = km.export_public_key(org_a, info.id).await.unwrap();

        // Org B imports the public key via PEM
        let trusted = km
            .trust_public_key_pem(org_b, &export.public_key_pem, Some("org-a-key"))
            .await
            .unwrap();

        assert_eq!(trusted.public_key, info.public_key);
        assert_eq!(trusted.fingerprint, info.fingerprint);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_list_signing_keys_includes_revoked() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_id = UniversalUuid::new_v4();

        let key = km
            .create_signing_key(org_id, "will-revoke", &master_key())
            .await
            .unwrap();
        km.revoke_signing_key(org_id, key.id).await.unwrap();

        // list_signing_keys returns all keys including revoked
        let keys = km.list_signing_keys(org_id).await.unwrap();
        assert_eq!(keys.len(), 1);
        assert!(!keys[0].is_active());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_list_trusted_keys_deduplicates_across_acl() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let parent = UniversalUuid::new_v4();
        let child = UniversalUuid::new_v4();

        let kp = crate::crypto::generate_signing_keypair();

        // Trust the same key in both orgs
        km.trust_public_key(parent, &kp.public_key, Some("direct"))
            .await
            .unwrap();
        km.trust_public_key(child, &kp.public_key, Some("child-copy"))
            .await
            .unwrap();

        km.grant_trust(parent, child).await.unwrap();

        // Should not have duplicates
        let keys = km.list_trusted_keys(parent).await.unwrap();
        assert_eq!(keys.len(), 1);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_multiple_orgs_isolated() {
        let dal = unique_dal().await;
        let km = DbKeyManager::new(dal);
        let org_a = UniversalUuid::new_v4();
        let org_b = UniversalUuid::new_v4();

        km.create_signing_key(org_a, "a-key", &master_key())
            .await
            .unwrap();
        km.create_signing_key(org_b, "b-key", &master_key())
            .await
            .unwrap();

        let a_keys = km.list_signing_keys(org_a).await.unwrap();
        let b_keys = km.list_signing_keys(org_b).await.unwrap();

        assert_eq!(a_keys.len(), 1);
        assert_eq!(b_keys.len(), 1);
        assert_eq!(a_keys[0].key_name, "a-key");
        assert_eq!(b_keys[0].key_name, "b-key");
    }
}
