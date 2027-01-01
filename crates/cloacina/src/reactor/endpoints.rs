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

//! The endpoint registry: it maps the names of accumulators and reactors to
//! their channel senders.
//!
//! The WebSocket and REST handlers find names in this registry, to send each
//! message to the correct accumulator or reactor channel. It can broadcast:
//! all the accumulators with the same name get the message.

use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{RwLock, mpsc};

use serde::{Deserialize, Serialize};

use crate::accumulator::{AccumulatorHealth, FreshnessHandle};
use crate::reactor::runtime::{ManualCommand, ReactorHandle};
use tokio::sync::watch;

/// An error of the endpoint registry.
#[derive(Debug, thiserror::Error)]
pub enum EndpointRegistryError {
    /// No accumulator has this name. The value is the name.
    #[error("no accumulator registered for '{0}'")]
    AccumulatorNotFound(String),

    /// No reactor has this name. The value is the name.
    #[error("no reactor registered for '{0}'")]
    ReactorNotFound(String),

    /// The accumulator did not take the bytes.
    #[error("failed to send to accumulator '{name}': its channel is full or closed")]
    AccumulatorSendFailed {
        /// The name of the accumulator.
        name: String,
    },

    /// The command channel of the reactor has no receiver.
    #[error("failed to send to reactor '{name}': channel closed")]
    ReactorSendFailed {
        /// The name of the reactor.
        name: String,
    },

    /// The key cannot use this accumulator. The value is the name.
    #[error("not authorized for accumulator '{0}'")]
    AccumulatorUnauthorized(String),

    /// The key cannot use this reactor. The value is the name.
    #[error("not authorized for reactor '{0}'")]
    ReactorUnauthorized(String),

    /// The key can use the reactor, but not this operation.
    #[error("operation '{op}' not permitted on reactor '{name}'")]
    OperationNotPermitted {
        /// The name of the reactor.
        name: String,
        /// The operation, as its `Debug` text.
        op: String,
    },

    /// Two different owners (packages or reactors) in the SAME tenant tried
    /// to claim the same endpoint name. The load fails, so no endpoint gets
    /// the messages of another. The second package must use a different
    /// name.
    #[error(
        "{kind} '{name}' is already registered in tenant '{tenant}' by {existing}; \
         {incoming} cannot claim the same name — rename the {kind} in one of the two packages"
    )]
    EndpointOwnershipConflict {
        /// The kind of endpoint: `accumulator` or `reactor`.
        kind: &'static str,
        /// The name of the endpoint.
        name: String,
        /// The tenant of the key, or `<untenanted>`.
        tenant: String,
        /// The owner that has the name now, as text for an operator.
        existing: String,
        /// The owner that tried to claim the name, as text for an operator.
        incoming: String,
    },

    /// An admin caller, with no tenant, named an endpoint that exists in more
    /// than one tenant. The registry refuses and does not guess.
    #[error(
        "{kind} '{name}' is ambiguous across tenants {tenants:?}; scope the request to a tenant"
    )]
    AmbiguousEndpoint {
        /// The kind of endpoint: `accumulator` or `reactor`.
        kind: &'static str,
        /// The name of the endpoint.
        name: String,
        /// The tenants that each have an endpoint with this name.
        tenants: Vec<String>,
    },

    /// CLOACINA-T-1053: a caller tried to add an endpoint with no tenant to a
    /// registry that requires tenants (the registry of a server).
    #[error("{kind} '{name}' has no tenant; this registry requires one")]
    TenantRequired {
        /// The kind of endpoint: `accumulator` or `reactor`.
        kind: &'static str,
        /// The name of the endpoint.
        name: String,
    },
}

/// The operations that a key can do on a reactor over WebSocket.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReactorOp {
    /// Fire the reactor now.
    ForceFire,
    /// Replace the input cache, then fire the reactor.
    FireWith,
    /// Read the state of the reactor.
    GetState,
    /// Pause the reactor.
    Pause,
    /// Resume a paused reactor.
    Resume,
    /// Read the health of the reactor.
    GetHealth,
}

/// The identity of a caller, for authorization checks.
pub struct KeyContext<'a> {
    /// The id of the API key.
    pub key_id: &'a uuid::Uuid,
    /// The tenant of the key, or `None` for a key with no tenant.
    pub tenant_id: Option<&'a str>,
    /// Whether the key is an admin key.
    pub is_admin: bool,
}

impl KeyContext<'_> {
    /// May this key act on something that `owner_tenant` owns?
    ///
    /// An admin may. Any other key may only when it has a tenant and that
    /// tenant is the owner. A key with no tenant that is not an admin may act
    /// on nothing: "no tenant" is not "admin" (CLOACINA-T-1053). An owner with
    /// no tenant is reachable by an admin only.
    pub fn may_act_for(&self, owner_tenant: Option<&str>) -> bool {
        if self.is_admin {
            return true;
        }
        matches!((self.tenant_id, owner_tenant), (Some(key), Some(owner)) if key == owner)
    }
}

/// The authorization policy of an accumulator endpoint.
#[derive(Debug, Clone, Default)]
pub struct AccumulatorAuthPolicy {
    /// If true, the policy accepts each authenticated key (the default with
    /// one tenant).
    pub allow_all_authenticated: bool,
    /// The tenant IDs whose keys the policy accepts. The policy reads it when
    /// `allow_all_authenticated` is false.
    pub allowed_tenants: Vec<String>,
    /// The API key IDs that can push to this accumulator, whatever their
    /// tenant.
    pub allowed_producers: Vec<uuid::Uuid>,
}

