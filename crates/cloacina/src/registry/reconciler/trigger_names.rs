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

//! One trigger name has one package in a tenant (CLOACINA-T-1632).
//!
//! The reconciler refuses a load when a different package in service has a trigger with
//! the same name, cron or poll. More than one replica can load the two
//! packages, in a different order. So the database decides which package has
//! the name, not the order of the loads in one process:
//!
//! 1. The package whose trigger has the schedule row with that name.
//! 2. With no such row, a package whose last load did not fail.
//! 3. The version that the registry got first.
//!
//! A replica that has the other package loaded takes it out of service. Its
//! load fails in the same way in each replica. It loads when the name is free.

use std::collections::{HashMap, HashSet};

use cloacina_workflow_plugin::TriggerPackageMetadata;

use super::pass_loads::PassLoads;
use super::{RegistryReconciler, TriggerSchedule};
use crate::registry::error::RegistryError;
use crate::registry::types::{WorkflowMetadata, WorkflowPackageId};

/// A package version in service, and the triggers that it declares.
pub(super) struct InService {
    metadata: WorkflowMetadata,
    triggers: Vec<TriggerPackageMetadata>,
}

/// What decides if a version has a trigger name.
#[derive(Clone, Copy)]
struct Claim {
    /// The schedule row with the name is that of its trigger.
    has_row: bool,
    /// Its last load failed.
    failed: bool,
    age: (chrono::DateTime<chrono::Utc>, WorkflowPackageId),
}

impl Claim {
    fn wins_over(self, other: Claim) -> bool {
        if self.has_row != other.has_row {
            return self.has_row;
        }
        if self.failed != other.failed {
            return other.failed;
        }
        // A version that is not in service and has no row holds no name back.
        (self.has_row || !self.failed) && self.age < other.age
    }
}

/// The workflow that a trigger starts. Metadata from before the field has the
/// name of the trigger.
fn target_workflow(trigger: &TriggerPackageMetadata) -> &str {
    if trigger.workflow_name.is_empty() {
        &trigger.name
    } else {
        &trigger.workflow_name
    }
}

/// `a cron trigger for the workflow 'w'`.
fn describe(trigger: &TriggerPackageMetadata) -> String {
    let kind = match trigger.cron_expression {
        Some(_) => "cron",
        None => "poll",
    };
    format!(
        "a {kind} trigger for the workflow '{}'",
        target_workflow(trigger)
    )
}

/// The reason for the refusal of `refused`, whose trigger has the name of a
/// trigger of `holder`.
fn refusal(
    (refused, trigger): (&WorkflowMetadata, &TriggerPackageMetadata),
    (holder, held): (&WorkflowMetadata, &TriggerPackageMetadata),
) -> String {
    format!(
        "the trigger '{}' of package {} v{} ({}) has the same name as a trigger of package {} v{} \
         ({}). A trigger name is unique in a tenant. Change the name in one of the two packages \
         and publish that package again, or delete the package that you do not need",
        trigger.name,
        refused.package_name,
        refused.version,
        describe(trigger),
        holder.package_name,
        holder.version,
        describe(held),
    )
}

/// Refuses a package that has two triggers with one name.
fn check_own_names(
    package: &WorkflowMetadata,
    triggers: &[TriggerPackageMetadata],
) -> Result<(), RegistryError> {
    let mut seen: HashMap<&str, &TriggerPackageMetadata> = HashMap::new();
    for trigger in triggers {
        if let Some(first) = seen.insert(&trigger.name, trigger) {
            return Err(RegistryError::RegistrationFailed {
                message: format!(
                    "package {} v{} has two triggers with the name '{}': {}, and {}. A trigger \
                     name is unique in a tenant. Change one of the names and publish the package \
                     again",
                    package.package_name,
                    package.version,
                    trigger.name,
                    describe(first),
                    describe(trigger),
                ),
            });
        }
    }
    Ok(())
}

