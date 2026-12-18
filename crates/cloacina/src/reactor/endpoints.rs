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
    #[error("no accumulator registered for '{0}'")]
    AccumulatorNotFound(String),

    #[error("no reactor registered for '{0}'")]
    ReactorNotFound(String),

    #[error("failed to send to accumulator '{name}': channel closed")]
    AccumulatorSendFailed { name: String },

    #[error("failed to send to reactor '{name}': channel closed")]
    ReactorSendFailed { name: String },

    #[error("not authorized for accumulator '{0}'")]
    AccumulatorUnauthorized(String),

    #[error("not authorized for reactor '{0}'")]
    ReactorUnauthorized(String),

    #[error("operation '{op}' not permitted on reactor '{name}'")]
    OperationNotPermitted { name: String, op: String },

    /// Two different owners (packages or reactors) in the SAME tenant tried
    /// to claim the same endpoint name. The load fails, so no endpoint gets
    /// the messages of another. The second package must use a different
    /// name.
    #[error(
        "{kind} '{name}' is already registered in tenant '{tenant}' by {existing}; \
         {incoming} cannot claim the same name — rename the {kind} in one of the two packages"
    )]
    EndpointOwnershipConflict {
        kind: &'static str,
        name: String,
        tenant: String,
        existing: String,
        incoming: String,
    },

    /// An admin caller, with no tenant, named an endpoint that exists in more
    /// than one tenant. The registry refuses and does not guess.
    #[error(
        "{kind} '{name}' is ambiguous across tenants {tenants:?}; scope the request to a tenant"
    )]
    AmbiguousEndpoint {
        kind: &'static str,
        name: String,
        tenants: Vec<String>,
    },

    /// CLOACINA-T-1053: a caller tried to add an endpoint with no tenant to a
    /// registry that requires tenants (the registry of a server).
    #[error("{kind} '{name}' has no tenant; this registry requires one")]
    TenantRequired { kind: &'static str, name: String },
}

/// The operations that a key can do on a reactor over WebSocket.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReactorOp {
    ForceFire,
    FireWith,
    GetState,
    Pause,
    Resume,
    GetHealth,
}

/// The identity of a caller, for authorization checks.
pub struct KeyContext<'a> {
    pub key_id: &'a uuid::Uuid,
    pub tenant_id: Option<&'a str>,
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
    pub tenant_id: Option<String>,
    pub name: String,
}

impl EndpointKey {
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
    pub tenant_id: Option<&'a str>,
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
    /// an accumulator also uses `send_to_accumulator`. But it is the feed of a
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

    /// Sends bytes to each accumulator under `name`. It does not wait: a full
    /// channel drops the bytes, with a warning.
    ///
    /// Returns how many channels took the bytes, always at least 1. A full
    /// channel does not wait: it drops its copy and logs a warning. The
    /// registry removes a closed channel.
    ///
    /// # Errors
    /// `AccumulatorNotFound` when no accumulator has the name `name`.
    /// `AccumulatorSendFailed` when no channel took the bytes, because each is
    /// full or closed. [`crate::reactor::routing::inject_event`] then forwards
    /// the event to the outbox (CLOACINA-T-1478).
    pub async fn send_to_accumulator(
        &self,
        name: &str,
        scope: EndpointScope<'_>,
        bytes: Vec<u8>,
    ) -> Result<usize, EndpointRegistryError> {
        let mut inner = self.inner.write().await;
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
        let senders = &mut inner
            .accumulators
            .get_mut(&key)
            .ok_or_else(|| EndpointRegistryError::AccumulatorNotFound(name.to_string()))?
            .senders;

        if senders.is_empty() {
            return Err(EndpointRegistryError::AccumulatorNotFound(name.to_string()));
        }

        let mut sent = 0;
        let mut closed = Vec::new();

        for (i, sender) in senders.iter().enumerate() {
            match sender.try_send(bytes.clone()) {
                Ok(()) => sent += 1,
                Err(mpsc::error::TrySendError::Closed(_)) => closed.push(i),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    // Channel full: this channel drops its copy; not counted.
                    tracing::warn!(
                        accumulator = %name,
                        "accumulator channel full, dropping message"
                    );
                }
            }
        }

        // Prune closed channels (reverse order to preserve indices)
        for i in closed.into_iter().rev() {
            senders.remove(i);
        }

        if sent == 0 {
            return Err(EndpointRegistryError::AccumulatorSendFailed {
                name: name.to_string(),
            });
        }

