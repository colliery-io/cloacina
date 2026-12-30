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

//! The thread-local slot that names the current importer (CLOACINA-T-0921).
//!
//! [`crate::runtime_scope::ScopedRuntime`] tells the Python decorators *which
//! `Runtime`* gets their registrations. This slot is the tenant form of it:
//! it tells them *whose* registration it is. Thus the process-wide Python
//! registries (`GRAPH_EXECUTORS`, `ACCUMULATOR_REGISTRY`) use the key
//! `(tenant, package, name)`, not the name alone.
//!
//! Without it, two tenants with a graph of the same name share one executor
//! slot. The second import then wins for the two tenants, with no error.
//! CLOACINA-T-0921 fixes the same fault in `EndpointRegistry`.
//!
//! The loader installs a [`ScopedRegistration`] around each package import.
//! An unscoped registration (embedded use, a direct `cloaca` import in a
//! REPL, unit tests) gets the default scope, with all fields `None`. That
//! scope acts as the registry by name did before CLOACINA-T-0921.

use std::cell::RefCell;

/// The identity of the package that this thread imports now.
///
/// A `None` field means "unknown, or not in a package": the embedded and test
/// paths.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct RegistrationScope {
    /// The tenant of the import, or `None` for an unknown tenant.
    pub tenant_id: Option<String>,
    /// The package of the import, or `None` for an unknown package.
    pub package: Option<String>,
}

impl RegistrationScope {
    /// Makes a scope from an optional tenant and an optional package.
    pub fn new(tenant_id: Option<&str>, package: Option<&str>) -> Self {
        Self {
            tenant_id: tenant_id.map(|s| s.to_string()),
            package: package.map(|s| s.to_string()),
        }
    }

    /// The unscoped identity: embedded use, a direct import, or a test.
    pub fn unscoped() -> Self {
        Self::default()
    }

    /// True when the tenant and the package are both unknown.
    pub fn is_unscoped(&self) -> bool {
        self.tenant_id.is_none() && self.package.is_none()
    }
}

thread_local! {
    static CURRENT_SCOPE: RefCell<RegistrationScope> =
        const { RefCell::new(RegistrationScope { tenant_id: None, package: None }) };
}

/// Gives the registration scope of this thread. All fields are `None` when
/// the thread has no scope.
pub fn current_registration_scope() -> RegistrationScope {
    CURRENT_SCOPE.with(|slot| slot.borrow().clone())
}

/// An RAII guard that installs a [`RegistrationScope`] for the time of an
/// import.
///
/// Unlike [`crate::runtime_scope::ScopedRuntime`], this guard can nest. It
/// keeps the previous scope and puts it back on drop. Thus a package import
/// that causes a different scoped import does not lose the outer scope.
pub struct ScopedRegistration {
    previous: RegistrationScope,
}

impl ScopedRegistration {
    /// Installs `scope` for this thread, and keeps the previous scope for the drop.
    pub fn new(scope: RegistrationScope) -> Self {
        let previous = CURRENT_SCOPE.with(|slot| slot.replace(scope));
        Self { previous }
    }

    /// A short form for the loader paths, which have the tenant and the
    /// package as `&str`.
    pub fn for_package(tenant_id: Option<&str>, package: Option<&str>) -> Self {
        Self::new(RegistrationScope::new(tenant_id, package))
    }
}

impl Drop for ScopedRegistration {
    fn drop(&mut self) {
        let restore = std::mem::take(&mut self.previous);
        CURRENT_SCOPE.with(|slot| {
            *slot.borrow_mut() = restore;
        });
    }
}

/// The package whose module this thread imports now (CLOACINA-T-1731).
///
/// It decides who owns what a `WorkflowBuilder` registers. The package name is
/// the name of the manifest. A [`RegistrationScope`] is different: for a
/// graph package it has the name of the module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ImportedPackage {
    /// The tenant of the import.
    pub(crate) tenant_id: String,
    /// The name of the package.
    pub(crate) package: String,
    /// The workflow that the manifest names. `None` for a graph package.
    pub(crate) workflow: Option<String>,
}

impl ImportedPackage {
    /// The two are of one package of one tenant.
    pub(crate) fn same_package(&self, other: &Self) -> bool {
        self.tenant_id == other.tenant_id && self.package == other.package
    }
}

thread_local! {
    static IMPORTED_PACKAGE: RefCell<Option<ImportedPackage>> = const { RefCell::new(None) };
}

/// Gives the package that this thread imports now. `None` in embedded use.
pub(crate) fn imported_package() -> Option<ImportedPackage> {
    IMPORTED_PACKAGE.with(|slot| slot.borrow().clone())
}

/// An RAII guard that installs the [`ImportedPackage`] of this thread for the
/// time of an import. It puts the previous one back on drop.
pub(crate) struct ScopedPackage {
    previous: Option<ImportedPackage>,
}

impl ScopedPackage {
    pub(crate) fn new(package: Option<ImportedPackage>) -> Self {
        let previous = IMPORTED_PACKAGE.with(|slot| slot.replace(package));
        Self { previous }
    }
}

impl Drop for ScopedPackage {
    fn drop(&mut self) {
        let restore = self.previous.take();
        IMPORTED_PACKAGE.with(|slot| *slot.borrow_mut() = restore);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scope_installs_and_restores() {
        assert!(current_registration_scope().is_unscoped());
        {
            let _outer = ScopedRegistration::for_package(Some("acme"), Some("pkg-a"));
            assert_eq!(
                current_registration_scope(),
                RegistrationScope::new(Some("acme"), Some("pkg-a"))
            );
            {
                let _inner = ScopedRegistration::for_package(Some("globex"), Some("pkg-b"));
                assert_eq!(
                    current_registration_scope(),
                    RegistrationScope::new(Some("globex"), Some("pkg-b"))
                );
            }
            // Nested scope restored the outer one, not the empty default.
            assert_eq!(
                current_registration_scope(),
                RegistrationScope::new(Some("acme"), Some("pkg-a"))
            );
        }
        assert!(current_registration_scope().is_unscoped());
    }
}