/// The authorization policy of a reactor endpoint.
#[derive(Debug, Clone, Default)]
pub struct ReactorAuthPolicy {
    /// If true, the policy accepts each authenticated key (the default with
    /// one tenant).
    pub allow_all_authenticated: bool,
    /// The tenant IDs whose keys the policy accepts. The policy reads it when
    /// `allow_all_authenticated` is false.
    pub allowed_tenants: Vec<String>,
    /// The API key IDs that can connect, whatever their tenant.
    pub allowed_operators: Vec<uuid::Uuid>,
    /// The operations that each key can do. A key that the policy accepts and
    /// that is not in this map can do all operations.
    pub operation_permissions: HashMap<uuid::Uuid, Vec<ReactorOp>>,
}

impl AccumulatorAuthPolicy {
    /// Makes a policy that accepts each authenticated key (global, or one
    /// tenant).
    pub fn allow_all() -> Self {
        Self {
            allow_all_authenticated: true,
            allowed_tenants: Vec::new(),
            allowed_producers: Vec::new(),
        }
    }

    /// Makes a policy for one tenant.
    pub fn for_tenant(tenant_id: &str) -> Self {
        Self {
            allow_all_authenticated: false,
            allowed_tenants: vec![tenant_id.to_string()],
            allowed_producers: Vec::new(),
        }
    }

    /// Tells if the policy accepts a key.
    pub fn is_authorized(&self, ctx: &KeyContext) -> bool {
        if self.allow_all_authenticated || ctx.is_admin {
            return true;
        }
        if self.allowed_producers.contains(ctx.key_id) {
            return true;
        }
        if let Some(key_tenant) = ctx.tenant_id {
            return self.allowed_tenants.iter().any(|t| t == key_tenant);
        }
        false
    }
}

impl ReactorAuthPolicy {
    /// Makes a policy that accepts each authenticated key (global, or one
    /// tenant).
    pub fn allow_all() -> Self {
        Self {
            allow_all_authenticated: true,
            allowed_tenants: Vec::new(),
            allowed_operators: Vec::new(),
            operation_permissions: HashMap::new(),
        }
    }

    /// Makes a policy for one tenant.
    pub fn for_tenant(tenant_id: &str) -> Self {
        Self {
            allow_all_authenticated: false,
            allowed_tenants: vec![tenant_id.to_string()],
            allowed_operators: Vec::new(),
            operation_permissions: HashMap::new(),
        }
    }

    /// Tells if the policy lets a key connect.
    pub fn is_authorized(&self, ctx: &KeyContext) -> bool {
        if self.allow_all_authenticated || ctx.is_admin {
            return true;
        }
        if self.allowed_operators.contains(ctx.key_id) {
            return true;
        }
        if let Some(key_tenant) = ctx.tenant_id {
            return self.allowed_tenants.iter().any(|t| t == key_tenant);
        }
        false
    }

    /// Tells if the policy lets a key do one operation.
    pub fn is_operation_permitted(&self, ctx: &KeyContext, op: &ReactorOp) -> bool {
        if self.allow_all_authenticated || ctx.is_admin {
            return true;
        }
        if !self.is_authorized(ctx) {
            return false;
        }
        // If no per-key restrictions, all ops are allowed
        match self.operation_permissions.get(ctx.key_id) {
            None => true,
            Some(permitted) => permitted.contains(op),
        }
    }
}

/// The discovery data that an accumulator adds for itself when its graph
/// loads. The channel registration
/// ([`EndpointRegistry::register_accumulator`]) holds only the socket sender.
/// This descriptor adds what the discovery API needs: mainly the reactor or
/// graph that the accumulator feeds. So an operator can see what a connection
/// to `/v1/ws/accumulator/{name}` drives.
#[derive(Debug, Clone)]
pub struct AccumulatorDescriptor {
    /// The reactor (graph) that this accumulator feeds.
    pub reactor: String,
    /// The tenant that owns it, or `None` for a graph with no tenant.
    pub tenant_id: Option<String>,
}

/// The key of each endpoint map: the tenant and the name.
///
/// The tenant is THE isolation boundary, so it is part of the *key*, not data
/// on the value. `tenant_id: None` is for embedded use with no tenant. It
/// keeps the allow-all behaviour from before tenants.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EndpointKey {
    /// The tenant, or `None` for embedded use with no tenant.
    pub tenant_id: Option<String>,
    /// The name of the endpoint.
    pub name: String,
}

impl EndpointKey {
    /// Makes a key from a tenant and a name.
    pub fn new(tenant_id: Option<&str>, name: &str) -> Self {
        Self {
            tenant_id: tenant_id.map(|t| t.to_string()),
            name: name.to_string(),
        }
    }

    fn tenant_label(&self) -> &str {
        self.tenant_id.as_deref().unwrap_or("<untenanted>")
    }
}

/// The full owner of each registration.
///
/// The key is `(tenant, name)`, and this is the rest of the origin. It has two
/// uses. First, the load fails when a *different* package or reactor claims a
/// name that another owner has in the same tenant. So no endpoint gets the messages of
/// another. Second, a deregistration removes only the entry of its own
/// owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointOwner {
    /// The tenant that owns it, or `None` for an embedded graph with no
    /// tenant.
    pub tenant_id: Option<String>,
    /// The package that owns it, when the loader knows it. `None` for a graph
    /// that code builds by hand, and for embedded graphs.
    pub package: Option<String>,
    /// The reactor that owns it (the graph of this endpoint).
    pub reactor: String,
}

