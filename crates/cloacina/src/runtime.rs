/*
 *  Copyright 2026 Colliery Software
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

//! Scoped runtime that unifies all cloacina registries.
//!
//! [`Runtime`] owns the registries for tasks, workflows, triggers, computation
//! graphs, trigger-less graphs, reactors and stream backends. Code can register
//! and unregister every entry at runtime. The reconciler uses this to hot-swap
//! packages.
//!
//! CLOACINA-T-0509 deleted the process-global static registries that came before
//! `Runtime`. [`Runtime::new`] seeds itself from the `inventory` entries that
//! the macros emit. The reconciler and the Python bindings push into it
//! directly through [`Runtime::register_task`], [`Runtime::register_workflow`], etc.
//!
//! ```rust,ignore
//! use cloacina::Runtime;
//!
//! let runtime = Runtime::new(); // seeded from inventory
//! runtime.register_task(namespace, || Arc::new(my_task()));
//! runtime.unregister_workflow("obsolete_workflow");
//! ```
//!
//! # Tenant scoping (CLOACINA-T-0924)
//!
//! Every tenant's runner in `cloacina-server` shares one `Runtime` allocation
//! (`TenantRunnerCache::shared_runtime`). So the name-keyed registries below
//! carry the tenant **in the key**: they are [`TenantKey`]`(tenant, name)`
//! maps. This matches the `EndpointKey` convention that CLOACINA-T-0921 set for
//! the `EndpointRegistry`. (`tasks` stays keyed by [`TaskNamespace`]. The
//! `task_executions` rows store `tenant::package::workflow::task`, so its
//! readers truly have all four parts. Every reader of the other five
//! registries addresses them by *bare name*.)
//!
//! Call sites such as `get_workflow(&str)` do not take the tenant. Instead the
//! **handle** carries it: `Runtime` is a cheap `Arc` share plus a scope.
//! These methods give views with different scopes over the *same*
//! registries: [`Runtime::scoped_to_tenant`] / [`Runtime::untenanted_view`] /
//! [`Runtime::admin_view`]. `DefaultRunner` binds its handle to `config.tenant_id()` at
//! construction. So the scheduler, executor, reconciler and cron scheduler
//! that it builds all inherit it.
//!
//! The resolution order is that of CLOACINA-T-0921, verbatim. First the
//! caller's own tenant. Then the untenanted entry (embedded /
//! pre-multi-tenancy, and what [`Runtime::seed_from_inventory`] always
//! writes). Then, for admin views only, a *unique* cross-tenant match. When
//! two tenants own a name, the runtime never guesses. So an untenanted
//! deployment behaves exactly as before this change: no entry has a tenant,
//! and every lookup ends at the untenanted entry.
//!
//! # Lock order
//!
//! A registry of this file is the last lock a thread takes. No constructor
//! runs while a thread holds one (CLOACINA-T-1403). A constructor can take a
//! lock of its own: one that Python registered takes the interpreter lock.
//! And a thread that holds the interpreter lock registers and looks up here.
//! So each registry keeps its constructors in an `Arc`: a lookup copies the
//! `Arc`, releases the registry, then calls the constructor. For the same
//! reason, the runtime drops a constructor that a registration or a removal
//! replaces only after it releases the registry.
//!
//! The stream backend registry is not part of this rule: Python registers no
//! stream backend, and a factory only builds a future.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use parking_lot::RwLock;

use crate::accumulator::stream_backend::{StreamBackendFactory, StreamBackendFuture, StreamConfig};
use crate::computation_graph::triggerless::TriggerlessGraphRegistration;
use crate::task::{Task, TaskNamespace};
use crate::tenant_scope::{TenantKey, TenantOwner, TenantScope, resolve_tenant_key, visible_keys};
use crate::trigger::Trigger;
use crate::workflow::{Workflow, WorkflowConstructor};
use cloacina_computation_graph::{
    ComputationGraphConstructor, ComputationGraphRegistration, ReactorConstructor,
    ReactorRegistration,
};

/// Type alias for trigger-less graph constructor functions.
pub(crate) type TriggerlessGraphConstructor =
    Box<dyn Fn() -> TriggerlessGraphRegistration + Send + Sync>;

/// Type alias for task constructor functions. It is in an `Arc`, so a lookup
/// can release the registry before it calls the constructor: see "Lock order"
/// in the module docs.
pub(crate) type TaskConstructorFn = Arc<dyn Fn() -> Arc<dyn Task> + Send + Sync>;

/// Type alias for trigger constructor functions.
pub(crate) type TriggerConstructorFn = Box<dyn Fn() -> Arc<dyn Trigger> + Send + Sync>;

/// A registration that the runtime refused, because a different package
/// already claims the name inside the same tenant (CLOACINA-T-0924).
///
/// This mirrors `EndpointRegistryError::EndpointOwnershipConflict` from
/// CLOACINA-T-0921. A silent replacement of the incumbent would cross-wire the
/// entities of two packages, so the second package must rename.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RuntimeRegistrationError {
    /// A different owner has the name in the same tenant.
    #[error(
        "{kind} '{name}' is already registered in tenant '{tenant}' by {existing}; \
         {incoming} cannot claim the same name — rename the {kind} in one of the two packages"
    )]
    OwnershipConflict {
        /// The kind of registry, for example a workflow or a trigger.
        kind: &'static str,
        /// The name that both owners claim.
        name: String,
        /// The tenant of the name, as a label.
        tenant: String,
        /// The owner that has the name now, as a label.
        existing: String,
        /// The owner that tried to claim the name, as a label.
        incoming: String,
    },
}

/// One entry in a [`ScopedRegistry`]: the constructor plus who claimed it.
struct ScopedEntry<V> {
    owner: TenantOwner,
    /// In an `Arc`, so a lookup can release the registry before it calls the
    /// constructor: see "Lock order" in the module docs.
    value: Arc<V>,
}

/// A `(tenant, name)`-keyed registry with owner-checked replacement.
///
/// The five bare-name registries share it, so they have exactly one keying
/// and one resolution rule between them.
struct ScopedRegistry<V> {
    /// Operator-facing noun used in conflict errors ("workflow", "reactor", …).
    kind: &'static str,
    entries: RwLock<HashMap<TenantKey, ScopedEntry<V>>>,
}

impl<V> ScopedRegistry<V> {
    fn new(kind: &'static str) -> Self {
        Self {
            kind,
            entries: RwLock::new(HashMap::new()),
        }
    }

    /// Insert under the own key of `scope`. Reject a claim on a live
    /// `(tenant, name)` that a *different, named* package holds.
    fn insert(
        &self,
        scope: TenantScope<'_>,
        name: String,
        owner: TenantOwner,
        value: V,
    ) -> Result<(), RuntimeRegistrationError> {
        let key = scope.own_key(&name);
        let mut guard = self.entries.write();
        if let Some(existing) = guard.get(&key)
            && !existing.owner.may_replace(&owner)
        {
            return Err(RuntimeRegistrationError::OwnershipConflict {
                kind: self.kind,
                name,
                tenant: key.tenant_label().to_string(),
                existing: existing.owner.label(),
                incoming: owner.label(),
            });
        }
        let replaced = guard.insert(
            key,
            ScopedEntry {
                owner,
                value: Arc::new(value),
            },
        );
        drop(guard);
        drop(replaced);
        Ok(())
    }

    /// Resolve `name` within `scope` and apply `f` to the stored value. The
    /// values are constructor closures, so at every call site this means "call
    /// the constructor". `f` runs after the read lock releases: see "Lock order"
    /// in the module docs.
    fn with<R>(&self, scope: TenantScope<'_>, name: &str, f: impl FnOnce(&V) -> R) -> Option<R> {
        let value = {
            let guard = self.entries.read();
            let key = resolve_tenant_key(&*guard, scope, name).ok()?;
            guard.get(&key).map(|entry| entry.value.clone())
        }?;
        Some(f(&value))
    }

    /// Remove the entry that `name` resolves to within `scope`. So a non-admin
    /// caller can never unregister the entry of another tenant.
    fn remove(&self, scope: TenantScope<'_>, name: &str) -> bool {
        let mut guard = self.entries.write();
        let Ok(key) = resolve_tenant_key(&*guard, scope, name) else {
            return false;
        };
        let removed = guard.remove(&key);
        drop(guard);
        removed.is_some()
    }

    /// Distinct entry names visible to `scope` (own tenant + untenanted, or
    /// everything for an admin view). Deduplicated, because a tenant entry and
    /// an untenanted entry can share a name.
    fn names(&self, scope: TenantScope<'_>) -> Vec<String> {
        let guard = self.entries.read();
        let mut seen = HashSet::new();
        visible_keys(&*guard, scope)
            .filter(|k| seen.insert(k.name.clone()))
            .map(|k| k.name.clone())
            .collect()
    }

    /// Every `(tenant, name)` key in the registry, unfiltered. Diagnostics and
    /// tests only.
    fn all_keys(&self) -> Vec<TenantKey> {
        self.entries.read().keys().cloned().collect()
    }

    /// Provenance of the entry `name` resolves to within `scope`, if any.
    fn owner(&self, scope: TenantScope<'_>, name: &str) -> Option<TenantOwner> {
        let guard = self.entries.read();
        let key = resolve_tenant_key(&*guard, scope, name).ok()?;
        guard.get(&key).map(|entry| entry.owner.clone())
    }

    /// Build the conflict error for a new claim on `name`.
    fn conflict(
        &self,
        scope: TenantScope<'_>,
        name: &str,
        existing: &TenantOwner,
        incoming: &TenantOwner,
    ) -> RuntimeRegistrationError {
        RuntimeRegistrationError::OwnershipConflict {
            kind: self.kind,
            name: name.to_string(),
            tenant: scope.own_key(name).tenant_label().to_string(),
            existing: existing.label(),
            incoming: incoming.label(),
        }
    }

    /// Whether `incoming` may claim `name` in `scope`. `Ok(true)` when the name
    /// is free. `Ok(false)` when an entry already exists that `incoming` may
    /// reuse or replace. `Err` when a different package owns it.
    fn check_claim(
        &self,
        scope: TenantScope<'_>,
        name: &str,
        incoming: &TenantOwner,
    ) -> Result<bool, RuntimeRegistrationError> {
        match self.owner(scope, name) {
            None => Ok(true),
            Some(existing) if existing.may_replace(incoming) => Ok(false),
            Some(existing) => Err(self.conflict(scope, name, &existing, incoming)),
        }
    }

    fn len(&self) -> usize {
        self.entries.read().len()
    }
}

/// A scoped runtime that holds the registries for every cloacina extension point.
///
/// Code registers and unregisters the entries of all seven namespaces (tasks,
/// workflows, triggers, computation graphs, trigger-less graphs, reactors and
/// stream backends) through the same surface. `Runtime` is cheap to clone: it
/// shares its registries through `Arc`.
///
/// A clone carries the same tenant scope. For a view with a different scope
/// over the same registries, use [`Runtime::scoped_to_tenant`],
/// [`Runtime::untenanted_view`] or [`Runtime::admin_view`].
#[derive(Clone)]
pub struct Runtime {
    inner: Arc<RuntimeInner>,
    scope: RuntimeScope,
}

/// The package version a loaded task belongs to: its `workflow_packages` row
/// and the version string (CLOACINA-T-1137).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedTaskVersion {
    /// The `workflow_packages` row of the loaded version.
    pub package_id: uuid::Uuid,
    /// The version string of that row.
    pub version: String,
}

/// The owned form of [`TenantScope`] carried on a [`Runtime`] handle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RuntimeScope {
    tenant_id: Option<String>,
    is_admin: bool,
}

impl RuntimeScope {
    fn as_tenant_scope(&self) -> TenantScope<'_> {
        TenantScope {
            tenant_id: self.tenant_id.as_deref(),
            is_admin: self.is_admin,
        }
    }
}

/// Lock order of the registries: see "Lock order" in the module docs. Each one
/// is the last lock a thread takes, and no constructor runs while a thread
/// holds one.
struct RuntimeInner {
    /// Already `tenant::package::workflow::task`-keyed — see the module docs
    /// for why this one keeps [`TaskNamespace`] rather than [`TenantKey`].
    tasks: RwLock<HashMap<TaskNamespace, TaskConstructorFn>>,
    /// The package version that a loaded task belongs to (CLOACINA-T-1137). The
    /// reconciler sets it for the tasks of a package that it loads. A task that
    /// registers any other way (macros, embedded use) has none.
    task_versions: RwLock<HashMap<TaskNamespace, LoadedTaskVersion>>,
    workflows: ScopedRegistry<WorkflowConstructor>,
    triggers: ScopedRegistry<TriggerConstructorFn>,
    computation_graphs: ScopedRegistry<ComputationGraphConstructor>,
    triggerless_graphs: ScopedRegistry<TriggerlessGraphConstructor>,
    reactors: ScopedRegistry<ReactorConstructor>,
    /// Keyed by backend *kind* (`"kafka"`, `"mock"`), not by an entity name that a
    /// tenant writes. The audit of CLOACINA-T-0921 found this map collision-safe by
    /// construction, so it stays a plain name map.
    stream_backends: RwLock<HashMap<String, StreamBackendFactory>>,
}

impl Runtime {
    /// Create a runtime seeded with every macro-registered entry from the
    /// `inventory` crate (tasks, workflows, triggers, computation graphs,
    /// trigger-less graphs, reactors, stream backends).
    ///
    /// The `inventory` crate collects entries in a linker section and reads them
    /// lazily after `main()`. So every entry that the `#[task]`, `#[workflow]`,
    /// `#[trigger]`, `#[computation_graph]`, `#[reactor]` and stream-backend
    /// macros register in the current binary is visible here. For a blank-slate
    /// runtime (for tests that need isolation), use [`Runtime::empty`] instead.
    pub fn new() -> Self {
        let rt = Self::empty();
        rt.seed_from_inventory();
        rt
    }

    /// Create an empty runtime with no registered entries in any namespace.
    ///
    /// Use this for complete isolation: the runtime has no macro-registered
    /// entries of any kind. It is for unit tests; production code should
    /// generally use [`Runtime::new`].
    pub fn empty() -> Self {
        Self {
            inner: Arc::new(RuntimeInner {
                tasks: RwLock::new(HashMap::new()),
                task_versions: RwLock::new(HashMap::new()),
                workflows: ScopedRegistry::new("workflow"),
                triggers: ScopedRegistry::new("trigger"),
                computation_graphs: ScopedRegistry::new("computation graph"),
                triggerless_graphs: ScopedRegistry::new("trigger-less computation graph"),
                reactors: ScopedRegistry::new("reactor"),
                stream_backends: RwLock::new(HashMap::new()),
            }),
            scope: RuntimeScope::default(),
        }
    }

    // -----------------------------------------------------------------------
    // Tenant scoping (CLOACINA-T-0924)
    // -----------------------------------------------------------------------

    /// The scope this handle registers and resolves under.
    fn scope(&self) -> TenantScope<'_> {
        self.scope.as_tenant_scope()
    }

    /// A view over the *same* registries, bound to `tenant_id`.
    ///
    /// Registrations through the returned handle land under `(tenant_id, name)`.
    /// Lookups try that tenant first, then fall back to the untenanted
    /// (inventory / embedded) entries. `DefaultRunner` calls this with
    /// `config.tenant_id()`.
    pub fn scoped_to_tenant(&self, tenant_id: impl Into<String>) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            scope: RuntimeScope {
                tenant_id: Some(tenant_id.into()),
                is_admin: false,
            },
        }
    }

    /// A view over the same registries with no tenant — the embedded /
    /// pre-multi-tenancy scope, and the scope `seed_from_inventory` writes
    /// under.
    pub fn untenanted_view(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            scope: RuntimeScope::default(),
        }
    }

    /// A view that may resolve any tenant's entry, but only when the name is
    /// unique across tenants. Intended for operator/diagnostic surfaces.
    pub fn admin_view(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            scope: RuntimeScope {
                tenant_id: None,
                is_admin: true,
            },
        }
    }

    /// The tenant of this handle, if any.
    pub fn tenant_id(&self) -> Option<&str> {
        self.scope.tenant_id.as_deref()
    }

    /// Whether this handle is an admin view.
    pub fn is_admin(&self) -> bool {
        self.scope.is_admin
    }

    /// `true` when both handles are views over the same registry allocation.
    ///
    /// Replaces `Arc::ptr_eq` comparisons of `Arc<Runtime>`: two per-tenant
    /// runners share one `RuntimeInner` but hold differently-scoped handles.
    pub fn shares_registries_with(&self, other: &Runtime) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Populate the runtime from the `inventory` entries that the macros emit.
    ///
    /// The linker-section collection of `inventory` works across `dlopen`'d
    /// cdylibs on Linux/macOS. So the reconciler calls this again after it loads
    /// a new workflow package, to pick up the entries that the new cdylib emits.
    ///
    /// This method always registers inventory entries **untenanted**, whatever
    /// scope this handle carries (CLOACINA-T-0924). They are compile-time
    /// declarations of the host binary, and a tenant never writes them. The
    /// reconciler runs this again after every `dlopen`. So scoped entries would
    /// cross-stamp the cdylib entries of one tenant onto the next tenant that
    /// loads. Untenanted entries stay reachable from every tenant through the
    /// resolution fallback, exactly as before CLOACINA-T-0924.
    pub fn seed_from_inventory(&self) {
        use crate::inventory_entries::{
            ComputationGraphEntry, ReactorEntry, StreamBackendEntry, TaskEntry, TriggerEntry,
            TriggerlessGraphEntry, WorkflowEntry,
        };

        let global = self.untenanted_view();

        for entry in inventory::iter::<TaskEntry> {
            let ns = (entry.namespace)();
            let ctor = entry.constructor;
            self.register_task(ns, move || ctor());
        }

        for entry in inventory::iter::<WorkflowEntry> {
            global.register_workflow(entry.name.to_string(), entry.constructor);
        }

        for entry in inventory::iter::<TriggerEntry> {
            global.register_trigger(entry.name.to_string(), entry.constructor);
        }

        for entry in inventory::iter::<ComputationGraphEntry> {
            global.register_computation_graph(entry.name.to_string(), entry.constructor);
        }

        for entry in inventory::iter::<TriggerlessGraphEntry> {
            global.register_triggerless_graph(entry.name.to_string(), entry.constructor);
        }

        for entry in inventory::iter::<ReactorEntry> {
            global.register_reactor(entry.name.to_string(), entry.constructor);
        }

        for entry in inventory::iter::<StreamBackendEntry> {
            let factory = entry.factory;
            self.register_stream_backend(
                entry.type_name.to_string(),
                Box::new(move |config| factory(config)),
            );
        }
    }

    // -----------------------------------------------------------------------
    // Task registry
    // -----------------------------------------------------------------------

    /// Register a task constructor for the given namespace.
    pub fn register_task<F>(&self, namespace: TaskNamespace, factory: F)
    where
        F: Fn() -> Arc<dyn Task> + Send + Sync + 'static,
    {
        let replaced = self
            .inner
            .tasks
            .write()
            .insert(namespace, Arc::new(factory));
        drop(replaced);
    }

    /// Remove a task constructor, and the package version recorded for it.
    /// Returns true if the entry existed.
    pub fn unregister_task(&self, namespace: &TaskNamespace) -> bool {
        self.inner.task_versions.write().remove(namespace);
        let removed = self.inner.tasks.write().remove(namespace);
        removed.is_some()
    }

    /// Record the package version a registered task belongs to
    /// (CLOACINA-T-1137). The in-process executor pins an execution to it.
    pub fn set_task_version(&self, namespace: TaskNamespace, version: LoadedTaskVersion) {
        self.inner.task_versions.write().insert(namespace, version);
    }

    /// The package version of a registered task, when the task came from a
    /// package.
    pub fn task_version(&self, namespace: &TaskNamespace) -> Option<LoadedTaskVersion> {
        self.inner.task_versions.read().get(namespace).cloned()
    }

    /// The constructor of the task `namespace` of the package version
    /// `package_id`. `None` when the runtime holds no such task, or holds it
    /// from another version (CLOACINA-T-1639).
    pub(crate) fn task_constructor_of_version(
        &self,
        namespace: &TaskNamespace,
        package_id: uuid::Uuid,
    ) -> Option<TaskConstructorFn> {
        let holds_version = || {
            self.inner
                .task_versions
                .read()
                .get(namespace)
                .is_some_and(|loaded| loaded.package_id == package_id)
        };
        if !holds_version() {
            return None;
        }
        let constructor = self.inner.tasks.read().get(namespace).cloned()?;
        // A new version can replace the task between the two reads. An unload
        // removes the version record before the task, and a load writes it
        // after the task. So the record is still there only when the
        // constructor is of this version.
        holds_version().then_some(constructor)
    }

    /// The constructor of the task `namespace`, of any version.
    pub(crate) fn task_constructor(&self, namespace: &TaskNamespace) -> Option<TaskConstructorFn> {
        self.inner.tasks.read().get(namespace).cloned()
    }

    /// Look up and instantiate a task by namespace. The constructor runs after
    /// the lookup releases the registry: see "Lock order" in the module docs.
    pub fn get_task(&self, namespace: &TaskNamespace) -> Option<Arc<dyn Task>> {
        let constructor = self.task_constructor(namespace)?;
        Some(constructor())
    }

    /// Check if the runtime has a task for the given namespace.
    #[cfg(test)]
    pub(crate) fn has_task(&self, namespace: &TaskNamespace) -> bool {
        self.inner.tasks.read().contains_key(namespace)
    }

    /// Snapshot of every task namespace in the registry now. For code that must
    /// list the tasks, e.g. all tasks of one tenant/package/workflow triple during
    /// a Python import.
    pub fn task_namespaces(&self) -> Vec<TaskNamespace> {
        self.inner.tasks.read().keys().cloned().collect()
    }

    // -----------------------------------------------------------------------
    // Workflow registry
    // -----------------------------------------------------------------------

    /// Register a workflow constructor by name, under the tenant of this handle.
    ///
    /// Unattributed registration: it never conflicts, so it cannot fail. From the
    /// package loader, use [`Runtime::try_register_workflow`]. There the loader
    /// knows the owner package, and a same-tenant collision must be loud.
    pub fn register_workflow<F>(&self, name: String, constructor: F)
    where
        F: Fn() -> Workflow + Send + Sync + 'static,
    {
        let _ = self.inner.workflows.insert(
            self.scope(),
            name,
            TenantOwner::unknown(),
            Box::new(constructor),
        );
    }

    /// Register a workflow constructor attributed to `owner`, rejecting a
    /// same-tenant claim on a name a *different* package already owns.
    ///
    /// # Errors
    /// Returns `OwnershipConflict` when a different package owns `name` in the tenant of this
    /// handle.
    pub fn try_register_workflow<F>(
        &self,
        owner: &TenantOwner,
        name: String,
        constructor: F,
    ) -> Result<(), RuntimeRegistrationError>
    where
        F: Fn() -> Workflow + Send + Sync + 'static,
    {
        self.inner
            .workflows
            .insert(self.scope(), name, owner.clone(), Box::new(constructor))
    }

    /// Remove a workflow constructor. Returns true if the entry existed.
    pub fn unregister_workflow(&self, name: &str) -> bool {
        self.inner.workflows.remove(self.scope(), name)
    }

    /// Look up and instantiate a workflow by name, within this handle's scope.
    pub fn get_workflow(&self, name: &str) -> Option<Workflow> {
        self.inner.workflows.with(self.scope(), name, |ctor| ctor())
    }

    /// Get every workflow name visible to this handle's scope.
    pub fn workflow_names(&self) -> Vec<String> {
        self.inner.workflows.names(self.scope())
    }

    /// Every `(tenant, workflow)` key in the process, unfiltered. Diagnostics
    /// and cross-tenant isolation tests.
    pub fn workflow_keys(&self) -> Vec<TenantKey> {
        self.inner.workflows.all_keys()
    }

    // -----------------------------------------------------------------------
    // Trigger registry
    // -----------------------------------------------------------------------

    /// Register a trigger constructor by name, under this handle's tenant.
    pub fn register_trigger<F>(&self, name: String, factory: F)
    where
        F: Fn() -> Arc<dyn Trigger> + Send + Sync + 'static,
    {
        let _ = self.inner.triggers.insert(
            self.scope(),
            name,
            TenantOwner::unknown(),
            Box::new(factory),
        );
    }

    /// Register a trigger constructor attributed to `owner`, rejecting a
    /// same-tenant claim on a name a *different* package already owns.
    ///
    /// # Errors
    /// Returns `OwnershipConflict` when a different package owns `name` in the tenant of this
    /// handle.
    pub fn try_register_trigger<F>(
        &self,
        owner: &TenantOwner,
        name: String,
        factory: F,
    ) -> Result<(), RuntimeRegistrationError>
    where
        F: Fn() -> Arc<dyn Trigger> + Send + Sync + 'static,
    {
        self.inner
            .triggers
            .insert(self.scope(), name, owner.clone(), Box::new(factory))
    }

    /// Ask whether `owner` may claim the trigger `name` in the scope of this
    /// handle, *before* it registers the trigger (CLOACINA-T-0924).
    ///
    /// The package loader has a fast path that reuses whatever the `inventory`
    /// of the cdylib already registered. Without this check, that path would let
    /// a second package silently adopt (and later tear down) the trigger of a
    /// first package. The results:
    /// - `Ok(true)`: the name is free; register it.
    /// - `Ok(false)`: an entry exists that this owner may reuse or replace.
    /// - `Err`: a different package owns the name in this tenant.
    ///
    /// # Errors
    /// Returns `OwnershipConflict` when a different package owns `name` in the tenant of this
    /// handle.
    pub fn may_claim_trigger(
        &self,
        owner: &TenantOwner,
        name: &str,
    ) -> Result<bool, RuntimeRegistrationError> {
        self.inner.triggers.check_claim(self.scope(), name, owner)
    }

    /// Remove a trigger constructor. Returns true if the entry existed.
    pub fn unregister_trigger(&self, name: &str) -> bool {
        self.inner.triggers.remove(self.scope(), name)
    }

    /// Look up and instantiate a trigger by name, within this handle's scope.
    pub fn get_trigger(&self, name: &str) -> Option<Arc<dyn Trigger>> {
        self.inner.triggers.with(self.scope(), name, |ctor| ctor())
    }

    /// Get every trigger name visible to this handle's scope.
    pub fn trigger_names(&self) -> Vec<String> {
        self.inner.triggers.names(self.scope())
    }

    /// Every `(tenant, trigger)` key in the process, unfiltered.
    pub fn trigger_keys(&self) -> Vec<TenantKey> {
        self.inner.triggers.all_keys()
    }

    // -----------------------------------------------------------------------
    // Computation graph registry
    // -----------------------------------------------------------------------

    /// Register a computation graph constructor by graph name, under this
    /// handle's tenant.
    pub fn register_computation_graph<F>(&self, name: String, constructor: F)
    where
        F: Fn() -> ComputationGraphRegistration + Send + Sync + 'static,
    {
        let _ = self.inner.computation_graphs.insert(
            self.scope(),
            name,
            TenantOwner::unknown(),
            Box::new(constructor),
        );
    }

    /// Register a computation graph attributed to `owner`, rejecting a
    /// same-tenant claim on a name a *different* package already owns.
    ///
    /// # Errors
    /// Returns `OwnershipConflict` when a different package owns `name` in the tenant of this
    /// handle.
    pub fn try_register_computation_graph<F>(
        &self,
        owner: &TenantOwner,
        name: String,
        constructor: F,
    ) -> Result<(), RuntimeRegistrationError>
    where
        F: Fn() -> ComputationGraphRegistration + Send + Sync + 'static,
    {
        self.inner.computation_graphs.insert(
            self.scope(),
            name,
            owner.clone(),
            Box::new(constructor),
        )
    }

    /// Remove a computation graph constructor. Returns true if the entry existed.
    pub fn unregister_computation_graph(&self, name: &str) -> bool {
        self.inner.computation_graphs.remove(self.scope(), name)
    }

    /// Look up and instantiate a computation graph registration by name.
    pub fn get_computation_graph(&self, name: &str) -> Option<ComputationGraphRegistration> {
        self.inner
            .computation_graphs
            .with(self.scope(), name, |ctor| ctor())
    }

    /// Get every computation graph name visible to this handle's scope.
    pub fn computation_graph_names(&self) -> Vec<String> {
        self.inner.computation_graphs.names(self.scope())
    }

    /// Every `(tenant, graph)` key in the process, unfiltered.
    pub fn computation_graph_keys(&self) -> Vec<TenantKey> {
        self.inner.computation_graphs.all_keys()
    }

    // -----------------------------------------------------------------------
    // Trigger-less computation graph registry
    // -----------------------------------------------------------------------

    /// Register a trigger-less computation graph constructor by graph name.
    ///
    /// A trigger-less graph comes from `#[computation_graph(graph = { ... })]`
    /// with no `trigger = reactor(...)` clause, and it operates on a
    /// `Context<Value>`. Workflow tasks (T-02) and Python decorators (T-03)
    /// invoke it directly.
    pub fn register_triggerless_graph<F>(&self, name: String, constructor: F)
    where
        F: Fn() -> TriggerlessGraphRegistration + Send + Sync + 'static,
    {
        let _ = self.inner.triggerless_graphs.insert(
            self.scope(),
            name,
            TenantOwner::unknown(),
            Box::new(constructor),
        );
    }

    /// Register a trigger-less graph attributed to `owner`, rejecting a
    /// same-tenant claim on a name a *different* package already owns.
    ///
    /// # Errors
    /// Returns `OwnershipConflict` when a different package owns `name` in the tenant of this
    /// handle.
    pub fn try_register_triggerless_graph<F>(
        &self,
        owner: &TenantOwner,
        name: String,
        constructor: F,
    ) -> Result<(), RuntimeRegistrationError>
    where
        F: Fn() -> TriggerlessGraphRegistration + Send + Sync + 'static,
    {
        self.inner.triggerless_graphs.insert(
            self.scope(),
            name,
            owner.clone(),
            Box::new(constructor),
        )
    }

    /// Ask whether `owner` may claim the trigger-less graph `name` in this
    /// handle's scope before registering it. See
    /// [`Runtime::may_claim_trigger`] for the three outcomes.
    ///
    /// # Errors
    /// Returns `OwnershipConflict` when a different package owns `name` in the tenant of this
    /// handle.
    pub fn may_claim_triggerless_graph(
        &self,
        owner: &TenantOwner,
        name: &str,
    ) -> Result<bool, RuntimeRegistrationError> {
        self.inner
            .triggerless_graphs
            .check_claim(self.scope(), name, owner)
    }

    /// Remove a trigger-less graph constructor. Returns true if the entry existed.
    pub fn unregister_triggerless_graph(&self, name: &str) -> bool {
        self.inner.triggerless_graphs.remove(self.scope(), name)
    }

    /// Look up and instantiate a trigger-less graph registration by name.
    pub fn get_triggerless_graph(&self, name: &str) -> Option<TriggerlessGraphRegistration> {
        self.inner
            .triggerless_graphs
            .with(self.scope(), name, |ctor| ctor())
    }

    /// Get every trigger-less graph name visible to this handle's scope.
    pub fn triggerless_graph_names(&self) -> Vec<String> {
        self.inner.triggerless_graphs.names(self.scope())
    }

    /// Every `(tenant, trigger-less graph)` key in the process, unfiltered.
    pub fn triggerless_graph_keys(&self) -> Vec<TenantKey> {
        self.inner.triggerless_graphs.all_keys()
    }

    // -----------------------------------------------------------------------
    // Reactor registry
    // -----------------------------------------------------------------------

    /// Register a reactor constructor by name.
    ///
    /// Reactors that `#[reactor]` declares land here. A graph that declares
    /// `trigger = reactor(X)` binds to the named reactor at load time.
    pub fn register_reactor<F>(&self, name: String, constructor: F)
    where
        F: Fn() -> ReactorRegistration + Send + Sync + 'static,
    {
        let _ = self.inner.reactors.insert(
            self.scope(),
            name,
            TenantOwner::unknown(),
            Box::new(constructor),
        );
    }

    /// Register a reactor attributed to `owner`, rejecting a same-tenant claim
    /// on a name a *different* package already owns.
    ///
    /// # Errors
    /// Returns `OwnershipConflict` when a different package owns `name` in the tenant of this
    /// handle.
    pub fn try_register_reactor<F>(
        &self,
        owner: &TenantOwner,
        name: String,
        constructor: F,
    ) -> Result<(), RuntimeRegistrationError>
    where
        F: Fn() -> ReactorRegistration + Send + Sync + 'static,
    {
        self.inner
            .reactors
            .insert(self.scope(), name, owner.clone(), Box::new(constructor))
    }

    /// Remove a reactor constructor. Returns true if the entry existed.
    pub fn unregister_reactor(&self, name: &str) -> bool {
        self.inner.reactors.remove(self.scope(), name)
    }

    /// Look up and instantiate a reactor registration by name.
    pub fn get_reactor(&self, name: &str) -> Option<ReactorRegistration> {
        self.inner.reactors.with(self.scope(), name, |ctor| ctor())
    }

    /// Get every reactor name visible to this handle's scope.
    pub fn reactor_names(&self) -> Vec<String> {
        self.inner.reactors.names(self.scope())
    }

    /// Every `(tenant, reactor)` key in the process, unfiltered.
    pub fn reactor_keys(&self) -> Vec<TenantKey> {
        self.inner.reactors.all_keys()
    }

    // -----------------------------------------------------------------------
    // Stream backend registry
    // -----------------------------------------------------------------------

    /// Register a stream backend factory by type name (e.g. `"kafka"`, `"mock"`).
    pub fn register_stream_backend(&self, type_name: String, factory: StreamBackendFactory) {
        self.inner
            .stream_backends
            .write()
            .insert(type_name, factory);
    }

    /// Remove a stream backend factory. Returns true if the entry existed.
    pub fn unregister_stream_backend(&self, type_name: &str) -> bool {
        self.inner
            .stream_backends
            .write()
            .remove(type_name)
            .is_some()
    }

    /// Check if the runtime has a stream backend for the given type name.
    #[cfg(test)]
    pub(crate) fn has_stream_backend(&self, type_name: &str) -> bool {
        self.inner.stream_backends.read().contains_key(type_name)
    }

    /// Get the creation future for a stream backend, with no lock held across the
    /// await. Returns `None` if the runtime has no backend for the type.
    pub fn create_stream_backend(
        &self,
        type_name: &str,
        config: StreamConfig,
    ) -> Option<StreamBackendFuture> {
        let guard = self.inner.stream_backends.read();
        let factory = guard.get(type_name)?;
        Some(factory(config))
    }

    /// Get all registered stream backend type names.
    #[cfg(test)]
    pub(crate) fn stream_backend_names(&self) -> Vec<String> {
        self.inner.stream_backends.read().keys().cloned().collect()
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tasks = self.inner.tasks.read().len();
        let workflows = self.inner.workflows.len();
        let triggers = self.inner.triggers.len();
        let cgs = self.inner.computation_graphs.len();
        let sbs = self.inner.stream_backends.read().len();
        f.debug_struct("Runtime")
            .field("tenant", &self.scope.tenant_id)
            .field("is_admin", &self.scope.is_admin)
            .field("tasks", &tasks)
            .field("workflows", &workflows)
            .field("triggers", &triggers)
            .field("computation_graphs", &cgs)
            .field("stream_backends", &sbs)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::TaskNamespace;

    #[test]
    fn register_and_unregister_workflow() {
        let rt = Runtime::empty();
        assert!(!rt.unregister_workflow("nope"));

        let wf = crate::workflow::Workflow::new("unit-test-wf");
        rt.register_workflow("unit-test-wf".to_string(), move || wf.clone());
        assert!(rt.get_workflow("unit-test-wf").is_some());
        assert_eq!(rt.workflow_names(), vec!["unit-test-wf".to_string()]);

        assert!(rt.unregister_workflow("unit-test-wf"));
        assert!(rt.get_workflow("unit-test-wf").is_none());
        assert!(rt.workflow_names().is_empty());
    }

    #[test]
    fn register_and_unregister_trigger_by_name() {
        // Triggers need a Trigger trait impl; skip full integration here and
        // cover the lifecycle via the workflow test. The shape of the API is
        // identical across namespaces.
        let rt = Runtime::empty();
        assert!(!rt.unregister_trigger("missing"));
        assert!(rt.get_trigger("missing").is_none());
        assert!(rt.trigger_names().is_empty());
    }

    #[test]
    fn register_and_unregister_task() {
        let rt = Runtime::empty();
        let ns = TaskNamespace::new("t", "p", "w", "task_a");
        assert!(!rt.unregister_task(&ns));
        assert!(!rt.has_task(&ns));
    }

    #[test]
    fn stream_backend_roundtrip_names_only() {
        let rt = Runtime::empty();
        assert!(!rt.has_stream_backend("mock"));
        assert!(rt.stream_backend_names().is_empty());
        assert!(!rt.unregister_stream_backend("mock"));
    }

    #[test]
    fn runtimes_are_independent() {
        let rt1 = Runtime::empty();
        let rt2 = Runtime::empty();
        let wf = crate::workflow::Workflow::new("iso");
        rt1.register_workflow("iso".to_string(), move || wf.clone());

        assert!(rt1.get_workflow("iso").is_some());
        assert!(rt2.get_workflow("iso").is_none());
    }

    #[test]
    fn debug_format_reports_sizes() {
        let rt = Runtime::empty();
        let debug = format!("{:?}", rt);
        assert!(debug.contains("computation_graphs: 0"));
        assert!(debug.contains("stream_backends: 0"));
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0924: tenant keying
    // -----------------------------------------------------------------------

    fn wf(name: &str) -> crate::workflow::Workflow {
        crate::workflow::Workflow::new(name)
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-1403: a constructor runs with no registry lock held
    // -----------------------------------------------------------------------

    /// A constructor that says when it starts, then waits for a release signal.
    struct SlowConstructor {
        started: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl SlowConstructor {
        fn run(&self) {
            self.started.lock().unwrap().send(()).unwrap();
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(10));
        }
    }

    /// Run `lookup` (it calls a slow constructor) on a thread. While the
    /// constructor runs, `register` must return. A constructor can wait for a
    /// lock of its own (a Python one waits for the interpreter lock). So no
    /// thread may hold the registry lock across a constructor.
    fn registration_returns_while_a_constructor_runs(
        install: impl FnOnce(SlowConstructor),
        lookup: impl FnOnce() + Send + 'static,
        register: impl FnOnce() + Send + 'static,
    ) {
        use std::sync::mpsc;
        use std::time::Duration;

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        install(SlowConstructor {
            started: std::sync::Mutex::new(started_tx),
            release: std::sync::Mutex::new(release_rx),
        });

        let reader = std::thread::spawn(lookup);
        started_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the constructor started");

        let (registered_tx, registered_rx) = mpsc::channel();
        let writer = std::thread::spawn(move || {
            register();
            let _ = registered_tx.send(());
        });
        let registered = registered_rx.recv_timeout(Duration::from_secs(3)).is_ok();

        release_tx.send(()).unwrap();
        reader.join().unwrap();
        writer.join().unwrap();
        assert!(
            registered,
            "a registration waited for a constructor that was running"
        );
    }

    struct StubTask;

    #[async_trait::async_trait]
    impl Task for StubTask {
        async fn execute(
            &self,
            context: crate::Context<serde_json::Value>,
        ) -> Result<crate::Context<serde_json::Value>, crate::TaskError> {
            Ok(context)
        }
        fn id(&self) -> &str {
            "stub"
        }
        fn dependencies(&self) -> &[TaskNamespace] {
            &[]
        }
    }

    #[test]
    fn task_registration_returns_while_a_task_constructor_runs() {
        let rt = Runtime::empty();
        let slow = TaskNamespace::new("t", "p", "w", "slow");
        let (install_rt, lookup_rt, register_rt) = (rt.clone(), rt.clone(), rt.clone());
        let lookup_ns = slow.clone();
        registration_returns_while_a_constructor_runs(
            move |constructor| {
                install_rt.register_task(slow, move || {
                    constructor.run();
                    Arc::new(StubTask) as Arc<dyn Task>
                });
            },
            move || assert!(lookup_rt.get_task(&lookup_ns).is_some()),
            move || {
                register_rt.register_task(TaskNamespace::new("t", "p", "w", "other"), || {
                    Arc::new(StubTask) as Arc<dyn Task>
                });
            },
        );
    }

    #[test]
    fn workflow_registration_returns_while_a_workflow_constructor_runs() {
        let rt = Runtime::empty();
        let (install_rt, lookup_rt, register_rt) = (rt.clone(), rt.clone(), rt.clone());
        registration_returns_while_a_constructor_runs(
            move |constructor| {
                install_rt.register_workflow("slow".to_string(), move || {
                    constructor.run();
                    wf("slow")
                });
            },
            move || assert!(lookup_rt.get_workflow("slow").is_some()),
            move || register_rt.register_workflow("other".to_string(), || wf("other")),
        );
    }

    /// Two tenants register the same workflow name on ONE shared runtime, and
    /// each resolves its own. CLOACINA-T-0924 targets this collision.
    #[test]
    fn two_tenants_same_workflow_name_do_not_collide() {
        let shared = Runtime::empty();
        let acme = shared.scoped_to_tenant("acme");
        let globex = shared.scoped_to_tenant("globex");
        assert!(acme.shares_registries_with(&globex));

        let a = wf("acme-only-desc");
        acme.register_workflow("pipeline".to_string(), move || a.clone());
        let g = wf("globex-only-desc");
        globex.register_workflow("pipeline".to_string(), move || g.clone());

        assert_eq!(
            acme.get_workflow("pipeline").unwrap().name(),
            "acme-only-desc"
        );
        assert_eq!(
            globex.get_workflow("pipeline").unwrap().name(),
            "globex-only-desc"
        );
        // Both entries are physically present under distinct keys.
        assert_eq!(shared.workflow_keys().len(), 2);
    }

    /// Unloading one tenant's entry leaves the other tenant's alive.
    #[test]
    fn unregister_is_tenant_scoped() {
        let shared = Runtime::empty();
        let acme = shared.scoped_to_tenant("acme");
        let globex = shared.scoped_to_tenant("globex");

        let a = wf("a");
        acme.register_workflow("pipeline".to_string(), move || a.clone());
        let g = wf("g");
        globex.register_workflow("pipeline".to_string(), move || g.clone());

        assert!(acme.unregister_workflow("pipeline"));
        assert!(acme.get_workflow("pipeline").is_none());
        assert_eq!(globex.get_workflow("pipeline").unwrap().name(), "g");
        assert_eq!(shared.workflow_keys().len(), 1);
    }

    /// A non-admin handle can never see, resolve, or drop another tenant's
    /// entry.
    #[test]
    fn other_tenants_entries_are_invisible() {
        let shared = Runtime::empty();
        let acme = shared.scoped_to_tenant("acme");
        let a = wf("a");
        acme.register_workflow("private".to_string(), move || a.clone());

        let globex = shared.scoped_to_tenant("globex");
        assert!(globex.get_workflow("private").is_none());
        assert!(globex.workflow_names().is_empty());
        assert!(!globex.unregister_workflow("private"));
        // …and the entry is untouched.
        assert!(acme.get_workflow("private").is_some());
    }

    /// Two packages inside the SAME tenant that claim one name get a loud error,
    /// not a silent overwrite; the incumbent survives. A new registration by the
    /// same package replaces the entry (the package-reload path depends on it).
    #[test]
    fn same_tenant_cross_package_collision_is_loud() {
        let rt = Runtime::empty().scoped_to_tenant("acme");
        let first = TenantOwner::package("pkg-a");
        let second = TenantOwner::package("pkg-b");

        let a = wf("from-a");
        rt.try_register_workflow(&first, "reports".to_string(), move || a.clone())
            .expect("first claim");

        let b = wf("from-b");
        let err = rt
            .try_register_workflow(&second, "reports".to_string(), move || b.clone())
            .expect_err("second package must not silently replace");
        let msg = err.to_string();
        assert!(msg.contains("pkg-a"), "{msg}");
        assert!(msg.contains("pkg-b"), "{msg}");
        assert!(msg.contains("acme"), "{msg}");
        assert_eq!(rt.get_workflow("reports").unwrap().name(), "from-a");

        // Same owner re-registering replaces.
        let a2 = wf("from-a-v2");
        rt.try_register_workflow(&first, "reports".to_string(), move || a2.clone())
            .expect("same package may replace");
        assert_eq!(rt.get_workflow("reports").unwrap().name(), "from-a-v2");
    }

    /// The same name in two *different* tenants is not a conflict, even when
    /// named packages own both.
    #[test]
    fn cross_tenant_same_name_is_not_a_conflict() {
        let shared = Runtime::empty();
        let owner = TenantOwner::package("pkg-a");
        for tenant in ["acme", "globex"] {
            let w = wf(tenant);
            shared
                .scoped_to_tenant(tenant)
                .try_register_workflow(&owner, "reports".to_string(), move || w.clone())
                .expect("distinct tenants never collide");
        }
        assert_eq!(shared.workflow_keys().len(), 2);
    }

    /// EMBEDDED COMPATIBILITY: an untenanted deployment does not change. No entry
    /// has a tenant, and every lookup, listing and unregister behaves exactly as
    /// before tenant keying.
    #[test]
    fn untenanted_path_is_unchanged() {
        let rt = Runtime::empty();
        assert_eq!(rt.tenant_id(), None);
        let w = wf("embedded");
        rt.register_workflow("embedded".to_string(), move || w.clone());
        assert!(rt.get_workflow("embedded").is_some());
        assert_eq!(rt.workflow_names(), vec!["embedded".to_string()]);
        assert!(rt.unregister_workflow("embedded"));
        assert!(rt.get_workflow("embedded").is_none());
        assert!(rt.workflow_names().is_empty());
    }

    /// Untenanted (inventory / macro-seeded) entries stay reachable from every
    /// tenant view. That fallback keeps `seed_from_inventory` useful on a
    /// per-tenant runner.
    #[test]
    fn untenanted_entries_are_visible_from_a_tenant_view() {
        let shared = Runtime::empty();
        let w = wf("inventory");
        shared.register_workflow("inventory".to_string(), move || w.clone());

        let acme = shared.scoped_to_tenant("acme");
        assert!(acme.get_workflow("inventory").is_some());
        assert_eq!(acme.workflow_names(), vec!["inventory".to_string()]);
    }

    /// The tenant's own entry shadows a same-named untenanted one.
    #[test]
    fn own_tenant_shadows_untenanted() {
        let shared = Runtime::empty();
        let global = wf("global");
        shared.register_workflow("dup".to_string(), move || global.clone());
        let acme = shared.scoped_to_tenant("acme");
        let own = wf("own");
        acme.register_workflow("dup".to_string(), move || own.clone());

        assert_eq!(acme.get_workflow("dup").unwrap().name(), "own");
        assert_eq!(shared.get_workflow("dup").unwrap().name(), "global");
        // Deduplicated in listings even though two keys carry the name.
        assert_eq!(acme.workflow_names(), vec!["dup".to_string()]);
    }

    /// An admin view resolves a unique cross-tenant name and refuses an
    /// ambiguous one rather than guessing.
    #[test]
    fn admin_view_resolves_unique_and_refuses_ambiguous() {
        let shared = Runtime::empty();
        let a = wf("a");
        shared
            .scoped_to_tenant("acme")
            .register_workflow("only-acme".to_string(), move || a.clone());

        let admin = shared.admin_view();
        assert!(admin.is_admin());
        assert!(admin.get_workflow("only-acme").is_some());

        for tenant in ["acme", "globex"] {
            let w = wf(tenant);
            shared
                .scoped_to_tenant(tenant)
                .register_workflow("shared-name".to_string(), move || w.clone());
        }
        assert!(
            admin.get_workflow("shared-name").is_none(),
            "an ambiguous name must not resolve to a guess"
        );
        // But the admin view can still enumerate everything.
        let mut names = admin.workflow_names();
        names.sort();
        assert_eq!(
            names,
            vec!["only-acme".to_string(), "shared-name".to_string()]
        );
    }

    /// The same isolation holds for the reactor registry. The unload bookkeeping
    /// of the reconciler walks that registry.
    #[test]
    fn reactors_and_graphs_are_tenant_scoped_too() {
        let shared = Runtime::empty();
        let acme = shared.scoped_to_tenant("acme");
        let globex = shared.scoped_to_tenant("globex");

        for rt in [&acme, &globex] {
            rt.register_triggerless_graph("g".to_string(), || unreachable!());
            rt.register_computation_graph("cg".to_string(), || unreachable!());
        }
        assert_eq!(shared.triggerless_graph_keys().len(), 2);
        assert_eq!(shared.computation_graph_keys().len(), 2);

        assert!(acme.unregister_triggerless_graph("g"));
        assert!(!acme.unregister_triggerless_graph("g"));
        assert_eq!(globex.triggerless_graph_names(), vec!["g".to_string()]);

        assert!(acme.unregister_computation_graph("cg"));
        assert_eq!(globex.computation_graph_names(), vec!["cg".to_string()]);
    }

    /// `seed_from_inventory` always writes untenanted entries, whatever scope the
    /// handle carries. Otherwise the re-seed of the reconciler after `dlopen`
    /// would stamp the cdylib entries of one tenant onto the next tenant that loads.
    #[test]
    fn inventory_seeding_is_always_untenanted() {
        let shared = Runtime::empty();
        shared.scoped_to_tenant("acme").seed_from_inventory();
        assert!(
            shared.workflow_keys().iter().all(|k| k.tenant_id.is_none()),
            "inventory entries must never be stamped with a tenant"
        );
        assert!(shared.reactor_keys().iter().all(|k| k.tenant_id.is_none()));
        assert!(shared.trigger_keys().iter().all(|k| k.tenant_id.is_none()));
    }
}
