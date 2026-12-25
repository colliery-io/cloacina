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

//! Shared primitives that put the tenant in the keys of the name registries of a process.
//!
//! The tenant is THE isolation boundary (see CLOACINA-D-0011 and the authz design).
//! Some maps live for the life of the process and use as key a name that a tenant
//! wrote. Such a map must carry the tenant *in the key*, not as data on the value.
//!
//! CLOACINA-T-0921 made this shape for the `EndpointRegistry`
//! (`EndpointKey` / `EndpointOwner` / `EndpointScope`). CLOACINA-T-0924 moved it
//! here. Thus the [`Runtime`](crate::Runtime) registries and the
//! [`ComputationGraphScheduler`](crate::computation_graph::scheduler::ComputationGraphScheduler)
//! use *one* convention, not a third one.
//!
//! Three ideas:
//!
//! * [`TenantKey`] — the **map key**: `(tenant, name)`. `tenant_id: None` is the
//!   untenanted/embedded single-tenant case. It keeps the behaviour from before
//!   multi-tenancy byte-for-byte.
//! * [`TenantOwner`] — the rest of the **provenance** on each entry
//!   (which package claimed the name). With it, a collision in one tenant
//!   between two packages gives a loud error, not a silent overwrite.
//! * [`TenantScope`] — the **caller's** scope. [`resolve_tenant_key`] uses it
//!   to resolve a bare `name` into a concrete key.
//!
//! ## Why not [`TaskNamespace`](crate::task::TaskNamespace)?
//!
//! `RuntimeInner.tasks` uses `TaskNamespace` (`tenant::package::workflow::task`)
//! as its key. By design, it does *not* move to this shape. The
//! `task_executions` rows keep the full namespace string of a task, so each
//! reader has all four parts.
//!
//! The registries of this module find an entry by **bare name** where they read it.
//! Examples: a workflow name from a `workflow_executions` row, a trigger name
//! from a cron schedule, a reactor name from a WebSocket path. Thus the package
//! goes in the *owner metadata* that finds collisions, not in the key.

use std::collections::HashMap;
use std::fmt;

/// The `(tenant, name)` lookup key of a registry of the process.
///
/// `tenant_id: None` is the untenanted/embedded entry. The key keeps the tenant
/// as given. By design, it does not fold the reserved `"public"` tenant onto `None`.
/// Thus this key matches the `EndpointKey` of CLOACINA-T-0921. Also, one deployment
/// never has two spellings of the same scope.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TenantKey {
    /// The tenant, or `None` for the untenanted entry.
    pub tenant_id: Option<String>,
    /// The bare name of the entry.
    pub name: String,
}

impl TenantKey {
    /// Makes a key from a tenant and a name.
    pub fn new(tenant_id: Option<&str>, name: &str) -> Self {
        Self {
            tenant_id: tenant_id.map(|t| t.to_string()),
            name: name.to_string(),
        }
    }

    /// The tenant label for the error messages that an operator reads.
    pub fn tenant_label(&self) -> &str {
        self.tenant_id.as_deref().unwrap_or("<untenanted>")
    }
}

impl fmt::Display for TenantKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}::{}", self.tenant_label(), self.name)
    }
}

/// The provenance of a registry entry, in addition to its [`TenantKey`].
///
/// The key is `(tenant, name)`. This value records *who* claimed it. A
/// **different package** can try to claim a live name in the same tenant.
/// With this value, the load refuses that claim loudly and does not quietly
/// replace the current owner. Also, the unload of a package removes only the
/// entries that the package installed.
///
/// `package: None` means "provenance unknown": registrations by hand,
/// macro/`inventory` seeds, and the Python decorator paths. An unknown owner
/// never *causes* a conflict (there is nothing to compare). Thus each older
/// caller works exactly as before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TenantOwner {
    /// The package that claimed the name, or `None` when the provenance is unknown.
    pub package: Option<String>,
}

impl TenantOwner {
    /// An owner with no package provenance (by hand / inventory / embedded).
    pub fn unknown() -> Self {
        Self { package: None }
    }