impl EndpointOwner {
    /// Makes an owner from a tenant, a package and a reactor name.
    pub fn new(
        tenant_id: Option<String>,
        package: Option<String>,
        reactor: impl Into<String>,
    ) -> Self {
        Self {
            tenant_id,
            package,
            reactor: reactor.into(),
        }
    }

    /// An owner with no tenant and no package: an embedded graph, or a graph
    /// that code builds by hand.
    pub fn embedded(reactor: impl Into<String>) -> Self {
        Self::new(None, None, reactor)
    }

    /// The map key of `name` for this owner.
    pub fn key(&self, name: &str) -> EndpointKey {
        EndpointKey {
            tenant_id: self.tenant_id.clone(),
            name: name.to_string(),
        }
    }

    /// The origin of the owner, as text for an operator, for conflict
    /// errors.
    fn describe(&self) -> String {
        match &self.package {
            Some(pkg) => format!("package '{}' (reactor '{}')", pkg, self.reactor),
            None => format!("reactor '{}'", self.reactor),
        }
    }
}

/// The tenant scope of a *caller* that looks up an endpoint.
///
/// The WebSocket and REST routes build it from the authenticated key. So a
/// bare `{name}` in a path finds the endpoint in the tenant of the caller.
#[derive(Debug, Clone, Copy, Default)]
pub struct EndpointScope<'a> {
    /// The tenant of the caller, or `None` for a caller with no tenant.
    pub tenant_id: Option<&'a str>,
    /// Whether the caller is an admin.
    pub is_admin: bool,
}

impl<'a> EndpointScope<'a> {
    /// A caller in `tenant_id` that is not an admin. `None` is a deployment
    /// with no tenant.
    pub fn of(tenant_id: Option<&'a str>) -> Self {
        Self {
            tenant_id,
            is_admin: false,
        }
    }

    /// A caller in one tenant that is not an admin.
    pub fn tenant(tenant_id: &'a str) -> Self {
        Self::of(Some(tenant_id))
    }

    /// The caller with no tenant (embedded use, or one tenant).
    pub fn untenanted() -> Self {
        Self::of(None)
    }

    /// An admin caller. It can reach the endpoint of any tenant, but only
    /// when one tenant alone has the name.
    pub fn admin() -> Self {
        Self {
            tenant_id: None,
            is_admin: true,
        }
    }

    /// Makes the lookup scope from the context of an authenticated key.
    pub fn from_key_context(ctx: &KeyContext<'a>) -> Self {
        Self {
            tenant_id: ctx.tenant_id,
            is_admin: ctx.is_admin,
        }
    }
}

/// Why a lookup in a scope did not find exactly one key.
enum ResolveMiss {
    NotFound,
    Ambiguous(Vec<String>),
}

/// Finds the [`EndpointKey`] of a bare `name` in `scope`.
///
/// The order:
/// 1. The tenant of the caller: the usual path with many tenants.
/// 2. The entry with no tenant (`tenant_id: None`): embedded graphs and graphs
///    from before tenants. They have an allow-all policy, and any caller can
///    always reach them.
/// 3. Admins only: one match in all the tenants. When two tenants have the
///    name, the result is [`ResolveMiss::Ambiguous`], never a guess.
///
/// So a caller that is not an admin can never find the endpoint of another
/// tenant. That is the purpose of the tenant in the key.
///
/// With `tenants_required` (the registry of a server, CLOACINA-T-1053), step
/// 2 is for admins only. A caller that is not an admin finds the entry of its
/// own tenant or nothing. A caller with no tenant finds nothing.
fn resolve_key<V>(
    map: &HashMap<EndpointKey, V>,
    scope: EndpointScope<'_>,
    name: &str,
    tenants_required: bool,
) -> Result<EndpointKey, ResolveMiss> {
    if tenants_required && !scope.is_admin {
        let Some(tenant) = scope.tenant_id else {
            return Err(ResolveMiss::NotFound);
        };
        let key = EndpointKey::new(Some(tenant), name);
        return if map.contains_key(&key) {
            Ok(key)
        } else {
            Err(ResolveMiss::NotFound)
        };
    }

    if let Some(tenant) = scope.tenant_id {
        let key = EndpointKey::new(Some(tenant), name);
        if map.contains_key(&key) {
            return Ok(key);
        }
    }

    let untenanted = EndpointKey::new(None, name);
    if map.contains_key(&untenanted) {
        return Ok(untenanted);
    }

    if scope.is_admin {
        let matches: Vec<&EndpointKey> = map.keys().filter(|k| k.name == name).collect();
        match matches.len() {
            0 => return Err(ResolveMiss::NotFound),
            1 => return Ok(matches[0].clone()),
            _ => {
                return Err(ResolveMiss::Ambiguous(
                    matches
                        .iter()
                        .map(|k| k.tenant_label().to_string())
                        .collect(),
                ));
            }
        }
    }

    Err(ResolveMiss::NotFound)
}

/// An accumulator registration: its owner, and the socket senders that get
/// each message for this `(tenant, name)` key.
struct AccumulatorEntry {
    owner: EndpointOwner,
    senders: Vec<mpsc::Sender<Vec<u8>>>,
}

/// A reactor registration: its owner, its manual command channel and its
/// shared handle.
struct ReactorEntry {
    owner: EndpointOwner,
    sender: mpsc::Sender<ManualCommand>,
    handle: ReactorHandle,
}

