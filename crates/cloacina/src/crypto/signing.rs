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

//! Ed25519 functions for package signatures.
//!
//! The functions:
//! - Make Ed25519 signing key pairs.
//! - Compute SHA-256 key fingerprints.
//! - Sign package hashes.
//! - Verify signatures.
//! - Read and write private keys as PKCS#8 PEM.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Errors of the signing functions.
#[derive(Debug, Error)]
pub enum SigningError {
    /// The private key does not have 32 bytes. The field holds the length that the
    /// caller gave.
    #[error("Invalid private key: expected 32 bytes, got {0}")]
    InvalidPrivateKeyLength(usize),

    /// The public key does not have 32 bytes. The field holds the length that the
    /// caller gave.
    #[error("Invalid public key: expected 32 bytes, got {0}")]
    InvalidPublicKeyLength(usize),

    /// The signature does not have 64 bytes. The field holds the length that the
    /// caller gave.
    #[error("Invalid signature: expected 64 bytes, got {0}")]
    InvalidSignatureLength(usize),

    /// The code cannot make a key from the input. Examples are text that is not
    /// PEM, or public key bytes that are not a valid Ed25519 key. The field holds
    /// the cause as text.
    #[error("Failed to create signing key: {0}")]
    KeyCreationFailed(String),

    /// The code cannot make a signature. The field holds the cause as text. No
    /// code in this crate returns this variant.
    #[error("Failed to create signature: {0}")]
    SignatureFailed(String),

    /// The signature does not match the data and the public key.
    #[error("Signature verification failed")]
    VerificationFailed,
}

/// A new Ed25519 key pair.
pub struct GeneratedKeypair {
    /// The 32-byte private key seed. Encrypt it before you store it.
    pub private_key: Vec<u8>,
    /// The 32-byte public key
    pub public_key: Vec<u8>,
    /// The SHA-256 hex fingerprint of the public key
    pub fingerprint: String,
}

/// Makes a new Ed25519 signing key pair.
///
/// # Returns
///
/// A `GeneratedKeypair` with the private key, the public key and the fingerprint.
pub fn generate_signing_keypair() -> GeneratedKeypair {
    // ed25519-dalek 2 wants a rand_core 0.6 RNG; draw the 32-byte seed
    // from rand 0.10 instead (CLOACINA-T-0963).
    let mut seed = [0u8; 32];
    rand::Rng::fill_bytes(&mut rand::rng(), &mut seed);
    let signing_key = SigningKey::from_bytes(&seed);
    let verifying_key = signing_key.verifying_key();

    let public_key_bytes = verifying_key.to_bytes();
    let fingerprint = compute_key_fingerprint(&public_key_bytes);

    GeneratedKeypair {
        private_key: signing_key.to_bytes().to_vec(),
        public_key: public_key_bytes.to_vec(),
        fingerprint,
    }
}

/// The 32-byte Ed25519 public key that belongs to a 32-byte private key seed.
///
/// # Errors
///
/// Returns `SigningError` if the private key is not 32 bytes.
pub fn public_key_of(private_key: &[u8]) -> Result<Vec<u8>, SigningError> {
    let key_bytes: [u8; 32] = private_key
        .try_into()
        .map_err(|_| SigningError::InvalidPrivateKeyLength(private_key.len()))?;
    Ok(SigningKey::from_bytes(&key_bytes)
        .verifying_key()
        .to_bytes()
        .to_vec())
}

/// PEM tag of a PKCS#8 private key.
const PRIVATE_KEY_PEM_TAG: &str = "PRIVATE KEY";

/// The ASN.1 DER prefix of an Ed25519 private key in PKCS#8 (RFC 8410), version 1,
/// with no attributes. `openssl genpkey -algorithm ed25519` writes this form.
/// The 32-byte seed follows the prefix.
const ED25519_PKCS8_PREFIX: [u8; 16] = [
    0x30, 0x2e, // SEQUENCE, 46 bytes
    0x02, 0x01, 0x00, // INTEGER 0 (version)
    0x30, 0x05, // SEQUENCE, 5 bytes (algorithm identifier)
    0x06, 0x03, 0x2b, 0x65, 0x70, // OID 1.3.101.112 (Ed25519)
    0x04, 0x22, // OCTET STRING, 34 bytes
    0x04, 0x20, // OCTET STRING, 32 bytes (the seed)
];

