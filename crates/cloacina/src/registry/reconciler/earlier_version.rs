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

use std::collections::HashSet;

use tracing::{error, info, warn};

use super::{ReconcileResult, RegistryReconciler};
use crate::registry::error::RegistryError;
use crate::registry::types::{WorkflowMetadata, WorkflowPackageId};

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

    /// Takes the schedules out of a loaded version before its unload, when
    /// `names_to_load` has its package: another version replaces it in this
    /// pass (CLOACINA-T-1697). Returns the version, or `None` when no version
    /// replaces it.
    ///
    /// The unload then deletes no schedule. A cron fire that comes due
    /// before the next load stays due, and the new version takes it.
    ///
    /// The tasks of the version stay for the runs that started on it
    /// (CLOACINA-T-1639).
    pub(super) async fn replace_version(
        &self,
        package_id: WorkflowPackageId,
        names_to_load: &HashSet<&str>,
    ) -> Option<WorkflowMetadata> {
        let mut loaded = self.loaded_packages.write().await;
        let state = loaded
            .get_mut(&package_id)
            .filter(|state| names_to_load.contains(state.metadata.package_name.as_str()))?;
        let schedule_ids = std::mem::take(&mut state.cron_schedule_ids);
        let metadata = state.metadata.clone();
        let task_namespaces = state.task_namespaces.clone();
        drop(loaded);
        self.keep_tasks_for_runs(&metadata, &task_namespaces).await;
        self.replaced_schedule_ids.lock().await.extend(schedule_ids);
        Some(metadata)
    }

    /// Deletes the schedules of the versions that this pass replaced
    /// (CLOACINA-T-1697). It keeps a schedule that a loaded package holds now.
    /// That package can be the new version, the earlier version after a failed
    /// load, or another package that took the trigger. After a failure, the
    /// schedule stays in the list, so the next pass tries again.
    pub(super) async fn delete_replaced_schedules(&self) {
        let mut replaced = self.replaced_schedule_ids.lock().await;
        let Some(registrar) = self.cron_registrar.as_ref() else {
            return;
        };
        if replaced.is_empty() {
            return;
        }
        let held: HashSet<String> = self
            .loaded_packages
            .read()
            .await
            .values()
            .flat_map(|state| state.cron_schedule_ids.iter().cloned())
            .collect();
        for schedule_id in std::mem::take(&mut *replaced) {
            if held.contains(&schedule_id) {
                continue;
            }
            if let Err(e) = registrar.unregister_cron_workflow(&schedule_id).await {
                warn!(
                    "Could not delete schedule '{}' of a replaced package version: {}; \
                     tried again at the next pass",
                    schedule_id, e
                );
                replaced.push(schedule_id);
            }
        }
    }
}
