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

//! Package signatures and their storage.
//!
//! This module gives:
//! - the [`PackageSigner`] trait, which signs packages;
//! - [`DbPackageSigner`], the implementation that keeps signatures in the database;
//! - [`DetachedSignature`], the format of a separate signature file.

use super::audit;
use crate::crypto::{compute_key_fingerprint, sign_package as crypto_sign, verify_signature};
use crate::dal::unified::DAL;
use crate::dal::unified::models::{NewUnifiedPackageSignature, UnifiedPackageSignature};
use crate::database::WriteTransaction;
use crate::database::schema::unified::package_signatures;
use crate::database::universal_types::{UniversalBinary, UniversalTimestamp, UniversalUuid};
use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use diesel::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use thiserror::Error;

/// The errors of the package signature operations.
#[derive(Debug, Error)]
pub enum PackageSignError {
    /// A file read or a file write fails. The field holds the I/O error.
    #[error("Failed to read package file: {0}")]
    FileReadError(#[from] std::io::Error),

    /// The signature step fails, or the key manager gives an error other than
    /// `NotFound` or `Revoked`. The field holds the cause as text.
    #[error("Signing failed: {0}")]
    SigningFailed(String),

    /// The key manager has no signing key with this id for the owner. The field
    /// holds the key id.
    #[error("Key not found: {0}")]
    KeyNotFound(UniversalUuid),

    /// The signing key has a revoke.
    #[error("Key has been revoked")]
    KeyRevoked,

    /// A database operation fails. The field holds the error as text.
    #[error("Database error: {0}")]
    Database(String),

    /// The database has no signature for the package hash. The field holds the
    /// hash.
    #[error("Signature not found for package hash: {0}")]
    SignatureNotFound(String),

    /// The verification fails. Examples are no valid signature from a trusted key,
    /// and a hash or a fingerprint that does not match. The field holds the reason.
    #[error("Verification failed: {0}")]
    VerificationFailed(String),

    /// The detached signature is not valid. Examples are JSON that does not parse,
    /// an unknown version or algorithm, and a signature that is not base64. The
    /// field holds the reason.
    #[error("Invalid signature file format: {0}")]
    InvalidSignatureFile(String),
}

/// A package signature with all its metadata.
#[derive(Debug, Clone)]
pub struct PackageSignatureInfo {
    /// The SHA-256 hash of the package file, as hex.
    pub package_hash: String,
    /// The SHA-256 fingerprint of the signing key, as hex.
    pub key_fingerprint: String,
    /// The 64-byte Ed25519 signature.
    pub signature: Vec<u8>,
    /// The time of the signature.
    pub signed_at: UniversalTimestamp,
}

/// The format of a detached signature file.
///
/// This JSON format is for a separate `.sig` file. Users can give the file
/// to others together with the package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetachedSignature {
    /// The format version (now 1).
    pub version: u32,
    /// The signature algorithm (now "ed25519").
    pub algorithm: String,
    /// The SHA-256 hash of the package file, as hex.
    pub package_hash: String,
    /// The SHA-256 fingerprint of the signing key, as hex.
    pub key_fingerprint: String,
    /// The 64-byte signature, in base64.
    pub signature: String,
    /// The time of the signature, as an RFC 3339 (ISO 8601) timestamp.
    pub signed_at: String,
}

impl DetachedSignature {
    /// The current version of the signature format.
    pub const VERSION: u32 = 1;

    /// The algorithm name of Ed25519.
    pub const ALGORITHM: &'static str = "ed25519";

    /// Makes a detached signature from signature information.
    pub fn from_signature_info(info: &PackageSignatureInfo) -> Self {
        Self {
            version: Self::VERSION,
            algorithm: Self::ALGORITHM.to_string(),
            package_hash: info.package_hash.clone(),
            key_fingerprint: info.key_fingerprint.clone(),
            signature: BASE64.encode(&info.signature),
            signed_at: info.signed_at.to_rfc3339(),
        }
    }

    /// Signs package bytes with a raw Ed25519 private key (the 32-byte seed),
    /// and returns the detached signature. It uses no database. The machine of
    /// a publisher does this (`cloacinactl package pack --sign`).
    ///
    /// # Errors
    ///
    /// Returns `PackageSignError::SigningFailed` when `private_key` does not have
    /// 32 bytes, or when the signature step fails.
    pub fn sign(package_data: &[u8], private_key: &[u8]) -> Result<Self, PackageSignError> {
        let public_key = crate::crypto::public_key_of(private_key)
            .map_err(|e| PackageSignError::SigningFailed(e.to_string()))?;
        let package_hash = DbPackageSigner::compute_data_hash(package_data)?;
        let hash_bytes = hex::decode(&package_hash)
            .map_err(|e| PackageSignError::SigningFailed(e.to_string()))?;
        let signature = crypto_sign(&hash_bytes, private_key)
            .map_err(|e| PackageSignError::SigningFailed(e.to_string()))?;
        Ok(Self::from_signature_info(&PackageSignatureInfo {
            package_hash,
            key_fingerprint: compute_key_fingerprint(&public_key),
            signature,
            signed_at: UniversalTimestamp::now(),
        }))
    }

    /// Returns `true` when the signature is for these bytes: its
    /// `package_hash` is their SHA-256. It tells nothing about the signer.
    pub fn is_for(&self, package_data: &[u8]) -> bool {
        DbPackageSigner::compute_data_hash(package_data)
            .map(|hash| hash == self.package_hash)
            .unwrap_or(false)
    }