    /// An owner: the package that claimed the name.
    pub fn package(package: impl Into<String>) -> Self {
        Self {
            package: Some(package.into()),
        }
    }

    /// `true` when `other` may replace an entry owned by `self`.
    ///
    /// The same package replaces (a package reload / restart needs this). An
    /// unknown owner on either side allows the change, because there is no
    /// provenance to contradict. Two *named and different* packages conflict.
    pub fn may_replace(&self, other: &TenantOwner) -> bool {
        match (&self.package, &other.package) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
    }

    /// The provenance string for the conflict errors that an operator reads.
    pub fn label(&self) -> String {
        match &self.package {
            Some(p) => format!("package '{}'", p),
            None => "an unattributed registration".to_string(),
        }
    }
}

/// The tenant scope of a *caller* that does a lookup.
///
/// Routes make this from the authenticated API key. Callers in the process make it
/// from the tenant of their runner/reconciler.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TenantScope<'a> {
    /// The tenant of the caller, or `None` for an untenanted caller.
    pub tenant_id: Option<&'a str>,
    /// Whether the caller is an admin.
    pub is_admin: bool,
}

impl<'a> TenantScope<'a> {
    /// A non-admin caller in `tenant_id` (`None` = untenanted deployment).
    pub fn of(tenant_id: Option<&'a str>) -> Self {
        Self {
            tenant_id,
            is_admin: false,
        }
    }

    /// A non-admin caller in a specific tenant.
    pub fn tenant(tenant_id: &'a str) -> Self {
        Self::of(Some(tenant_id))
    }

    /// The untenanted (embedded / single-tenant) caller.
    pub fn untenanted() -> Self {
        Self::of(None)
    }

    /// An admin caller: can reach the entry of any tenant, but only when the name
    /// has one meaning across tenants.
    pub fn admin() -> Self {
        Self {
            tenant_id: None,
            is_admin: true,
        }
    }

    /// The key this scope *writes* under.
    pub fn own_key(&self, name: &str) -> TenantKey {
        TenantKey::new(self.tenant_id, name)
    }
}

/// Why a scoped lookup failed to land on exactly one key.
#[derive(Debug, PartialEq, Eq)]
pub enum TenantResolveMiss {
    /// No key in the scope has this name.
    NotFound,
    /// The name exists in more than one tenant and the caller is an admin.
    /// Report all of them; do not guess.
    Ambiguous(Vec<String>),
}

impl fmt::Display for TenantResolveMiss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TenantResolveMiss::NotFound => write!(f, "not found in this tenant scope"),
            TenantResolveMiss::Ambiguous(tenants) => write!(
                f,
                "name is ambiguous across tenants {:?}; address it with an explicit tenant",
                tenants
            ),
        }
    }
}

/// Resolve a bare `name` to a concrete [`TenantKey`] within `scope`.
///
/// Order:
/// 1. the caller's own tenant — the normal multi-tenant path;
/// 2. the untenanted entry (`tenant_id: None`) — embedded entries and entries
///    from before tenancy, which every caller could always reach;
/// 3. admins only: the one match across tenants. When two tenants own the same
///    name, the result is [`TenantResolveMiss::Ambiguous`], never a guess.
///
/// A non-admin caller can therefore never resolve another tenant's entry.
///
/// # Errors
/// Returns `NotFound` when no visible key has this name.
/// Returns `Ambiguous` when the caller is an admin and more than one tenant has the name.
pub fn resolve_tenant_key<V>(
    map: &HashMap<TenantKey, V>,
    scope: TenantScope<'_>,
    name: &str,
) -> Result<TenantKey, TenantResolveMiss> {
    if let Some(tenant) = scope.tenant_id {
        let key = TenantKey::new(Some(tenant), name);
        if map.contains_key(&key) {
            return Ok(key);
        }
    }

    let untenanted = TenantKey::new(None, name);
    if map.contains_key(&untenanted) {
        return Ok(untenanted);
    }

    if scope.is_admin {
        let mut matches: Vec<&TenantKey> = map.keys().filter(|k| k.name == name).collect();
        matches.sort();
        match matches.len() {
            0 => return Err(TenantResolveMiss::NotFound),
            1 => return Ok(matches[0].clone()),
            _ => {
                return Err(TenantResolveMiss::Ambiguous(
                    matches
                        .iter()
                        .map(|k| k.tenant_label().to_string())
                        .collect(),
                ));
            }
        }
    }

    Err(TenantResolveMiss::NotFound)
}

