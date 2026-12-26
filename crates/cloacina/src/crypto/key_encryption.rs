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

//! AES-256-GCM encryption of private keys and secrets at rest.
//!
//! The database keeps private keys and secrets encrypted with AES-256-GCM.
//! The encrypted format is `nonce (12 bytes) || ciphertext || tag (16 bytes)`.
//!
//! Get the encryption key from a safe source, for example:
//! - A master key in a hardware security module (HSM).
//! - A key that a key derivation function (KDF), such as Argon2, makes from a passphrase.
//! - A key management service (KMS).

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use rand::Rng;
use thiserror::Error;

/// Errors of an encryption or a decryption.
#[derive(Debug, Error)]
pub enum KeyEncryptionError {
    /// The AES-256-GCM cipher cannot start or cannot encrypt. The field holds the
    /// cause as text.
    #[error("Encryption failed: {0}")]
    EncryptionFailed(String),

    /// The AES-256-GCM cipher cannot start or cannot decrypt. A wrong key, changed
    /// data or other associated data gives this variant. The field holds the cause
    /// as text.
    #[error("Decryption failed: {0}")]
    DecryptionFailed(String),

    /// The key does not have 32 bytes. The field holds the length that the caller
    /// gave.
    #[error("Invalid key length: expected 32 bytes, got {0}")]
    InvalidKeyLength(usize),

    /// The encrypted data has fewer than 29 bytes: the nonce, the tag and one
    /// byte of ciphertext.
    #[error("Invalid encrypted data: too short")]
    InvalidEncryptedData,
}

/// The size of the AES-256-GCM nonce in bytes.
const NONCE_SIZE: usize = 12;

/// Encrypts an Ed25519 private key with AES-256-GCM.
///
/// # Arguments
///
/// * `private_key` - The 32-byte Ed25519 private key seed to encrypt
/// * `encryption_key` - The 32-byte AES-256 encryption key
///
/// # Returns
///
/// The encrypted data, in the format `nonce (12 bytes) || ciphertext || tag (16 bytes)`.
///
/// # Errors
///
/// Returns `KeyEncryptionError` if the encryption key is not 32 bytes, or if the
/// encryption fails.
#[allow(deprecated)]
pub fn encrypt_private_key(
    private_key: &[u8],
    encryption_key: &[u8],
) -> Result<Vec<u8>, KeyEncryptionError> {
    if encryption_key.len() != 32 {
        return Err(KeyEncryptionError::InvalidKeyLength(encryption_key.len()));
    }

    let cipher = Aes256Gcm::new_from_slice(encryption_key)
        .map_err(|e| KeyEncryptionError::EncryptionFailed(e.to_string()))?;

    // Generate a random nonce
    let mut nonce_bytes = [0u8; NONCE_SIZE];
    rand::rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    // Encrypt the private key
    let ciphertext = cipher
        .encrypt(nonce, private_key)
        .map_err(|e| KeyEncryptionError::EncryptionFailed(e.to_string()))?;

    // Concatenate nonce || ciphertext (which includes the tag)
    let mut encrypted = Vec::with_capacity(NONCE_SIZE + ciphertext.len());
    encrypted.extend_from_slice(&nonce_bytes);
    encrypted.extend_from_slice(&ciphertext);

    Ok(encrypted)
}

