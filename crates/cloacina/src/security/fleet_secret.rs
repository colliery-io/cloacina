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

//! The fleet secret path: the server wraps, the agent unwraps
//! (CLOACINA-T-0861, COLLIERY-I-0132 D-2/D-5/D-6, NFR-003).
//!
//! This module joins the [`crate::crypto::envelope`] HPKE primitive and the
//! [`cloacina_fleet_protocol`] wire types into the two halves of the fleet path:
//!
//! - **Server:** [`resolve_and_wrap_secrets`] gets each named secret through a
//!   [`SecretResolver`], for example the gated
//!   [`crate::security::SecretStoreResolver`]. The resolver checks the grant and
//!   decrypts the secret. The function then wraps the plaintext with HPKE to the
//!   ephemeral public key of the agent. The result is a set of
//!   [`cloacina_fleet_protocol::WrappedSecret`] blobs. Only
//!   ciphertext leaves the server.
//! - **Agent:** [`InMemorySecretResolver::from_wrapped`] unwraps those blobs with
//!   the ephemeral private key of the agent into an in-memory map. The task code
//!   then reads them through [`cloacina_workflow::Context::secret`]. The agent
//!   never holds the at-rest KEK, and never writes the plaintext to storage.
//!
//! ## Binding (replay and isolation)
//!
//! The AEAD associated data of each wrap is `"{execution_id}/{name}"`
//! ([`secret_aad`]). Both sides make it in the same way. Thus a ciphertext for
//! one task execution and secret does not open as a different one. This binding
//! adds to the binding to one key pair that the HPKE KEM gives.
//!
//! ## Forward secrecy for each dispatch, through a one-time key pool (D-5)
//!
//! The live fleet protocol is **push**, not claim. The server pushes a
//! `WorkPacket`, and no round trip for each dispatch lets the agent attach a
//! new key. Thus D-5 uses a **one-time key pool**. The agent makes a pool of
//! ephemeral key pairs ([`AgentKeyPool`]). It sends the public halves, each
//! with a `key_id`, at registration and when it adds keys. The server keeps
//! the unused public keys in a table that all replicas share (CLOACINA-T-1172).
//! [`ServerKeyPool`] is an in-memory form of that pool.
//!
//! For each dispatch that has secrets, the server **consumes exactly one** key
//! and puts its `key_id` on the packet. The agent finds the matching private
//! key, unwraps ONCE, and discards the key. Thus each dispatch gets a new
//! single-use key, with no added dispatch latency. When the pool is empty, the
//! server sends nothing: it never sends plaintext and never uses a key again.
//! The task then waits until the agent adds keys at its next heartbeat.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine;

use cloacina_workflow::secret::{SecretResolver, SecretResolverError};

use crate::crypto::envelope::{
    self, EnvelopeError, EphemeralPrivateKey, generate_ephemeral_keypair,
};
use cloacina_fleet_protocol::{EphemeralKeyEntry, WrappedSecret};

/// Errors from the fleet wrap/unwrap path.
#[derive(Debug, thiserror::Error)]
pub enum FleetSecretError {
    /// The server could not resolve a secret before the wrap.
    #[error("resolve failed for '{name}': {source}")]
    Resolve {
        /// The name of the secret.
        name: String,
        #[source]
        /// The error of the resolver.
        source: SecretResolverError,
    },

    /// The HPKE wrap or unwrap failed.
    #[error(transparent)]
    Envelope(#[from] EnvelopeError),

    /// A base64 field of a [`WrappedSecret`] has a bad encoding.
    #[error("malformed wrapped-secret encoding for '{0}'")]
    Encoding(String),

    /// The unwrapped bytes are not a valid JSON `{field: value}` map.
    #[error("unwrapped payload for '{0}' was not a valid field map")]
    Payload(String),
}

/// Returns the AEAD associated data that binds a wrap to one execution and one secret.
///
/// The server (wrap) and the agent (unwrap) MUST make this value in the same way.
pub fn secret_aad(execution_id: &str, name: &str) -> Vec<u8> {
    format!("{execution_id}/{name}").into_bytes()
}

/// Server side: resolves each named secret through `resolver`, which checks
/// the grant. Then it wraps each secret with HPKE to `recipient_public_key`,
/// bound to `execution_id`.
///
/// Use as `resolver` the resolver of CLOACINA-T-0858/T-0860, limited to the tenant and
/// the grant. The wrap step adds no authorization: it trusts the gate of the
/// resolver. The function returns one [`WrappedSecret`] for each name. The
/// plaintext exists here only for a short time, on the stack. The function
/// never logs it and never writes it to storage (NFR-001).
///
/// # Errors
///
/// Returns `FleetSecretError::Resolve` when the resolver fails for a name.
/// Returns the errors of [`wrap_field_map`] when a wrap fails.
pub async fn resolve_and_wrap_secrets(
    resolver: &dyn SecretResolver,
    names: &[String],
    execution_id: &str,
    recipient_public_key: &[u8],
) -> Result<Vec<WrappedSecret>, FleetSecretError> {
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let fields = resolver
            .resolve(name)
            .await
            .map_err(|source| FleetSecretError::Resolve {
                name: name.clone(),
                source,
            })?;
        out.push(wrap_field_map(
            name,
            &fields,
            execution_id,
            recipient_public_key,
        )?);
    }
    Ok(out)
}

