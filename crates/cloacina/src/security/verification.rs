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

//! The check of the author of a package (CLOACINA-A-0018, CLOACINA-T-1780).
//!
//! The author signs the package digest: the SHA-256 of the files of the
//! package, as `fidius_core::package::package_digest` computes it. The
//! signature is the file `package.sig` of the archive, 64 bytes of Ed25519.
//! It does not name its key. So the check tries each key that counts.
//!
//! This module gives:
//! - [`SecurityConfig`], the signature settings;
//! - [`AuthorTrust`], which keys count for a package;
//! - [`VerificationError`], one error for each type of failure.

use ed25519_dalek::{Signature, VerifyingKey};
use thiserror::Error;

use super::audit;
use super::{DbKeyManager, KeyError, KeyManager, TrustedKeyInfo};
use crate::dal::DAL;
use crate::database::Database;
use crate::database::universal_types::UniversalUuid;

/// The security settings of package verification.
#[derive(Debug, Clone, Default)]
pub struct SecurityConfig {
    /// Whether a package must have a signature (default: false).
    ///
    /// When `true`, a package without a valid signature from a trusted key
    /// does not load, with a hard error.
    ///
    /// When `false`, packages load without verification (for local development).
    pub require_signatures: bool,

    /// The optional master key that decrypts signing keys.
    ///
    /// You need it only to sign with signing keys from the database. To only
    /// verify (to load packages), you do not need it.
    pub key_encryption_key: Option<[u8; 32]>,

    /// The verification org of the server (CLOACINA-A-0018). The check of an
    /// upload to a tenant first uses the trusted keys of the tenant
    /// ([`super::tenant_org_id`]). Then it uses the keys of this verification
    /// org, if there is one. Each tenant trusts a key of the verification org.
    /// `None` means that each tenant trusts only its own keys.
    pub verification_org_id: Option<UniversalUuid>,
}

impl SecurityConfig {
    /// Creates security settings that require signatures.
    pub fn require_signatures() -> Self {
        Self {
            require_signatures: true,
            key_encryption_key: None,
            verification_org_id: None,
        }
    }

    /// Sets the key encryption key, to sign with keys from the database.
    pub fn with_encryption_key(mut self, key: [u8; 32]) -> Self {
        self.key_encryption_key = Some(key);
        self
    }
}

/// Why the check of the author refuses a package.
#[derive(Debug, Error)]
pub enum VerificationError {
    /// The package has no `package.sig`.
    #[error("the package has no signature")]
    SignatureNotFound,

    /// `package.sig` does not have 64 bytes.
    #[error("package.sig is not a signature: it has {0} bytes, not 64")]
    MalformedSignature(usize),

    /// No trusted key made the signature, or a file of the package changed
    /// after it. The signature does not tell the two apart.
    #[error("no trusted key made the signature of these files")]
    UntrustedSigner,

    /// A key made the signature that had the trust, and a revoke took it
    /// (CLOACINA-T-1062).
    #[error("a revoked key signed the package: {fingerprint}")]
    RevokedSigner {
        /// The fingerprint of the key.
        fingerprint: String,
    },

    /// The read of the keys fails.
    #[error("the read of the trusted keys failed: {0}")]
    Keys(#[from] KeyError),
}

impl VerificationError {
    /// The code of the refusal, for the answer to an upload. `None` when the
    /// check could not run.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::SignatureNotFound => Some("signature_required"),
            Self::MalformedSignature(_) => Some("malformed_signature"),
            Self::UntrustedSigner => Some("untrusted_signer"),
            Self::RevokedSigner { .. } => Some("signer_revoked"),
            Self::Keys(_) => None,
        }
    }
}

/// The key that signed a package, and the owner that trusts it.
#[derive(Debug, Clone)]
pub struct Author {
    /// The fingerprint of the key.
    pub fingerprint: String,
    /// The name of the trusted key, if it has one.
    pub key_name: Option<String>,
    /// The owner (`org_id`) whose trusted keys have the key.
    pub trusted_by: UniversalUuid,
}

