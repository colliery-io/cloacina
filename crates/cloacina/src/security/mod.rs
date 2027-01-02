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

//! Package signatures, keys, secrets and the security audit log.
//!
//! This module gives:
//! - the [`KeyManager`] trait, which manages signing keys and trusted keys;
//! - [`DbKeyManager`], the implementation that keeps keys in the database;
//! - [`BuilderKeyStore`], the keys that the compilers sign their builds with;
//! - key generation, encryption of private keys, and PEM export and import;
//! - [`SecretStore`] and the secret resolvers, which keep and supply secrets;
//! - the fleet secret transport (`fleet_secret`) and secret grants (`secret_grant`);
//! - security audit log events for a SIEM (`audit`).

#[cfg(feature = "server-internal")]
pub mod api_keys;
#[cfg_attr(feature = "server-internal", visibility::make(pub))]
pub(crate) mod audit;
mod builder_key;
mod db_key_manager;
#[cfg(feature = "server-internal")]
pub mod fleet_secret;
mod key_manager;
pub mod ownership;
mod package_signer;
pub mod secret_grant;
mod secret_resolver;
mod secret_store;
mod verification;
#[cfg(feature = "server-internal")]
pub mod workflow_secret;

pub use builder_key::{
    BUILDER_KEY_ENV, BuilderKey, BuilderKeyError, BuilderKeyInfo, BuilderKeyKind, BuilderKeyStore,
};
pub use cloacina_storage::tenant_org::tenant_org_id;
pub use db_key_manager::DbKeyManager;
#[cfg(feature = "server-internal")]
pub use fleet_secret::{
    AgentKeyPool, FleetSecretError, InMemorySecretResolver, ServerKeyPool, decode_pool_public_key,
    resolve_and_wrap_secrets, secret_aad, secret_ref_names, wrap_field_map,
};
pub use key_manager::{KeyError, KeyManager, PublicKeyExport, SigningKeyInfo, TrustedKeyInfo};
pub use package_signer::{
    DbPackageSigner, DetachedSignature, PackageSignError, PackageSignatureInfo, PackageSigner,
};
pub use secret_grant::{
    DeclaredSecretResolver, SecretGrant, SecretGrantMode, declared_secret_grant,
};
#[cfg(feature = "server-internal")]
pub use secret_grant::{
    SecretRefusal, SecretRefusalRecorder, UndeclaredBinding, record_secret_refusal,
    register_secret_refusal_recorder, secret_bindings, undeclared_binding, undeclared_run_binding,
};
pub use secret_resolver::{
    KEK_ENV_VAR, SecretAllow, SecretResolverConfigError, SecretStoreResolver,
};
pub use secret_store::{
    DataKeyState, SecretError, SecretMetadata, SecretStore, dek_associated_data,
    secret_associated_data,
};
pub use verification::{
    SecurityConfig, SignatureSource, VerificationError, VerificationResult,
    verify_detached_signature_for_orgs, verify_package, verify_package_bytes,
    verify_package_bytes_for_orgs, verify_package_offline, verify_stored_signature_for_orgs,
    verify_stored_signature_hash_for_orgs,
};
#[cfg(feature = "server-internal")]
pub use workflow_secret::{
    WORKFLOW_SECRETS_DIR_ENV, WORKFLOW_SECRETS_ROOT, WorkflowSecretReadError, read_workflow_secret,
    workflow_secrets_root,
};