/// Wraps a `{field: value}` map that is already resolved into a [`WrappedSecret`].
///
/// It is separate from [`resolve_and_wrap_secrets`], so that a caller (or a
/// test) that already has the values can wrap them directly.
///
/// # Errors
///
/// Returns `FleetSecretError::Payload` when the field map does not serialize
/// as JSON. Returns `FleetSecretError::Envelope` when the HPKE wrap fails.
pub fn wrap_field_map(
    name: &str,
    fields: &BTreeMap<String, String>,
    execution_id: &str,
    recipient_public_key: &[u8],
) -> Result<WrappedSecret, FleetSecretError> {
    // Canonical JSON of the field map is the plaintext we seal.
    let plaintext =
        serde_json::to_vec(fields).map_err(|_| FleetSecretError::Payload(name.to_string()))?;
    let aad = secret_aad(execution_id, name);
    let (enc, ciphertext) = envelope::wrap(recipient_public_key, &plaintext, &aad)?;
    let b64 = base64::engine::general_purpose::STANDARD;
    Ok(WrappedSecret {
        name: name.to_string(),
        enc_b64: b64.encode(enc),
        ciphertext_b64: b64.encode(ciphertext),
    })
}

/// A [`SecretResolver`] that gives resolved values from an in-memory map. It
/// is the resolver of the fleet **agent** (CLOACINA-T-0861).
///
/// [`Self::from_wrapped`] makes it from the [`WrappedSecret`] blobs of a
/// dispatch. It holds the decrypted `{field: value}` maps in memory for the run
/// only. It has no database and no KEK, and it writes nothing to storage. Its
/// [`Debug`] output shows only the names.
#[derive(Clone, Default)]
pub struct InMemorySecretResolver {
    secrets: HashMap<String, BTreeMap<String, String>>,
    /// CLOACINA-T-1081: when set, the resolver refuses a name that it does not
    /// hold (`NotGranted`), and does not call it missing (`NotFound`). The
    /// agent sets it. The server sends only the secrets that the package of
    /// the task declares, so the package has no grant for a name not sent.
    refuse_unsent: bool,
}

impl std::fmt::Debug for InMemorySecretResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Names only — never values.
        let names: Vec<&String> = self.secrets.keys().collect();
        f.debug_struct("InMemorySecretResolver")
            .field("names", &names)
            .finish()
    }
}

impl InMemorySecretResolver {
    /// Makes the resolver directly from a table of name to field map. Tests,
    /// and a caller that already holds the plaintext, use it.
    pub fn new(secrets: HashMap<String, BTreeMap<String, String>>) -> Self {
        Self {
            secrets,
            refuse_unsent: false,
        }
    }

    /// Returns the same resolver, which answers `NotGranted` for a name that
    /// it does not hold (CLOACINA-T-1081). This is for the agent: the package
    /// of the task does not declare a name that the work packet does not carry.
    pub fn refusing_unsent(mut self) -> Self {
        self.refuse_unsent = true;
        self
    }

