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

//! The key manager trait and its types.
//!
//! The [`KeyManager`] trait is the interface that manages Ed25519 signing keys,
//! trusted public keys, and the trust ACLs between owners (`org_id`).

use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use async_trait::async_trait;
use thiserror::Error;

/// The errors of the key manager operations.
#[derive(Debug, Error)]
pub enum KeyError {
    /// The key manager has no key with this id for the owner, or a revoke
    /// changes no row. The field holds the key id.
    #[error("Key not found: {0}")]
    NotFound(UniversalUuid),

    /// The signing key has a revoke, so the key manager does not give its private
    /// key. The field holds the key id.
    #[error("Key has been revoked: {0}")]
    Revoked(UniversalUuid),

    /// The owner already has a signing key with this name. The field holds the
    /// name.
    #[error("Key name already exists for this organization: {0}")]
    DuplicateName(String),

    /// The public key does not have 32 bytes. The field holds the reason.
    #[error("Invalid key format: {0}")]
    InvalidFormat(String),

    /// The PEM text is not valid, has the wrong tag, or has the wrong DER length
    /// or prefix. The field holds the reason.
    #[error("Invalid PEM format: {0}")]
    InvalidPem(String),

    /// The encryption of a new private key fails. The field holds the cause as
    /// text.
    #[error("Encryption error: {0}")]
    Encryption(String),

    /// The decryption of a stored private key fails. The field holds the cause
    /// as text.
    #[error("Decryption error: {0}")]
    Decryption(String),

    /// A trust ACL with this parent and child is already there.
    #[error("Trust relationship already exists")]
    TrustAlreadyExists,

    /// The revoke of a trust ACL finds no live ACL of this parent and child.
    #[error("Trust relationship not found")]
    TrustNotFound,

    /// A database operation fails. The field holds the error as text.
    #[error("Database error: {0}")]
    Database(String),
}

/// Information about a signing key. It holds no private key data.
#[derive(Debug, Clone)]
pub struct SigningKeyInfo {
    /// The id of the signing key.
    pub id: UniversalUuid,
    /// The id of the owner of the key.
    pub org_id: UniversalUuid,
    /// The name of the key, unique for each owner.
    pub key_name: String,
    /// The SHA-256 fingerprint of the public key, as hex.
    pub fingerprint: String,
    /// The 32-byte Ed25519 public key.
    pub public_key: Vec<u8>,
    /// The time of the creation of the key.
    pub created_at: UniversalTimestamp,
    /// The time of the revoke, or `None` when the key is active.
    pub revoked_at: Option<UniversalTimestamp>,
}

impl SigningKeyInfo {
    /// Returns `true` when the key is active (not revoked).
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// Information about a trusted public key that verification uses.
#[derive(Debug, Clone)]
pub struct TrustedKeyInfo {
    /// The id of the trusted key row.
    pub id: UniversalUuid,
    /// The id of the owner that trusts the key.
    pub org_id: UniversalUuid,
    /// The SHA-256 fingerprint of the public key, as hex.
    pub fingerprint: String,
    /// The 32-byte Ed25519 public key.
    pub public_key: Vec<u8>,
    /// An optional name for people to read.
    pub key_name: Option<String>,
    /// The time at which the owner added the trust.
    pub trusted_at: UniversalTimestamp,
    /// The time of the revoke, or `None` when the key has trust.
    pub revoked_at: Option<UniversalTimestamp>,
}

impl TrustedKeyInfo {
    /// Returns `true` when the key has trust (not revoked).
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// A public key, exported in more than one format.
#[derive(Debug, Clone)]
pub struct PublicKeyExport {
    /// The SHA-256 fingerprint of the public key, as hex.
    pub fingerprint: String,
    /// The public key as PEM (Ed25519 SubjectPublicKeyInfo format).
    pub public_key_pem: String,
    /// The raw 32-byte Ed25519 public key.
    pub public_key_raw: Vec<u8>,
}

/// The trait that manages signing keys, trusted keys and trust ACLs.
///
/// An implementation must be thread-safe (`Send + Sync`). It must NOT keep
/// results in a cache, so that a key revocation has an immediate effect.
#[async_trait]
pub trait KeyManager: Send + Sync {
    /// Makes a new Ed25519 signing key pair and keeps it, encrypted, in the database.
    ///
    /// # Arguments
    ///
    /// * `org_id` - The owner of the key.
    /// * `name` - A name for people to read. It must be unique for each `org_id`.
    /// * `master_key` - The 32-byte AES-256 key that encrypts the private key.
    ///
    /// # Returns
    ///
    /// Information about the new signing key.
    async fn create_signing_key(
        &self,
        org_id: UniversalUuid,
        name: &str,
        master_key: &[u8],
    ) -> Result<SigningKeyInfo, KeyError>;

