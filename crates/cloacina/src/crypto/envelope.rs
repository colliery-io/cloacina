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

//! The HPKE envelope that wraps a secret for one dispatch (CLOACINA-T-0861).
//!
//! This module is the wrap step of the fleet secret design (COLLIERY-I-0132 D-2/D-5/D-6,
//! NFR-003). A remote agent makes ephemeral X25519 key pairs and sends their
//! public keys to the server. The server uses one key for each dispatch that has
//! secrets (see `security::fleet_secret`). The server resolves the
//! secret at rest and wraps the value to that public key with HPKE (RFC 9180).
//! The agent unwraps the value with the matching private key into the in-memory
//! `Secrets` accessor. The agent does not write the plaintext to storage.
//!
//! ## Suite
//!
//! The module uses one fixed RFC 9180 cipher suite. A choice of suites can come
//! later, because the wire format can carry a suite id:
//!
//! - **KEM:** X25519-HKDF-SHA256 (`0x0020`)
//! - **KDF:** HKDF-SHA256 (`0x0001`)
//! - **AEAD:** ChaCha20Poly1305 (`0x0003`)
//!
//! ## Binding
//!
//! The ephemeral public key binds each wrap to one recipient. The HPKE `info`
//! string and the AEAD associated data (`aad`) of each message also bind it to
//! an application context. The caller must give an `aad` that names the
//! execution and the secret. Then a captured ciphertext does not open for a
//! different execution, even with the same key.

use hpke::{
    Deserializable, Kem as KemTrait, OpModeR, OpModeS, Serializable, aead::ChaCha20Poly1305,
    kdf::HkdfSha256, kem::X25519HkdfSha256,
};
use thiserror::Error;

/// KEM: X25519 with HKDF-SHA256.
type Kem = X25519HkdfSha256;
/// KDF: HKDF-SHA256.
type Kdf = HkdfSha256;
/// AEAD: ChaCha20Poly1305.
type Aead = ChaCha20Poly1305;

/// The domain separation string that goes into each HPKE context of this module.
/// It makes Cloacina fleet secret wraps different from all other uses of HPKE.
/// It also pins the version of the wire format.
const HPKE_INFO: &[u8] = b"cloacina/fleet-secret-envelope/v1";

/// Errors from an envelope wrap or unwrap.
#[derive(Debug, Error)]
pub enum EnvelopeError {
    /// The bytes of the recipient public key are not a valid X25519 public key.
    #[error("invalid recipient public key")]
    InvalidPublicKey,

    /// The bytes of the encapsulated key (`enc`) are not valid.
    #[error("invalid encapsulated key")]
    InvalidEncappedKey,

    /// The HPKE seal (the wrap) failed.
    #[error("envelope wrap failed: {0}")]
    Wrap(String),

    /// The HPKE open (the unwrap) failed. The cause is a wrong key, a changed
    /// ciphertext or a wrong aad.
    #[error("envelope unwrap failed: {0}")]
    Unwrap(String),
}

/// The recipient (agent) half of an ephemeral key pair.
///
/// It holds the ephemeral X25519 private key. The code does not serialize it to
/// the wire or write it to storage. Only the paired public key
/// ([`EphemeralKeypair::public_key_bytes`]) leaves the agent.
pub struct EphemeralPrivateKey(<Kem as KemTrait>::PrivateKey);

impl std::fmt::Debug for EphemeralPrivateKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never render private key material.
        f.write_str("EphemeralPrivateKey(<redacted>)")
    }
}

/// A new ephemeral key pair for one use.
///
/// The agent keeps `private` and sends `public_key_bytes` to the server. The
/// server wraps secrets to `public_key_bytes`, and the agent unwraps them with
/// `private`.
#[derive(Debug)]
pub struct EphemeralKeypair {
    /// The private half. The agent keeps it, and it does not leave the process.
    pub private: EphemeralPrivateKey,
    /// The serialized X25519 public key. The agent sends it to the server, so
    /// that the server can wrap secrets to it.
    pub public_key_bytes: Vec<u8>,
}

/// Makes a new ephemeral X25519 key pair (D-5).
///
/// Key generation takes microseconds. Use each key pair for one dispatch only.
/// Then a leaked key exposes the secrets of one execution at most.
pub fn generate_ephemeral_keypair() -> EphemeralKeypair {
    let (private, public) = Kem::gen_keypair();
    EphemeralKeypair {
        private: EphemeralPrivateKey(private),
        public_key_bytes: public.to_bytes().to_vec(),
    }
}