    /// Returns the signature as the row that a database keeps. It fails for a
    /// format that this build does not know, or for a signature that is not
    /// base64. The `signed_at` of the result is the time of this call. The
    /// signature does not cover the time in the file, so the function drops it.
    ///
    /// # Errors
    ///
    /// Returns `PackageSignError::InvalidSignatureFile` when this code does not know
    /// the version or the algorithm, or when the signature is not base64.
    pub fn to_signature_info(&self) -> Result<PackageSignatureInfo, PackageSignError> {
        if self.version != Self::VERSION {
            return Err(PackageSignError::InvalidSignatureFile(format!(
                "Unsupported version: {}",
                self.version
            )));
        }
        if self.algorithm != Self::ALGORITHM {
            return Err(PackageSignError::InvalidSignatureFile(format!(
                "Unsupported algorithm: {}",
                self.algorithm
            )));
        }
        Ok(PackageSignatureInfo {
            package_hash: self.package_hash.clone(),
            key_fingerprint: self.key_fingerprint.clone(),
            signature: self.signature_bytes()?,
            signed_at: UniversalTimestamp::now(),
        })
    }

    /// Parses a detached signature from JSON.
    ///
    /// # Errors
    ///
    /// Returns `PackageSignError::InvalidSignatureFile` when `json` does not parse
    /// as a `DetachedSignature`.
    pub fn from_json(json: &str) -> Result<Self, PackageSignError> {
        serde_json::from_str(json)
            .map_err(|e| PackageSignError::InvalidSignatureFile(e.to_string()))
    }

    /// Serializes the signature to JSON.
    ///
    /// # Errors
    ///
    /// Returns `PackageSignError::InvalidSignatureFile` when the serialization
    /// fails.
    pub fn to_json(&self) -> Result<String, PackageSignError> {
        serde_json::to_string_pretty(self)
            .map_err(|e| PackageSignError::InvalidSignatureFile(e.to_string()))
    }

    /// Returns the raw signature bytes.
    ///
    /// # Errors
    ///
    /// Returns `PackageSignError::InvalidSignatureFile` when the signature is not
    /// base64.
    pub fn signature_bytes(&self) -> Result<Vec<u8>, PackageSignError> {
        BASE64
            .decode(&self.signature)
            .map_err(|e| PackageSignError::InvalidSignatureFile(e.to_string()))
    }

    /// Writes the detached signature to a file.
    ///
    /// # Errors
    ///
    /// Returns `PackageSignError::InvalidSignatureFile` when the serialization
    /// fails. Returns `PackageSignError::FileReadError` when the write fails.
    pub fn write_to_file(&self, path: &Path) -> Result<(), PackageSignError> {
        let json = self.to_json()?;
        std::fs::write(path, json)?;
        Ok(())
    }

    /// Reads a detached signature from a file.
    ///
    /// # Errors
    ///
    /// Returns `PackageSignError::FileReadError` when the read fails. Returns
    /// `PackageSignError::InvalidSignatureFile` when the file does not parse.
    pub fn read_from_file(path: &Path) -> Result<Self, PackageSignError> {
        let json = std::fs::read_to_string(path)?;
        Self::from_json(&json)
    }
}

/// The trait that signs packages and manages their signatures.
#[async_trait]
pub trait PackageSigner: Send + Sync {
    /// Signs a package file with a key from the database.
    ///
    /// # Arguments
    ///
    /// * `package_path` - The path of the package file to sign.
    /// * `org_id` - The owner of the signing key. A key of a different owner
    ///   gives [`PackageSignError::KeyNotFound`].
    /// * `key_id` - The ID of the signing key in the database.
    /// * `master_key` - The AES-256 key that decrypts the signing key.
    /// * `store_signature` - Whether to keep the signature in the database,
    ///   for `org_id`.
    ///
    /// # Returns
    ///
    /// The signature information.
    async fn sign_package_with_db_key(
        &self,
        package_path: &Path,
        org_id: UniversalUuid,
        key_id: UniversalUuid,
        master_key: &[u8],
        store_signature: bool,
    ) -> Result<PackageSignatureInfo, PackageSignError>;

    /// Signs a package file with a raw key, with no database (offline).
    ///
    /// # Arguments
    ///
    /// * `package_path` - The path of the package file to sign.
    /// * `private_key` - The 32-byte Ed25519 private key.
    /// * `public_key` - The 32-byte Ed25519 public key, for the fingerprint.
    ///
    /// # Returns
    ///
    /// The signature information.
    ///
    /// # Errors
    ///
    /// In `DbPackageSigner`: returns `PackageSignError::FileReadError` when the
    /// read of the file fails. Returns `PackageSignError::SigningFailed` when the
    /// signature step fails.
    fn sign_package_with_raw_key(
        &self,
        package_path: &Path,
        private_key: &[u8],
        public_key: &[u8],
    ) -> Result<PackageSignatureInfo, PackageSignError>;

    /// Signs package data that is already in memory.
    ///
    /// # Errors
    ///
    /// In `DbPackageSigner`: returns `PackageSignError::SigningFailed` when the
    /// signature step fails, for example with a private key that is not valid.
    fn sign_package_data(
        &self,
        package_data: &[u8],
        private_key: &[u8],
        public_key: &[u8],
    ) -> Result<PackageSignatureInfo, PackageSignError>;

    /// Keeps a signature in the database, with no owner. A check that filters
    /// on the owner does not count this row.
    async fn store_signature(
        &self,
        signature: &PackageSignatureInfo,
    ) -> Result<UniversalUuid, PackageSignError>;