/// Decrypts an Ed25519 private key that [`encrypt_private_key`] encrypted.
///
/// # Arguments
///
/// * `encrypted_data` - The encrypted data, in the format `nonce (12 bytes) || ciphertext || tag`
/// * `encryption_key` - The 32-byte AES-256 encryption key
///
/// # Returns
///
/// The decrypted 32-byte Ed25519 private key seed.
///
/// # Errors
///
/// Returns `KeyEncryptionError` if the encryption key is not 32 bytes, if the
/// data is shorter than 29 bytes, or if the decryption fails.
#[allow(deprecated)]
pub fn decrypt_private_key(
    encrypted_data: &[u8],
    encryption_key: &[u8],
) -> Result<Vec<u8>, KeyEncryptionError> {
    if encryption_key.len() != 32 {
        return Err(KeyEncryptionError::InvalidKeyLength(encryption_key.len()));
    }

    // Minimum size: nonce (12) + tag (16) + at least 1 byte of ciphertext
    if encrypted_data.len() < NONCE_SIZE + 17 {
        return Err(KeyEncryptionError::InvalidEncryptedData);
    }

    let cipher = Aes256Gcm::new_from_slice(encryption_key)
        .map_err(|e| KeyEncryptionError::DecryptionFailed(e.to_string()))?;

    // Extract nonce and ciphertext
    let nonce = Nonce::from_slice(&encrypted_data[..NONCE_SIZE]);
    let ciphertext = &encrypted_data[NONCE_SIZE..];

    // Decrypt
    let plaintext = cipher
        .decrypt(nonce, ciphertext)
        .map_err(|e| KeyEncryptionError::DecryptionFailed(e.to_string()))?;

    Ok(plaintext)
}

/// Encrypts any bytes with AES-256-GCM, with no associated data.
///
/// This function calls [`encrypt_private_key`]. The name tells what it is for:
/// the AEAD accepts any plaintext. The output format is
/// `nonce (12 bytes) || ciphertext || tag (16 bytes)`. The secret store uses
/// [`encrypt_bytes_bound`] (CLOACINA-T-1071).
///
/// # Errors
///
/// Returns `KeyEncryptionError` when `key` does not have 32 bytes, or when the
/// encryption fails.
pub fn encrypt_bytes(plaintext: &[u8], key: &[u8]) -> Result<Vec<u8>, KeyEncryptionError> {
    encrypt_private_key(plaintext, key)
}

/// Decrypts the bytes that [`encrypt_bytes`] or [`encrypt_private_key`] made.
///
/// # Errors
///
/// Returns `KeyEncryptionError` when `key` does not have 32 bytes, when the data
/// has fewer than 29 bytes, or when the decryption fails.
pub fn decrypt_bytes(encrypted_data: &[u8], key: &[u8]) -> Result<Vec<u8>, KeyEncryptionError> {
    decrypt_private_key(encrypted_data, key)
}

/// Encrypts bytes with AES-256-GCM, bound to `associated_data`
/// (CLOACINA-T-1071).
///
/// Only the same key and the same associated data decrypt the output. Thus a
/// ciphertext that moves to a place with other associated data does not decrypt
/// there. The output does not hold the associated data. The output format is
/// `nonce (12 bytes) || ciphertext || tag (16 bytes)`, as for [`encrypt_bytes`].
///
/// # Errors
///
/// Returns `KeyEncryptionError` when `key` does not have 32 bytes, or when the
/// encryption fails.
#[allow(deprecated)]
pub fn encrypt_bytes_bound(
    plaintext: &[u8],
    key: &[u8],
    associated_data: &[u8],
) -> Result<Vec<u8>, KeyEncryptionError> {
    if key.len() != 32 {
        return Err(KeyEncryptionError::InvalidKeyLength(key.len()));
    }
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| KeyEncryptionError::EncryptionFailed(e.to_string()))?;

    let mut nonce_bytes = [0u8; NONCE_SIZE];
    rand::rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext,
                aad: associated_data,
            },
        )
        .map_err(|e| KeyEncryptionError::EncryptionFailed(e.to_string()))?;

    let mut encrypted = Vec::with_capacity(NONCE_SIZE + ciphertext.len());
    encrypted.extend_from_slice(&nonce_bytes);
    encrypted.extend_from_slice(&ciphertext);
    Ok(encrypted)
}

