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

//! The secret resolver on the [`SecretStore`] of a tenant
//! (COLLIERY-I-0132 / CLOACINA-T-0858, design D-1).
//!
//! [`SecretStoreResolver`] is the embedded and in-process backend of the
//! [`cloacina_workflow::Context::secret`] accessor. It holds the three items
//! that a resolution needs: a [`SecretStore`] handle, the `org_id` of the
//! tenant, and the server **KEK**. When a task asks, it decrypts a named secret
//! into its `{field: value}` map through [`SecretStore::resolve_secret`]. It
//! returns the plaintext to the task, and never writes it to storage or to a
//! log (NFR-001).
//!
//! ## The source of the server KEK (D-7)
//!
//! The server KEK comes from the `CLOACINA_SECRET_KEK` environment variable.
//! The code uses the same pattern for other configuration values, for example
//! `CLOACINA_VAR_*` in [`crate::var`]. The value is a base64 (standard)
//! **or** hex encoding of exactly 32 bytes (AES-256). A caller that manages
//! the KEK itself makes the resolver directly with [`SecretStoreResolver::new`].

use async_trait::async_trait;
use base64::Engine;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use cloacina_workflow::secret::{SecretResolver, SecretResolverError};

use crate::database::universal_types::UniversalUuid;
use crate::security::{SecretError, SecretStore};

/// The environment variable that holds the server KEK (base64 or hex of 32 bytes).
pub const KEK_ENV_VAR: &str = "CLOACINA_SECRET_KEK";

/// The secret names that a [`SecretStoreResolver`] may resolve
/// (COLLIERY-I-0132 / CLOACINA-T-0860, design D-3). This is the trust boundary that the
/// resolver enforces.
///
/// The resolver already limits each lookup to its `org_id`: the tenant is the
/// outer boundary. This policy is the *inner* gate. It says which named
/// secrets in the tenant the holder may resolve.
///
/// - [`SecretAllow::All`]: the **trusted embedded-host** path. The host owns
///   the KEK and connects the resolver directly (CLOACINA-T-0858). Thus it may resolve
///   any secret in its own tenant. The ungated constructors
///   [`SecretStoreResolver::new`] and [`SecretStoreResolver::from_env`] give it.
/// - [`SecretAllow::List`]: the **fail-closed gated** path for untrusted code
///   of a packaged workflow or a WASM constructor. The set is the granted
///   `ResolvedGrants.secrets` of the constructor. The resolver refuses a name
///   that is not in the set, before any decrypt. An empty set refuses all
///   names. The gated constructor [`SecretStoreResolver::new_gated`] takes it.
///   With the `constructors-wasm` feature, the `from_grants` functions also
///   make it.
///
/// The two paths have separate constructors on purpose. A caller cannot forget
/// the list on the packaged path: `new_gated` needs an explicit policy, and
/// the caller must name `All` to remove the gate.
#[derive(Debug, Clone)]
pub enum SecretAllow {
    /// Trusted: the resolver may resolve any secret in its tenant.
    All,
    /// Fail-closed: the resolver may resolve only the names in this set.
    List(HashSet<String>),
}

impl SecretAllow {
    /// Makes the fail-closed allow-list from the resolved grants of a
    /// constructor. This is the gate of the packaged and WASM path
    /// (`ResolvedGrants.secrets` to an allow-list).
    ///
    /// It exists only with `constructors-wasm`, the feature that defines the
    /// grant model. The embedded host makes a [`SecretAllow`] directly.
    #[cfg(feature = "constructors-wasm")]
    pub fn from_grants(grants: &crate::registry::loader::grants::ResolvedGrants) -> Self {
        SecretAllow::List(grants.secrets.iter().cloned().collect())
    }

    /// Whether this policy lets the resolver resolve `name`.
    fn permits(&self, name: &str) -> bool {
        match self {
            SecretAllow::All => true,
            SecretAllow::List(set) => set.contains(name),
        }
    }
}

