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

//! The loads that failed (CLOACINA-T-1665): what the registry records about
//! them, and when the reconciler tries them again.
//!
//! The cause of a failed load can pass, or stay. For example, a publisher
//! package can load later, but a condition that does not parse stays. The error
//! does not tell which. So each failure of a version doubles the time to its
//! next try, up to [`MAX_RETRY_DELAY`].

use std::collections::HashSet;
use std::time::{Duration, Instant};

use tracing::{debug, error, warn};

use super::earlier_version::ReplacedSchedule;
use super::pass_loads::PassLoads;
use super::{PackageLoadMode, RegistryReconciler};
use crate::registry::types::{WorkflowMetadata, WorkflowPackageId};

/// The longest time between two tries of a load that fails.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(300);

/// A version whose last load here failed.
pub(super) struct FailedLoad {
    reason: String,
    failures: u32,
    next_try: Instant,
}

impl RegistryReconciler {
    /// Removes from `to_load` each version whose last load failed and whose
    /// next try is not due. `in_registry` has the versions in service: the
    /// record of each other version goes.
    ///
    /// A version with no error in the registry is due. A person activated it,
    /// or another server loaded it.
    pub(super) async fn keep_due_loads(
        &self,
        to_load: &mut Vec<WorkflowPackageId>,
        in_registry: &HashSet<WorkflowPackageId>,
    ) {
        {
            let mut failed = self.failed_loads.write().await;
            failed.retain(|id, _| in_registry.contains(id));
            if failed.is_empty() {
                return;
            }
        }
        let with_error = match self.registry.versions_with_load_error().await {
            Ok(ids) => Some(ids),
            Err(e) => {
                debug!("could not read the load errors of the packages: {e}");
                None
            }
        };
        let failed = self.failed_loads.read().await;
        let now = Instant::now();
        to_load.retain(|id| {
            failed.get(id).is_none_or(|load| {
                now >= load.next_try || with_error.as_ref().is_some_and(|ids| !ids.contains(id))
            })
        });
    }

    /// Records that a version loaded here. Each version whose load failed is
    /// then due: this one can be the publisher that it waits for.
    pub(super) async fn record_loaded(&self, metadata: &WorkflowMetadata) {
        self.failed_loads.write().await.remove(&metadata.id);
        self.make_failed_loads_due().await;
        self.write_load(metadata, None).await;
    }

    /// Makes the next pass try each failed load again.
    pub(super) async fn make_failed_loads_due(&self) {
        let now = Instant::now();
        for load in self.failed_loads.write().await.values_mut() {
            load.next_try = now;
        }
    }

    /// Records that the load of a version failed here with `reason`, and
    /// sets the time of its next try. The registry gets the reason, but not
    /// for a version that waits for its metadata document.
    ///
    /// It logs an error for the first failure and for a new reason only.
    pub(super) async fn record_failed_load(
        &self,
        metadata: &WorkflowMetadata,
        reason: &str,
        pass: &PassLoads,
    ) {
        let waits = self.waits_for_document(metadata.id, pass).await;
        {
            let mut failed = self.failed_loads.write().await;
            let before = failed.remove(&metadata.id);
            let known = before.as_ref().is_some_and(|load| load.reason == reason);
            let failures = before.map_or(0, |load| load.failures) + 1;
            let delay = if waits {
                Duration::ZERO
            } else {
                retry_delay(self.config.reconcile_interval, failures)
            };
            if known {
                debug!(
                    "Package {} v{} does not load, try {}; the next try is in {:?}: {}",
                    metadata.package_name, metadata.version, failures, delay, reason
                );
            } else {
                error!(
                    "Failed to load package {} v{} ({}); the next try is in {:?}: {}",
                    metadata.package_name, metadata.version, metadata.id, delay, reason
                );
            }
            failed.insert(
                metadata.id,
                FailedLoad {
                    reason: reason.to_string(),
                    failures,
                    next_try: Instant::now() + delay,
                },
            );
        }
        if !waits {
            self.write_load(metadata, Some(reason)).await;
        }
    }

    /// Writes the result of a load to the registry. A failure of the write
    /// gives a warning: the load itself does not change.
    async fn write_load(&self, metadata: &WorkflowMetadata, error: Option<&str>) {
        if let Err(e) = self.registry.record_load(metadata.id, error).await {
            warn!(
                "Package {} v{}: the result of its load was not recorded: {}",
                metadata.package_name, metadata.version, e
            );
        }
    }

    /// Tells if a version waits for the compiler to describe it. A server
    /// that loads packages from their metadata does not load it before that.
    /// The compiler describes no version from before the catalog.
    async fn waits_for_document(&self, package_id: WorkflowPackageId, pass: &PassLoads) -> bool {
        self.config.package_load_mode == PackageLoadMode::MetadataOnly
            && !pass.before_catalog.contains(&package_id)
            && matches!(
                self.registry.get_package_description(package_id).await,
                Ok(Some(stored)) if stored.document.is_none() && stored.describe_error.is_none()
            )
    }

    /// The version that was in service before `metadata`, when this process
    /// did not load it. The process then started between the build of
    /// `metadata` and its first load.
    ///
    /// The schedules of the triggers of that version then leave it, as in an
    /// unload. The new version takes the ones that it
    /// declares, and the end of the pass deletes the others.
    pub(super) async fn version_before_restart(
        &self,
        metadata: &WorkflowMetadata,
    ) -> Option<WorkflowMetadata> {
        let earlier = match self.registry.version_in_service_before(metadata.id).await {
            Ok(earlier) => earlier?,
            Err(e) => {
                warn!(
                    "Package {}: could not read the version before {}: {}",
                    metadata.package_name, metadata.version, e
                );
                return None;
            }
        };
        if let Some(registrar) = &self.cron_registrar
            && let Ok(Some(stored)) = self.registry.get_package_description(earlier.id).await
            && let Some(document) = stored.document
        {
            let triggers: Vec<String> = document.triggers.into_iter().map(|t| t.name).collect();
            match registrar.schedules_of_triggers(&triggers).await {
                Ok(rows) => self
                    .replaced_schedules
                    .lock()
                    .await
                    .extend(rows.into_iter().map(|row| ReplacedSchedule {
                        id: row.id,
                        package_name: earlier.package_name.clone(),
                    })),
                Err(e) => warn!(
                    "Package {}: could not read the schedules of version {}: {}",
                    earlier.package_name, earlier.version, e
                ),
            }
        }
        Some(earlier)
    }
}

/// The time from the failure number `failures` to the next try: the interval
/// of the passes, doubled for each failure before it.
fn retry_delay(interval: Duration, failures: u32) -> Duration {
    interval
        .saturating_mul(2u32.saturating_pow(failures.saturating_sub(1)))
        .min(MAX_RETRY_DELAY.max(interval))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_failure_doubles_the_delay_up_to_the_limit() {
        let interval = Duration::from_secs(5);
        let delays: Vec<u64> = (1..=8)
            .map(|n| retry_delay(interval, n).as_secs())
            .collect();
        assert_eq!(delays, [5, 10, 20, 40, 80, 160, 300, 300]);
        assert_eq!(retry_delay(interval, u32::MAX).as_secs(), 300);
        // An interval over the limit stays the delay.
        assert_eq!(retry_delay(Duration::from_secs(900), 3).as_secs(), 900);
    }
}