/// Wraps `plaintext` to `recipient_public_key` with HPKE (a single-shot seal).
///
/// It returns `(enc, ciphertext)`. `enc` is the HPKE encapsulated key, and
/// `ciphertext` is the payload that the AEAD seals. The unwrap needs both. The
/// AEAD authenticates `aad` but does not encrypt it. Bind `aad` to the execution
/// and the secret name.
///
/// Send only `(enc, ciphertext)` on the wire. Do not send the plaintext.
///
/// # Errors
///
/// Returns `EnvelopeError::InvalidPublicKey` when `recipient_public_key` is not
/// an X25519 public key. Returns `EnvelopeError::Wrap` when the HPKE seal fails.
pub fn wrap(
    recipient_public_key: &[u8],
    plaintext: &[u8],
    aad: &[u8],
) -> Result<(Vec<u8>, Vec<u8>), EnvelopeError> {
    let pk_recip = <Kem as KemTrait>::PublicKey::from_bytes(recipient_public_key)
        .map_err(|_| EnvelopeError::InvalidPublicKey)?;

    let (encapped, ciphertext) = hpke::single_shot_seal::<Aead, Kdf, Kem>(
        &OpModeS::Base,
        &pk_recip,
        HPKE_INFO,
        plaintext,
        aad,
    )
    .map_err(|e| EnvelopeError::Wrap(e.to_string()))?;

    Ok((encapped.to_bytes().to_vec(), ciphertext))
}

/// Unwraps an `(enc, ciphertext)` pair with HPKE and the recipient private key.
///
/// `aad` must be the same as the value given to [`wrap`], or the AEAD open
/// fails. A wrong key, a changed ciphertext or a different aad gives an error.
///
/// # Errors
///
/// Returns `EnvelopeError::InvalidEncappedKey` when `enc` is not an encapsulated
/// key. Returns `EnvelopeError::Unwrap` when the HPKE open fails.
pub fn unwrap(
    recipient_private_key: &EphemeralPrivateKey,
    enc: &[u8],
    ciphertext: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, EnvelopeError> {
    let encapped = <Kem as KemTrait>::EncappedKey::from_bytes(enc)
        .map_err(|_| EnvelopeError::InvalidEncappedKey)?;

    hpke::single_shot_open::<Aead, Kdf, Kem>(
        &OpModeR::Base,
        &recipient_private_key.0,
        &encapped,
        HPKE_INFO,
        ciphertext,
        aad,
    )
    .map_err(|e| EnvelopeError::Unwrap(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const AAD: &[u8] = b"exec-1/db_prod";

    #[test]
    fn round_trip_recovers_plaintext() {
        let kp = generate_ephemeral_keypair();
        let plaintext = b"super-secret-password";

        let (enc, ct) = wrap(&kp.public_key_bytes, plaintext, AAD).expect("wrap");
        // The ciphertext must not equal the plaintext.
        assert_ne!(ct.as_slice(), plaintext.as_slice());

        let recovered = unwrap(&kp.private, &enc, &ct, AAD).expect("unwrap");
        assert_eq!(recovered.as_slice(), plaintext.as_slice());
    }

    #[test]
    fn blob_wrapped_to_a_does_not_unwrap_with_b() {
        let a = generate_ephemeral_keypair();
        let b = generate_ephemeral_keypair();
        let plaintext = b"bound-to-A-only";

        let (enc, ct) = wrap(&a.public_key_bytes, plaintext, AAD).expect("wrap to A");

        // Different keypair (a different agent / different execution) must fail.
        let err = unwrap(&b.private, &enc, &ct, AAD).expect_err("must not unwrap with B");
        assert!(matches!(err, EnvelopeError::Unwrap(_)));
    }

    #[test]
    fn tampered_ciphertext_fails() {
        let kp = generate_ephemeral_keypair();
        let (enc, mut ct) = wrap(&kp.public_key_bytes, b"integrity", AAD).expect("wrap");

        // Flip a bit in the AEAD ciphertext.
        ct[0] ^= 0x01;
        assert!(unwrap(&kp.private, &enc, &ct, AAD).is_err());
    }

    #[test]
    fn tampered_encapped_key_fails() {
        let kp = generate_ephemeral_keypair();
        let (mut enc, ct) = wrap(&kp.public_key_bytes, b"integrity", AAD).expect("wrap");

        enc[0] ^= 0x01;
        assert!(unwrap(&kp.private, &enc, &ct, AAD).is_err());
    }

    #[test]
    fn wrong_aad_fails() {
        let kp = generate_ephemeral_keypair();
        let (enc, ct) = wrap(&kp.public_key_bytes, b"aad-bound", AAD).expect("wrap");

        // A ciphertext bound to exec-1/db_prod must not open under a different
        // execution's aad — this is the replay/isolation binding.
        let err =
            unwrap(&kp.private, &enc, &ct, b"exec-2/db_prod").expect_err("aad mismatch must fail");
        assert!(matches!(err, EnvelopeError::Unwrap(_)));
    }

    #[test]
    fn public_key_is_x25519_sized() {
        let kp = generate_ephemeral_keypair();
        // X25519 public keys are 32 bytes.
        assert_eq!(kp.public_key_bytes.len(), 32);
    }

    #[test]
    fn invalid_public_key_rejected() {
        // Too short to be an X25519 public key.
        let err = wrap(&[0u8; 4], b"x", AAD).expect_err("bad pubkey");
        assert!(matches!(err, EnvelopeError::InvalidPublicKey));
    }
}