    /// An empty resolver. It gives nothing: each lookup is `NotFound`.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Agent side: unwraps a set of [`WrappedSecret`] blobs with the ephemeral
    /// private key into an in-memory resolver.
    ///
    /// `execution_id` MUST be the value that the server used for the wrap: the
    /// `task_execution_id` of the work packet. Then the AAD of each message
    /// matches. If it does not match, the AEAD open fails closed.
    ///
    /// # Errors
    ///
    /// Returns `FleetSecretError::Encoding` when a base64 field does not decode.
    /// Returns `FleetSecretError::Envelope` when the HPKE unwrap fails. Returns
    /// `FleetSecretError::Payload` when the unwrapped bytes are not a JSON field map.
    pub fn from_wrapped(
        private_key: &EphemeralPrivateKey,
        wrapped: &[WrappedSecret],
        execution_id: &str,
    ) -> Result<Self, FleetSecretError> {
        let b64 = base64::engine::general_purpose::STANDARD;
        let mut secrets = HashMap::with_capacity(wrapped.len());
        for w in wrapped {
            let enc = b64
                .decode(&w.enc_b64)
                .map_err(|_| FleetSecretError::Encoding(w.name.clone()))?;
            let ciphertext = b64
                .decode(&w.ciphertext_b64)
                .map_err(|_| FleetSecretError::Encoding(w.name.clone()))?;
            let aad = secret_aad(execution_id, &w.name);
            let plaintext = envelope::unwrap(private_key, &enc, &ciphertext, &aad)?;
            let fields: BTreeMap<String, String> = serde_json::from_slice(&plaintext)
                .map_err(|_| FleetSecretError::Payload(w.name.clone()))?;
            secrets.insert(w.name.clone(), fields);
        }
        Ok(Self::new(secrets))
    }

    /// Returns the plain table of name to field map (CLOACINA-T-1028). The
    /// agent unwraps the secrets of a dispatch. It gives them to the worker
    /// process of the task through a pipe. The worker process makes its
    /// resolver from them with [`Self::new`]. The values are secret: do not
    /// log the result.
    pub fn into_secrets(self) -> HashMap<String, BTreeMap<String, String>> {
        self.secrets
    }

    /// Returns the resolver as a trait object, ready to attach to a `Context`.
    pub fn into_arc(self) -> Arc<dyn SecretResolver> {
        Arc::new(self)
    }
}

#[async_trait]
impl SecretResolver for InMemorySecretResolver {
    async fn resolve(&self, name: &str) -> Result<BTreeMap<String, String>, SecretResolverError> {
        match self.secrets.get(name) {
            Some(fields) => Ok(fields.clone()),
            None if self.refuse_unsent => {
                tracing::warn!(
                    secret.name = %name,
                    "secret refused: not sent with this task; a task reads only the secrets \
                     its package declares"
                );
                Err(SecretResolverError::NotGranted(format!(
                    "{name}: not sent with this task; a task reads only the secrets its \
                     package declares and the run binds"
                )))
            }
            None => Err(SecretResolverError::NotFound(name.to_string())),
        }
    }
}

/// Returns the secret NAMES that a context refers to through the CLOACINA-T-0859
/// `{"$secret": name}` alias map. The map is under
/// [`cloacina_workflow::secret::SECRET_REFS_KEY`].
///
/// The result is the sorted set of secret names, with no duplicates, that a
/// fleet dispatch must resolve and wrap. It holds only NAMES. The alias map
/// by design holds no secret values (NFR-001). The `FleetExecutor` of the
/// server uses it to find the secrets that a task needs, from the merged
/// context that it already makes.
pub fn secret_ref_names(context: &serde_json::Value) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    if let Some(serde_json::Value::Object(map)) =
        context.get(cloacina_workflow::secret::SECRET_REFS_KEY)
    {
        for v in map.values() {
            if let serde_json::Value::String(name) = v {
                names.insert(name.clone());
            }
        }
    }
    names.into_iter().collect()
}

/// Decodes the base64 public key of an [`EphemeralKeyEntry`] into raw X25519 bytes.
///
/// # Errors
///
/// Returns `FleetSecretError::Encoding` with the `key_id` of the entry when the
/// public key is not valid base64.
pub fn decode_pool_public_key(entry: &EphemeralKeyEntry) -> Result<Vec<u8>, FleetSecretError> {
    base64::engine::general_purpose::STANDARD
        .decode(&entry.public_key_b64)
        .map_err(|_| FleetSecretError::Encoding(entry.key_id.clone()))
}

/// The one-time ephemeral key pool of the **agent** (CLOACINA-T-0861 / D-5).
///
/// The pool makes ephemeral X25519 key pairs. It keeps the private halves under
/// an opaque `key_id`. It gives the public halves as [`EphemeralKeyEntry`]
/// values, which the agent sends to the server. The agent uses a private key
/// **at most once**: for a dispatch that names a `key_id`, the agent
/// [`take`](AgentKeyPool::take)s (removes) that key and unwraps. The private
/// key data never leaves the process, and the pool never serializes it.
///
/// CLOACINA-T-1172: the pool keeps the keys in the order that it made them.
/// Thus [`keep_newest`](AgentKeyPool::keep_newest) can drop the oldest keys
/// above a limit. Nobody asks for a key that the server no longer holds, for
/// example after the server removes an agent row and the agent registers
/// again. Without the limit, such a key stays in the pool forever.
#[derive(Default)]
pub struct AgentKeyPool {
    keys: HashMap<String, EphemeralPrivateKey>,
    /// The key ids, oldest first.
    order: VecDeque<String>,
}