/// Decrypts the bytes that [`encrypt_bytes_bound`] made, with the same
/// associated data. Other associated data gives
/// [`KeyEncryptionError::DecryptionFailed`].
///
/// # Errors
///
/// Returns `KeyEncryptionError` when `key` does not have 32 bytes, when the data
/// has fewer than 29 bytes, or when the decryption fails.
#[allow(deprecated)]
pub fn decrypt_bytes_bound(
    encrypted_data: &[u8],
    key: &[u8],
    associated_data: &[u8],
) -> Result<Vec<u8>, KeyEncryptionError> {
    if key.len() != 32 {
        return Err(KeyEncryptionError::InvalidKeyLength(key.len()));
    }
    if encrypted_data.len() < NONCE_SIZE + 17 {
        return Err(KeyEncryptionError::InvalidEncryptedData);
    }
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| KeyEncryptionError::DecryptionFailed(e.to_string()))?;

    let nonce = Nonce::from_slice(&encrypted_data[..NONCE_SIZE]);
    cipher
        .decrypt(
            nonce,
            Payload {
                msg: &encrypted_data[NONCE_SIZE..],
                aad: associated_data,
            },
        )
        .map_err(|e| KeyEncryptionError::DecryptionFailed(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_encrypt_decrypt_roundtrip() {
        let private_key = [0x42u8; 32]; // Dummy private key
        let encryption_key = [0x01u8; 32]; // Dummy encryption key

        let encrypted = encrypt_private_key(&private_key, &encryption_key).unwrap();

        // Encrypted should be larger than original (nonce + tag overhead)
        assert!(encrypted.len() > private_key.len());

        let decrypted = decrypt_private_key(&encrypted, &encryption_key).unwrap();

        assert_eq!(decrypted, private_key);
    }

    #[test]
    fn test_wrong_key_fails() {
        let private_key = [0x42u8; 32];
        let encryption_key = [0x01u8; 32];
        let wrong_key = [0x02u8; 32];

        let encrypted = encrypt_private_key(&private_key, &encryption_key).unwrap();
        let result = decrypt_private_key(&encrypted, &wrong_key);

        assert!(result.is_err());
    }

    #[test]
    fn test_invalid_key_length() {
        let private_key = [0x42u8; 32];
        let short_key = [0x01u8; 16];

        let result = encrypt_private_key(&private_key, &short_key);
        assert!(matches!(
            result,
            Err(KeyEncryptionError::InvalidKeyLength(16))
        ));
    }

    #[test]
    fn test_invalid_encrypted_data() {
        let encryption_key = [0x01u8; 32];
        let too_short = [0u8; 20]; // Less than nonce + tag + 1

        let result = decrypt_private_key(&too_short, &encryption_key);
        assert!(matches!(
            result,
            Err(KeyEncryptionError::InvalidEncryptedData)
        ));
    }

    #[test]
    fn test_tampered_ciphertext_fails() {
        let private_key = [0x42u8; 32];
        let encryption_key = [0x01u8; 32];

        let mut encrypted = encrypt_private_key(&private_key, &encryption_key).unwrap();

        // Tamper with the ciphertext
        encrypted[NONCE_SIZE + 5] ^= 0xFF;

        let result = decrypt_private_key(&encrypted, &encryption_key);
        assert!(result.is_err());
    }

    /// CLOACINA-T-1071: a bound ciphertext decrypts with its own associated
    /// data only; the unbound read does not open it.
    #[test]
    fn a_bound_ciphertext_decrypts_with_its_own_associated_data_only() {
        let key = [0x01u8; 32];
        let sealed = encrypt_bytes_bound(b"value", &key, b"cloacina:test:v1:a").unwrap();

        assert_eq!(
            decrypt_bytes_bound(&sealed, &key, b"cloacina:test:v1:a").unwrap(),
            b"value"
        );
        assert!(decrypt_bytes_bound(&sealed, &key, b"cloacina:test:v1:b").is_err());
        assert!(decrypt_bytes(&sealed, &key).is_err());
    }

    /// The unbound form is the bound form with empty associated data. Thus
    /// `decrypt_bytes` opens the old rows, and a non-empty associated data does not.
    #[test]
    fn an_unbound_ciphertext_does_not_decrypt_as_bound() {
        let key = [0x01u8; 32];
        let sealed = encrypt_bytes(b"value", &key).unwrap();
        assert!(decrypt_bytes_bound(&sealed, &key, b"cloacina:test:v1:a").is_err());
        assert_eq!(decrypt_bytes(&sealed, &key).unwrap(), b"value");
    }
}