impl RegistryReconciler {
    /// Checks that `package` can have the names of its `triggers`. A loaded
    /// package that does not have the right to one of them goes out of service.
    ///
    /// Errors: [`RegistryError::RegistrationFailed`] when two triggers of the
    /// package have one name, or when a different package has a name. Also
    /// when it cannot read the registry or the schedules.
    pub(super) async fn check_trigger_names(
        &self,
        package: &WorkflowMetadata,
        triggers: &[TriggerPackageMetadata],
        pass: &mut PassLoads,
    ) -> Result<(), RegistryError> {
        check_own_names(package, triggers)?;
        if triggers.is_empty() {
            return Ok(());
        }
        let in_service = match &mut pass.in_service {
            Some(in_service) => in_service,
            none => none.insert(self.triggers_in_service().await?),
        };
        {
            // A package with no metadata document shows its triggers when it
            // is loaded.
            let loaded = self.loaded_packages.read().await;
            for other in in_service.iter_mut() {
                if let Some(state) = loaded.get(&other.metadata.id) {
                    other.triggers.clone_from(&state.triggers);
                }
            }
        }
        let pairs: Vec<(&InService, &TriggerPackageMetadata, &TriggerPackageMetadata)> = in_service
            .iter()
            .filter(|other| other.metadata.package_name != package.package_name)
            .flat_map(|other| {
                other.triggers.iter().filter_map(move |theirs| {
                    let ours = triggers.iter().find(|t| t.name == theirs.name)?;
                    Some((other, theirs, ours))
                })
            })
            .collect();
        if pairs.is_empty() {
            return Ok(());
        }

        let names: Vec<String> = pairs.iter().map(|(_, _, t)| t.name.clone()).collect();
        let rows = match &self.cron_registrar {
            Some(registrar) => registrar
                .schedules_of_triggers(&names)
                .await
                .map_err(|message| RegistryError::RegistrationFailed { message })?,
            None => Vec::new(),
        };
        let failed = self.registry.versions_with_load_error().await?;
        let mut losers: HashMap<WorkflowPackageId, String> = HashMap::new();
        for (other, theirs, ours) in pairs {
            let mine = self.claim(package, ours, &rows, &failed).await;
            let other_claim = self.claim(&other.metadata, theirs, &rows, &failed).await;
            if other_claim.wins_over(mine) {
                return Err(RegistryError::RegistrationFailed {
                    message: refusal((package, ours), (&other.metadata, theirs)),
                });
            }
            losers.insert(
                other.metadata.id,
                refusal((&other.metadata, theirs), (package, ours)),
            );
        }
        for (id, reason) in losers {
            self.take_out_of_service(id, reason, pass).await?;
        }
        Ok(())
    }

    /// The versions in service, with the triggers of the metadata document of
    /// each one.
    async fn triggers_in_service(&self) -> Result<Vec<InService>, RegistryError> {
        let mut found = Vec::new();
        for metadata in self.registry.list_workflows().await? {
            let triggers = self.described_triggers(metadata.id).await?;
            found.push(InService { metadata, triggers });
        }
        Ok(found)
    }

    /// The triggers in the metadata document of a version. Empty with no
    /// document.
    pub(super) async fn described_triggers(
        &self,
        id: WorkflowPackageId,
    ) -> Result<Vec<TriggerPackageMetadata>, RegistryError> {
        Ok(self
            .registry
            .get_package_description(id)
            .await?
            .and_then(|stored| stored.document)
            .map(|document| document.triggers)
            .unwrap_or_default())
    }

    async fn claim(
        &self,
        package: &WorkflowMetadata,
        trigger: &TriggerPackageMetadata,
        rows: &[TriggerSchedule],
        failed: &HashSet<WorkflowPackageId>,
    ) -> Claim {
        let row = rows.iter().find(|row| row.trigger_name == trigger.name);
        let has_row = match row {
            None => false,
            Some(row) => {
                (row.cron == trigger.cron_expression.is_some()
                    && row.workflow_name == target_workflow(trigger))
                    // The version before this one had the row, and this pass
                    // unloaded it.
                    || self.replaced_schedules.lock().await.iter().any(|replaced| {
                        replaced.id == row.id && replaced.package_name == package.package_name
                    })
            }
        };
        Claim {
            has_row,
            failed: failed.contains(&package.id),
            age: (package.created_at, package.id),
        }
    }

    /// Unloads a package whose trigger name another package has, and records
    /// `reason` as the error of its load. Does nothing for a package that this
    /// server did not load.
    async fn take_out_of_service(
        &self,
        id: WorkflowPackageId,
        reason: String,
        pass: &mut PassLoads,
    ) -> Result<(), RegistryError> {
        let Some(metadata) = self
            .loaded_packages
            .read()
            .await
            .get(&id)
            .map(|state| state.metadata.clone())
        else {
            return Ok(());
        };
        // Its open runs keep their tasks.
        self.replace_version(id, &HashSet::from([metadata.package_name.as_str()]))
            .await;
        self.unload_package(id).await?;
        self.record_failed_load(&metadata, &reason, false).await;
        pass.loaded.retain(|loaded| *loaded != id);
        pass.unloaded.push(id);
        pass.failed.push((id, reason));
        Ok(())
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests;