/// The registry that maps `(tenant, endpoint name)` to channel senders.
///
/// The computation graph scheduler and the WebSocket handlers share it. The
/// scheduler adds endpoints when it starts them. The handlers look them up
/// when a message comes in. One registry serves the whole server process, so
/// [`EndpointKey`] is the key of each map. A key of the name alone let two
/// tenants' accumulators of the same name send into each other's channels.
///
/// The registry has two modes (CLOACINA-T-1053):
///
/// - [`EndpointRegistry::new`] is the embedded mode. An endpoint can have no
///   tenant, it gets an allow-all policy, and each lookup can fall back to it.
/// - [`EndpointRegistry::requiring_tenants`] is the server mode. Each endpoint
///   has a tenant, and a key reaches only the endpoints of its own tenant. A
///   key with no tenant that is not an admin reaches none.
#[derive(Clone)]
pub struct EndpointRegistry {
    inner: Arc<RwLock<EndpointRegistryInner>>,
    /// The server mode: see the doc of the type.
    tenants_required: bool,
}

struct EndpointRegistryInner {
    /// `(tenant, accumulator name)` → owner and socket senders (a `Vec`, to
    /// broadcast).
    accumulators: HashMap<EndpointKey, AccumulatorEntry>,
    /// `(tenant, reactor name)` → owner, manual command sender and shared
    /// handle.
    reactors: HashMap<EndpointKey, ReactorEntry>,
    /// `(tenant, accumulator name)` → auth policy.
    accumulator_policies: HashMap<EndpointKey, AccumulatorAuthPolicy>,
    /// `(tenant, reactor name)` → auth policy.
    reactor_policies: HashMap<EndpointKey, ReactorAuthPolicy>,
    /// `(tenant, accumulator name)` → health watch receiver.
    accumulator_health: HashMap<EndpointKey, watch::Receiver<AccumulatorHealth>>,
    /// `(tenant, accumulator name)` → freshness probe (`events_total` and the
    /// time of the last event).
    accumulator_freshness: HashMap<EndpointKey, FreshnessHandle>,
    /// `(tenant, accumulator name)` → discovery descriptor.
    accumulator_meta: HashMap<EndpointKey, AccumulatorDescriptor>,
    /// `(tenant, accumulator name)` → `(operator inject count, epoch ms of the
    /// last inject)`. The REST inject route counts each operator inject here.
    /// Events of a real source come in on the socket of the accumulator. So
    /// this counts the manual injects, which the UI marks.
    accumulator_injects: HashMap<EndpointKey, (u64, i64)>,
}