/// Decodes an Ed25519 private key in PKCS#8 PEM (`-----BEGIN PRIVATE KEY-----`)
/// to its 32-byte seed.
///
/// # Errors
///
/// Returns `SigningError::KeyCreationFailed` when the text is not PEM. It gives
/// the same error for a PEM with a different tag, such as an encrypted key, and
/// for a key that is not Ed25519. The message does not hold key material.
pub fn decode_private_key_pem(pem_str: &str) -> Result<Vec<u8>, SigningError> {
    let pem = pem::parse(pem_str)
        .map_err(|_| SigningError::KeyCreationFailed("the file is not a PEM file".to_string()))?;
    if pem.tag() != PRIVATE_KEY_PEM_TAG {
        return Err(SigningError::KeyCreationFailed(format!(
            "expected a PEM block '{}', got '{}'",
            PRIVATE_KEY_PEM_TAG,
            pem.tag()
        )));
    }
    let der = pem.contents();
    if der.len() != ED25519_PKCS8_PREFIX.len() + 32
        || der[..ED25519_PKCS8_PREFIX.len()] != ED25519_PKCS8_PREFIX
    {
        return Err(SigningError::KeyCreationFailed(
            "the key is not an unencrypted Ed25519 private key in PKCS#8".to_string(),
        ));
    }
    Ok(der[ED25519_PKCS8_PREFIX.len()..].to_vec())
}

/// Encodes a 32-byte Ed25519 private key seed as PKCS#8 PEM, the form
/// [`decode_private_key_pem`] reads.
///
/// # Errors
///
/// Returns `SigningError` if the private key is not 32 bytes.
pub fn encode_private_key_pem(private_key: &[u8]) -> Result<String, SigningError> {
    if private_key.len() != 32 {
        return Err(SigningError::InvalidPrivateKeyLength(private_key.len()));
    }
    let mut der = Vec::with_capacity(ED25519_PKCS8_PREFIX.len() + 32);
    der.extend_from_slice(&ED25519_PKCS8_PREFIX);
    der.extend_from_slice(private_key);
    Ok(pem::encode(&pem::Pem::new(PRIVATE_KEY_PEM_TAG, der)))
}

/// Computes the SHA-256 hex fingerprint of a public key.
///
/// # Arguments
///
/// * `public_key` - The 32-byte Ed25519 public key
///
/// # Returns
///
/// The SHA-256 hash of the public key, as a hex string of 64 characters.
pub fn compute_key_fingerprint(public_key: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(public_key);
    let hash = hasher.finalize();
    hex::encode(hash)
}

/// Signs a package hash with an Ed25519 private key.
///
/// # Arguments
///
/// * `package_hash` - The SHA-256 hash of the package (as raw bytes or as the bytes of a hex string)
/// * `private_key` - The 32-byte Ed25519 private key seed
///
/// # Returns
///
/// The 64-byte Ed25519 signature.
///
/// # Errors
///
/// Returns `SigningError` if the private key is not 32 bytes.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn sign_package(
    package_hash: &[u8],
    private_key: &[u8],
) -> Result<Vec<u8>, SigningError> {
    if private_key.len() != 32 {
        return Err(SigningError::InvalidPrivateKeyLength(private_key.len()));
    }

    let key_bytes: [u8; 32] = private_key
        .try_into()
        .map_err(|_| SigningError::InvalidPrivateKeyLength(private_key.len()))?;

    let signing_key = SigningKey::from_bytes(&key_bytes);
    let signature = signing_key.sign(package_hash);

    Ok(signature.to_bytes().to_vec())
}

/// Verifies a package signature with an Ed25519 public key.
///
/// # Arguments
///
/// * `package_hash` - The SHA-256 hash of the signed package
/// * `signature` - The 64-byte Ed25519 signature
/// * `public_key` - The 32-byte Ed25519 public key
///
/// # Returns
///
/// `Ok(())` if the signature is valid.
///
/// # Errors
///
/// Returns `SigningError` if a key or signature length is wrong, if the public
/// key is not valid, or if the verification fails.
pub fn verify_signature(
    package_hash: &[u8],
    signature: &[u8],
    public_key: &[u8],
) -> Result<(), SigningError> {
    if public_key.len() != 32 {
        return Err(SigningError::InvalidPublicKeyLength(public_key.len()));
    }
    if signature.len() != 64 {
        return Err(SigningError::InvalidSignatureLength(signature.len()));
    }

    let key_bytes: [u8; 32] = public_key
        .try_into()
        .map_err(|_| SigningError::InvalidPublicKeyLength(public_key.len()))?;

    let sig_bytes: [u8; 64] = signature
        .try_into()
        .map_err(|_| SigningError::InvalidSignatureLength(signature.len()))?;

    let verifying_key = VerifyingKey::from_bytes(&key_bytes)
        .map_err(|e| SigningError::KeyCreationFailed(e.to_string()))?;

    let sig = Signature::from_bytes(&sig_bytes);

    verifying_key
        .verify(package_hash, &sig)
        .map_err(|_| SigningError::VerificationFailed)
}

