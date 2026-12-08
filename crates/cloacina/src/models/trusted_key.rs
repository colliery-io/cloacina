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

//! Domain models for trusted public keys.
//!
//! A trusted key is a public key that an `org_id` trusts to verify package
//! signatures. An `org_id` is the id of a tenant or of the verification org.
//! An operator imports a trusted key from an external source, or the system
//! derives it from a signing key of the same `org_id`.

use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use serde::{Deserialize, Serialize};

/// Domain model for a trusted public key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedKey {
    pub id: UniversalUuid,
    pub org_id: UniversalUuid,
    /// SHA256 hex fingerprint of the public key
    pub key_fingerprint: String,
    /// Ed25519 public key (32 bytes)
    pub public_key: Vec<u8>,
    /// Optional human-readable name for the key
    pub key_name: Option<String>,
    pub trusted_at: UniversalTimestamp,
    /// None if active, Some if revoked
    pub revoked_at: Option<UniversalTimestamp>,
}

impl TrustedKey {
    /// Returns true if this key is active (not revoked).
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }

    /// Returns true if this key has a `revoked_at`.
    pub fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }
}

/// Model for creating a new trusted key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewTrustedKey {
    pub org_id: UniversalUuid,
    pub key_fingerprint: String,
    pub public_key: Vec<u8>,
    pub key_name: Option<String>,
}

impl NewTrustedKey {
    pub fn new(
        org_id: UniversalUuid,
        key_fingerprint: String,
        public_key: Vec<u8>,
        key_name: Option<String>,
    ) -> Self {
        Self {
            org_id,
            key_fingerprint,
            public_key,
            key_name,
        }
    }

    /// Create a trusted key from a signing key's public key.
    pub fn from_signing_key(
        org_id: UniversalUuid,
        key_fingerprint: String,
        public_key: Vec<u8>,
        key_name: String,
    ) -> Self {
        Self {
            org_id,
            key_fingerprint,
            public_key,
            key_name: Some(key_name),
        }
    }
}