/// The errors when the code makes a [`SecretStoreResolver`] from configuration or the environment.
#[derive(Debug, thiserror::Error)]
pub enum SecretResolverConfigError {
    #[error("environment variable {0} is not set")]
    /// The environment variable has no value. The field holds the name of the
    /// variable. `kek_from_env` returns it.
    MissingEnv(&'static str),

    #[error("{0} must be base64 or hex encoding of exactly 32 bytes")]
    /// The KEK text is not base64 or hex of 32 bytes. The field holds the name of
    /// the variable. `parse_kek` returns it.
    InvalidKek(&'static str),
}

/// Resolves secrets: it decrypts them from the [`SecretStore`] of a tenant.
///
/// It holds the server KEK in memory for the life of the resolver. It never
/// serializes the KEK, never logs it, and never shows it through [`Debug`]
/// (see the manual impl below).
#[derive(Clone)]
pub struct SecretStoreResolver {
    store: SecretStore,
    org_id: UniversalUuid,
    kek: Vec<u8>,
    /// The allow-list gate (CLOACINA-T-0860, D-3). `All` for the trusted
    /// embedded host. `List` (fail-closed) for the gated packaged path.
    allow: SecretAllow,
}

impl std::fmt::Debug for SecretStoreResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never render the KEK. `allow` holds secret NAMES only (no values), so it
        // is safe to render — and useful when auditing what a resolver may reach.
        f.debug_struct("SecretStoreResolver")
            .field("org_id", &self.org_id)
            .field("kek", &"<redacted>")
            .field("allow", &self.allow)
            .finish()
    }
}

impl SecretStoreResolver {
    /// Makes a **trusted, ungated** resolver from an explicit KEK (32 bytes).
    ///
    /// The embedded host connects through this constructor (CLOACINA-T-0858). The host
    /// owns the KEK and has trust, so the resolver may resolve any secret in
    /// `org_id` ([`SecretAllow::All`]). Do NOT give a resolver of this type to
    /// untrusted packaged or WASM code. For that code, use
    /// [`new_gated`](Self::new_gated) or `from_grants` (feature
    /// `constructors-wasm`), so that the resolver enforces its granted allow-list.
    ///
    /// `kek` must be 32 bytes. A wrong length gives a backend error later, at
    /// resolve time, as the store itself does.
    pub fn new(store: SecretStore, org_id: UniversalUuid, kek: Vec<u8>) -> Self {
        Self {
            store,
            org_id,
            kek,
            allow: SecretAllow::All,
        }
    }

    /// Makes a **gated, fail-closed** resolver. Its `resolve` accepts only the
    /// names that `allow` permits (CLOACINA-T-0860, D-3).
    ///
    /// The untrusted path of a packaged workflow or a WASM constructor uses this
    /// constructor. Give it a [`SecretAllow::List`], for example from
    /// `SecretAllow::from_grants` on the `ResolvedGrants` of the constructor.
    /// Then the resolver refuses a name that the tenant did not grant, before
    /// any decrypt. An empty [`SecretAllow::List`] refuses all names.
    pub fn new_gated(
        store: SecretStore,
        org_id: UniversalUuid,
        kek: Vec<u8>,
        allow: SecretAllow,
    ) -> Self {
        Self {
            store,
            org_id,
            kek,
            allow,
        }
    }

    /// Makes a gated resolver whose allow-list is the granted secrets of the
    /// constructor (`ResolvedGrants.secrets`). The packaged path needs only
    /// this one call.
    ///
    /// It exists only with `constructors-wasm` (the feature that defines the
    /// grant model). This function makes the trust boundary of the packaged and
    /// WASM path. The resolver of untrusted constructor code comes from *its*
    /// grants, and fails closed.
    #[cfg(feature = "constructors-wasm")]
    pub fn from_grants(
        store: SecretStore,
        org_id: UniversalUuid,
        kek: Vec<u8>,
        grants: &crate::registry::loader::grants::ResolvedGrants,
    ) -> Self {
        Self::new_gated(store, org_id, kek, SecretAllow::from_grants(grants))
    }

    /// Returns the resolver as a trait object, ready to attach to a `Context`.
    pub fn into_arc(self) -> Arc<dyn SecretResolver> {
        Arc::new(self)
    }