    /// Gets information about a signing key, without the private key.
    ///
    /// The key must belong to `org_id`. A key of a different owner gives
    /// [`KeyError::NotFound`], the same answer as for an unknown key.
    async fn get_signing_key_info(
        &self,
        org_id: UniversalUuid,
        key_id: UniversalUuid,
    ) -> Result<SigningKeyInfo, KeyError>;

    /// Gets the decrypted signing key, to sign with it.
    ///
    /// The key must belong to `org_id`. A key of a different owner gives
    /// [`KeyError::NotFound`], the same answer as for an unknown key. A revoked
    /// key gives [`KeyError::Revoked`].
    ///
    /// # Arguments
    ///
    /// * `org_id` - The owner of the key.
    /// * `key_id` - The ID of the signing key.
    /// * `master_key` - The 32-byte AES-256 key that decrypts the private key.
    ///
    /// # Returns
    ///
    /// A tuple of (public_key, private_key), as raw bytes.
    async fn get_signing_key(
        &self,
        org_id: UniversalUuid,
        key_id: UniversalUuid,
        master_key: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>), KeyError>;

    /// Exports a public key in more than one format, to give to others.
    ///
    /// The key must belong to `org_id`. A key of a different owner gives
    /// [`KeyError::NotFound`], the same answer as for an unknown key.
    async fn export_public_key(
        &self,
        org_id: UniversalUuid,
        key_id: UniversalUuid,
    ) -> Result<PublicKeyExport, KeyError>;

    /// Imports an external public key, and trusts it for verification.
    ///
    /// # Arguments
    ///
    /// * `org_id` - The owner that trusts the key.
    /// * `public_key` - The 32-byte Ed25519 public key.
    /// * `name` - An optional name for people to read.
    async fn trust_public_key(
        &self,
        org_id: UniversalUuid,
        public_key: &[u8],
        name: Option<&str>,
    ) -> Result<TrustedKeyInfo, KeyError>;

    /// Imports a public key from PEM, and adds it to the trusted keys.
    async fn trust_public_key_pem(
        &self,
        org_id: UniversalUuid,
        pem: &str,
        name: Option<&str>,
    ) -> Result<TrustedKeyInfo, KeyError>;

    /// Revokes a signing key. After this, nobody can sign with the key.
    ///
    /// The key must belong to `org_id`. The call does not revoke a key of a
    /// different owner, and returns [`KeyError::NotFound`], the same answer
    /// as for an unknown key.
    async fn revoke_signing_key(
        &self,
        org_id: UniversalUuid,
        key_id: UniversalUuid,
    ) -> Result<(), KeyError>;

    /// Revokes a trusted key. After this, no verification accepts the key.
    ///
    /// The key must be one that `org_id` trusts directly. The call does not
    /// revoke a key of a different owner, and returns
    /// [`KeyError::NotFound`], the same answer as for an unknown key.
    async fn revoke_trusted_key(
        &self,
        org_id: UniversalUuid,
        key_id: UniversalUuid,
    ) -> Result<(), KeyError>;

    /// Grants trust from `parent_org` to `child_org` (a trust ACL).
    ///
    /// After the grant, `parent_org` also trusts each key that `child_org`
    /// trusts directly. The trust does not chain: `parent_org` does not get
    /// the keys that `child_org` gets through its own trust ACLs.
    async fn grant_trust(
        &self,
        parent_org: UniversalUuid,
        child_org: UniversalUuid,
    ) -> Result<(), KeyError>;

    /// Revokes the trust ACL from `parent_org` to `child_org`.
    async fn revoke_trust(
        &self,
        parent_org: UniversalUuid,
        child_org: UniversalUuid,
    ) -> Result<(), KeyError>;

    /// Lists all signing keys of `org_id`, the revoked ones included.
    async fn list_signing_keys(
        &self,
        org_id: UniversalUuid,
    ) -> Result<Vec<SigningKeyInfo>, KeyError>;

    /// Lists the live trusted keys of `org_id`, with the keys it gets through trust ACLs.
    async fn list_trusted_keys(
        &self,
        org_id: UniversalUuid,
    ) -> Result<Vec<TrustedKeyInfo>, KeyError>;

    /// Finds a live trusted key by its fingerprint, for verification.
    ///
    /// It searches the keys that `org_id` trusts directly, and the keys it
    /// gets through trust ACLs.
    async fn find_trusted_key(
        &self,
        org_id: UniversalUuid,
        fingerprint: &str,
    ) -> Result<Option<TrustedKeyInfo>, KeyError>;
}