/// Computes the SHA-256 hash of package data.
///
/// # Arguments
///
/// * `data` - The package binary data
///
/// # Returns
///
/// The SHA-256 hash, as a hex string of 64 characters.
pub(crate) fn compute_package_hash(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let hash = hasher.finalize();
    hex::encode(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_keypair() {
        let keypair = generate_signing_keypair();

        assert_eq!(keypair.private_key.len(), 32);
        assert_eq!(keypair.public_key.len(), 32);
        assert_eq!(keypair.fingerprint.len(), 64); // SHA256 hex = 64 chars
    }

    #[test]
    fn test_sign_and_verify() {
        let keypair = generate_signing_keypair();
        let package_hash = b"test package hash data";

        let signature = sign_package(package_hash, &keypair.private_key).unwrap();

        assert_eq!(signature.len(), 64);

        // Verify should succeed
        let result = verify_signature(package_hash, &signature, &keypair.public_key);
        assert!(result.is_ok());
    }

    #[test]
    fn test_verify_wrong_key_fails() {
        let keypair1 = generate_signing_keypair();
        let keypair2 = generate_signing_keypair();
        let package_hash = b"test package hash data";

        let signature = sign_package(package_hash, &keypair1.private_key).unwrap();

        // Verify with wrong key should fail
        let result = verify_signature(package_hash, &signature, &keypair2.public_key);
        assert!(matches!(result, Err(SigningError::VerificationFailed)));
    }

    #[test]
    fn test_verify_tampered_data_fails() {
        let keypair = generate_signing_keypair();
        let package_hash = b"test package hash data";
        let tampered_hash = b"tampered package hash";

        let signature = sign_package(package_hash, &keypair.private_key).unwrap();

        // Verify with tampered data should fail
        let result = verify_signature(tampered_hash, &signature, &keypair.public_key);
        assert!(matches!(result, Err(SigningError::VerificationFailed)));
    }

    /// CLOACINA-T-1062: the key file of `cloacinactl package pack --sign`.
    #[test]
    fn test_private_key_pem_round_trip_and_public_key() {
        let keypair = generate_signing_keypair();
        let pem = encode_private_key_pem(&keypair.private_key).unwrap();
        assert!(pem.starts_with("-----BEGIN PRIVATE KEY-----"));
        let seed = decode_private_key_pem(&pem).unwrap();
        assert_eq!(seed, keypair.private_key);
        assert_eq!(public_key_of(&seed).unwrap(), keypair.public_key);
    }

    #[test]
    fn test_decode_private_key_pem_refuses_other_input() {
        let keypair = generate_signing_keypair();
        // Not PEM.
        assert!(decode_private_key_pem("not a pem").is_err());
        // A public key block.
        let public = pem::encode(&pem::Pem::new("PUBLIC KEY", keypair.public_key.clone()));
        assert!(decode_private_key_pem(&public).is_err());
        // The right tag, the wrong content.
        let short = pem::encode(&pem::Pem::new("PRIVATE KEY", vec![0u8; 20]));
        let err = decode_private_key_pem(&short).unwrap_err().to_string();
        assert!(err.contains("Ed25519"), "{err}");
        // No key material in the message.
        assert!(!err.contains(&hex::encode(&keypair.private_key)));
        assert!(public_key_of(&[0u8; 5]).is_err());
        assert!(encode_private_key_pem(&[0u8; 5]).is_err());
    }

    #[test]
    fn test_fingerprint_is_deterministic() {
        let public_key = [0x42u8; 32];

        let fp1 = compute_key_fingerprint(&public_key);
        let fp2 = compute_key_fingerprint(&public_key);

        assert_eq!(fp1, fp2);
    }

    #[test]
    fn test_invalid_key_lengths() {
        let package_hash = b"test";

        let result = sign_package(package_hash, &[0u8; 16]);
        assert!(matches!(
            result,
            Err(SigningError::InvalidPrivateKeyLength(16))
        ));

        let result = verify_signature(package_hash, &[0u8; 64], &[0u8; 16]);
        assert!(matches!(
            result,
            Err(SigningError::InvalidPublicKeyLength(16))
        ));

        let result = verify_signature(package_hash, &[0u8; 32], &[0u8; 32]);
        assert!(matches!(
            result,
            Err(SigningError::InvalidSignatureLength(32))
        ));
    }

    #[test]
    fn test_compute_package_hash() {
        let data = b"hello world";
        let hash = compute_package_hash(data);

        // SHA256 of "hello world" is known
        assert_eq!(hash.len(), 64);
        assert_eq!(
            hash,
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );
    }
}
