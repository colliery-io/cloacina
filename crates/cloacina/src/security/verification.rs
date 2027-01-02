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

use std::sync::Arc;

use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::audit;
use super::{DbKeyManager, KeyError, KeyManager, TrustedKeyInfo};
use crate::crypto::compute_key_fingerprint;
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
#[derive(Clone)]
pub struct AuthorTrust {
    keys: AuthorKeys,
    /// If the check refuses a package with no signature. It always checks a
    /// signature that is there.
    pub required: bool,
}

impl std::fmt::Debug for AuthorTrust {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorTrust")
            .field("org_ids", &self.org_ids())
            .field("required", &self.required)
            .finish_non_exhaustive()
    }
}

/// Where [`AuthorTrust`] gets the keys.
#[derive(Clone)]
enum AuthorKeys {
    /// Each check reads the keys again. So a revoke counts at once.
    Database {
        /// The owners whose trusted keys count, in order: the tenant, then the
        /// verification org of the server, if there is one.
        org_ids: Vec<UniversalUuid>,
        database: Database,
    },
    /// The keys at the start of a build, from the server.
    Given(Arc<GivenKeys>),
}

/// The value of [`AUTHOR_TRUST_ENV`]. It holds public keys only.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GivenKeys {
    required: bool,
    org_ids: Vec<UniversalUuid>,
    live: Vec<AuthorKey>,
    revoked: Vec<AuthorKey>,
}

/// A public key of an author, and the owner that trusts it or trusted it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct AuthorKey {
    /// The 32 bytes of the key, as hex.
    public_key: String,
    org_id: UniversalUuid,
    #[serde(skip)]
    name: Option<String>,
}

impl AuthorKey {
    fn new(key: TrustedKeyInfo, org_id: UniversalUuid) -> Self {
        Self {
            public_key: hex::encode(key.public_key),
            org_id,
            name: key.key_name,
        }
    }

    /// `None` for a stored key that is not a point of the curve: it signs nothing.
    fn verifying_key(&self) -> Option<VerifyingKey> {
        let bytes = hex::decode(&self.public_key).ok()?;
        VerifyingKey::try_from(bytes.as_slice()).ok()
    }

    fn signed(&self, digest: &[u8; 32], signature: &Signature) -> bool {
        // The same check as the catalog of fidius.
        self.verifying_key()
            .is_some_and(|key| key.verify_strict(digest, signature).is_ok())
    }

    fn fingerprint(&self) -> String {
        compute_key_fingerprint(&hex::decode(&self.public_key).unwrap_or_default())
    }
}

/// The environment variable with the author keys for a build that the server
/// starts. The build connects with the role of its tenant, which cannot read
/// the table of the trusted keys.
pub const AUTHOR_TRUST_ENV: &str = "CLOACINA_AUTHOR_TRUST";

impl AuthorTrust {
    /// The trusted keys of `org_ids` in `database`. The first owner that trusts
    /// a key decides: give the tenant first.
    pub fn of_database(org_ids: Vec<UniversalUuid>, database: Database, required: bool) -> Self {
        Self {
            keys: AuthorKeys::Database { org_ids, database },
            required,
        }
    }

    /// Who can sign a package of a tenant: a trusted key of the tenant, or of
    /// the verification org of the server (CLOACINA-A-0018). `database` has the
    /// trusted keys.
    pub fn of_tenant(tenant: &str, database: Database, config: &SecurityConfig) -> Self {
        let org_ids = super::author_org_ids(tenant, config.verification_org_id);
        Self::of_database(org_ids, database, config.require_signatures)
    }

    /// The keys from the value of [`AUTHOR_TRUST_ENV`].
    ///
    /// # Errors
    ///
    /// Returns an error when `text` is not such a value.
    pub fn from_text(text: &str) -> Result<Self, serde_json::Error> {
        let given: GivenKeys = serde_json::from_str(text)?;
        Ok(Self {
            required: given.required,
            keys: AuthorKeys::Given(Arc::new(given)),
        })
    }

    /// The value of [`AUTHOR_TRUST_ENV`], with the keys of this moment.
    ///
    /// # Errors
    ///
    /// Returns [`VerificationError::Keys`] when the read of the keys fails.
    pub async fn to_text(&self) -> Result<String, VerificationError> {
        let live = self.live_keys().await?;
        let mut revoked = self.keys_ever_trusted().await?;
        revoked.retain(|old| !live.iter().any(|key| key.public_key == old.public_key));
        let given = GivenKeys {
            required: self.required,
            org_ids: self.org_ids().to_vec(),
            live,
            revoked,
        };
        Ok(serde_json::to_string(&given).map_err(|e| KeyError::Database(e.to_string()))?)
    }

