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

use std::collections::{HashMap, HashSet};

use tracing::{debug, error, info, warn};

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
    /// The loads that wait for a trigger of another package.
    waiting: Vec<StagedPackage>,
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
        info!("Reconciler: {} package(s) to load", packages.len());
        for package in packages {
            if !pass.replaced.contains_key(&package.package_name)
                && let Some(earlier) = self.version_before_restart(package).await
            {
                pass.replaced.insert(earlier.package_name.clone(), earlier);
            }
            self.load_in_pass((*package).clone(), pass).await?;
        }
        while let Some((staged, missing)) = self.next_waiting(pass) {
            let metadata = staged.state.metadata.clone();
            let loaded = if missing.is_empty() {
                self.put_into_service(staged).await
            } else {
                self.abandon_load(staged).await;
                Err(Self::missing_triggers_error(&metadata, &missing))
            };
            self.end_load(metadata, loaded, pass).await?;
        }
        Ok(())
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

    /// Loads one package. When its workflow misses a trigger, the load waits
    /// for the end of the pass.
    async fn load_in_pass(
        &self,
        package: WorkflowMetadata,
        pass: &mut PassLoads,
    ) -> Result<(), RegistryError> {
        info!(
            "Reconciler: loading {} v{} (id={})",
            package.package_name, package.version, package.id
        );
        let loaded = match self.stage_package(package.clone()).await {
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
                self.put_into_service(staged).await
            }
            Err(e) => Err(e),
        };
        self.end_load(package, loaded, pass).await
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
            self.record_failed_load(&package, &e.to_string()).await;
        }
        pass.failed.push((package.id, message));
        if let Some(earlier) = earlier {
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
mod tests;