impl EndpointRegistry {
    /// Makes an empty registry that accepts endpoints with no tenant.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(EndpointRegistryInner {
                accumulators: HashMap::new(),
                reactors: HashMap::new(),
                accumulator_policies: HashMap::new(),
                reactor_policies: HashMap::new(),
                accumulator_health: HashMap::new(),
                accumulator_freshness: HashMap::new(),
                accumulator_meta: HashMap::new(),
                accumulator_injects: HashMap::new(),
            })),
            tenants_required: false,
        }
    }

    /// A registry for a server with many tenants (CLOACINA-T-1053).
    ///
    /// - The registry refuses an endpoint with no tenant
    ///   ([`EndpointRegistryError::TenantRequired`]). So no allow-all endpoint exists.
    /// - A caller that is not an admin finds a name in its own tenant only.
    /// - A caller with no tenant that is not an admin finds nothing, and no
    ///   check lets it in.
    pub fn requiring_tenants() -> Self {
        Self {
            tenants_required: true,
            ..Self::new()
        }
    }

    /// Whether this registry refuses endpoints with no tenant.
    pub fn tenants_required(&self) -> bool {
        self.tenants_required
    }

    /// Records an operator inject into an accumulator. Only the REST inject
    /// endpoint calls it: the path of a human operator. The WebSocket push of
    /// an accumulator uses the same send. But it is the feed of a
    /// data source, for example the demo producer, so it must NOT count here.
    pub async fn note_accumulator_operator_inject(&self, name: &str, scope: EndpointScope<'_>) {
        let now = chrono::Utc::now().timestamp_millis();
        let mut inner = self.inner.write().await;
        let Ok(key) = resolve_key(&inner.accumulators, scope, name, self.tenants_required) else {
            return;
        };
        let entry = inner.accumulator_injects.entry(key).or_insert((0, 0));
        entry.0 += 1;
        entry.1 = now;
    }

    /// `(operator inject count, epoch ms of the last inject)` of an
    /// accumulator, or `None` if no operator injected into it.
    pub async fn accumulator_inject_stat(
        &self,
        name: &str,
        scope: EndpointScope<'_>,
    ) -> Option<(u64, i64)> {
        let inner = self.inner.read().await;
        let key = resolve_key(&inner.accumulators, scope, name, self.tenants_required).ok()?;
        inner.accumulator_injects.get(&key).copied()
    }

    /// Adds the socket sender of an accumulator under `(owner.tenant, name)`.
    ///
    /// Many accumulator *instances* of the same owner can share a name. Each
    /// of them gets each message, and a restart adds the accumulator again in
    /// this way. A *different* owner that claims a `(tenant, name)` that has
    /// an owner gets [`EndpointRegistryError::EndpointOwnershipConflict`]. Without that
    /// check, two packages sent into the channels of each other.
    ///
    /// # Errors
    /// Returns `TenantRequired` when the registry requires tenants and `owner` has none.
    /// Returns `EndpointOwnershipConflict` when a different owner has this `(tenant, name)`.
    pub async fn register_accumulator(
        &self,
        owner: &EndpointOwner,
        name: String,
        sender: mpsc::Sender<Vec<u8>>,
    ) -> Result<(), EndpointRegistryError> {
        if self.tenants_required && owner.tenant_id.is_none() {
            return Err(EndpointRegistryError::TenantRequired {
                kind: "accumulator",
                name,
            });
        }
        let key = owner.key(&name);
        let mut inner = self.inner.write().await;
        match inner.accumulators.get_mut(&key) {
            Some(entry) => {
                if &entry.owner != owner {
                    return Err(EndpointRegistryError::EndpointOwnershipConflict {
                        kind: "accumulator",
                        name,
                        tenant: key.tenant_label().to_string(),
                        existing: entry.owner.describe(),
                        incoming: owner.describe(),
                    });
                }
                entry.senders.push(sender);
            }
            None => {
                inner.accumulators.insert(
                    key,
                    AccumulatorEntry {
                        owner: owner.clone(),
                        senders: vec![sender],
                    },
                );
            }
        }
        Ok(())
    }

    /// Adds the manual command sender and the shared handle of a reactor
    /// under `(owner.tenant, name)`. The owner rule is the same as for
    /// [`register_accumulator`](Self::register_accumulator). A different owner
    /// that claims a live `(tenant, name)` gets an error at load time.
    ///
    /// # Errors
    /// Returns `TenantRequired` when the registry requires tenants and `owner` has none.
    /// Returns `EndpointOwnershipConflict` when a different owner has this `(tenant, name)`.
    pub async fn register_reactor(
        &self,
        owner: &EndpointOwner,
        name: String,
        sender: mpsc::Sender<ManualCommand>,
        handle: ReactorHandle,
    ) -> Result<(), EndpointRegistryError> {
        if self.tenants_required && owner.tenant_id.is_none() {
            return Err(EndpointRegistryError::TenantRequired {
                kind: "reactor",
                name,
            });
        }
        let key = owner.key(&name);
        let mut inner = self.inner.write().await;
        if let Some(existing) = inner.reactors.get(&key)
            && &existing.owner != owner
        {
            return Err(EndpointRegistryError::EndpointOwnershipConflict {
                kind: "reactor",
                name,
                tenant: key.tenant_label().to_string(),
                existing: existing.owner.describe(),
                incoming: owner.describe(),
            });
        }
        inner.reactors.insert(
            key,
            ReactorEntry {
                owner: owner.clone(),
                sender,
                handle,
            },
        );
        Ok(())
    }

    /// Adds the discovery descriptor of an accumulator: its reactor and its
    /// tenant. The graph gives it at load. The key is `(tenant, name)`. A new
    /// load by the same owner replaces it.
    pub async fn register_accumulator_meta(
        &self,
        owner: &EndpointOwner,
        name: String,
        descriptor: AccumulatorDescriptor,
    ) {
        let mut inner = self.inner.write().await;
        inner.accumulator_meta.insert(owner.key(&name), descriptor);
    }

    /// The discovery descriptor of an accumulator that `scope` can see.
    pub async fn accumulator_descriptor(
        &self,
        name: &str,
        scope: EndpointScope<'_>,
    ) -> Option<AccumulatorDescriptor> {
        let inner = self.inner.read().await;
        let key = resolve_key(&inner.accumulator_meta, scope, name, self.tenants_required).ok()?;
        inner.accumulator_meta.get(&key).cloned()
    }

    /// Removes the accumulator that `owner` added under `name`, with all its
    /// side tables. It does nothing when the live entry has another owner. The
    /// unload of a package of tenant A must not remove the accumulator of the
    /// same name of tenant B.
    pub async fn deregister_accumulator(&self, owner: &EndpointOwner, name: &str) {
        let key = owner.key(name);
        let mut inner = self.inner.write().await;
        match inner.accumulators.get(&key) {
            Some(entry) if &entry.owner == owner => {}
            Some(entry) => {
                tracing::warn!(
                    accumulator = %name,
                    tenant = %key.tenant_label(),
                    owner = %entry.owner.describe(),
                    requester = %owner.describe(),
                    "refusing to deregister an accumulator owned by another package"
                );
                return;
            }
            None => return,
        }
        inner.accumulators.remove(&key);
        inner.accumulator_meta.remove(&key);
        inner.accumulator_health.remove(&key);
        inner.accumulator_freshness.remove(&key);
        inner.accumulator_policies.remove(&key);
        inner.accumulator_injects.remove(&key);
    }

    /// Removes the reactor that `owner` added under `name`. It does nothing
    /// when the live entry has another owner.
    pub async fn deregister_reactor(&self, owner: &EndpointOwner, name: &str) {
        let key = owner.key(name);
        let mut inner = self.inner.write().await;
        match inner.reactors.get(&key) {
            Some(entry) if &entry.owner == owner => {}
            Some(entry) => {
                tracing::warn!(
                    reactor = %name,
                    tenant = %key.tenant_label(),
                    owner = %entry.owner.describe(),
                    requester = %owner.describe(),
                    "refusing to deregister a reactor owned by another package"
                );
                return;
            }
            None => return,
        }
        inner.reactors.remove(&key);
        inner.reactor_policies.remove(&key);
    }

    /// Gives the shared handle of a reactor (for GetState, Pause and Resume),
    /// found in the tenant scope of the caller.
    pub async fn get_reactor_handle(
        &self,
        name: &str,
        scope: EndpointScope<'_>,
    ) -> Option<ReactorHandle> {
        let inner = self.inner.read().await;
        let key = resolve_key(&inner.reactors, scope, name, self.tenants_required).ok()?;
        inner.reactors.get(&key).map(|e| e.handle.clone())
    }

    /// Sets the auth policy of an accumulator endpoint.
    pub async fn set_accumulator_policy(
        &self,
        owner: &EndpointOwner,
        name: String,
        policy: AccumulatorAuthPolicy,
    ) {
        let mut inner = self.inner.write().await;
        inner.accumulator_policies.insert(owner.key(&name), policy);
    }

    /// Sets the auth policy of a reactor endpoint.
    pub async fn set_reactor_policy(
        &self,
        owner: &EndpointOwner,
        name: String,
        policy: ReactorAuthPolicy,
    ) {
        let mut inner = self.inner.write().await;
        inner.reactor_policies.insert(owner.key(&name), policy);
    }

    /// Checks if a key can use an accumulator endpoint.
    ///
    /// Gives `Ok(())` when the policy lets the key in, and an error when it
    /// does not. The default is no access: with no policy, the key cannot use
    /// the endpoint.
    ///
    /// # Errors
    /// Returns `AccumulatorUnauthorized` when the name does not resolve in the scope of the key.
    /// It returns the same error when no policy exists or the policy refuses the key.
    pub async fn check_accumulator_auth(
        &self,
        name: &str,
        ctx: &KeyContext<'_>,
    ) -> Result<(), EndpointRegistryError> {
        let inner = self.inner.read().await;
        let scope = EndpointScope::from_key_context(ctx);
        // CLOACINA-T-0921: an unresolvable name (including another tenant's) is
        // indistinguishable from "no policy" — deny by default either way, and
        // never leak that the name exists in a tenant the caller can't see.
        let Ok(key) = resolve_key(
            &inner.accumulator_policies,
            scope,
            name,
            self.tenants_required,
        ) else {
            return Err(EndpointRegistryError::AccumulatorUnauthorized(
                name.to_string(),
            ));
        };
        match inner.accumulator_policies.get(&key) {
            None => Err(EndpointRegistryError::AccumulatorUnauthorized(
                name.to_string(),
            )),
            Some(policy) => {
                if policy.is_authorized(ctx) {
                    Ok(())
                } else {
                    Err(EndpointRegistryError::AccumulatorUnauthorized(
                        name.to_string(),
                    ))
                }
            }
        }
    }

    /// Checks if a key can use a reactor endpoint.
    ///
    /// # Errors
    /// Returns `ReactorUnauthorized` when the name does not resolve in the scope of the key.
    /// It returns the same error when no policy exists or the policy refuses the key.
    pub async fn check_reactor_auth(
        &self,
        name: &str,
        ctx: &KeyContext<'_>,
    ) -> Result<(), EndpointRegistryError> {
        let inner = self.inner.read().await;
        let scope = EndpointScope::from_key_context(ctx);
        let Ok(key) = resolve_key(&inner.reactor_policies, scope, name, self.tenants_required)
        else {
            return Err(EndpointRegistryError::ReactorUnauthorized(name.to_string()));
        };
        match inner.reactor_policies.get(&key) {
            None => Err(EndpointRegistryError::ReactorUnauthorized(name.to_string())),
            Some(policy) => {
                if policy.is_authorized(ctx) {
                    Ok(())
                } else {
                    Err(EndpointRegistryError::ReactorUnauthorized(name.to_string()))
                }
            }
        }
    }

    /// Checks if a key can do one reactor operation.
    ///
    /// # Errors
    /// Returns `ReactorUnauthorized` when the name does not resolve or no policy exists.
    /// Returns `OperationNotPermitted` when the policy refuses this operation for the key.
    pub async fn check_reactor_op_auth(
        &self,
        name: &str,
        ctx: &KeyContext<'_>,
        op: &ReactorOp,
    ) -> Result<(), EndpointRegistryError> {
        let inner = self.inner.read().await;
        let scope = EndpointScope::from_key_context(ctx);
        let Ok(key) = resolve_key(&inner.reactor_policies, scope, name, self.tenants_required)
        else {
            return Err(EndpointRegistryError::ReactorUnauthorized(name.to_string()));
        };
        match inner.reactor_policies.get(&key) {
            None => Err(EndpointRegistryError::ReactorUnauthorized(name.to_string())),
            Some(policy) => {
                if policy.is_operation_permitted(ctx, op) {
                    Ok(())
                } else {
                    Err(EndpointRegistryError::OperationNotPermitted {
                        name: name.to_string(),
                        op: format!("{:?}", op),
                    })
                }
            }
        }
    }

    /// Sends bytes to each accumulator under `name`, if each has room now. It
    /// is for a caller that keeps the event in the outbox and tries it again
    /// (CLOACINA-T-1383): it must not wait for one full accumulator.
    ///
    /// Either each open channel gets the bytes, or none does. Gives how many
    /// channels took them.
    ///
    /// # Errors
    /// Returns `AccumulatorNotFound` when no accumulator with senders has this name.
    /// Returns `AmbiguousEndpoint` when the name matches in more than one tenant.
    /// Returns `AccumulatorSendFailed` when a channel is full, or no channel is open.
    pub(crate) async fn try_send_to_accumulator(
        &self,
        name: &str,
        scope: EndpointScope<'_>,
        bytes: Vec<u8>,
    ) -> Result<usize, EndpointRegistryError> {
        let (key, senders) = self.accumulator_senders(name, scope).await?;
        let mut room = Vec::with_capacity(senders.len());
        for sender in &senders {
            match sender.try_reserve() {
                Ok(permit) => room.push(permit),
                Err(mpsc::error::TrySendError::Closed(())) => {}
                Err(mpsc::error::TrySendError::Full(())) => {
                    return Err(EndpointRegistryError::AccumulatorSendFailed {
                        name: name.to_string(),
                    });
                }
            }
        }
        self.fill(name, &key, senders.len(), room, bytes).await
    }

    /// Sends serialized bytes to each accumulator under `name`, and waits for
    /// room in each channel (CLOACINA-T-1324, CLOACINA-T-1383). The events of
    /// one caller arrive in their order.
    ///
    /// Either each open channel gets the bytes, or none does. A caller that
    /// drops the future, for example at a time limit, has sent nothing. The
    /// wait has no limit of its own. It ends when the accumulator stops. A
    /// graph function must not wait for an accumulator of its own reactor: the
    /// reactor makes room only after the function returns.
    ///
    /// Gives how many channels took the bytes.
    ///
    /// # Errors
    /// Returns `AccumulatorNotFound` when no accumulator with senders has this name.
    /// Returns `AmbiguousEndpoint` when the name matches in more than one tenant.
    /// Returns `AccumulatorSendFailed` when no channel is open.
    pub async fn send_to_accumulator_waiting(
        &self,
        name: &str,
        scope: EndpointScope<'_>,
        bytes: Vec<u8>,
    ) -> Result<usize, EndpointRegistryError> {
        // The lock is not held while the send waits.
        let (key, senders) = self.accumulator_senders(name, scope).await?;
        let mut room = Vec::with_capacity(senders.len());
        for sender in &senders {
            if let Ok(permit) = sender.reserve().await {
                room.push(permit);
            }
        }
        self.fill(name, &key, senders.len(), room, bytes).await
    }

    /// The channels of the accumulator `name` in `scope`, at least one.
    async fn accumulator_senders(
        &self,
        name: &str,
        scope: EndpointScope<'_>,
    ) -> Result<(EndpointKey, Vec<mpsc::Sender<Vec<u8>>>), EndpointRegistryError> {
        let inner = self.inner.read().await;
        let key = match resolve_key(&inner.accumulators, scope, name, self.tenants_required) {
            Ok(k) => k,
            Err(ResolveMiss::NotFound) => {
                return Err(EndpointRegistryError::AccumulatorNotFound(name.to_string()));
            }
            Err(ResolveMiss::Ambiguous(tenants)) => {
                return Err(EndpointRegistryError::AmbiguousEndpoint {
                    kind: "accumulator",
                    name: name.to_string(),
                    tenants,
                });
            }
        };
        match inner.accumulators.get(&key) {
            Some(entry) if !entry.senders.is_empty() => {
                let senders = entry.senders.clone();
                Ok((key, senders))
            }
            _ => Err(EndpointRegistryError::AccumulatorNotFound(name.to_string())),
        }
    }

    /// Puts `bytes` in each place of `room`. When `room` is not all of the
    /// `channels` of the accumulator, the others are not open, and the registry
    /// removes them.
    async fn fill(
        &self,
        name: &str,
        key: &EndpointKey,
        channels: usize,
        room: Vec<mpsc::Permit<'_, Vec<u8>>>,
        bytes: Vec<u8>,
    ) -> Result<usize, EndpointRegistryError> {
        let sent = room.len();
        for permit in room {
            permit.send(bytes.clone());
        }
        if sent < channels
            && let Some(entry) = self.inner.write().await.accumulators.get_mut(key)
        {
            entry.senders.retain(|sender| !sender.is_closed());
        }
        if sent == 0 {
            return Err(EndpointRegistryError::AccumulatorSendFailed {
                name: name.to_string(),
            });
        }
        Ok(sent)
    }

    /// Sends a manual command to a reactor.
    ///
    /// # Errors
    /// Returns `ReactorNotFound` when no reactor has this name in the scope.
    /// Returns `AmbiguousEndpoint` when the name matches in more than one tenant.
    /// Returns `ReactorSendFailed` when the command channel of the reactor has no receiver.
    pub async fn send_to_reactor(
        &self,
        name: &str,
        scope: EndpointScope<'_>,
        command: ManualCommand,
    ) -> Result<(), EndpointRegistryError> {
        let inner = self.inner.read().await;
        let key = match resolve_key(&inner.reactors, scope, name, self.tenants_required) {
            Ok(k) => k,
            Err(ResolveMiss::NotFound) => {
                return Err(EndpointRegistryError::ReactorNotFound(name.to_string()));
            }
            Err(ResolveMiss::Ambiguous(tenants)) => {
                return Err(EndpointRegistryError::AmbiguousEndpoint {
                    kind: "reactor",
                    name: name.to_string(),
                    tenants,
                });
            }
        };
        let sender = &inner
            .reactors
            .get(&key)
            .ok_or_else(|| EndpointRegistryError::ReactorNotFound(name.to_string()))?
            .sender;

        sender
            .send(command)
            .await
            .map_err(|_| EndpointRegistryError::ReactorSendFailed {
                name: name.to_string(),
            })
    }

    /// Lists the names of all accumulators, in all tenants. It is for
    /// operators and diagnosis only. The list for one key's tenant is
    /// [`list_accumulators_with_health_for_key`](Self::list_accumulators_with_health_for_key).
    pub async fn list_accumulators(&self) -> Vec<String> {
        let inner = self.inner.read().await;
        inner.accumulators.keys().map(|k| k.name.clone()).collect()
    }

    /// Lists the names of all reactors, in all tenants.
    pub async fn list_reactors(&self) -> Vec<String> {
        let inner = self.inner.read().await;
        inner.reactors.keys().map(|k| k.name.clone()).collect()
    }

    /// Lists each accumulator as its full `(tenant, name)` key.
    pub async fn list_accumulator_keys(&self) -> Vec<EndpointKey> {
        let inner = self.inner.read().await;
        inner.accumulators.keys().cloned().collect()
    }

    /// Lists each reactor as its full `(tenant, name)` key.
    pub async fn list_reactor_keys(&self) -> Vec<EndpointKey> {
        let inner = self.inner.read().await;
        inner.reactors.keys().cloned().collect()
    }

    /// Adds the health watch receiver of an accumulator.
    pub async fn register_accumulator_health(
        &self,
        owner: &EndpointOwner,
        name: String,
        health_rx: watch::Receiver<AccumulatorHealth>,
    ) {
        let mut inner = self.inner.write().await;
        inner.accumulator_health.insert(owner.key(&name), health_rx);
    }

    /// Adds the freshness probe of an accumulator: the shared handle of
    /// `events_total` and the last event, from its `BoundarySender`.
    pub async fn register_accumulator_freshness(
        &self,
        owner: &EndpointOwner,
        name: String,
        handle: FreshnessHandle,
    ) {
        let mut inner = self.inner.write().await;
        inner.accumulator_freshness.insert(owner.key(&name), handle);
    }

    /// Gives the current health of an accumulator that `scope` can see.
    pub async fn get_accumulator_health(
        &self,
        name: &str,
        scope: EndpointScope<'_>,
    ) -> Option<AccumulatorHealth> {
        let inner = self.inner.read().await;
        let key = resolve_key(
            &inner.accumulator_health,
            scope,
            name,
            self.tenants_required,
        )
        .ok()?;
        inner
            .accumulator_health
            .get(&key)
            .map(|rx| rx.borrow().clone())
    }

    /// Lists all accumulators with their current health and freshness.
    pub async fn list_accumulators_with_health(
        &self,
    ) -> Vec<(String, AccumulatorHealth, Option<FreshnessHandle>)> {
        let inner = self.inner.read().await;
        inner
            .accumulators
            .keys()
            .map(|key| {
                let health = inner
                    .accumulator_health
                    .get(key)
                    .map(|rx| rx.borrow().clone())
                    .unwrap_or(AccumulatorHealth::Live); // default for accumulators without health tracking
                let fresh = inner.accumulator_freshness.get(key).cloned();
                (key.name.clone(), health, fresh)
            })
            .collect()
    }

    /// Lists the accumulators that the caller can use. The first check is the
    /// tenant: a key that is not an admin never sees an accumulator of another
    /// tenant. Then `AccumulatorAuthPolicy::is_authorized` of the accumulator
    /// checks the `KeyContext` of the caller. An accumulator with no policy
    /// accepts each authenticated key. An admin key sees all of them.
    ///
    /// This closes SEC-05, a list of health across tenants. The route handler
    /// of `/v1/health/accumulators` uses this, not the full
    /// `list_accumulators_with_health`. So tenant B cannot list the names of
    /// the accumulators of tenant A.
    pub async fn list_accumulators_with_health_for_key(
        &self,
        ctx: &KeyContext<'_>,
    ) -> Vec<(String, AccumulatorHealth, Option<FreshnessHandle>)> {
        let inner = self.inner.read().await;
        inner
            .accumulators
            .keys()
            .filter(|key| {
                // CLOACINA-T-0921: the key's own tenant is the first gate — an
                // entry owned by another tenant is invisible regardless of
                // policy. Untenanted entries stay globally visible in the
                // embedded mode (the single-tenant deployment). A registry
                // that requires tenants holds none, and shows one to an admin
                // only (CLOACINA-T-1053).
                let tenant_visible = match (&key.tenant_id, ctx.tenant_id) {
                    (None, _) => !self.tenants_required || ctx.is_admin,
                    (Some(_), _) if ctx.is_admin => true,
                    (Some(owner), Some(caller)) => owner == caller,
                    (Some(_), None) => false,
                };
                if !tenant_visible {
                    return false;
                }
                // Then apply the per-accumulator policy. Accumulators without a
                // policy entry default to `allow_all_authenticated` so the
                // pre-tenancy single-tenant deployments aren't suddenly
                // empty after this change.
                match inner.accumulator_policies.get(*key) {
                    Some(policy) => policy.is_authorized(ctx),
                    None => AccumulatorAuthPolicy::allow_all().is_authorized(ctx),
                }
            })
            .map(|key| {
                let health = inner
                    .accumulator_health
                    .get(key)
                    .map(|rx| rx.borrow().clone())
                    .unwrap_or(AccumulatorHealth::Live);
                let fresh = inner.accumulator_freshness.get(key).cloned();
                (key.name.clone(), health, fresh)
            })
            .collect()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl EndpointRegistry {
    /// Gives the number of accumulator senders under a name that `scope` can
    /// see.
    pub async fn accumulator_count(&self, name: &str, scope: EndpointScope<'_>) -> usize {
        let inner = self.inner.read().await;
        let Ok(key) = resolve_key(&inner.accumulators, scope, name, self.tenants_required) else {
            return 0;
        };
        inner
            .accumulators
            .get(&key)
            .map(|e| e.senders.len())
            .unwrap_or(0)
    }
}

impl Default for EndpointRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