    fn org_ids(&self) -> &[UniversalUuid] {
        match &self.keys {
            AuthorKeys::Database { org_ids, .. } => org_ids,
            AuthorKeys::Given(given) => &given.org_ids,
        }
    }

    /// Each key that counts now, with its owner.
    async fn live_keys(&self) -> Result<Vec<AuthorKey>, KeyError> {
        match &self.keys {
            AuthorKeys::Database { org_ids, database } => {
                let key_manager = DbKeyManager::new(DAL::new(database.clone()));
                let mut keys = Vec::new();
                for org in org_ids {
                    let trusted = key_manager.list_trusted_keys(*org).await?;
                    keys.extend(trusted.into_iter().map(|key| AuthorKey::new(key, *org)));
                }
                Ok(keys)
            }
            AuthorKeys::Given(given) => Ok(given.live.clone()),
        }
    }

    /// Each key that had the trust at some time. A given trust names only the
    /// revoked ones.
    async fn keys_ever_trusted(&self) -> Result<Vec<AuthorKey>, KeyError> {
        match &self.keys {
            AuthorKeys::Database { org_ids, database } => {
                let key_manager = DbKeyManager::new(DAL::new(database.clone()));
                let keys = key_manager.keys_ever_trusted(org_ids).await?;
                Ok(keys
                    .into_iter()
                    .map(|key| {
                        let org = key.org_id;
                        AuthorKey::new(key, org)
                    })
                    .collect())
            }
            AuthorKeys::Given(given) => Ok(given.revoked.clone()),
        }
    }

    /// The keys that count now, for a catalog.
    ///
    /// # Errors
    ///
    /// Returns [`VerificationError::Keys`] when the read of the keys fails.
    pub async fn verifying_keys(&self) -> Result<Vec<VerifyingKey>, VerificationError> {
        let keys = self.live_keys().await?;
        Ok(keys.iter().filter_map(AuthorKey::verifying_key).collect())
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
                    let org = self.org_ids().first().copied();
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
        let signed = |key: &AuthorKey| key.signed(digest, &signature);

        let keys = self.live_keys().await?;
        if let Some(key) = keys.into_iter().find(signed) {
            return Ok(Author {
                fingerprint: key.fingerprint(),
                key_name: key.name,
                trusted_by: key.org_id,
            });
        }
        let keys = self.keys_ever_trusted().await?;
        Err(match keys.iter().find(|key| signed(key)) {
            Some(key) => VerificationError::RevokedSigner {
                fingerprint: key.fingerprint(),
            },
            None => VerificationError::UntrustedSigner,
        })
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use crate::crypto::{generate_signing_keypair, sign_package};

    /// A build that the server starts gets the same answers from the text as from
    /// the database at that moment.
    #[tokio::test]
    async fn the_keys_of_a_text_count_as_those_of_the_database() {
        let database = crate::database::test_database().await;
        let keys = DbKeyManager::new(DAL::new(database.clone()));
        let (tenant, server) = (UniversalUuid::new_v4(), UniversalUuid::new_v4());
        let [live, revoked, of_server, unknown] = [(); 4].map(|()| generate_signing_keypair());
        let trust = async |org, key: &crate::crypto::GeneratedKeypair| {
            let trusted = keys.trust_public_key(org, &key.public_key, Some("release"));
            trusted.await.unwrap().id
        };
        trust(tenant, &live).await;
        let id = trust(tenant, &revoked).await;
        keys.revoke_trusted_key(tenant, id).await.unwrap();
        trust(server, &of_server).await;

        let stored = AuthorTrust::of_database(vec![tenant, server], database, true);
        let text = stored.to_text().await.unwrap();
        let given = AuthorTrust::from_text(&text).unwrap();
        assert!(given.required);
        let digest = [7u8; 32];
        let sign = |key: &crate::crypto::GeneratedKeypair| {
            sign_package(&digest, &key.private_key).unwrap().to_vec()
        };
        for (key, owner) in [(&live, tenant), (&of_server, server)] {
            for trust in [&stored, &given] {
                let author = trust.check(&digest, Some(&sign(key))).await.unwrap();
                assert_eq!(author.trusted_by, owner);
                assert_eq!(author.fingerprint, compute_key_fingerprint(&key.public_key));
            }
        }
        for (key, code) in [(&revoked, "signer_revoked"), (&unknown, "untrusted_signer")] {
            for trust in [&stored, &given] {
                let error = trust.check(&digest, Some(&sign(key))).await.unwrap_err();
                assert_eq!(error.code(), Some(code));
            }
        }
        assert!(AuthorTrust::from_text("{}").is_err());
    }
}
