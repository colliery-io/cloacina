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

//! Integration tests for package signing and verification.
//!
//! These tests verify the complete signing workflow including:
//! - Sign and verify packages
//! - Trust chain resolution via ACLs
//! - Key rotation workflows
//! - The builder keys of a tenant
//! - Security failure cases (tampered packages, untrusted signers, revoked keys)

mod builder_keys;
mod key_rotation;
mod reconciler_did_check;
mod security_failures;
mod sign_and_verify;
mod trust_chain;