/// Every key in `map` visible to `scope`: the caller's own tenant plus the
/// untenanted entries, or everything for an admin.
pub fn visible_keys<'m, V>(
    map: &'m HashMap<TenantKey, V>,
    scope: TenantScope<'_>,
) -> impl Iterator<Item = &'m TenantKey> + use<'m, V> {
    let tenant = scope.tenant_id.map(|t| t.to_string());
    let is_admin = scope.is_admin;
    map.keys().filter(move |k| {
        is_admin || k.tenant_id.is_none() || k.tenant_id.as_deref() == tenant.as_deref()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map_with(keys: &[(Option<&str>, &str)]) -> HashMap<TenantKey, u32> {
        keys.iter()
            .enumerate()
            .map(|(i, (t, n))| (TenantKey::new(*t, n), i as u32))
            .collect()
    }

    #[test]
    fn own_tenant_wins_over_untenanted() {
        let m = map_with(&[(None, "wf"), (Some("a"), "wf")]);
        let k = resolve_tenant_key(&m, TenantScope::tenant("a"), "wf").unwrap();
        assert_eq!(k.tenant_id.as_deref(), Some("a"));
    }

    #[test]
    fn untenanted_is_the_embedded_fallback() {
        let m = map_with(&[(None, "wf")]);
        let k = resolve_tenant_key(&m, TenantScope::tenant("a"), "wf").unwrap();
        assert_eq!(k.tenant_id, None);
        let k = resolve_tenant_key(&m, TenantScope::untenanted(), "wf").unwrap();
        assert_eq!(k.tenant_id, None);
    }

    #[test]
    fn non_admin_never_reaches_another_tenant() {
        let m = map_with(&[(Some("a"), "wf")]);
        assert_eq!(
            resolve_tenant_key(&m, TenantScope::tenant("b"), "wf").unwrap_err(),
            TenantResolveMiss::NotFound
        );
        assert_eq!(
            resolve_tenant_key(&m, TenantScope::untenanted(), "wf").unwrap_err(),
            TenantResolveMiss::NotFound
        );
    }

    #[test]
    fn admin_resolves_unique_and_refuses_ambiguous() {
        let m = map_with(&[(Some("a"), "wf")]);
        assert!(resolve_tenant_key(&m, TenantScope::admin(), "wf").is_ok());

        let m = map_with(&[(Some("a"), "wf"), (Some("b"), "wf")]);
        match resolve_tenant_key(&m, TenantScope::admin(), "wf") {
            Err(TenantResolveMiss::Ambiguous(tenants)) => assert_eq!(tenants.len(), 2),
            other => panic!("expected ambiguity, got {:?}", other.map(|k| k.to_string())),
        }
    }

    #[test]
    fn visible_keys_hides_other_tenants() {
        let m = map_with(&[(None, "a"), (Some("t1"), "b"), (Some("t2"), "c")]);
        let mut seen: Vec<String> = visible_keys(&m, TenantScope::tenant("t1"))
            .map(|k| k.name.clone())
            .collect();
        seen.sort();
        assert_eq!(seen, vec!["a".to_string(), "b".to_string()]);

        let all: Vec<String> = visible_keys(&m, TenantScope::admin())
            .map(|k| k.name.clone())
            .collect();
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn owner_replacement_policy() {
        let pkg_a = TenantOwner::package("a");
        let pkg_b = TenantOwner::package("b");
        let unknown = TenantOwner::unknown();

        assert!(pkg_a.may_replace(&pkg_a));
        assert!(!pkg_a.may_replace(&pkg_b));
        // Unattributed registrations stay permissive in both directions so no
        // pre-existing hand-wired caller starts failing.
        assert!(unknown.may_replace(&pkg_a));
        assert!(pkg_a.may_replace(&unknown));
    }
}