    /// Parses a KEK from a base64 (standard) or hex string. The KEK must be 32 bytes.
    ///
    /// # Errors
    ///
    /// Returns `SecretResolverConfigError::InvalidKek` when `raw` is not base64 or
    /// hex of exactly 32 bytes.
    pub fn parse_kek(raw: &str) -> Result<Vec<u8>, SecretResolverConfigError> {
        let raw = raw.trim();
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(raw)
            && bytes.len() == 32
        {
            return Ok(bytes);
        }
        if let Ok(bytes) = hex::decode(raw)
            && bytes.len() == 32
        {
            return Ok(bytes);
        }
        Err(SecretResolverConfigError::InvalidKek(KEK_ENV_VAR))
    }

    /// Reads and parses the server KEK from `CLOACINA_SECRET_KEK`.
    ///
    /// # Errors
    ///
    /// Returns `SecretResolverConfigError::MissingEnv` when the variable is not
    /// there. Returns `SecretResolverConfigError::InvalidKek` when its value is not
    /// base64 or hex of exactly 32 bytes.
    pub fn kek_from_env() -> Result<Vec<u8>, SecretResolverConfigError> {
        let raw = std::env::var(KEK_ENV_VAR)
            .map_err(|_| SecretResolverConfigError::MissingEnv(KEK_ENV_VAR))?;
        Self::parse_kek(&raw)
    }

    /// Makes a trusted resolver with the KEK from `CLOACINA_SECRET_KEK`.
    ///
    /// It returns `Ok(None)` when the variable has no value: this deployment
    /// has no secrets. It returns `Err` when the value has a bad format.
    ///
    /// # Errors
    ///
    /// Returns `SecretResolverConfigError::InvalidKek` when the value is not base64
    /// or hex of exactly 32 bytes.
    pub fn from_env(
        store: SecretStore,
        org_id: UniversalUuid,
    ) -> Result<Option<Self>, SecretResolverConfigError> {
        match std::env::var(KEK_ENV_VAR) {
            Err(_) => Ok(None),
            Ok(raw) => {
                let kek = Self::parse_kek(&raw)?;
                Ok(Some(Self::new(store, org_id, kek)))
            }
        }
    }
}