    /// Finds a signature by its package hash.
    async fn find_signature(
        &self,
        package_hash: &str,
    ) -> Result<Option<PackageSignatureInfo>, PackageSignError>;

    /// Finds all signatures of a package hash.
    async fn find_signatures(
        &self,
        package_hash: &str,
    ) -> Result<Vec<PackageSignatureInfo>, PackageSignError>;

    /// Verifies a package against the signatures in the database.
    ///
    /// # Arguments
    ///
    /// * `package_path` - The path of the package file to verify.
    /// * `org_id` - The owner whose trusted keys the check uses.
    ///
    /// # Returns
    ///
    /// The signature info if verification succeeds.
    async fn verify_package(
        &self,
        package_path: &Path,
        org_id: UniversalUuid,
    ) -> Result<PackageSignatureInfo, PackageSignError>;

    /// Verifies a package against a detached signature.
    ///
    /// # Errors
    ///
    /// In `DbPackageSigner`: returns `PackageSignError::InvalidSignatureFile` when
    /// the algorithm is not `ed25519`, or when the signature is not base64. Returns
    /// `PackageSignError::FileReadError` when the read of the file fails. Returns
    /// `PackageSignError::VerificationFailed` when the hash or the fingerprint does
    /// not match, or when the signature is not valid.
    fn verify_package_with_detached_signature(
        &self,
        package_path: &Path,
        signature: &DetachedSignature,
        public_key: &[u8],
    ) -> Result<(), PackageSignError>;
}

/// The package signer that keeps signatures in the database.
#[derive(Clone)]
pub struct DbPackageSigner {
    dal: DAL,
}

impl DbPackageSigner {
    /// Creates a package signer on the database of `dal`.
    pub fn new(dal: DAL) -> Self {
        Self { dal }
    }

    /// Calculates the SHA-256 hash of a file, as hex.
    fn compute_file_hash(path: &Path) -> Result<String, PackageSignError> {
        let data = std::fs::read(path)?;
        Self::compute_data_hash(&data)
    }

    /// Calculates the SHA-256 hash of data, as hex.
    fn compute_data_hash(data: &[u8]) -> Result<String, PackageSignError> {
        let mut hasher = Sha256::new();
        hasher.update(data);
        Ok(hex::encode(hasher.finalize()))
    }

    /// Converts a database row to a `PackageSignatureInfo`.
    fn to_signature_info(sig: UnifiedPackageSignature) -> PackageSignatureInfo {
        PackageSignatureInfo {
            package_hash: sig.package_hash,
            key_fingerprint: sig.key_fingerprint,
            signature: sig.signature.into_inner(),
            signed_at: sig.signed_at,
        }
    }

    /// Keeps a signature with the owner (`org_id`) whose trusted keys accepted
    /// its signer (CLOACINA-A-0018, CLOACINA-T-1062).
    ///
    /// The table holds one row for a package hash and a key. The function
    /// replaces a row that already exists for the two. Thus a second upload of
    /// the same bytes by the same key leaves one row, with the owner of the
    /// last check.
    ///
    /// # Errors
    ///
    /// Returns `PackageSignError::Database` when the delete or the insert fails.
    pub async fn store_signature_for_org(
        &self,
        org_id: UniversalUuid,
        signature: &PackageSignatureInfo,
    ) -> Result<UniversalUuid, PackageSignError> {
        let id = UniversalUuid::new_v4();
        let new_sig = NewUnifiedPackageSignature {
            id,
            package_hash: signature.package_hash.clone(),
            key_fingerprint: signature.key_fingerprint.clone(),
            signature: UniversalBinary::new(signature.signature.clone()),
            signed_at: signature.signed_at,
            org_id: Some(org_id),
        };

        crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction(|conn| {
                diesel::delete(
                    package_signatures::table
                        .filter(package_signatures::package_hash.eq(&new_sig.package_hash))
                        .filter(package_signatures::key_fingerprint.eq(&new_sig.key_fingerprint)),
                )
                .execute(conn)?;
                diesel::insert_into(package_signatures::table)
                    .values(&new_sig)
                    .execute(conn)
            })
        })
        .map_err(|e| PackageSignError::Database(e.to_string()))?;

        Ok(id)
    }

    /// Returns the signatures of a package hash that the database keeps for
    /// one of `org_ids`, each with its owner. The result has no row without an
    /// owner, because no check accepted such a row for an owner.
    ///
    /// # Errors
    ///
    /// Returns `PackageSignError::Database` when the query fails.
    pub async fn find_signatures_for_orgs(
        &self,
        package_hash: &str,
        org_ids: &[UniversalUuid],
    ) -> Result<Vec<(PackageSignatureInfo, UniversalUuid)>, PackageSignError> {
        let hash = package_hash.to_string();
        let orgs: Vec<UniversalUuid> = org_ids.to_vec();

        let sigs: Vec<UnifiedPackageSignature> = crate::interact_on_backend!(self.dal, |conn| {
            package_signatures::table
                .filter(package_signatures::package_hash.eq(&hash))
                .filter(package_signatures::org_id.eq_any(&orgs))
                .order(package_signatures::signed_at.asc())
                .load(conn)
        })
        .map_err(|e| PackageSignError::Database(e.to_string()))?;

        Ok(sigs
            .into_iter()
            .filter_map(|sig| {
                let org = sig.org_id?;
                Some((Self::to_signature_info(sig), org))
            })
            .collect())
    }
}