impl std::fmt::Debug for AgentKeyPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // key_ids only — never private key material.
        f.debug_struct("AgentKeyPool")
            .field("available", &self.keys.len())
            .finish()
    }
}

impl AgentKeyPool {
    /// An empty pool.
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes `n` new one-time key pairs. It keeps each private key under a new
    /// `key_id`, and returns the public entries for the agent to send to the server.
    pub fn mint(&mut self, n: usize) -> Vec<EphemeralKeyEntry> {
        let b64 = base64::engine::general_purpose::STANDARD;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            let kp = generate_ephemeral_keypair();
            let key_id = uuid::Uuid::new_v4().to_string();
            out.push(EphemeralKeyEntry {
                key_id: key_id.clone(),
                public_key_b64: b64.encode(&kp.public_key_bytes),
            });
            self.order.push_back(key_id.clone());
            self.keys.insert(key_id, kp.private);
        }
        out
    }

    /// Keeps at most `max` private keys. It drops the oldest keys above `max`,
    /// and never uses them. It returns the number of keys that it drops. The
    /// server can still hold the public half of a dropped key. Then the one
    /// dispatch that uses that key fails at the agent. Keep `max` well above
    /// the pool target of the server.
    pub fn keep_newest(&mut self, max: usize) -> usize {
        let mut dropped = 0;
        while self.keys.len() > max {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if self.keys.remove(&oldest).is_some() {
                dropped += 1;
            }
        }
        dropped
    }

    /// Returns the number of unused private keys in the pool.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Returns `true` when the pool holds no unused keys.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Takes (removes) the private key of `key_id` for **one-time** use. It
    /// returns `None` when the `key_id` is unknown or already used. The caller
    /// MUST then fail the task execution cleanly, and not run it without its
    /// secrets.
    pub fn take(&mut self, key_id: &str) -> Option<EphemeralPrivateKey> {
        let key = self.keys.remove(key_id)?;
        self.order.retain(|id| id != key_id);
        Some(key)
    }
}

/// An in-memory list of the UNUSED one-time public keys of one agent, as the
/// **server** sees them (CLOACINA-T-0861 / D-5).
///
/// [`consume`](ServerKeyPool::consume) gives each key exactly once and removes
/// it. Thus no two dispatches use the same key. When `consume` returns `None`,
/// the caller MUST NOT send the secrets: never send plaintext, and never use a
/// key again. The pool is FIFO, so the server uses the oldest key first.
#[derive(Debug, Default, Clone)]
pub struct ServerKeyPool {
    unused: VecDeque<EphemeralKeyEntry>,
}

impl ServerKeyPool {
    /// An empty pool.
    pub fn new() -> Self {
        Self::default()
    }

    /// Fills the pool from the entries that an agent sends, for example at registration.
    pub fn from_entries(entries: Vec<EphemeralKeyEntry>) -> Self {
        Self {
            unused: entries.into(),
        }
    }

    /// Adds new entries when the agent adds keys. It skips an entry whose
    /// `key_id` is already in the pool. Thus a retry cannot add the same key twice.
    pub fn replenish(&mut self, entries: impl IntoIterator<Item = EphemeralKeyEntry>) -> usize {
        let mut added = 0;
        for e in entries {
            if !self.unused.iter().any(|x| x.key_id == e.key_id) {
                self.unused.push_back(e);
                added += 1;
            }
        }
        added
    }

    /// Consumes one unused key (FIFO), and removes it, so that nobody gets it
    /// again (one-time). It returns `None` when the pool is empty.
    pub fn consume(&mut self) -> Option<EphemeralKeyEntry> {
        self.unused.pop_front()
    }

    /// Returns the number of unused keys that remain.
    pub fn len(&self) -> usize {
        self.unused.len()
    }

    /// Returns `true` when the pool has no unused keys.
    pub fn is_empty(&self) -> bool {
        self.unused.is_empty()
    }