#[async_trait]
impl SecretResolver for SecretStoreResolver {
    async fn resolve(&self, name: &str) -> Result<BTreeMap<String, String>, SecretResolverError> {
        // Enforce the granted allow-list BEFORE any decrypt (CLOACINA-T-0860, D-3).
        // The audit line records the secret NAME only — never a value (NFR-001).
        if !self.allow.permits(name) {
            tracing::warn!(
                secret.name = %name,
                org_id = %self.org_id,
                "secret resolution DENIED: name not in the holder's secrets grant"
            );
            return Err(SecretResolverError::NotGranted(name.to_string()));
        }
        tracing::debug!(
            secret.name = %name,
            org_id = %self.org_id,
            "secret resolution allowed by grant; resolving"
        );
        self.store
            .resolve_secret(self.org_id, name, &self.kek)
            .await
            .map_err(|e| match e {
                SecretError::NotFound(n) => SecretResolverError::NotFound(n),
                // Everything else (decryption, DB, serialization) is a backend
                // failure; the message is already non-plaintext.
                other => SecretResolverError::Backend(other.to_string()),
            })
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use crate::dal::unified::DAL;
    use crate::database::Database;
    use cloacina_workflow::Context;

    async fn unique_dal() -> DAL {
        let url = format!(
            "file:secret_resolver_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");
        DAL::new(db)
    }

    fn kek() -> Vec<u8> {
        vec![7u8; 32]
    }

    #[test]
    fn test_parse_kek_accepts_base64_and_hex_32_bytes() {
        let raw = [3u8; 32];
        let b64 = base64::engine::general_purpose::STANDARD.encode(raw);
        assert_eq!(SecretStoreResolver::parse_kek(&b64).unwrap(), raw.to_vec());

        let hexed = hex::encode(raw);
        assert_eq!(
            SecretStoreResolver::parse_kek(&hexed).unwrap(),
            raw.to_vec()
        );
    }

    #[test]
    fn test_parse_kek_rejects_wrong_length() {
        let short = base64::engine::general_purpose::STANDARD.encode([1u8; 16]);
        assert!(SecretStoreResolver::parse_kek(&short).is_err());
    }

    #[tokio::test]
    async fn test_resolver_resolves_stored_secret_through_context() {
        let dal = unique_dal().await;
        let store = SecretStore::new(dal);
        let org = UniversalUuid::new_v4();

        let mut fields = BTreeMap::new();
        fields.insert("password".to_string(), "resolver-secret".to_string());
        store
            .create_secret(org, "db_prod", &fields, &kek())
            .await
            .unwrap();

        let resolver = SecretStoreResolver::new(store, org, kek()).into_arc();
        let ctx = Context::<serde_json::Value>::new().with_secret_resolver(resolver);

        let resolved = ctx.secret("db_prod").await.unwrap();
        assert_eq!(resolved.get("password").unwrap(), "resolver-secret");

        // The resolved plaintext never entered the serialized context.
        let json = ctx.to_json().unwrap();
        assert!(!json.contains("resolver-secret"), "secret leaked: {json}");
    }

    #[tokio::test]
    async fn test_resolver_missing_secret_maps_to_not_found() {
        let dal = unique_dal().await;
        let store = SecretStore::new(dal);
        let org = UniversalUuid::new_v4();
        let resolver = SecretStoreResolver::new(store, org, kek()).into_arc();
        let ctx = Context::<serde_json::Value>::new().with_secret_resolver(resolver);

        assert!(matches!(
            ctx.secret("absent").await.unwrap_err(),
            cloacina_workflow::SecretAccessError::NotFound(_)
        ));
    }

    // ── Grant enforcement (CLOACINA-T-0860, D-3) ──────────────────────────────

    /// A gated resolver resolves a GRANTED name and REFUSES a name with no
    /// grant. The refused secret exists in the store, so the grant causes the
    /// refusal, not a missing secret. The resolver never decrypts that secret.
    #[tokio::test]
    async fn test_gated_resolver_allows_granted_denies_ungranted() {
        let dal = unique_dal().await;
        let store = SecretStore::new(dal);
        let org = UniversalUuid::new_v4();

        let mut db_fields = BTreeMap::new();
        db_fields.insert("password".to_string(), "granted-value".to_string());
        store
            .create_secret(org, "db_prod", &db_fields, &kek())
            .await
            .unwrap();
        // `other` also EXISTS in the store, but is not granted.
        let mut other_fields = BTreeMap::new();
        other_fields.insert("token".to_string(), "ungranted-value".to_string());
        store
            .create_secret(org, "other", &other_fields, &kek())
            .await
            .unwrap();

        let allow = SecretAllow::List(HashSet::from(["db_prod".to_string()]));
        let resolver = SecretStoreResolver::new_gated(store, org, kek(), allow);

        // Granted name resolves.
        let resolved = resolver.resolve("db_prod").await.unwrap();
        assert_eq!(resolved.get("password").unwrap(), "granted-value");

        // Un-granted name is denied with NotGranted (not NotFound), before decrypt.
        assert!(matches!(
            resolver.resolve("other").await.unwrap_err(),
            SecretResolverError::NotGranted(n) if n == "other"
        ));
    }

    /// Fail-closed: an EMPTY gated allow-list refuses all names.
    #[tokio::test]
    async fn test_empty_gated_allow_list_denies_everything() {
        let dal = unique_dal().await;
        let store = SecretStore::new(dal);
        let org = UniversalUuid::new_v4();

        let mut fields = BTreeMap::new();
        fields.insert("password".to_string(), "v".to_string());
        store
            .create_secret(org, "db_prod", &fields, &kek())
            .await
            .unwrap();

        let resolver =
            SecretStoreResolver::new_gated(store, org, kek(), SecretAllow::List(HashSet::new()));

        assert!(matches!(
            resolver.resolve("db_prod").await.unwrap_err(),
            SecretResolverError::NotGranted(_)
        ));
    }

    /// `from_grants` turns a `ResolvedGrants.secrets` list into the gate.
    #[cfg(feature = "constructors-wasm")]
    #[tokio::test]
    async fn test_from_grants_builds_gate_from_resolved_grants() {
        use crate::registry::loader::grants::{GrantSpec, translate};

        let dal = unique_dal().await;
        let store = SecretStore::new(dal);
        let org = UniversalUuid::new_v4();

        let mut fields = BTreeMap::new();
        fields.insert("password".to_string(), "granted-value".to_string());
        store
            .create_secret(org, "db_prod", &fields, &kek())
            .await
            .unwrap();

        let grants = translate(&GrantSpec::from_lists(
            vec![],
            vec![],
            vec![],
            vec![],
            vec!["db_prod".into()],
        ))
        .unwrap();
        let resolver = SecretStoreResolver::from_grants(store, org, kek(), &grants);

        assert_eq!(
            resolver.resolve("db_prod").await.unwrap().get("password"),
            Some(&"granted-value".to_string())
        );
        assert!(matches!(
            resolver.resolve("nope").await.unwrap_err(),
            SecretResolverError::NotGranted(_)
        ));
    }

    /// The trusted (ungated) resolver resolves ANY name in its tenant. This is
    /// the embedded-host path, where the host owns the KEK.
    #[tokio::test]
    async fn test_trusted_resolver_resolves_any_name_in_tenant() {
        let dal = unique_dal().await;
        let store = SecretStore::new(dal);
        let org = UniversalUuid::new_v4();

        for name in ["db_prod", "stripe", "anything_else"] {
            let mut fields = BTreeMap::new();
            fields.insert("k".to_string(), format!("v-{name}"));
            store
                .create_secret(org, name, &fields, &kek())
                .await
                .unwrap();
        }

        // `new` ⇒ SecretAllow::All (trusted).
        let resolver = SecretStoreResolver::new(store, org, kek());
        for name in ["db_prod", "stripe", "anything_else"] {
            assert_eq!(
                resolver.resolve(name).await.unwrap().get("k"),
                Some(&format!("v-{name}"))
            );
        }
    }

    /// The tenant is the OUTER boundary: an allowed name resolves only in the
    /// `org_id` of the resolver. A secret of `org_a` gives NotFound to a
    /// resolver of `org_b`, also when the grant holds the name.
    #[tokio::test]
    async fn test_grant_does_not_cross_tenant_scope() {
        let dal = unique_dal().await;
        let store = SecretStore::new(dal);
        let org_a = UniversalUuid::new_v4();
        let org_b = UniversalUuid::new_v4();

        let mut fields = BTreeMap::new();
        fields.insert("password".to_string(), "a-only".to_string());
        store
            .create_secret(org_a, "db_prod", &fields, &kek())
            .await
            .unwrap();

        // Grant names `db_prod`, but the resolver is bound to org_b.
        let allow = SecretAllow::List(HashSet::from(["db_prod".to_string()]));
        let resolver = SecretStoreResolver::new_gated(store, org_b, kek(), allow);

        // Passes the grant gate (name is allowed) but is NotFound in org_b's scope.
        assert!(matches!(
            resolver.resolve("db_prod").await.unwrap_err(),
            SecretResolverError::NotFound(_)
        ));
    }

    #[tokio::test]
    async fn test_resolver_wrong_kek_maps_to_backend_error() {
        let dal = unique_dal().await;
        let store = SecretStore::new(dal);
        let org = UniversalUuid::new_v4();

        let mut fields = BTreeMap::new();
        fields.insert("password".to_string(), "resolver-secret".to_string());
        store
            .create_secret(org, "db_prod", &fields, &kek())
            .await
            .unwrap();

        let resolver = SecretStoreResolver::new(store, org, vec![9u8; 32]).into_arc();
        let ctx = Context::<serde_json::Value>::new().with_secret_resolver(resolver);

        assert!(matches!(
            ctx.secret("db_prod").await.unwrap_err(),
            cloacina_workflow::SecretAccessError::Backend(_)
        ));
    }
}