#[async_trait]
impl PackageSigner for DbPackageSigner {
    async fn sign_package_with_db_key(
        &self,
        package_path: &Path,
        org_id: UniversalUuid,
        key_id: UniversalUuid,
        master_key: &[u8],
        store_signature: bool,
    ) -> Result<PackageSignatureInfo, PackageSignError> {
        use super::db_key_manager::DbKeyManager;
        use super::key_manager::KeyManager;

        let path_str = package_path.display().to_string();

        // Get the signing key from the database
        let key_manager = DbKeyManager::new(self.dal.clone());
        let (public_key, private_key) = key_manager
            .get_signing_key(org_id, key_id, master_key)
            .await
            .map_err(|e| {
                audit::log_package_sign_failed(&path_str, &e.to_string());
                match e {
                    super::key_manager::KeyError::NotFound(_) => {
                        PackageSignError::KeyNotFound(key_id)
                    }
                    super::key_manager::KeyError::Revoked(_) => PackageSignError::KeyRevoked,
                    e => PackageSignError::SigningFailed(e.to_string()),
                }
            })?;

        // Sign the package
        let signature = self
            .sign_package_with_raw_key(package_path, &private_key, &public_key)
            .inspect_err(|e| {
                audit::log_package_sign_failed(&path_str, &e.to_string());
            })?;

        // Audit log: package signed successfully
        audit::log_package_signed(
            &path_str,
            &signature.package_hash,
            &signature.key_fingerprint,
        );

        // Optionally store in database, for the organization that signed
        // (CLOACINA-T-1062): a check that filters on the organization finds it.
        if store_signature {
            self.store_signature_for_org(org_id, &signature).await?;
        }

        Ok(signature)
    }

    fn sign_package_with_raw_key(
        &self,
        package_path: &Path,
        private_key: &[u8],
        public_key: &[u8],
    ) -> Result<PackageSignatureInfo, PackageSignError> {
        let package_data = std::fs::read(package_path)?;
        self.sign_package_data(&package_data, private_key, public_key)
    }

    fn sign_package_data(
        &self,
        package_data: &[u8],
        private_key: &[u8],
        public_key: &[u8],
    ) -> Result<PackageSignatureInfo, PackageSignError> {
        // Compute package hash
        let package_hash = Self::compute_data_hash(package_data)?;

        // Sign the hash
        let hash_bytes = hex::decode(&package_hash)
            .map_err(|e| PackageSignError::SigningFailed(e.to_string()))?;

        let signature = crypto_sign(&hash_bytes, private_key)
            .map_err(|e| PackageSignError::SigningFailed(e.to_string()))?;

        // Compute key fingerprint
        let fingerprint = compute_key_fingerprint(public_key);

        Ok(PackageSignatureInfo {
            package_hash,
            key_fingerprint: fingerprint,
            signature,
            signed_at: UniversalTimestamp::now(),
        })
    }

    async fn store_signature(
        &self,
        signature: &PackageSignatureInfo,
    ) -> Result<UniversalUuid, PackageSignError> {
        let id = UniversalUuid::new_v4();

        let new_sig = NewUnifiedPackageSignature {
            id,
            package_hash: signature.package_hash.clone(),
            key_fingerprint: signature.key_fingerprint.clone(),
            signature: UniversalBinary::new(signature.signature.clone()),
            signed_at: signature.signed_at,
            // No organization: a check that filters on the organization
            // (the upload of a server, the load of a runner) does not count
            // this row. `store_signature_for_org` stores one that counts.
            org_id: None,
        };

        crate::interact_on_backend!(self.dal, |conn| {
            diesel::insert_into(package_signatures::table)
                .values(&new_sig)
                .execute(conn)
        })
        .map_err(|e| PackageSignError::Database(e.to_string()))?;

        Ok(id)
    }

    async fn find_signature(
        &self,
        package_hash: &str,
    ) -> Result<Option<PackageSignatureInfo>, PackageSignError> {
        let hash = package_hash.to_string();

        let sig: Option<UnifiedPackageSignature> = crate::interact_on_backend!(self.dal, |conn| {
            package_signatures::table
                .filter(package_signatures::package_hash.eq(&hash))
                .first(conn)
                .optional()
        })
        .map_err(|e| PackageSignError::Database(e.to_string()))?;

        Ok(sig.map(Self::to_signature_info))
    }

    async fn find_signatures(
        &self,
        package_hash: &str,
    ) -> Result<Vec<PackageSignatureInfo>, PackageSignError> {
        let hash = package_hash.to_string();

        let sigs: Vec<UnifiedPackageSignature> = crate::interact_on_backend!(self.dal, |conn| {
            package_signatures::table
                .filter(package_signatures::package_hash.eq(&hash))
                .load(conn)
        })
        .map_err(|e| PackageSignError::Database(e.to_string()))?;

        Ok(sigs.into_iter().map(Self::to_signature_info).collect())
    }

    async fn verify_package(
        &self,
        package_path: &Path,
        org_id: UniversalUuid,
    ) -> Result<PackageSignatureInfo, PackageSignError> {
        use super::db_key_manager::DbKeyManager;
        use super::key_manager::KeyManager;

        // Compute package hash
        let package_hash = Self::compute_file_hash(package_path)?;

        // Find signatures for this package
        let signatures = self.find_signatures(&package_hash).await?;
        if signatures.is_empty() {
            return Err(PackageSignError::SignatureNotFound(package_hash));
        }

        // Check if any signature is from a trusted key
        let key_manager = DbKeyManager::new(self.dal.clone());
        let hash_bytes = hex::decode(&package_hash)
            .map_err(|e| PackageSignError::VerificationFailed(e.to_string()))?;

        for sig in signatures {
            // Check if this key is trusted
            if let Ok(Some(trusted_key)) = key_manager
                .find_trusted_key(org_id, &sig.key_fingerprint)
                .await
            {
                // Verify the signature
                if verify_signature(&hash_bytes, &sig.signature, &trusted_key.public_key).is_ok() {
                    return Ok(sig);
                }
            }
        }

        Err(PackageSignError::VerificationFailed(
            "No valid signature from a trusted key".to_string(),
        ))
    }