        Ok(sent)
    }

    /// Sends serialized bytes to an accumulator, and waits for room in its
    /// channel (CLOACINA-T-1324). [`Self::send_to_accumulator`] drops what a
    /// full channel cannot take. The worker of a graph runner must not drop
    /// it, because the agent acks an injected event when a checkpoint covers
    /// it. The events of one caller arrive in their order. Gives how many
    /// senders took the bytes.
    pub async fn send_to_accumulator_waiting(
        &self,
        name: &str,
        scope: EndpointScope<'_>,
        bytes: Vec<u8>,
    ) -> Result<usize, EndpointRegistryError> {
        // The lock is not held while the send waits.
        let senders = {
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
            inner
                .accumulators
                .get(&key)
                .map(|entry| entry.senders.clone())
                .unwrap_or_default()
        };
        if senders.is_empty() {
            return Err(EndpointRegistryError::AccumulatorNotFound(name.to_string()));
        }
        let mut sent = 0;
        for sender in &senders {
            if sender.send(bytes.clone()).await.is_ok() {
                sent += 1;
            }
        }
        if sent == 0 {
            return Err(EndpointRegistryError::AccumulatorSendFailed {
                name: name.to_string(),
            });
        }
        Ok(sent)
    }

    /// Sends a manual command to a reactor.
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
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn dummy_handle() -> ReactorHandle {
        ReactorHandle {
            cache: Arc::new(RwLock::new(
                crate::computation_graph::types::InputCache::new(),
            )),
            paused: Arc::new(AtomicBool::new(false)),
            stats: Arc::new(crate::reactor::runtime::ReactorStats::default()),
            barriers: Default::default(),
        }
    }

    /// An owner with no tenant: the embedded shape that most of these tests
    /// use.
    fn owner(reactor: &str) -> EndpointOwner {
        EndpointOwner::embedded(reactor)
    }

    /// An owner in one tenant and package.
    fn tenant_owner(tenant: &str, package: &str, reactor: &str) -> EndpointOwner {
        EndpointOwner::new(Some(tenant.to_string()), Some(package.to_string()), reactor)
    }

    const GLOBAL: EndpointScope<'static> = EndpointScope {
        tenant_id: None,
        is_admin: false,
    };

    #[tokio::test]
    async fn test_accumulator_descriptor_roundtrip_and_deregister() {
        // COLLIERY-I-0127 follow-up: the self-registered discoverability descriptor
        // is readable and cleared on deregister.
        let registry = EndpointRegistry::new();
        let acme = tenant_owner("acme", "mm-pkg", "market_maker");
        let acme_scope = EndpointScope::tenant("acme");
        assert!(
            registry
                .accumulator_descriptor("alpha", acme_scope)
                .await
                .is_none()
        );

        // The accumulator itself must exist for deregistration to own-match.
        let (tx, _rx) = mpsc::channel(10);
        registry
            .register_accumulator(&acme, "alpha".to_string(), tx)
            .await
            .unwrap();
        registry
            .register_accumulator_meta(
                &acme,
                "alpha".to_string(),
                AccumulatorDescriptor {
                    reactor: "market_maker".to_string(),
                    tenant_id: Some("acme".to_string()),
                },
            )
            .await;

        let d = registry
            .accumulator_descriptor("alpha", acme_scope)
            .await
            .expect("descriptor present");
        assert_eq!(d.reactor, "market_maker");
        assert_eq!(d.tenant_id.as_deref(), Some("acme"));

        registry.deregister_accumulator(&acme, "alpha").await;
        assert!(
            registry
                .accumulator_descriptor("alpha", acme_scope)
                .await
                .is_none(),
            "deregister should clear the descriptor"
        );
    }

    /// CLOACINA-T-1324: the waiting send does not drop what a full channel
    /// cannot take, as `send_to_accumulator` does. It waits for room.
    #[tokio::test]
    async fn the_waiting_send_keeps_what_a_full_channel_cannot_take() {
        let registry = Arc::new(EndpointRegistry::new());
        let (tx, mut rx) = mpsc::channel(1);
        let o = owner("g");
        registry
            .register_accumulator(&o, "alpha".to_string(), tx)
            .await
            .unwrap();

        // The channel holds one: the second plain send is dropped.
        registry
            .send_to_accumulator("alpha", GLOBAL, vec![0])
            .await
            .unwrap();
        assert!(matches!(
            registry.send_to_accumulator("alpha", GLOBAL, vec![9]).await,
            Err(EndpointRegistryError::AccumulatorSendFailed { .. })
        ));

        // The waiting sends arrive, each one, in their order.
        let sender = {
            let registry = registry.clone();
            tokio::spawn(async move {
                for n in 1..=3u8 {
                    registry
                        .send_to_accumulator_waiting("alpha", GLOBAL, vec![n])
                        .await
                        .unwrap();
                }
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let mut received = Vec::new();
        for _ in 0..4 {
            received.push(rx.recv().await.unwrap());
        }
        sender.await.unwrap();
        assert_eq!(received, vec![vec![0], vec![1], vec![2], vec![3]]);

        // A closed channel is an error, not a wait.
        drop(rx);
        assert!(matches!(
            registry
                .send_to_accumulator_waiting("alpha", GLOBAL, vec![4])
                .await,
            Err(EndpointRegistryError::AccumulatorSendFailed { .. })
        ));
    }

    #[tokio::test]
    async fn test_register_send_deregister_accumulator() {
        let registry = EndpointRegistry::new();
        let (tx, mut rx) = mpsc::channel(10);
        let o = owner("g");

        registry
            .register_accumulator(&o, "alpha".to_string(), tx)
            .await
            .unwrap();

        let data = vec![1, 2, 3];
        let sent = registry
            .send_to_accumulator("alpha", GLOBAL, data.clone())
            .await
            .unwrap();
        assert_eq!(sent, 1);

        let received = rx.recv().await.unwrap();
        assert_eq!(received, data);

        registry.deregister_accumulator(&o, "alpha").await;

        let err = registry
            .send_to_accumulator("alpha", GLOBAL, vec![4, 5])
            .await
            .unwrap_err();
        assert!(matches!(err, EndpointRegistryError::AccumulatorNotFound(_)));
    }

    #[tokio::test]
    async fn test_broadcast_to_multiple_accumulators() {
        let registry = EndpointRegistry::new();
        let (tx1, mut rx1) = mpsc::channel(10);
        let (tx2, mut rx2) = mpsc::channel(10);
        let o = owner("g");

        registry
            .register_accumulator(&o, "alpha".to_string(), tx1)
            .await
            .unwrap();
        registry
            .register_accumulator(&o, "alpha".to_string(), tx2)
            .await
            .unwrap();

        assert_eq!(registry.accumulator_count("alpha", GLOBAL).await, 2);

        let data = vec![10, 20, 30];
        let sent = registry
            .send_to_accumulator("alpha", GLOBAL, data.clone())
            .await
            .unwrap();
        assert_eq!(sent, 2);

        assert_eq!(rx1.recv().await.unwrap(), data);
        assert_eq!(rx2.recv().await.unwrap(), data);
    }

    #[tokio::test]
    async fn test_send_to_unregistered_accumulator() {
        let registry = EndpointRegistry::new();
        let err = registry
            .send_to_accumulator("nonexistent", GLOBAL, vec![1])
            .await
            .unwrap_err();
        assert!(matches!(err, EndpointRegistryError::AccumulatorNotFound(_)));
    }

    #[tokio::test]
    async fn test_register_send_deregister_reactor() {
        let registry = EndpointRegistry::new();
        let (tx, mut rx) = mpsc::channel(10);
        let o = owner("market_maker");

        registry
            .register_reactor(&o, "market_maker".to_string(), tx, dummy_handle())
            .await
            .unwrap();

        registry
            .send_to_reactor("market_maker", GLOBAL, ManualCommand::ForceFire)
            .await
            .unwrap();

        let cmd = rx.recv().await.unwrap();
        assert!(matches!(cmd, ManualCommand::ForceFire));

        registry.deregister_reactor(&o, "market_maker").await;

        let err = registry
            .send_to_reactor("market_maker", GLOBAL, ManualCommand::ForceFire)
            .await
            .unwrap_err();
        assert!(matches!(err, EndpointRegistryError::ReactorNotFound(_)));
    }

    #[tokio::test]
    async fn test_send_to_unregistered_reactor() {
        let registry = EndpointRegistry::new();
        let err = registry
            .send_to_reactor("nonexistent", GLOBAL, ManualCommand::ForceFire)
            .await
            .unwrap_err();
        assert!(matches!(err, EndpointRegistryError::ReactorNotFound(_)));
    }

    #[tokio::test]
    async fn test_closed_accumulator_channel_pruned() {
        let registry = EndpointRegistry::new();
        let (tx1, rx1) = mpsc::channel(10);
        let (tx2, mut rx2) = mpsc::channel(10);
        let o = owner("g");

        registry
            .register_accumulator(&o, "alpha".to_string(), tx1)
            .await
            .unwrap();
        registry
            .register_accumulator(&o, "alpha".to_string(), tx2)
            .await
            .unwrap();

        // Drop rx1 — its channel is now closed
        drop(rx1);

        let data = vec![42];
        let sent = registry
            .send_to_accumulator("alpha", GLOBAL, data.clone())
            .await
            .unwrap();
        assert_eq!(sent, 1); // only tx2 succeeded

        assert_eq!(rx2.recv().await.unwrap(), data);

        // Closed channel should have been pruned
        assert_eq!(registry.accumulator_count("alpha", GLOBAL).await, 1);
    }

    #[tokio::test]
    async fn test_list_accumulators_and_reactors() {
        let registry = EndpointRegistry::new();
        let (tx1, _rx1) = mpsc::channel(10);
        let (tx2, _rx2) = mpsc::channel::<ManualCommand>(10);

        registry
            .register_accumulator(&owner("g"), "alpha".to_string(), tx1)
            .await
            .unwrap();
        registry
            .register_reactor(
                &owner("market_maker"),
                "market_maker".to_string(),
                tx2,
                dummy_handle(),
            )
            .await
            .unwrap();

        let accumulators = registry.list_accumulators().await;
        assert_eq!(accumulators, vec!["alpha"]);

        let reactors = registry.list_reactors().await;
        assert_eq!(reactors, vec!["market_maker"]);
    }

    #[tokio::test]
    async fn test_accumulator_auth_deny_by_default() {
        let registry = EndpointRegistry::new();
        let key_id = uuid::Uuid::new_v4();
        let ctx = KeyContext {
            key_id: &key_id,
            tenant_id: None,
            is_admin: false,
        };
        // No policy set → deny
        let err = registry
            .check_accumulator_auth("alpha", &ctx)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            EndpointRegistryError::AccumulatorUnauthorized(_)
        ));
    }

    #[tokio::test]
    async fn test_accumulator_auth_authorized_key() {
        let registry = EndpointRegistry::new();
        let key_id = uuid::Uuid::new_v4();

        registry
            .set_accumulator_policy(
                &owner("g"),
                "alpha".to_string(),
                AccumulatorAuthPolicy {
                    allow_all_authenticated: false,
                    allowed_tenants: Vec::new(),
                    allowed_producers: vec![key_id],
                },
            )
            .await;

        // Authorized key succeeds
        let ctx = KeyContext {
            key_id: &key_id,
            tenant_id: None,
            is_admin: false,
        };
        registry
            .check_accumulator_auth("alpha", &ctx)
            .await
            .unwrap();

        // Different key is denied
        let other_key = uuid::Uuid::new_v4();
        let other_ctx = KeyContext {
            key_id: &other_key,
            tenant_id: None,
            is_admin: false,
        };
        let err = registry
            .check_accumulator_auth("alpha", &other_ctx)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            EndpointRegistryError::AccumulatorUnauthorized(_)
        ));
    }

    #[tokio::test]
    async fn test_accumulator_auth_tenant_scoped() {
        let registry = EndpointRegistry::new();
        let key_id = uuid::Uuid::new_v4();

        registry
            .set_accumulator_policy(
                &owner("g"),
                "alpha".to_string(),
                AccumulatorAuthPolicy::for_tenant("acme"),
            )
            .await;

        // Acme key → allowed
        let acme_ctx = KeyContext {
            key_id: &key_id,
            tenant_id: Some("acme"),
            is_admin: false,
        };
        registry
            .check_accumulator_auth("alpha", &acme_ctx)
            .await
            .unwrap();

        // Other tenant → denied
        let other_ctx = KeyContext {
            key_id: &key_id,
            tenant_id: Some("other"),
            is_admin: false,
        };
        assert!(
            registry
                .check_accumulator_auth("alpha", &other_ctx)
                .await
                .is_err()
        );

        // Admin → always allowed
        let admin_ctx = KeyContext {
            key_id: &key_id,
            tenant_id: Some("other"),
            is_admin: true,
        };
        registry
            .check_accumulator_auth("alpha", &admin_ctx)
            .await
            .unwrap();

        // Global key (no tenant) → denied for tenant-scoped endpoint
        let global_ctx = KeyContext {
            key_id: &key_id,
            tenant_id: None,
            is_admin: false,
        };
        assert!(
            registry
                .check_accumulator_auth("alpha", &global_ctx)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn test_reactor_auth_with_operation_permissions() {
        let registry = EndpointRegistry::new();
        let key_id = uuid::Uuid::new_v4();

        let mut op_perms = HashMap::new();
        op_perms.insert(key_id, vec![ReactorOp::ForceFire, ReactorOp::GetState]);

        registry
            .set_reactor_policy(
                &owner("mm"),
                "mm".to_string(),
                ReactorAuthPolicy {
                    allow_all_authenticated: false,
                    allowed_tenants: Vec::new(),
                    allowed_operators: vec![key_id],
                    operation_permissions: op_perms,
                },
            )
            .await;

        let ctx = KeyContext {
            key_id: &key_id,
            tenant_id: None,
            is_admin: false,
        };

        // Authorized ops succeed
        registry
            .check_reactor_op_auth("mm", &ctx, &ReactorOp::ForceFire)
            .await
            .unwrap();
        registry
            .check_reactor_op_auth("mm", &ctx, &ReactorOp::GetState)
            .await
            .unwrap();

        // Unauthorized op denied
        let err = registry
            .check_reactor_op_auth("mm", &ctx, &ReactorOp::Pause)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            EndpointRegistryError::OperationNotPermitted { .. }
        ));
    }

    // -----------------------------------------------------------------
    // CLOACINA-T-0921: tenant is THE isolation boundary
    // -----------------------------------------------------------------

    /// Two tenants each add an accumulator named `ticks`. An inject into the
    /// one of tenant A must NOT reach tenant B. The unload of A must leave B
    /// alive.
    #[tokio::test]
    async fn test_cloaci_t_0921_same_name_accumulators_isolated_across_tenants() {
        let registry = EndpointRegistry::new();
        let acme = tenant_owner("acme", "acme-feed", "market_maker");
        let globex = tenant_owner("globex", "globex-feed", "risk_engine");

        let (tx_a, mut rx_a) = mpsc::channel(10);
        let (tx_b, mut rx_b) = mpsc::channel(10);
        registry
            .register_accumulator(&acme, "ticks".to_string(), tx_a)
            .await
            .expect("tenant A registers");
        registry
            .register_accumulator(&globex, "ticks".to_string(), tx_b)
            .await
            .expect("tenant B registers the same name in its own tenant");

        // Inject as tenant A.
        let payload = vec![7, 7, 7];
        let sent = registry
            .send_to_accumulator("ticks", EndpointScope::tenant("acme"), payload.clone())
            .await
            .expect("A's inject lands");
        assert_eq!(sent, 1, "exactly one recipient — A's own accumulator");
        assert_eq!(rx_a.try_recv().unwrap(), payload);
        assert!(
            rx_b.try_recv().is_err(),
            "tenant B must receive nothing from tenant A's inject"
        );

        // Unloading A leaves B intact and reachable.
        registry.deregister_accumulator(&acme, "ticks").await;
        assert!(
            registry
                .send_to_accumulator("ticks", EndpointScope::tenant("acme"), vec![1])
                .await
                .is_err(),
            "A's accumulator is gone"
        );
        let sent_b = registry
            .send_to_accumulator("ticks", EndpointScope::tenant("globex"), vec![9])
            .await
            .expect("B survives A's unload");
        assert_eq!(sent_b, 1);
        assert_eq!(rx_b.try_recv().unwrap(), vec![9]);
    }

    /// A tenant cannot reach the endpoint of another tenant by its name. A
    /// caller with no tenant that is not an admin cannot either.
    #[tokio::test]
    async fn test_cloaci_t_0921_cross_tenant_lookup_is_not_found() {
        let registry = EndpointRegistry::new();
        let acme = tenant_owner("acme", "acme-feed", "market_maker");
        let (tx, _rx) = mpsc::channel(10);
        registry
            .register_accumulator(&acme, "ticks".to_string(), tx)
            .await
            .unwrap();

        for scope in [EndpointScope::tenant("globex"), EndpointScope::untenanted()] {
            let err = registry
                .send_to_accumulator("ticks", scope, vec![1])
                .await
                .unwrap_err();
            assert!(
                matches!(err, EndpointRegistryError::AccumulatorNotFound(_)),
                "cross-tenant/global lookup must not resolve, got {err:?}"
            );
        }

        // An admin reaches it, because the name is unambiguous.
        registry
            .send_to_accumulator("ticks", EndpointScope::admin(), vec![1])
            .await
            .expect("admin resolves the unique cross-tenant match");
    }

    /// An admin that names an endpoint in two tenants gets a refusal, not a
    /// random choice.
    #[tokio::test]
    async fn test_cloaci_t_0921_admin_ambiguous_name_refused() {
        let registry = EndpointRegistry::new();
        let (tx_a, _ra) = mpsc::channel(10);
        let (tx_b, _rb) = mpsc::channel(10);
        registry
            .register_accumulator(&tenant_owner("acme", "p", "r"), "ticks".to_string(), tx_a)
            .await
            .unwrap();
        registry
            .register_accumulator(&tenant_owner("globex", "p", "r"), "ticks".to_string(), tx_b)
            .await
            .unwrap();

        let err = registry
            .send_to_accumulator("ticks", EndpointScope::admin(), vec![1])
            .await
            .unwrap_err();
        match err {
            EndpointRegistryError::AmbiguousEndpoint {
                name, mut tenants, ..
            } => {
                assert_eq!(name, "ticks");
                tenants.sort();
                assert_eq!(tenants, vec!["acme".to_string(), "globex".to_string()]);
            }
            other => panic!("expected AmbiguousEndpoint, got {other:?}"),
        }
    }

    /// When two packages in the SAME tenant claim one accumulator name, the
    /// load fails with an error. No accumulator gets the messages of the
    /// other.
    #[tokio::test]
    async fn test_cloaci_t_0921_same_tenant_second_claim_rejects_loudly() {
        let registry = EndpointRegistry::new();
        let first = tenant_owner("acme", "pkg-one", "reactor_one");
        let second = tenant_owner("acme", "pkg-two", "reactor_two");

        let (tx1, mut rx1) = mpsc::channel(10);
        let (tx2, mut rx2) = mpsc::channel(10);
        registry
            .register_accumulator(&first, "ticks".to_string(), tx1)
            .await
            .expect("first claim wins");

        let err = registry
            .register_accumulator(&second, "ticks".to_string(), tx2)
            .await
            .expect_err("second package must be rejected");
        let msg = err.to_string();
        assert!(matches!(
            err,
            EndpointRegistryError::EndpointOwnershipConflict { .. }
        ));
        assert!(
            msg.contains("pkg-one") && msg.contains("pkg-two") && msg.contains("acme"),
            "error must name both packages and the tenant: {msg}"
        );

        // The incumbent is untouched: it still receives, the rejected one never does.
        registry
            .send_to_accumulator("ticks", EndpointScope::tenant("acme"), vec![5])
            .await
            .unwrap();
        assert_eq!(rx1.try_recv().unwrap(), vec![5]);
        assert!(rx2.try_recv().is_err());
    }

    /// The same rule for reactors.
    #[tokio::test]
    async fn test_cloaci_t_0921_reactor_same_tenant_second_claim_rejects() {
        let registry = EndpointRegistry::new();
        let first = tenant_owner("acme", "pkg-one", "rx");
        let second = tenant_owner("acme", "pkg-two", "rx");
        let (tx1, _r1) = mpsc::channel(10);
        let (tx2, _r2) = mpsc::channel(10);

        registry
            .register_reactor(&first, "rx".to_string(), tx1, dummy_handle())
            .await
            .unwrap();
        let err = registry
            .register_reactor(&second, "rx".to_string(), tx2, dummy_handle())
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            EndpointRegistryError::EndpointOwnershipConflict { .. }
        ));
    }

    /// A deregistration acts for its owner only. The unload of another
    /// package does nothing.
    #[tokio::test]
    async fn test_cloaci_t_0921_deregister_is_owner_scoped() {
        let registry = EndpointRegistry::new();
        let mine = tenant_owner("acme", "pkg-one", "rx-one");
        let theirs = tenant_owner("acme", "pkg-two", "rx-two");
        let (tx, _rx) = mpsc::channel(10);
        registry
            .register_accumulator(&mine, "ticks".to_string(), tx)
            .await
            .unwrap();

        // A different package in the same tenant cannot tear it down.
        registry.deregister_accumulator(&theirs, "ticks").await;
        assert_eq!(
            registry
                .accumulator_count("ticks", EndpointScope::tenant("acme"))
                .await,
            1,
            "another package's deregister must be a no-op"
        );

        registry.deregister_accumulator(&mine, "ticks").await;
        assert_eq!(
            registry
                .accumulator_count("ticks", EndpointScope::tenant("acme"))
                .await,
            0
        );
    }

    /// The health list filters on the tenant of the key, not only on the
    /// policy.
    #[tokio::test]
    async fn test_cloaci_t_0921_health_listing_filters_by_key_tenant() {
        let registry = EndpointRegistry::new();
        let (tx_a, _ra) = mpsc::channel(10);
        let (tx_b, _rb) = mpsc::channel(10);
        registry
            .register_accumulator(&tenant_owner("acme", "p", "r"), "a_acc".to_string(), tx_a)
            .await
            .unwrap();
        registry
            .register_accumulator(&tenant_owner("globex", "p", "r"), "b_acc".to_string(), tx_b)
            .await
            .unwrap();
        // Deliberately leave both policies unset — the pre-T-0921 code would
        // then fall back to allow_all and expose BOTH names to either tenant.

        let key_id = uuid::Uuid::new_v4();
        let acme_ctx = KeyContext {
            key_id: &key_id,
            tenant_id: Some("acme"),
            is_admin: false,
        };
        let visible: Vec<String> = registry
            .list_accumulators_with_health_for_key(&acme_ctx)
            .await
            .into_iter()
            .map(|(n, _, _)| n)
            .collect();
        assert_eq!(visible, vec!["a_acc".to_string()]);
    }

    // CLOACINA-T-1053: "no tenant" grants nothing by itself

    fn ctx<'a>(key_id: &'a uuid::Uuid, tenant: Option<&'a str>, is_admin: bool) -> KeyContext<'a> {
        KeyContext {
            key_id,
            tenant_id: tenant,
            is_admin,
        }
    }

    /// A registry that requires tenants. It holds the accumulator `ticks` and
    /// the reactor `rx` of `public` and of `acme`, each with its tenant
    /// policy.
    async fn server_registry() -> (EndpointRegistry, Vec<mpsc::Receiver<Vec<u8>>>) {
        let registry = EndpointRegistry::requiring_tenants();
        let mut receivers = Vec::new();
        for tenant in ["public", "acme"] {
            let owner = tenant_owner(tenant, "pkg", "rx");
            let (tx, rx) = mpsc::channel(10);
            receivers.push(rx);
            registry
                .register_accumulator(&owner, "ticks".to_string(), tx)
                .await
                .unwrap();
            let (cmd_tx, _cmd_rx) = mpsc::channel(10);
            registry
                .register_reactor(&owner, "rx".to_string(), cmd_tx, dummy_handle())
                .await
                .unwrap();
            registry
                .set_accumulator_policy(
                    &owner,
                    "ticks".to_string(),
                    AccumulatorAuthPolicy::for_tenant(tenant),
                )
                .await;
            registry
                .set_reactor_policy(
                    &owner,
                    "rx".to_string(),
                    ReactorAuthPolicy::for_tenant(tenant),
                )
                .await;
        }
        (registry, receivers)
    }

    #[test]
    fn test_t1053_may_act_for_needs_admin_or_the_same_tenant() {
        let id = uuid::Uuid::new_v4();
        // An admin acts for every owner, with or without a tenant of its own.
        assert!(ctx(&id, None, true).may_act_for(Some("acme")));
        assert!(ctx(&id, None, true).may_act_for(None));
        // A tenant key acts for its own tenant only.
        assert!(ctx(&id, Some("acme"), false).may_act_for(Some("acme")));
        assert!(!ctx(&id, Some("acme"), false).may_act_for(Some("globex")));
        assert!(!ctx(&id, Some("acme"), false).may_act_for(None));
        // A key with no tenant that is not an admin acts for nobody, not even
        // for an owner with no tenant.
        assert!(!ctx(&id, None, false).may_act_for(Some("acme")));
        assert!(!ctx(&id, None, false).may_act_for(Some("public")));
        assert!(!ctx(&id, None, false).may_act_for(None));
    }

    #[tokio::test]
    async fn test_t1053_server_registry_refuses_an_endpoint_with_no_tenant() {
        let registry = EndpointRegistry::requiring_tenants();
        assert!(registry.tenants_required());
        let (tx, _rx) = mpsc::channel(10);
        let err = registry
            .register_accumulator(&owner("rx"), "ticks".to_string(), tx)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            EndpointRegistryError::TenantRequired {
                kind: "accumulator",
                ..
            }
        ));
        let (cmd_tx, _cmd_rx) = mpsc::channel(10);
        let err = registry
            .register_reactor(&owner("rx"), "rx".to_string(), cmd_tx, dummy_handle())
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            EndpointRegistryError::TenantRequired {
                kind: "reactor",
                ..
            }
        ));
        assert!(registry.list_accumulator_keys().await.is_empty());
        assert!(registry.list_reactor_keys().await.is_empty());
    }

    /// The key an OIDC `_` rule makes: no tenant, not an admin.
    #[tokio::test]
    async fn test_t1053_no_tenant_non_admin_key_reaches_nothing_on_a_server() {
        let (registry, mut receivers) = server_registry().await;
        let id = uuid::Uuid::new_v4();
        let nobody = ctx(&id, None, false);

        assert!(
            registry
                .check_accumulator_auth("ticks", &nobody)
                .await
                .is_err()
        );
        assert!(registry.check_reactor_auth("rx", &nobody).await.is_err());
        for op in [
            ReactorOp::ForceFire,
            ReactorOp::FireWith,
            ReactorOp::Pause,
            ReactorOp::Resume,
            ReactorOp::GetState,
        ] {
            assert!(
                registry
                    .check_reactor_op_auth("rx", &nobody, &op)
                    .await
                    .is_err(),
                "{op:?} must be denied"
            );
        }
        assert!(
            registry
                .list_accumulators_with_health_for_key(&nobody)
                .await
                .is_empty()
        );

        let scope = EndpointScope::from_key_context(&nobody);
        assert!(matches!(
            registry.send_to_accumulator("ticks", scope, vec![1]).await,
            Err(EndpointRegistryError::AccumulatorNotFound(_))
        ));
        assert!(matches!(
            registry
                .send_to_reactor("rx", scope, ManualCommand::ForceFire)
                .await,
            Err(EndpointRegistryError::ReactorNotFound(_))
        ));
        assert!(registry.get_reactor_handle("rx", scope).await.is_none());
        for rx in receivers.iter_mut() {
            assert!(rx.try_recv().is_err(), "no tenant may receive the event");
        }
    }

    /// `public` is a tenant like any other. The key of another tenant cannot
    /// see, inject into, fire or pause its graphs.
    #[tokio::test]
    async fn test_t1053_public_endpoints_are_closed_to_other_tenants() {
        let registry = EndpointRegistry::requiring_tenants();
        let public = tenant_owner("public", "pkg", "pub_rx");
        let (tx, mut rx) = mpsc::channel(10);
        registry
            .register_accumulator(&public, "pub_ticks".to_string(), tx)
            .await
            .unwrap();
        let (cmd_tx, mut cmd_rx) = mpsc::channel(10);
        registry
            .register_reactor(&public, "pub_rx".to_string(), cmd_tx, dummy_handle())
            .await
            .unwrap();
        registry
            .set_accumulator_policy(
                &public,
                "pub_ticks".to_string(),
                AccumulatorAuthPolicy::for_tenant("public"),
            )
            .await;
        registry
            .set_reactor_policy(
                &public,
                "pub_rx".to_string(),
                ReactorAuthPolicy::for_tenant("public"),
            )
            .await;

        let id = uuid::Uuid::new_v4();
        let acme = ctx(&id, Some("acme"), false);
        let acme_scope = EndpointScope::from_key_context(&acme);
        assert!(
            registry
                .check_accumulator_auth("pub_ticks", &acme)
                .await
                .is_err()
        );
        assert!(registry.check_reactor_auth("pub_rx", &acme).await.is_err());
        assert!(
            registry
                .check_reactor_op_auth("pub_rx", &acme, &ReactorOp::Pause)
                .await
                .is_err()
        );
        assert!(
            registry
                .check_reactor_op_auth("pub_rx", &acme, &ReactorOp::ForceFire)
                .await
                .is_err()
        );
        assert!(
            registry
                .list_accumulators_with_health_for_key(&acme)
                .await
                .is_empty()
        );
        assert!(
            registry
                .send_to_accumulator("pub_ticks", acme_scope, vec![1])
                .await
                .is_err()
        );
        assert!(
            registry
                .send_to_reactor("pub_rx", acme_scope, ManualCommand::ForceFire)
                .await
                .is_err()
        );
        assert!(
            registry
                .get_reactor_handle("pub_rx", acme_scope)
                .await
                .is_none()
        );
        assert!(rx.try_recv().is_err());
        assert!(cmd_rx.try_recv().is_err());

        // A `public` key and an admin reach them.
        let public_key = ctx(&id, Some("public"), false);
        assert!(
            registry
                .check_accumulator_auth("pub_ticks", &public_key)
                .await
                .is_ok()
        );
        assert!(
            registry
                .check_reactor_op_auth("pub_rx", &public_key, &ReactorOp::ForceFire)
                .await
                .is_ok()
        );
        let listed: Vec<String> = registry
            .list_accumulators_with_health_for_key(&public_key)
            .await
            .into_iter()
            .map(|(n, _, _)| n)
            .collect();
        assert_eq!(listed, vec!["pub_ticks".to_string()]);
        let admin = ctx(&id, None, true);
        assert!(
            registry
                .check_accumulator_auth("pub_ticks", &admin)
                .await
                .is_ok()
        );
        assert!(registry.check_reactor_auth("pub_rx", &admin).await.is_ok());
    }

    /// Embedded use (no server, no tenants) keeps the open behaviour. Any key
    /// can reach an endpoint with no tenant and the allow-all policy.
    #[tokio::test]
    async fn test_t1053_embedded_registry_keeps_allow_all_for_untenanted() {
        let registry = EndpointRegistry::new();
        assert!(!registry.tenants_required());
        let embedded = owner("rx");
        let (tx, mut rx) = mpsc::channel(10);
        registry
            .register_accumulator(&embedded, "ticks".to_string(), tx)
            .await
            .unwrap();
        registry
            .set_accumulator_policy(
                &embedded,
                "ticks".to_string(),
                AccumulatorAuthPolicy::allow_all(),
            )
            .await;

        let id = uuid::Uuid::new_v4();
        for key in [ctx(&id, None, false), ctx(&id, Some("acme"), false)] {
            assert!(registry.check_accumulator_auth("ticks", &key).await.is_ok());
            assert_eq!(
                registry
                    .list_accumulators_with_health_for_key(&key)
                    .await
                    .len(),
                1
            );
        }
        registry
            .send_to_accumulator("ticks", EndpointScope::tenant("acme"), vec![7])
            .await
            .unwrap();
        assert_eq!(rx.try_recv().unwrap(), vec![7]);
    }
}
