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

//! The loads of one reconcile pass.
//!
//! A workflow can subscribe to a trigger of another package. The pass loads
//! the packages in the order of their rows, and that package can come later.
//! So a load that misses only such a trigger waits (CLOACINA-T-1757). It has
//! done each step but the last ones, and nothing else sees it.
//!
//! After the last load of the pass, each one whose triggers are now there goes
//! into service. Then the ones that wait for each other go together. Each
//! other one fails.
//!
//! A computation graph can use a reactor of another package. The graph binds to
//! the reactor in the middle of its load, so a load that misses the reactor
//! cannot stop there and wait. It leaves nothing, and the pass does it again
//! after the last load, when the reactor is there (CLOACINA-T-1767).

use std::collections::{HashMap, HashSet};

use tracing::{debug, error, info, warn};

use super::trigger_names::InService;
use super::{RegistryReconciler, StagedPackage};
use crate::registry::error::RegistryError;
use crate::registry::plugin_interface::{
    built_for_of_error, is_stale_artifact_error, needs_new_build_reason,
};
use crate::registry::types::{WorkflowMetadata, WorkflowPackageId};
use crate::registry::workflow_registry::InterfaceRebuild;

/// What one pass did, and what it has still to do.
#[derive(Default)]
pub(super) struct PassLoads {
    pub(super) loaded: Vec<WorkflowPackageId>,
    pub(super) unloaded: Vec<WorkflowPackageId>,
    pub(super) failed: Vec<(WorkflowPackageId, String)>,
    /// The version that was in service before the pass, by package name. The
    /// pass goes back to it when the load of the new one fails
    /// (CLOACINA-T-1664).
    pub(super) replaced: HashMap<String, WorkflowMetadata>,
    /// The versions in service that have no catalog entry. They do not load
    /// (CLOACINA-T-1782).
    pub(super) before_catalog: HashSet<WorkflowPackageId>,
    /// The loads that wait for a trigger of another package.
    waiting: Vec<StagedPackage>,
    /// The loads that failed because a reactor of another package was not
    /// there.
    no_reactor: Vec<MissedReactor>,
    /// The versions in service and their triggers, from the first load that
    /// reads them.
    pub(super) in_service: Option<Vec<InService>>,
}

/// A load that did not find the reactor of its graph.
struct MissedReactor {
    package: WorkflowMetadata,
    reactor: String,
    /// The error of the load, for a reactor that no package has.
    error: RegistryError,
}

impl RegistryReconciler {
    /// Loads `packages` in their order, then the ones that had to wait.
    ///
    /// Errors: the first failed load, when `continue_on_package_error` is
    /// false. No load waits after that.
    pub(super) async fn load_all(
        &self,
        packages: &[&WorkflowMetadata],
        pass: &mut PassLoads,
    ) -> Result<(), RegistryError> {
        let result = self.load_each(packages, pass).await;
        for staged in std::mem::take(&mut pass.waiting) {
            self.abandon_load(staged).await;
        }
        result
    }

    async fn load_each(
        &self,
        packages: &[&WorkflowMetadata],
        pass: &mut PassLoads,
    ) -> Result<(), RegistryError> {
        // An idle pass runs each few seconds and writes no line
        // (CLOACINA-T-1614).
        if !packages.is_empty() {
            let ids: Vec<_> = packages.iter().map(|p| p.id).collect();
            info!("Reconciler: {} package(s) to load: {:?}", ids.len(), ids);
        }
        for package in packages {
            if !pass.replaced.contains_key(&package.package_name)
                && let Some(earlier) = self.version_before_restart(package).await
            {
                pass.replaced.insert(earlier.package_name.clone(), earlier);
            }
            self.load_in_pass((*package).clone(), pass).await?;
        }
        loop {
            // First each load that can succeed now: it can bring what another
            // one waits for. A load that fails goes back to its earlier
            // version, which can bring it too.
            if let Some(index) = self.reactor_now_there(pass).await {
                let missed = pass.no_reactor.remove(index);
                self.load_in_pass(missed.package, pass).await?;
                continue;
            }
            let ready = pass
                .waiting
                .iter()
                .any(|staged| self.missing_triggers(staged).is_empty());
            if !ready && !pass.no_reactor.is_empty() {
                let missed = pass.no_reactor.remove(0);
                self.end_load(missed.package, Err(missed.error), pass)
                    .await?;
                continue;
            }
            let Some((staged, missing)) = self.next_waiting(pass) else {
                return Ok(());
            };
            let metadata = staged.state.metadata.clone();
            let loaded = if missing.is_empty() {
                self.enter_service(staged, pass).await
            } else {
                self.abandon_load(staged).await;
                Err(Self::missing_triggers_error(&metadata, &missing))
            };
            self.end_load(metadata, loaded, pass).await?;
        }
    }

