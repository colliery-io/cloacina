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

//! The return to the earlier version of a package after the load of a new
//! version failed (CLOACINA-T-1664).
//!
//! The registry has one active version of a package. When another version
//! becomes active, a pass unloads the loaded one and loads the new one. When
//! that load fails, the pass asks the registry to go back, and loads the
//! earlier version again. So the workflow stays in service.
//!
//! The schedules of the replaced version stay until the end of the pass
//! (CLOACINA-T-1697). The version that loads next takes them, with the fires
//! that are due.

use std::collections::{HashMap, HashSet};

use tracing::{debug, error, info, warn};

use super::{ReconcileResult, RegistryReconciler};
use crate::registry::error::RegistryError;
use crate::registry::types::{WorkflowMetadata, WorkflowPackageId};

/// A schedule of a package version that a pass unloaded.
pub(super) struct ReplacedSchedule {
    pub(super) id: String,
    pub(super) package_name: String,
}

impl RegistryReconciler {
    /// Goes back to `earlier` after the load of `failed` failed with `error`.
    /// Returns `true` when the registry went back: `failed` is then no
    /// longer the active version of its package.
    ///
    /// The steps, in order:
    /// 1. The registry retires `failed` with the reason and makes `earlier`
    ///    active again, in one transaction. When it changes nothing, this
    ///    function stops: another replica went back, or the registry cannot.
    /// 2. The pass loads `earlier` again and adds it to the loaded packages
    ///    of `result`. When this load fails, the next pass tries it again,
    ///    as for each active version.
    // Cognitive complexity 40 (limit 25), 3 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn return_to_earlier_version(
        &self,
        failed: &WorkflowMetadata,
        earlier: WorkflowMetadata,
        error: &RegistryError,
        result: &mut ReconcileResult,
    ) -> bool {
        let package = &failed.package_name;
        let earlier_version = &earlier.version;
        let reason = format!(
            "version {} did not load: {}; the server went back to version {}",
            failed.version, error, earlier_version
        );
        match self
            .registry
            .return_to_earlier_version(failed.id, earlier.id, &reason)
            .await
        {
            Ok(true) => warn!("Package {}: {}", package, reason),
            Ok(false) => {
                info!(
                    "Package {}: version {} did not load, and the registry did not go back to \
                     version {} for this pass; the next pass loads the version that is active",
                    package, failed.version, earlier_version
                );
                return false;
            }
            Err(e) => {
                warn!(
                    "Package {}: version {} did not load, and the return to version {} failed: {}",
                    package, failed.version, earlier_version, e
                );
                return false;
            }
        }

        match self.load_package(earlier.clone()).await {
            Ok(()) => {
                self.record_loaded(&earlier).await;
                info!(
                    "Loaded package: {} v{} (in service again)",
                    package, earlier_version
                );
                result.packages_loaded.push(earlier.id);
            }
            Err(e) => {
                error!(
                    "Package {}: version {} is active again but its load failed",
                    package, earlier_version
                );
                self.record_failed_load(&earlier, &e.to_string()).await;
            }
        }
        true
    }

    /// Keeps the tasks of a loaded version for the runs that started on it
    /// (CLOACINA-T-1639). It does so before the unload, when `names_to_load`
    /// has the package: another version replaces this one in the pass. Returns
    /// the version, or `None` when no version replaces it.
    pub(super) async fn replace_version(
        &self,
        package_id: WorkflowPackageId,
        names_to_load: &HashSet<&str>,
    ) -> Option<WorkflowMetadata> {
        let loaded = self.loaded_packages.read().await;
        let state = loaded
            .get(&package_id)
            .filter(|state| names_to_load.contains(state.metadata.package_name.as_str()))?;
        let metadata = state.metadata.clone();
        let task_namespaces = state.task_namespaces.clone();
        drop(loaded);
        self.keep_tasks_for_runs(&metadata, &task_namespaces).await;
        Some(metadata)
    }

    /// Deletes the schedules of the unloaded versions that no version in
    /// service uses, at the end of a pass (CLOACINA-T-1697).
    ///
    /// A schedule that a loaded package holds stays. That package can be the
    /// new version, the earlier version after a failed load, or another
    /// package that took the trigger. For each other schedule, the registry
    /// decides, not the memory of this process (CLOACINA-T-1755). When it has
    /// a version of the package in service that this process has not loaded,
    /// the schedule stays in the list for the next pass. It also stays after a
    /// failure.
    pub(super) async fn delete_replaced_schedules(&self) {
        let mut replaced = self.replaced_schedules.lock().await;
        let Some(registrar) = self.cron_registrar.as_ref() else {
            return;
        };
        if replaced.is_empty() {
            return;
        }
        let mut held: HashSet<String> = HashSet::new();
        let mut versions: HashMap<String, Vec<WorkflowPackageId>> = HashMap::new();
        for (id, state) in self.loaded_packages.read().await.iter() {
            held.extend(state.schedule_ids.iter().cloned());
            versions
                .entry(state.metadata.package_name.clone())
                .or_default()
                .push(*id);
        }
        for schedule in std::mem::take(&mut *replaced) {
            if held.contains(&schedule.id) {
                continue;
            }
            // With no package rows, this process is the only one.
            let deleted = if self.registry.keeps_package_rows() {
                registrar
                    .unregister_replaced_schedule(
                        &schedule.id,
                        &schedule.package_name,
                        versions
                            .get(&schedule.package_name)
                            .map_or(&[], Vec::as_slice),
                    )
                    .await
            } else {
                registrar
                    .unregister_cron_workflow(&schedule.id)
                    .await
                    .map(|()| true)
            };
            match deleted {
                Ok(true) => {}
                Ok(false) => {
                    debug!(
                        "Schedule '{}' stays: package {} has a version in service that is not \
                         loaded here",
                        schedule.id, schedule.package_name
                    );
                    replaced.push(schedule);
                }
                Err(e) => {
                    warn!(
                        "Could not delete schedule '{}' of an unloaded version of package {}: \
                         {}; tried again at the next pass",
                        schedule.id, schedule.package_name, e
                    );
                    replaced.push(schedule);
                }
            }
        }
    }
}