    fn verify_package_with_detached_signature(
        &self,
        package_path: &Path,
        signature: &DetachedSignature,
        public_key: &[u8],
    ) -> Result<(), PackageSignError> {
        // Verify algorithm
        if signature.algorithm != DetachedSignature::ALGORITHM {
            return Err(PackageSignError::InvalidSignatureFile(format!(
                "Unsupported algorithm: {}",
                signature.algorithm
            )));
        }

        // Compute package hash
        let package_hash = Self::compute_file_hash(package_path)?;

        // Verify hash matches
        if package_hash != signature.package_hash {
            return Err(PackageSignError::VerificationFailed(
                "Package hash does not match signature".to_string(),
            ));
        }

        // Verify key fingerprint matches
        let expected_fingerprint = compute_key_fingerprint(public_key);
        if expected_fingerprint != signature.key_fingerprint {
            return Err(PackageSignError::VerificationFailed(
                "Key fingerprint does not match signature".to_string(),
            ));
        }

        // Verify signature
        let hash_bytes = hex::decode(&package_hash)
            .map_err(|e| PackageSignError::VerificationFailed(e.to_string()))?;
        let sig_bytes = signature.signature_bytes()?;

        verify_signature(&hash_bytes, &sig_bytes, public_key)
            .map_err(|_| PackageSignError::VerificationFailed("Invalid signature".to_string()))?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::generate_signing_keypair;
    use tempfile::NamedTempFile;

    #[test]
    fn test_sign_and_verify_with_raw_key() {
        // Create a temporary file to sign
        let temp_file = NamedTempFile::new().unwrap();
        std::fs::write(temp_file.path(), b"test package content").unwrap();

        // Generate a keypair
        let keypair = generate_signing_keypair();

        // Create a signer (we can't use DbPackageSigner without a database)
        // but we can test the raw key signing functions
        let package_data = std::fs::read(temp_file.path()).unwrap();
        let package_hash = DbPackageSigner::compute_data_hash(&package_data).unwrap();

        // Sign
        let hash_bytes = hex::decode(&package_hash).unwrap();
        let signature = crate::crypto::sign_package(&hash_bytes, &keypair.private_key).unwrap();

        // Verify
        let result = crate::crypto::verify_signature(&hash_bytes, &signature, &keypair.public_key);
        assert!(result.is_ok());
    }

    #[test]
    fn test_detached_signature_roundtrip() {
        let info = PackageSignatureInfo {
            package_hash: "abc123".to_string(),
            key_fingerprint: "def456".to_string(),
            signature: vec![0u8; 64],
            signed_at: UniversalTimestamp::now(),
        };

        let detached = DetachedSignature::from_signature_info(&info);

        // Roundtrip through JSON
        let json = detached.to_json().unwrap();
        let parsed = DetachedSignature::from_json(&json).unwrap();

        assert_eq!(parsed.version, DetachedSignature::VERSION);
        assert_eq!(parsed.algorithm, DetachedSignature::ALGORITHM);
        assert_eq!(parsed.package_hash, info.package_hash);
        assert_eq!(parsed.key_fingerprint, info.key_fingerprint);
        assert_eq!(parsed.signature_bytes().unwrap(), info.signature);
    }

    #[test]
    fn test_detached_signature_file_io() {
        let info = PackageSignatureInfo {
            package_hash: "abc123".to_string(),
            key_fingerprint: "def456".to_string(),
            signature: vec![0u8; 64],
            signed_at: UniversalTimestamp::now(),
        };

        let detached = DetachedSignature::from_signature_info(&info);

        // Write to file
        let temp_file = NamedTempFile::new().unwrap();
        detached.write_to_file(temp_file.path()).unwrap();

        // Read back
        let loaded = DetachedSignature::read_from_file(temp_file.path()).unwrap();
        assert_eq!(loaded.package_hash, info.package_hash);
    }

    #[test]
    fn test_compute_data_hash_deterministic() {
        let data = b"hello world";
        let hash1 = DbPackageSigner::compute_data_hash(data).unwrap();
        let hash2 = DbPackageSigner::compute_data_hash(data).unwrap();
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn test_compute_data_hash_different_inputs() {
        let hash1 = DbPackageSigner::compute_data_hash(b"aaa").unwrap();
        let hash2 = DbPackageSigner::compute_data_hash(b"bbb").unwrap();
        assert_ne!(hash1, hash2);
    }

    #[test]
    fn test_compute_data_hash_empty_input() {
        let result = DbPackageSigner::compute_data_hash(b"");
        assert!(result.is_ok());
        assert!(!result.unwrap().is_empty());
    }

    #[test]
    fn test_compute_data_hash_large_payload() {
        let data = vec![0xFFu8; 10 * 1024 * 1024]; // 10 MB
        let result = DbPackageSigner::compute_data_hash(&data);
        assert!(result.is_ok());
    }

    #[test]
    fn test_compute_file_hash_matches_data_hash() {
        let temp_file = NamedTempFile::new().unwrap();
        let content = b"test content for hash comparison";
        std::fs::write(temp_file.path(), content).unwrap();

        let file_hash = DbPackageSigner::compute_file_hash(temp_file.path()).unwrap();
        let data_hash = DbPackageSigner::compute_data_hash(content).unwrap();
        assert_eq!(file_hash, data_hash);
    }

    #[test]
    fn test_compute_file_hash_nonexistent_file() {
        let result = DbPackageSigner::compute_file_hash(std::path::Path::new("/nonexistent/file"));
        assert!(result.is_err());
    }

    #[test]
    fn test_detached_signature_invalid_json() {
        let result = DetachedSignature::from_json("not valid json");
        assert!(result.is_err());
    }

    #[test]
    fn test_detached_signature_version_and_algorithm() {
        let info = PackageSignatureInfo {
            package_hash: "hash".to_string(),
            key_fingerprint: "fp".to_string(),
            signature: vec![1, 2, 3],
            signed_at: UniversalTimestamp::now(),
        };
        let detached = DetachedSignature::from_signature_info(&info);
        assert_eq!(detached.version, DetachedSignature::VERSION);
        assert_eq!(detached.algorithm, DetachedSignature::ALGORITHM);
    }

    #[test]
    fn test_detached_signature_corrupted_base64() {
        let info = PackageSignatureInfo {
            package_hash: "hash".to_string(),
            key_fingerprint: "fp".to_string(),
            signature: vec![1, 2, 3],
            signed_at: UniversalTimestamp::now(),
        };
        let mut detached = DetachedSignature::from_signature_info(&info);
        detached.signature = "not!valid!base64!!!".to_string();
        let result = detached.signature_bytes();
        assert!(result.is_err());
    }

    #[test]
    fn test_sign_verify_roundtrip_different_data() {
        let keypair = generate_signing_keypair();

        for content in &[
            b"small".as_slice(),
            b"medium content here",
            &vec![0xAB; 1024],
        ] {
            let hash = DbPackageSigner::compute_data_hash(content).unwrap();
            let hash_bytes = hex::decode(&hash).unwrap();
            let signature = crate::crypto::sign_package(&hash_bytes, &keypair.private_key).unwrap();
            let result =
                crate::crypto::verify_signature(&hash_bytes, &signature, &keypair.public_key);
            assert!(
                result.is_ok(),
                "verification failed for content of len {}",
                content.len()
            );
        }
    }

    #[test]
    fn test_sign_verify_wrong_key_fails() {
        let keypair1 = generate_signing_keypair();
        let keypair2 = generate_signing_keypair();

        let data = b"test data";
        let hash = DbPackageSigner::compute_data_hash(data).unwrap();
        let hash_bytes = hex::decode(&hash).unwrap();
        let signature = crate::crypto::sign_package(&hash_bytes, &keypair1.private_key).unwrap();

        // Verify with wrong key should fail
        let result = crate::crypto::verify_signature(&hash_bytes, &signature, &keypair2.public_key);
        assert!(result.is_err());
    }

    #[test]
    fn test_sign_verify_tampered_data_fails() {
        let keypair = generate_signing_keypair();

        let data = b"original data";
        let hash = DbPackageSigner::compute_data_hash(data).unwrap();
        let hash_bytes = hex::decode(&hash).unwrap();
        let signature = crate::crypto::sign_package(&hash_bytes, &keypair.private_key).unwrap();

        // Verify with tampered hash should fail
        let tampered_hash = DbPackageSigner::compute_data_hash(b"tampered data").unwrap();
        let tampered_bytes = hex::decode(&tampered_hash).unwrap();
        let result =
            crate::crypto::verify_signature(&tampered_bytes, &signature, &keypair.public_key);
        assert!(result.is_err());
    }

    // ── Database-backed PackageSigner tests ──────────────────────────

    #[cfg(feature = "sqlite")]
    mod db_tests {
        use super::*;
        use crate::dal::unified::DAL;
        use crate::database::Database;
        use crate::security::db_key_manager::DbKeyManager;
        use crate::security::key_manager::KeyManager;

        async fn unique_dal() -> DAL {
            let url = format!(
                "file:pkgsign_test_{}?mode=memory&cache=shared",
                uuid::Uuid::new_v4()
            );
            let db = Database::new(&url, "", 5);
            db.run_migrations()
                .await
                .expect("migrations should succeed");
            DAL::new(db)
        }

        fn master_key() -> [u8; 32] {
            [0u8; 32]
        }

        #[tokio::test]
        async fn test_sign_package_data_with_raw_key() {
            let dal = unique_dal().await;
            let signer = DbPackageSigner::new(dal);
            let keypair = generate_signing_keypair();

            let data = b"package binary content";
            let sig_info = signer
                .sign_package_data(data, &keypair.private_key, &keypair.public_key)
                .unwrap();

            assert!(!sig_info.package_hash.is_empty());
            assert_eq!(sig_info.signature.len(), 64);
            assert!(!sig_info.key_fingerprint.is_empty());
        }

        #[tokio::test]
        async fn test_sign_package_with_raw_key_file() {
            let dal = unique_dal().await;
            let signer = DbPackageSigner::new(dal);
            let keypair = generate_signing_keypair();

            let temp_file = NamedTempFile::new().unwrap();
            std::fs::write(temp_file.path(), b"file based content").unwrap();

            let sig_info = signer
                .sign_package_with_raw_key(
                    temp_file.path(),
                    &keypair.private_key,
                    &keypair.public_key,
                )
                .unwrap();

            assert!(!sig_info.package_hash.is_empty());
            assert_eq!(sig_info.signature.len(), 64);
        }

        #[tokio::test]
        async fn test_store_and_find_signature() {
            let dal = unique_dal().await;
            let signer = DbPackageSigner::new(dal);
            let keypair = generate_signing_keypair();

            let data = b"storable package";
            let sig_info = signer
                .sign_package_data(data, &keypair.private_key, &keypair.public_key)
                .unwrap();

            let _sig_id = signer.store_signature(&sig_info).await.unwrap();

            let found = signer.find_signature(&sig_info.package_hash).await.unwrap();
            assert!(found.is_some());
            let found = found.unwrap();
            assert_eq!(found.package_hash, sig_info.package_hash);
            assert_eq!(found.key_fingerprint, sig_info.key_fingerprint);
        }

        #[tokio::test]
        async fn test_find_signature_not_found() {
            let dal = unique_dal().await;
            let signer = DbPackageSigner::new(dal);

            let found = signer.find_signature("nonexistent_hash").await.unwrap();
            assert!(found.is_none());
        }

        #[tokio::test]
        async fn test_find_signatures_multiple() {
            let dal = unique_dal().await;
            let signer = DbPackageSigner::new(dal);
            let kp1 = generate_signing_keypair();
            let kp2 = generate_signing_keypair();

            let data = b"multi-signed package";
            let sig1 = signer
                .sign_package_data(data, &kp1.private_key, &kp1.public_key)
                .unwrap();
            let sig2 = signer
                .sign_package_data(data, &kp2.private_key, &kp2.public_key)
                .unwrap();

            signer.store_signature(&sig1).await.unwrap();
            signer.store_signature(&sig2).await.unwrap();

            let sigs = signer.find_signatures(&sig1.package_hash).await.unwrap();
            assert_eq!(sigs.len(), 2);
        }

        #[tokio::test]
        async fn test_sign_package_with_db_key() {
            let dal = unique_dal().await;
            let km = DbKeyManager::new(dal.clone());
            let signer = DbPackageSigner::new(dal);
            let org_id = UniversalUuid::new_v4();
            let mk = master_key();

            let key_info = km
                .create_signing_key(org_id, "signer-key", &mk)
                .await
                .unwrap();

            let temp_file = NamedTempFile::new().unwrap();
            std::fs::write(temp_file.path(), b"db-key-signed package").unwrap();

            let sig_info = signer
                .sign_package_with_db_key(temp_file.path(), org_id, key_info.id, &mk, false)
                .await
                .unwrap();

            assert!(!sig_info.package_hash.is_empty());
            assert_eq!(sig_info.signature.len(), 64);
        }

        #[tokio::test]
        async fn test_sign_package_with_db_key_and_store() {
            let dal = unique_dal().await;
            let km = DbKeyManager::new(dal.clone());
            let signer = DbPackageSigner::new(dal);
            let org_id = UniversalUuid::new_v4();
            let mk = master_key();

            let key_info = km
                .create_signing_key(org_id, "store-key", &mk)
                .await
                .unwrap();

            let temp_file = NamedTempFile::new().unwrap();
            std::fs::write(temp_file.path(), b"stored signature content").unwrap();

            let sig_info = signer
                .sign_package_with_db_key(temp_file.path(), org_id, key_info.id, &mk, true)
                .await
                .unwrap();

            // Verify the signature was stored
            let found = signer.find_signature(&sig_info.package_hash).await.unwrap();
            assert!(found.is_some());
        }

        #[tokio::test]
        async fn test_sign_package_with_db_key_revoked_fails() {
            let dal = unique_dal().await;
            let km = DbKeyManager::new(dal.clone());
            let signer = DbPackageSigner::new(dal);
            let org_id = UniversalUuid::new_v4();
            let mk = master_key();

            let key_info = km
                .create_signing_key(org_id, "revoked-signer", &mk)
                .await
                .unwrap();
            km.revoke_signing_key(org_id, key_info.id).await.unwrap();

            let temp_file = NamedTempFile::new().unwrap();
            std::fs::write(temp_file.path(), b"content").unwrap();

            let result = signer
                .sign_package_with_db_key(temp_file.path(), org_id, key_info.id, &mk, false)
                .await;
            assert!(matches!(result, Err(PackageSignError::KeyRevoked)));
        }

        /// CLOACINA-T-1060: an owner cannot sign with a key of a different owner.
        #[tokio::test]
        async fn test_sign_package_with_db_key_of_another_org_is_refused() {
            let dal = unique_dal().await;
            let km = DbKeyManager::new(dal.clone());
            let signer = DbPackageSigner::new(dal);
            let owner_org = UniversalUuid::new_v4();
            let other_org = UniversalUuid::new_v4();
            let mk = master_key();

            let key_info = km
                .create_signing_key(owner_org, "owner-signer", &mk)
                .await
                .unwrap();

            let temp_file = NamedTempFile::new().unwrap();
            std::fs::write(temp_file.path(), b"content").unwrap();

            let result = signer
                .sign_package_with_db_key(temp_file.path(), other_org, key_info.id, &mk, true)
                .await;
            assert!(
                matches!(result, Err(PackageSignError::KeyNotFound(id)) if id == key_info.id),
                "another org signed with the key: {result:?}"
            );
        }

        #[tokio::test]
        async fn test_sign_package_with_db_key_not_found() {
            let dal = unique_dal().await;
            let signer = DbPackageSigner::new(dal);

            let temp_file = NamedTempFile::new().unwrap();
            std::fs::write(temp_file.path(), b"content").unwrap();

            let result = signer
                .sign_package_with_db_key(
                    temp_file.path(),
                    UniversalUuid::new_v4(),
                    UniversalUuid::new_v4(),
                    &[0u8; 32],
                    false,
                )
                .await;
            assert!(matches!(result, Err(PackageSignError::KeyNotFound(_))));
        }

        #[tokio::test]
        async fn test_verify_package_with_detached_signature() {
            let dal = unique_dal().await;
            let signer = DbPackageSigner::new(dal);
            let keypair = generate_signing_keypair();

            let temp_file = NamedTempFile::new().unwrap();
            let content = b"detached-sig verification content";
            std::fs::write(temp_file.path(), content).unwrap();

            let sig_info = signer
                .sign_package_with_raw_key(
                    temp_file.path(),
                    &keypair.private_key,
                    &keypair.public_key,
                )
                .unwrap();

            let detached = DetachedSignature::from_signature_info(&sig_info);

            let result = signer.verify_package_with_detached_signature(
                temp_file.path(),
                &detached,
                &keypair.public_key,
            );
            assert!(result.is_ok());
        }

        #[tokio::test]
        async fn test_verify_package_detached_tampered_fails() {
            let dal = unique_dal().await;
            let signer = DbPackageSigner::new(dal);
            let keypair = generate_signing_keypair();

            let temp_file = NamedTempFile::new().unwrap();
            std::fs::write(temp_file.path(), b"original content").unwrap();

            let sig_info = signer
                .sign_package_with_raw_key(
                    temp_file.path(),
                    &keypair.private_key,
                    &keypair.public_key,
                )
                .unwrap();

            let detached = DetachedSignature::from_signature_info(&sig_info);

            // Tamper with the file
            std::fs::write(temp_file.path(), b"tampered content").unwrap();

            let result = signer.verify_package_with_detached_signature(
                temp_file.path(),
                &detached,
                &keypair.public_key,
            );
            assert!(matches!(
                result,
                Err(PackageSignError::VerificationFailed(_))
            ));
        }

        #[tokio::test]
        async fn test_verify_package_detached_wrong_key_fails() {
            let dal = unique_dal().await;
            let signer = DbPackageSigner::new(dal);
            let keypair1 = generate_signing_keypair();
            let keypair2 = generate_signing_keypair();

            let temp_file = NamedTempFile::new().unwrap();
            std::fs::write(temp_file.path(), b"signed content").unwrap();

            let sig_info = signer
                .sign_package_with_raw_key(
                    temp_file.path(),
                    &keypair1.private_key,
                    &keypair1.public_key,
                )
                .unwrap();
            let detached = DetachedSignature::from_signature_info(&sig_info);

            let result = signer.verify_package_with_detached_signature(
                temp_file.path(),
                &detached,
                &keypair2.public_key,
            );
            assert!(matches!(
                result,
                Err(PackageSignError::VerificationFailed(_))
            ));
        }

        #[tokio::test]
        async fn test_verify_package_detached_wrong_algorithm() {
            let dal = unique_dal().await;
            let signer = DbPackageSigner::new(dal);
            let keypair = generate_signing_keypair();

            let temp_file = NamedTempFile::new().unwrap();
            std::fs::write(temp_file.path(), b"content").unwrap();

            let sig_info = signer
                .sign_package_with_raw_key(
                    temp_file.path(),
                    &keypair.private_key,
                    &keypair.public_key,
                )
                .unwrap();
            let mut detached = DetachedSignature::from_signature_info(&sig_info);
            detached.algorithm = "rsa".to_string();

            let result = signer.verify_package_with_detached_signature(
                temp_file.path(),
                &detached,
                &keypair.public_key,
            );
            assert!(matches!(
                result,
                Err(PackageSignError::InvalidSignatureFile(_))
            ));
        }

        #[tokio::test]
        async fn test_verify_package_trusted_key() {
            let dal = unique_dal().await;
            let km = DbKeyManager::new(dal.clone());
            let signer = DbPackageSigner::new(dal);
            let org_id = UniversalUuid::new_v4();
            let mk = master_key();

            // Create a signing key and sign a package
            let key_info = km
                .create_signing_key(org_id, "verify-key", &mk)
                .await
                .unwrap();

            let temp_file = NamedTempFile::new().unwrap();
            std::fs::write(temp_file.path(), b"verifiable content").unwrap();

            let sig_info = signer
                .sign_package_with_db_key(temp_file.path(), org_id, key_info.id, &mk, true)
                .await
                .unwrap();

            // Trust the signing key's public key for verification
            km.trust_public_key(org_id, &key_info.public_key, Some("self-trust"))
                .await
                .unwrap();

            // Verify the package
            let result = signer.verify_package(temp_file.path(), org_id).await;
            assert!(result.is_ok());
            let verified = result.unwrap();
            assert_eq!(verified.package_hash, sig_info.package_hash);
        }

        #[tokio::test]
        async fn test_verify_package_no_signature_fails() {
            let dal = unique_dal().await;
            let signer = DbPackageSigner::new(dal);
            let org_id = UniversalUuid::new_v4();

            let temp_file = NamedTempFile::new().unwrap();
            std::fs::write(temp_file.path(), b"unsigned content").unwrap();

            let result = signer.verify_package(temp_file.path(), org_id).await;
            assert!(matches!(
                result,
                Err(PackageSignError::SignatureNotFound(_))
            ));
        }
    }
}