    /// Returns the number of keys that the pool needs to reach `target` (0 at
    /// or above it). The server sends this number to the agent, which then adds keys.
    pub fn replenish_deficit(&self, target: usize) -> usize {
        target.saturating_sub(self.unused.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::envelope::generate_ephemeral_keypair;
    use cloacina_workflow::Context;

    fn field_map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// The full loop: wrap a field map to the public key of an agent, unwrap
    /// it into the in-memory resolver, and read it through `Context::secret()`.
    #[tokio::test]
    async fn wrap_unwrap_serves_through_context() {
        let kp = generate_ephemeral_keypair();
        let fields = field_map(&[("host", "db.internal"), ("password", "hunter2")]);

        let wrapped = wrap_field_map("db_prod", &fields, "exec-1", &kp.public_key_bytes).unwrap();
        // Only ciphertext on the wire — the plaintext must not appear.
        assert!(!wrapped.ciphertext_b64.contains("hunter2"));
        assert!(!wrapped.enc_b64.contains("hunter2"));

        let resolver =
            InMemorySecretResolver::from_wrapped(&kp.private, &[wrapped], "exec-1").unwrap();
        let ctx = Context::<serde_json::Value>::new().with_secret_resolver(resolver.into_arc());

        let resolved = ctx.secret("db_prod").await.unwrap();
        assert_eq!(resolved.get("password").unwrap(), "hunter2");
        assert_eq!(resolved.get("host").unwrap(), "db.internal");

        // Plaintext never entered the serialized context (NFR-001 on the agent).
        let json = ctx.to_json().unwrap();
        assert!(
            !json.contains("hunter2"),
            "secret leaked into context: {json}"
        );
    }

    /// CLOACINA-T-1081: the agent refuses a name that the work packet does
    /// not carry, also when the packet carries no secret. The secrets that
    /// the packet carries still arrive.
    #[tokio::test]
    async fn the_agent_refuses_a_name_the_packet_does_not_carry() {
        let kp = generate_ephemeral_keypair();
        let fields = field_map(&[("password", "hunter2")]);
        let wrapped = wrap_field_map("a_secret", &fields, "exec-1", &kp.public_key_bytes).unwrap();
        let resolver = InMemorySecretResolver::from_wrapped(&kp.private, &[wrapped], "exec-1")
            .unwrap()
            .refusing_unsent();
        let ctx = Context::<serde_json::Value>::new().with_secret_resolver(resolver.into_arc());

        assert_eq!(
            ctx.secret("a_secret")
                .await
                .unwrap()
                .get("password")
                .unwrap(),
            "hunter2"
        );
        match ctx.secret("b_secret").await {
            Err(cloacina_workflow::SecretAccessError::NotGranted(message)) => {
                assert!(message.starts_with("b_secret: not sent with this task"));
            }
            Err(other) => panic!("expected NotGranted, got {other}"),
            Ok(_) => panic!("expected NotGranted, the secret was read"),
        }

        let empty = Context::<serde_json::Value>::new()
            .with_secret_resolver(InMemorySecretResolver::empty().refusing_unsent().into_arc());
        assert!(matches!(
            empty.secret("b_secret").await,
            Err(cloacina_workflow::SecretAccessError::NotGranted(_))
        ));

        // Without the mark, a name not held is still NotFound (embedded use).
        assert!(matches!(
            InMemorySecretResolver::empty().resolve("b_secret").await,
            Err(SecretResolverError::NotFound(_))
        ));
    }

    /// The key of agent B cannot unwrap a blob that the server wrapped to
    /// agent A. This is the isolation on the wire: a different key pair or
    /// execution cannot unwrap.
    #[test]
    fn blob_for_agent_a_not_unwrappable_by_agent_b() {
        let a = generate_ephemeral_keypair();
        let b = generate_ephemeral_keypair();
        let wrapped = wrap_field_map(
            "db_prod",
            &field_map(&[("password", "A-only")]),
            "exec-1",
            &a.public_key_bytes,
        )
        .unwrap();

        let err = InMemorySecretResolver::from_wrapped(&b.private, &[wrapped], "exec-1")
            .expect_err("agent B must not unwrap A's blob");
        assert!(matches!(err, FleetSecretError::Envelope(_)));
    }

    /// The AAD binds the blob to its execution. The correct key with the wrong
    /// execution id must fail, so a replay into a different execution fails.
    #[test]
    fn blob_bound_to_execution_id() {
        let kp = generate_ephemeral_keypair();
        let wrapped = wrap_field_map(
            "db_prod",
            &field_map(&[("password", "bound")]),
            "exec-1",
            &kp.public_key_bytes,
        )
        .unwrap();

        let err = InMemorySecretResolver::from_wrapped(&kp.private, &[wrapped], "exec-2")
            .expect_err("wrong execution id must fail");
        assert!(matches!(err, FleetSecretError::Envelope(_)));
    }

    // ── D-5 one-time key pool ───────────────────────────────────────────────

    fn decode_pk(entry: &EphemeralKeyEntry) -> Vec<u8> {
        decode_pool_public_key(entry).unwrap()
    }

    /// CLOACINA-T-1172: the agent keeps a limited number of private keys, and
    /// drops the oldest above the limit. The count does not include a taken key.
    #[test]
    fn the_agent_pool_keeps_the_newest_keys_up_to_its_cap() {
        let mut agent = AgentKeyPool::new();
        let old = agent.mint(3);
        let new = agent.mint(2);
        assert!(agent.take(&old[1].key_id).is_some());
        assert_eq!(agent.len(), 4);

        assert_eq!(agent.keep_newest(2), 2);
        assert_eq!(agent.len(), 2);
        assert!(
            agent.take(&old[0].key_id).is_none(),
            "the oldest is dropped"
        );
        assert!(agent.take(&old[2].key_id).is_none());
        assert!(agent.take(&new[0].key_id).is_some(), "the newest stay");
        assert!(agent.take(&new[1].key_id).is_some());
        assert_eq!(agent.keep_newest(2), 0);
    }

    /// Two dispatches consume two DIFFERENT keys from the pool. The wrapped blob
    /// of each execution unwraps ONLY with its own key. The blob of execution 2
    /// does not unwrap with the key of execution 1, and the reverse is also
    /// true. A consumed key leaves the agent pool (one-time use).
    #[test]
    fn two_dispatches_use_two_different_one_time_keys() {
        let mut agent = AgentKeyPool::new();
        let mut server = ServerKeyPool::from_entries(agent.mint(2));

        // Dispatch 1 consumes a key; wrap a secret to it.
        let k1 = server.consume().expect("key for exec-1");
        let w1 = wrap_field_map(
            "db",
            &field_map(&[("password", "value-1")]),
            "exec-1",
            &decode_pk(&k1),
        )
        .unwrap();

        // Dispatch 2 consumes a DIFFERENT key.
        let k2 = server.consume().expect("key for exec-2");
        assert_ne!(k1.key_id, k2.key_id, "each dispatch must spend a fresh key");
        let w2 = wrap_field_map(
            "db",
            &field_map(&[("password", "value-2")]),
            "exec-2",
            &decode_pk(&k2),
        )
        .unwrap();

        // Agent unwraps exec-1 with exec-1's key (take = one-time removal).
        let priv1 = agent.take(&k1.key_id).expect("exec-1 private key");
        InMemorySecretResolver::from_wrapped(&priv1, std::slice::from_ref(&w1), "exec-1")
            .expect("exec-1 unwraps with its own key");
        // exec-2's blob must NOT unwrap with exec-1's key.
        assert!(
            InMemorySecretResolver::from_wrapped(&priv1, std::slice::from_ref(&w2), "exec-2")
                .is_err(),
            "exec-2 blob must not open with exec-1 key"
        );

        // Agent unwraps exec-2 with exec-2's key; exec-1's blob must NOT open with it.
        let priv2 = agent.take(&k2.key_id).expect("exec-2 private key");
        assert!(
            InMemorySecretResolver::from_wrapped(&priv2, std::slice::from_ref(&w1), "exec-1")
                .is_err(),
            "exec-1 blob must not open with exec-2 key"
        );
        InMemorySecretResolver::from_wrapped(&priv2, std::slice::from_ref(&w2), "exec-2")
            .expect("exec-2 unwraps with its own key");

        // One-time: both keys are now gone from the agent pool.
        assert!(agent.take(&k1.key_id).is_none());
        assert!(agent.take(&k2.key_id).is_none());
        assert!(agent.is_empty());
    }

    /// The server cannot consume a key_id twice, because `consume` removes it.
    #[test]
    fn a_key_cannot_be_consumed_twice() {
        let mut agent = AgentKeyPool::new();
        let entries = agent.mint(1);
        let key_id = entries[0].key_id.clone();
        let mut server = ServerKeyPool::from_entries(entries);

        let first = server.consume().expect("first consume");
        assert_eq!(first.key_id, key_id);
        assert!(
            server.consume().is_none(),
            "the same key must not be consumable again"
        );
    }

    /// An empty pool fails cleanly (`consume` returns `None`, no key used
    /// again). `replenish` adds capacity again.
    #[test]
    fn pool_exhaustion_then_replenish() {
        let mut agent = AgentKeyPool::new();
        let mut server = ServerKeyPool::from_entries(agent.mint(1));

        assert!(server.consume().is_some());
        assert!(server.consume().is_none(), "exhausted pool yields no key");
        assert_eq!(
            server.replenish_deficit(3),
            3,
            "server should ask for 3 keys"
        );

        // Agent tops up; consumption works again.
        let added = server.replenish(agent.mint(2));
        assert_eq!(added, 2);
        assert!(server.consume().is_some());
        assert_eq!(server.replenish_deficit(3), 2);
    }

    /// `replenish` skips a key_id that it already holds, so a retry adds no key twice.
    #[test]
    fn replenish_dedupes_by_key_id() {
        let mut agent = AgentKeyPool::new();
        let entries = agent.mint(2);
        let mut server = ServerKeyPool::new();
        assert_eq!(server.replenish(entries.clone()), 2);
        assert_eq!(server.replenish(entries), 0, "retry adds nothing");
        assert_eq!(server.len(), 2);
    }

    /// The full path over the real `WorkPacket` wire shape. The server consumes
    /// a key from the pool, wraps, and sets `secret_key_id`. The agent finds the
    /// key, unwraps ONCE, and `Context::secret` returns the value. Only the
    /// ciphertext and the key_id cross the wire. The serialized packet holds no
    /// plaintext.
    #[tokio::test]
    async fn pool_end_to_end_only_ciphertext_and_key_id_on_wire() {
        use cloacina_fleet_protocol::{AGENT_PROTOCOL_VERSION, ArtifactRef, WorkPacket};

        let mut agent = AgentKeyPool::new();
        let mut server = ServerKeyPool::from_entries(agent.mint(1));

        // Server side: consume a key, wrap the secret to it, build the packet.
        let key = server.consume().expect("a pooled key");
        let wrapped = wrap_field_map(
            "db_prod",
            &field_map(&[("password", "hunter2")]),
            "exec-9",
            &decode_pk(&key),
        )
        .unwrap();
        let packet = WorkPacket {
            protocol_version: AGENT_PROTOCOL_VERSION,
            task_execution_id: "exec-9".into(),
            workflow_execution_id: "w1".into(),
            task_name: "ns::task".into(),
            attempt: 1,
            context: serde_json::json!({}),
            artifact: ArtifactRef {
                digest: "d".into(),
                fetch_url: "/x".into(),
                build_target_triple: "aarch64-apple-darwin".into(),
            },
            timeout_seconds: 60,
            tenant_id: None,
            language: None,
            wrapped_secrets: vec![wrapped],
            secret_key_id: Some(key.key_id.clone()),
            workflow_secret_refs: Vec::new(),
            dispatch_id: None,
            pool: None,
            cpu_millis: None,
            memory_bytes: None,
            inline: false,
            output_max_bytes: None,
        };

        // Wire assertion: the plaintext value must not appear anywhere in the
        // serialized packet (NFR-001/NFR-003).
        let json = serde_json::to_string(&packet).unwrap();
        assert!(!json.contains("hunter2"), "plaintext leaked onto the wire");
        assert!(json.contains(&key.key_id), "packet must carry the key_id");

        // Agent side: look up the key by the packet's `secret_key_id`, take it
        // (one-time), unwrap into the resolver, serve through Context.
        let key_id = packet.secret_key_id.as_deref().unwrap();
        let priv_key = agent
            .take(key_id)
            .expect("agent holds the pooled private key");
        let resolver = InMemorySecretResolver::from_wrapped(
            &priv_key,
            &packet.wrapped_secrets,
            &packet.task_execution_id,
        )
        .unwrap();
        let ctx = Context::<serde_json::Value>::new().with_secret_resolver(resolver.into_arc());
        assert_eq!(
            ctx.secret("db_prod")
                .await
                .unwrap()
                .get("password")
                .unwrap(),
            "hunter2"
        );

        // The key is now spent — a replay of the same packet can't re-unwrap.
        assert!(agent.take(key_id).is_none());
    }

    /// CLOACINA-T-1518: an agent from before workflow secrets ignores
    /// `workflow_secret_refs`. It builds the task's resolver from the
    /// wrapped secrets alone. It refuses an unsent name (the 0.13 agent's
    /// `refusing_unsent`). So the task gets a refusal and no value: it fails
    /// closed. The older agent's packet type is the packet without the field,
    /// which serde reads by ignoring the unknown key.
    #[tokio::test]
    async fn an_agent_that_ignores_workflow_secret_refs_fails_closed() {
        #[derive(serde::Deserialize)]
        struct OlderPacket {
            #[serde(default)]
            wrapped_secrets: Vec<cloacina_fleet_protocol::WrappedSecret>,
        }
        let wire = serde_json::json!({
            "protocol_version": 1, "task_execution_id": "t", "workflow_execution_id": "w",
            "task_name": "a::orders_etl::wf::load", "attempt": 1, "context": {},
            "artifact": {"digest": "d", "fetch_url": "/x", "build_target_triple": "x"},
            "timeout_seconds": 60, "tenant_id": "a",
            "workflow_secret_refs": ["orders-db"]
        });
        let older: OlderPacket = serde_json::from_value(wire).unwrap();
        assert!(older.wrapped_secrets.is_empty());
        let resolver = InMemorySecretResolver::new(HashMap::new())
            .refusing_unsent()
            .into_arc();
        let ctx = Context::<serde_json::Value>::new().with_secret_resolver(resolver);
        let err = ctx.secret("orders-db").await.unwrap_err();
        assert!(
            matches!(err, cloacina_workflow::SecretAccessError::NotGranted(_)),
            "{err}"
        );
    }

    /// The server reads the secret names from the values of the CLOACINA-T-0859
    /// `$secret` alias map, sorted and with no duplicates. No map, or an empty
    /// map, gives no names.
    #[test]
    fn secret_ref_names_reads_the_alias_map() {
        let ctx = serde_json::json!({
            "some_param": 1,
            cloacina_workflow::secret::SECRET_REFS_KEY: {
                "db": "db_prod",
                "also_db": "db_prod",
                "api": "stripe",
            }
        });
        assert_eq!(
            secret_ref_names(&ctx),
            vec!["db_prod".to_string(), "stripe".to_string()]
        );

        // No alias map → no names.
        assert!(secret_ref_names(&serde_json::json!({"x": 1})).is_empty());
    }

    /// An unknown key_id is a clean lookup miss, never a silent run without the
    /// secrets. This occurs when the server consumes a key that the agent no
    /// longer has, for example after a restart.
    #[test]
    fn unknown_key_id_is_a_clean_miss() {
        let mut agent = AgentKeyPool::new();
        let _ = agent.mint(1);
        assert!(agent.take("never-minted-this").is_none());
    }

    #[tokio::test]
    async fn in_memory_resolver_reports_missing() {
        let resolver = InMemorySecretResolver::empty();
        assert!(matches!(
            resolver.resolve("absent").await.unwrap_err(),
            SecretResolverError::NotFound(_)
        ));
    }

    // DB-backed: uses a sqlite in-memory store, so gate to the sqlite backend
    // (matches the db_key_manager.rs convention — the postgres-only lane has no
    // sqlite backend compiled in and would panic in Database::new).
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn resolve_and_wrap_through_store_and_grant_gate() {
        use crate::dal::unified::DAL;
        use crate::database::Database;
        use crate::database::universal_types::UniversalUuid;
        use crate::security::{SecretAllow, SecretStore, SecretStoreResolver};
        use std::collections::HashSet;

        // Real store, real gated resolver (CLOACINA-T-0860), real KEK.
        let url = format!(
            "file:fleet_secret_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.unwrap();
        let store = SecretStore::new(DAL::new(db));
        let org = UniversalUuid::new_v4();
        let kek = vec![7u8; 32];

        store
            .create_secret(
                org,
                "db_prod",
                &field_map(&[("password", "at-rest-value")]),
                &kek,
            )
            .await
            .unwrap();
        // Exists but will NOT be granted.
        store
            .create_secret(org, "other", &field_map(&[("token", "nope")]), &kek)
            .await
            .unwrap();

        let allow = SecretAllow::List(HashSet::from(["db_prod".to_string()]));
        let resolver = SecretStoreResolver::new_gated(store, org, kek, allow);

        // Agent side generates the keypair.
        let kp = generate_ephemeral_keypair();

        // Server side resolves (grant-checked) + wraps.
        let wrapped = resolve_and_wrap_secrets(
            &resolver,
            &["db_prod".to_string()],
            "exec-42",
            &kp.public_key_bytes,
        )
        .await
        .unwrap();
        assert_eq!(wrapped.len(), 1);
        assert!(!wrapped[0].ciphertext_b64.contains("at-rest-value"));

        // Agent unwraps and serves through Context.
        let agent_resolver =
            InMemorySecretResolver::from_wrapped(&kp.private, &wrapped, "exec-42").unwrap();
        let ctx =
            Context::<serde_json::Value>::new().with_secret_resolver(agent_resolver.into_arc());
        assert_eq!(
            ctx.secret("db_prod")
                .await
                .unwrap()
                .get("password")
                .unwrap(),
            "at-rest-value"
        );

        // An un-granted secret is denied at wrap time (the gate, before any wire).
        let denied = resolve_and_wrap_secrets(
            &resolver,
            &["other".to_string()],
            "exec-42",
            &kp.public_key_bytes,
        )
        .await;
        assert!(matches!(
            denied,
            Err(FleetSecretError::Resolve {
                source: SecretResolverError::NotGranted(_),
                ..
            })
        ));
    }
}
