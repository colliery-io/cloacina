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

//! Secret resolution side channel (COLLIERY-I-0132 / CLOACINA-T-0858, design D-1).
//!
//! A task or a constructor reads a resolved secret through [`Context::secret`].
//! This accessor is on the execution scope, and it is **structurally distinct**
//! from the durable [`Context`](crate::Context) data. The accessor *returns* the
//! resolved plaintext to the task. The plaintext never goes into the serialized
//! `data` map of the context. Thus it can never land in `schedules.params`, the
//! fires log, audit rows, or execution history (NFR-001).
//!
//! This module defines only the trait and the error types of the authoring crate.
//! The concrete backend is `SecretStoreResolver` in the `cloacina` runtime crate.
//! It decrypts against the `SecretStore` of the tenant. The executor attaches it
//! to the `Context` at fire time.
//!
//! [`Context::secret`]: <crate::Context::secret>

use async_trait::async_trait;
use std::collections::BTreeMap;
use thiserror::Error;

/// Reserved `Context` data key holding the instance's `{"$secret": name}` binding
/// map (COLLIERY-I-0132 / CLOACINA-T-0859, design D-4).
///
/// At fire time, `merge_instance_params` finds each `{"$secret": "name"}` param
/// value. It keeps the **resolved value** out of the context. It records here only
/// the `local_binding_name -> secret_name` alias, which is not sensitive. The map
/// carries NAMES ONLY (never values), so the durable context can hold it safely.
/// It survives the fire → persist → execute boundary. With it,
/// [`Context::secret`](crate::Context::secret) resolves the declared local binding
/// name of a task to the concrete secret that the instance chose.
pub const SECRET_REFS_KEY: &str = "__cloacina_secret_refs__";

/// The form of a secret reference for the declared name `declared`, as an execute
/// context or instance params write it (CLOACINA-T-1035):
/// `{"db": {"$secret": "<name of a stored secret>"}}`. Error messages show it
/// so that a caller sees what to add.
pub fn secret_ref_form(declared: &str) -> String {
    format!("{{\"{declared}\": {{\"$secret\": \"<name of a stored secret>\"}}}}")
}

/// Error returned by a [`SecretResolver`] backend implementation.
#[derive(Debug, Error)]
pub enum SecretResolverError {
    /// No secret of that name is visible to this tenant or scope.
    #[error("secret not found: {0}")]
    NotFound(String),

    /// The name is not in this scope's granted secret allow-list
    /// (COLLIERY-I-0132 / CLOACINA-T-0860, design D-3). The resolver returns it **before** any
    /// decryption: the holder has no authority to resolve this secret, if it exists
    /// or not. It is distinct from [`NotFound`](Self::NotFound), so that audit rows
    /// and logs do not confuse a denial with a missing secret.
    #[error("secret not granted: {0}")]
    NotGranted(String),

    /// The backend failed to resolve (decrypt failure, DB error, misconfigured
    /// KEK, …). The message is a redacted, non-plaintext description.
    #[error("secret backend error: {0}")]
    Backend(String),
}

/// Error surfaced to a task body by the [`Context`](crate::Context) secret
/// accessor.
#[derive(Debug, Error)]
pub enum SecretAccessError {
    /// This execution scope has no resolver. On the embedded or in-process path,
    /// the host or the runner sets one. When it is absent, `context.secret(...)`
    /// fails with this error. It does not return an empty value.
    #[error("secrets backend not configured for this execution scope")]
    NotConfigured,

    /// The named secret does not exist (or is not visible to this tenant).
    /// The message also shows the reference form: the usual cause is a
    /// declared secret that the context does not bind (CLOACINA-T-1035).
    #[error(
        "secret not found: {0}. A declared secret is bound in the context with a reference: {form}",
        form = secret_ref_form(.0)
    )]
    NotFound(String),

    /// The execution scope's grant does not include this secret name
    /// (COLLIERY-I-0132 / CLOACINA-T-0860, D-3). The resolver denies it **before** any
    /// decrypt. To allow it, add the name to the `secrets` grant of the constructor.
    #[error("secret not granted: {0}")]
    NotGranted(String),

    /// The secret exists but has no field of that name.
    #[error("secret '{secret}' has no field '{field}'")]
    FieldNotFound {
        /// The name of the secret.
        secret: String,
        /// The name of the field that the secret does not have.
        field: String,
    },

    /// The backend failed to resolve the secret.
    #[error("secret backend error: {0}")]
    Backend(String),
}

/// A backend that resolves a named secret into its plaintext `{field: value}`
/// map at fire time.
///
/// Implementations decrypt at the last possible moment and return the fields to
/// the caller. They MUST NOT persist or log the plaintext. The runtime attaches
/// a resolver to the [`Context`](crate::Context) through a handle that it does
/// not serialize (see
/// [`Context::set_secret_resolver`](crate::Context::set_secret_resolver)). This
/// handle keeps resolution structurally separate from the durable context.
#[async_trait]
pub trait SecretResolver: Send + Sync {
    /// Resolve `name` to its decrypted `{field: value}` map.
    async fn resolve(&self, name: &str) -> Result<BTreeMap<String, String>, SecretResolverError>;

    /// Resolve `name` for a task of the package `package` (CLOACINA-T-1518).
    /// A backend that hands a secret only to some packages (a workflow
    /// secret of the tenants file) checks the package here, and refuses with
    /// [`SecretResolverError::NotGranted`]. The default ignores the package.
    async fn resolve_for_package(
        &self,
        name: &str,
        _package: &str,
    ) -> Result<BTreeMap<String, String>, SecretResolverError> {
        self.resolve(name).await
    }
}

/// In-memory resolver over already-resolved secret values, keyed by concrete
/// secret name (CLOACINA-T-0895).
///
/// The packaged-task bridge uses this on the PLUGIN side. Before the plugin call,
/// the host resolves each secret that a `{"$secret"}` reference names, through
/// its real backend. It sends the values across the boundary in the
/// `TaskExecutionRequest`. The plugin shell makes the execution scope again with
/// this resolver, so `context.secret(...)` works the same inside the package. The
/// values live only in this object, for one task invocation. They never go into
/// the durable context (NFR-001).
pub struct MapSecretResolver {
    secrets: BTreeMap<String, BTreeMap<String, String>>,
}

impl MapSecretResolver {
    /// Wrap a `{secret_name: {field: value}}` map.
    pub fn new(secrets: BTreeMap<String, BTreeMap<String, String>>) -> Self {
        Self { secrets }
    }
}

// Values must never appear in logs; a manual Debug keeps names only.
impl std::fmt::Debug for MapSecretResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MapSecretResolver")
            .field("names", &self.secrets.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[async_trait]
impl SecretResolver for MapSecretResolver {
    async fn resolve(&self, name: &str) -> Result<BTreeMap<String, String>, SecretResolverError> {
        self.secrets
            .get(name)
            .cloned()
            .ok_or_else(|| SecretResolverError::NotFound(name.to_string()))
    }
}