    /// The first load of `no_reactor` whose reactor the scheduler has now.
    async fn reactor_now_there(&self, pass: &PassLoads) -> Option<usize> {
        let scheduler = self.graph_scheduler.read().await;
        let scheduler = scheduler.as_ref()?;
        for (index, missed) in pass.no_reactor.iter().enumerate() {
            let there = scheduler
                .reactor_accumulator_names(&missed.reactor, self.tenant_scope())
                .await;
            if there.is_some() {
                return Some(index);
            }
        }
        None
    }

    /// Takes the next load that waits, with the triggers that it misses and
    /// that make it fail. The order is:
    /// 1. A load whose triggers are all there now.
    /// 2. A load that misses a trigger that no waiting load has. It fails, and
    ///    its package can go back to a version with a trigger that another
    ///    load waits for.
    /// 3. When there is none, the loads that wait have the triggers of each
    ///    other. Each one can go.
    fn next_waiting(&self, pass: &mut PassLoads) -> Option<(StagedPackage, Vec<String>)> {
        let offered: HashSet<&String> = pass
            .waiting
            .iter()
            .flat_map(|staged| &staged.state.trigger_names)
            .collect();
        let missing: Vec<Vec<String>> = pass
            .waiting
            .iter()
            .map(|staged| self.missing_triggers(staged))
            .collect();
        let ready = missing.iter().position(|names| names.is_empty());
        let fails = missing
            .iter()
            .position(|names| names.iter().any(|name| !offered.contains(name)));
        let (index, missing) = match (ready, fails) {
            (Some(index), _) => (index, Vec::new()),
            (None, Some(index)) => (index, missing[index].clone()),
            (None, None) if missing.is_empty() => return None,
            (None, None) => (0, Vec::new()),
        };
        Some((pass.waiting.remove(index), missing))
    }