/// Which author keys count for a package, and if it needs a signature.
///
/// Each check reads the keys again. So a revoke counts at once.
#[derive(Clone)]
pub struct AuthorTrust {
    /// The owners whose trusted keys count, in order: the tenant, then the
    /// verification org of the server, if there is one.
    pub org_ids: Vec<UniversalUuid>,
    /// The database that has the trusted keys.
    pub database: Database,
    /// If the check refuses a package with no signature. It always checks a
    /// signature that is there.
    pub required: bool,
}

impl AuthorTrust {
    fn key_manager(&self) -> DbKeyManager {
        DbKeyManager::new(DAL::new(self.database.clone()))
    }

    /// Each key that counts now, with its owner.
    async fn live_keys(&self) -> Result<Vec<(TrustedKeyInfo, UniversalUuid)>, KeyError> {
        let key_manager = self.key_manager();
        let mut keys = Vec::new();
        for org in &self.org_ids {
            let trusted = key_manager.list_trusted_keys(*org).await?;
            keys.extend(trusted.into_iter().map(|key| (key, *org)));
        }
        Ok(keys)
    }

    /// The keys that count now, for a catalog.
    ///
    /// # Errors
    ///
    /// Returns [`VerificationError::Keys`] when the read of the keys fails.
    pub async fn verifying_keys(&self) -> Result<Vec<VerifyingKey>, VerificationError> {
        let keys = self.live_keys().await?;
        Ok(keys
            .iter()
            .filter_map(|(key, _)| verifying_key(key))
            .collect())
    }

    /// Finds the key that signed a package. `digest` is the package digest, and
    /// `signature` has the bytes of `package.sig`.
    ///
    /// The first owner that trusts the key decides, and the result names it.
    ///
    /// # Errors
    ///
    /// Returns [`VerificationError::SignatureNotFound`] with no signature, also
    /// when `required` is `false`. Returns [`VerificationError::RevokedSigner`] when
    /// a revoke took the trust from the key, and
    /// [`VerificationError::UntrustedSigner`] when no owner ever gave it.
    /// Returns the other errors for a broken signature and for a failed read.
    pub async fn check(
        &self,
        digest: &[u8; 32],
        signature: Option<&[u8]>,
    ) -> Result<Author, VerificationError> {
        let signature = signature.ok_or(VerificationError::SignatureNotFound)?;
        let hash = hex::encode(digest);
        let result = self.author_of(digest, signature).await;
        match &result {
            Ok(author) => audit::log_verification_success(
                author.trusted_by,
                &hash,
                &author.fingerprint,
                author.key_name.as_deref(),
            ),
            Err(e) => {
                if let Some(code) = e.code() {
                    let org = self.org_ids.first().copied();
                    let org = org.unwrap_or(UniversalUuid(uuid::Uuid::nil()));
                    let signer = match e {
                        VerificationError::RevokedSigner { fingerprint } => Some(&**fingerprint),
                        _ => None,
                    };
                    audit::log_verification_failure(org, &hash, code, signer);
                }
            }
        }
        result
    }

    /// As [`Self::check`], with no event in the audit log.
    pub(crate) async fn author_of(
        &self,
        digest: &[u8; 32],
        signature: &[u8],
    ) -> Result<Author, VerificationError> {
        let bytes: [u8; 64] = signature
            .try_into()
            .map_err(|_| VerificationError::MalformedSignature(signature.len()))?;
        let signature = Signature::from_bytes(&bytes);
        // The same check as the catalog of fidius.
        let signed = |key: &TrustedKeyInfo| {
            verifying_key(key).is_some_and(|key| key.verify_strict(digest, &signature).is_ok())
        };

        let keys = self.live_keys().await?;
        if let Some((key, org)) = keys.into_iter().find(|(key, _)| signed(key)) {
            return Ok(Author {
                fingerprint: key.fingerprint,
                key_name: key.key_name,
                trusted_by: org,
            });
        }
        let keys = self.key_manager().keys_ever_trusted(&self.org_ids).await?;
        Err(match keys.into_iter().find(signed) {
            Some(key) => VerificationError::RevokedSigner {
                fingerprint: key.fingerprint,
            },
            None => VerificationError::UntrustedSigner,
        })
    }
}

/// `None` for a stored key that is not a point of the curve: it signs nothing.
fn verifying_key(key: &TrustedKeyInfo) -> Option<VerifyingKey> {
    VerifyingKey::try_from(key.public_key.as_slice()).ok()
}
