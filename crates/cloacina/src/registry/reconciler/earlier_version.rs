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

use chrono::{DateTime, Utc};
use tracing::{error, info, warn};

use super::{ReconcileResult, RegistryReconciler};
use crate::registry::error::RegistryError;
use crate::registry::types::WorkflowMetadata;

/// A version that a pass unloaded because the registry made another version
/// of its package active.
pub(super) struct ReplacedVersion {
    /// The version, as the reconciler loaded it.
    pub(super) metadata: WorkflowMetadata,
    /// The time just before its unload. A cron fire after it had no schedule.
    pub(super) unloaded_at: DateTime<Utc>,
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
    /// 3. Each cron schedule of the reloaded version keeps the fires since
    ///    the unload.
    // Cognitive complexity 40 (limit 25), 3 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn return_to_earlier_version(
        &self,
        failed: &WorkflowMetadata,
        earlier: ReplacedVersion,
        error: &RegistryError,
        result: &mut ReconcileResult,
    ) -> bool {
        let package = &failed.package_name;
        let earlier_version = &earlier.metadata.version;
        let reason = format!(
            "version {} did not load: {}; the server went back to version {}",
            failed.version, error, earlier_version
        );
        match self
            .registry
            .return_to_earlier_version(failed.id, earlier.metadata.id, &reason)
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

        match self.load_package(earlier.metadata.clone()).await {
            Ok(()) => {
                info!(
                    "Loaded package: {} v{} (in service again)",
                    package, earlier_version
                );
                result.packages_loaded.push(earlier.metadata.id);
                self.keep_cron_fires_since(&earlier).await;
            }
            Err(e) => error!(
                "Package {}: version {} is active again but its load failed; \
                 it is tried again at the next pass: {}",
                package, earlier_version, e
            ),
        }
        true
    }

    /// Keeps the cron fires of a reloaded version since its unload. On a
    /// failure it logs a warning, and the schedule fires at its next time.
    async fn keep_cron_fires_since(&self, earlier: &ReplacedVersion) {
        let Some(registrar) = self.cron_registrar.as_ref() else {
            return;
        };
        let schedule_ids = self
            .loaded_packages
            .read()
            .await
            .get(&earlier.metadata.id)
            .map(|state| state.cron_schedule_ids.clone())
            .unwrap_or_default();
        for schedule_id in schedule_ids {
            if let Err(e) = registrar
                .keep_fires_since(&schedule_id, earlier.unloaded_at)
                .await
            {
                warn!(
                    "Package {} v{}: the fires of schedule '{}' since the unload were not kept: {}",
                    earlier.metadata.package_name, earlier.metadata.version, schedule_id, e
                );
            }
        }
    }
}