    /// Loads one package. When its workflow misses a trigger, or its graph a
    /// reactor, the load waits for the end of the pass.
    async fn load_in_pass(
        &self,
        package: WorkflowMetadata,
        pass: &mut PassLoads,
    ) -> Result<(), RegistryError> {
        info!(
            "Reconciler: loading {} v{} (id={})",
            package.package_name, package.version, package.id
        );
        if pass.before_catalog.contains(&package.id) {
            let error = self.refuse_before_catalog(&package).await;
            return self.end_load(package, Err(error), pass).await;
        }
        let staged = match self.described_triggers(package.id).await {
            Ok(triggers) => match self.check_trigger_names(&package, &triggers, pass).await {
                Ok(()) => self.stage_package(package.clone()).await,
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        };
        let loaded = match staged {
            Ok(staged) => {
                let missing = self.missing_triggers(&staged);
                if !missing.is_empty() {
                    debug!(
                        "Package {} v{} waits for the trigger(s) {:?}",
                        package.package_name, package.version, missing
                    );
                    pass.waiting.push(staged);
                    return Ok(());
                }
                self.enter_service(staged, pass).await
            }
            Err(error) => match self.wait_for_reactor(&package, error, pass) {
                Ok(()) => return Ok(()),
                Err(error) => Err(error),
            },
        };
        self.end_load(package, loaded, pass).await
    }

    /// Puts a load into service, when its trigger names are still free. The
    /// load can have waited, and a package with no metadata document shows its
    /// triggers only now.
    async fn enter_service(
        &self,
        staged: StagedPackage,
        pass: &mut PassLoads,
    ) -> Result<(), RegistryError> {
        let names = self
            .check_trigger_names(&staged.state.metadata, &staged.triggers, pass)
            .await;
        if let Err(e) = names {
            self.abandon_load(staged).await;
            return Err(e);
        }
        self.put_into_service(staged).await
    }

    /// Keeps a load that failed because it missed a reactor for the end of the
    /// pass. Gives each other error back.
    fn wait_for_reactor(
        &self,
        package: &WorkflowMetadata,
        error: RegistryError,
        pass: &mut PassLoads,
    ) -> Result<(), RegistryError> {
        let Some(reactor) = self.missing_reactor.lock().take() else {
            return Err(error);
        };
        debug!(
            "Package {} v{} waits for the reactor '{}'",
            package.package_name, package.version, reactor
        );
        pass.no_reactor.push(MissedReactor {
            package: package.clone(),
            reactor,
            error,
        });
        Ok(())
    }

    /// Records the end of a load in the registry and in `pass`. After a failed
    /// load, the version that was in service before goes back into service
    /// (CLOACINA-T-1664).
    async fn end_load(
        &self,
        package: WorkflowMetadata,
        loaded: Result<(), RegistryError>,
        pass: &mut PassLoads,
    ) -> Result<(), RegistryError> {
        let Err(e) = loaded else {
            self.record_loaded(&package).await;
            info!(
                "Loaded package: {} v{}",
                package.package_name, package.version
            );
            pass.loaded.push(package.id);
            return Ok(());
        };
        let message = format!(
            "Failed to load package {} ({}:{}): {}",
            package.id, package.package_name, package.version, e
        );
        let earlier = match pass.replaced.remove(&package.package_name) {
            Some(earlier) if self.return_to_earlier_version(&package, &earlier, &e).await => {
                Some(earlier)
            }
            _ => None,
        };
        if earlier.is_some() {
            error!("{}", message);
        } else {
            if is_stale_artifact_error(&message) {
                self.request_new_build(&package, &message, &e).await;
            }
            // The compiler describes no version from before the catalog.
            let waits = !pass.before_catalog.contains(&package.id)
                && self.waits_for_document(package.id).await;
            self.record_failed_load(&package, &e.to_string(), waits)
                .await;
        }
        pass.failed.push((package.id, message));
        if let Some(earlier) = earlier {
            pass.in_service = None;
            Box::pin(self.load_in_pass(earlier, pass)).await?;
        }
        if self.config.continue_on_package_error {
            Ok(())
        } else {
            Err(e)
        }
    }

    /// Asks for one rebuild of a version whose library is for another plugin
    /// interface or fidius ABI (CLOACINA-T-0835, CLOACINA-T-1085).
    ///
    /// A rebuild from the kept source can correct it. The registry gives one
    /// rebuild for each package and interface version, and records it on the
    /// row. After it, the row needs a new publish: no process asks again.
    async fn request_new_build(
        &self,
        package: &WorkflowMetadata,
        message: &str,
        error: &RegistryError,
    ) {
        let built_for = built_for_of_error(message);
        let reason = needs_new_build_reason(
            built_for,
            &format!("the rebuilt library still fails to load: {error}"),
        );
        let result = self
            .registry
            .request_interface_rebuild(package.id, built_for, &reason)
            .await;
        let what = match result {
            Ok(InterfaceRebuild::Requested) => {
                "was built for another plugin interface or fidius ABI; asked for one rebuild \
                 from its kept source"
                    .to_string()
            }
            Ok(InterfaceRebuild::Marked) => format!("needs a new publish: {reason}"),
            Ok(InterfaceRebuild::Unchanged) => {
                debug!(
                    "Stale library of {} v{}, but this registry cannot schedule a rebuild",
                    package.package_name, package.version
                );
                return;
            }
            Err(e) => format!("has a stale library, and its rebuild was not recorded: {e}"),
        };
        warn!(
            "Package {} v{} {}",
            package.package_name, package.version, what
        );
    }
}

#[cfg(all(test, feature = "sqlite"))]
pub(super) mod tests;
