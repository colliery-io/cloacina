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

//! The tasks of earlier package versions, for the runs that started on them
//! (CLOACINA-T-1639).
//!
//! A run ends on the package version that it started with. When another
//! version comes into service, the pass keeps the tasks of the version before
//! it here. Each other part of that version goes out of service: its
//! workflow, triggers, graphs, reactors and schedules. A version leaves this
//! store when no open run has a pin to it.
//!
//! A version that is not in the store loads again from its row, when a task
//! of one of its runs asks for it. This occurs after a restart, and after the
//! store dropped the version to stay in its limit.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use tracing::{info, warn};

use super::{PackageLoadMode, RegistryReconciler};
use crate::Runtime;
use crate::registry::error::RegistryError;
use crate::registry::loader::package_loader::PackageLoader;
use crate::registry::loader::task_registrar::TaskRegistrar;
use crate::registry::traits::LoadSignature;
use crate::registry::types::{WorkflowMetadata, WorkflowPackageId};
use crate::runtime::TaskConstructorFn;
use crate::task::{Task, TaskNamespace};

/// The most earlier versions that a reconciler keeps loaded. Over this limit,
/// the version that no task used for the longest time goes. It loads again when
/// a run needs it.
const MAX_EARLIER_VERSIONS: usize = 16;

/// The slot through which an executor finds the reconciler that loads the
/// packages of its runner. It is empty when the runner has no reconciler.
pub(crate) type ReconcilerSlot = Arc<std::sync::OnceLock<Arc<RegistryReconciler>>>;

/// The tasks of a package version that is not in service.
pub(super) struct EarlierVersion {
    pub(super) metadata: WorkflowMetadata,
    /// The signature that the version passed the load check with.
    pub(super) signature: Option<LoadSignature>,
    tasks: HashMap<TaskNamespace, TaskConstructorFn>,
    last_used: Instant,
}

/// The earlier versions that a reconciler keeps, by package row.
pub(super) type EarlierVersions = HashMap<WorkflowPackageId, EarlierVersion>;

impl RegistryReconciler {
    /// Returns the task `namespace` of the package version `package_id`, for a
    /// run with a pin to that version.
    ///
    /// The version can be the one in service or an earlier one. When this
    /// process does not have it, the function waits for the pass in flight. It
    /// loads the other packages in service first. Then it loads the version
    /// from its row. The load runs on its own task: it goes on when the caller
    /// stops its wait.
    ///
    /// The error is a text for the failure of the task.
    pub(crate) async fn task_of_version(
        self: &Arc<Self>,
        package_id: WorkflowPackageId,
        namespace: &TaskNamespace,
    ) -> Result<Arc<dyn Task>, String> {
        if let Some(task) = self.loaded_task_of_version(package_id, namespace) {
            return Ok(task);
        }
        let this = self.clone();
        let namespace = namespace.clone();
        tokio::spawn(async move {
            let _pass = this.pass_lock.lock().await;
            if let Some(task) = this.loaded_task_of_version(package_id, &namespace) {
                return Ok(task);
            }
            // The versions in service load first. In one Python interpreter,
            // the first import of a vendored library decides its version.
            let not_loaded = this
                .packages_not_loaded()
                .await
                .map_err(|e| e.to_string())?;
            if not_loaded > 0 {
                this.reconcile_pass().await.map_err(|e| e.to_string())?;
                if let Some(task) = this.loaded_task_of_version(package_id, &namespace) {
                    return Ok(task);
                }
            }
            this.load_earlier_version(package_id)
                .await
                .map_err(|e| e.to_string())?;
            this.loaded_task_of_version(package_id, &namespace)
                .ok_or_else(|| "the version has no such task".to_string())
        })
        .await
        .map_err(|e| format!("the load of the version stopped: {e}"))?
    }

    /// The task `namespace` of the version `package_id`, when this process has
    /// it.
    /// The constructor runs after the locks are free: see "Lock order" in the
    /// docs of [`crate::runtime`].
    fn loaded_task_of_version(
        &self,
        package_id: WorkflowPackageId,
        namespace: &TaskNamespace,
    ) -> Option<Arc<dyn Task>> {
        let in_service = self
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.task_constructor_of_version(namespace, package_id));
        let constructor = in_service.or_else(|| {
            let mut versions = self.earlier_versions.lock();
            let version = versions.get_mut(&package_id)?;
            version.last_used = Instant::now();
            version.tasks.get(namespace).cloned()
        })?;
        Some(constructor())
    }

    /// Keeps the tasks of a loaded version, before its unload for another
    /// version. The caller does not use it for a package that left the
    /// registry: a delete does not succeed while an open run has a pin to the
    /// version.
    pub(super) async fn keep_tasks_for_runs(
        &self,
        metadata: &WorkflowMetadata,
        namespaces: &[TaskNamespace],
    ) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        // An agent gets the code of the pinned version from the registry. With
        // no package rows, no run is pinned.
        if self.config.package_load_mode != PackageLoadMode::InProcess
            || !self.registry.keeps_package_rows()
        {
            return;
        }
        let tasks: HashMap<_, _> = namespaces
            .iter()
            .filter_map(|ns| {
                let constructor = runtime.task_constructor_of_version(ns, metadata.id)?;
                Some((ns.clone(), constructor))
            })
            .collect();
        if tasks.is_empty() {
            return;
        }
        let signature = self
            .loaded_signatures
            .read()
            .await
            .get(&metadata.id)
            .cloned();
        self.store_earlier_version(EarlierVersion {
            metadata: metadata.clone(),
            signature,
            tasks,
            last_used: Instant::now(),
        });
    }

    /// Puts a version into the store. Over the limit, the version that no task
    /// used for the longest time goes.
    fn store_earlier_version(&self, version: EarlierVersion) {
        let mut dropped = Vec::new();
        {
            let mut versions = self.earlier_versions.lock();
            dropped.extend(versions.insert(version.metadata.id, version));
            while versions.len() > MAX_EARLIER_VERSIONS {
                let Some(oldest) = versions
                    .iter()
                    .min_by_key(|(_, v)| v.last_used)
                    .map(|(id, _)| *id)
                else {
                    break;
                };
                dropped.extend(versions.remove(&oldest));
            }
        }
        // The constructors drop here, after the lock: see "Lock order" in the
        // docs of `crate::runtime`.
        drop(dropped);
    }

    /// The versions of the store, as `name version`, in order.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn earlier_version_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .earlier_versions
            .lock()
            .values()
            .map(|v| format!("{} {}", v.metadata.package_name, v.metadata.version))
            .collect();
        names.sort();
        names
    }

    /// Takes a version out of the store. Returns `false` when the store does
    /// not have it.
    pub(super) fn drop_earlier_version(&self, package_id: WorkflowPackageId) -> bool {
        let dropped = self.earlier_versions.lock().remove(&package_id);
        dropped.is_some()
    }

    /// Takes out of the store each version with no pin of an open run, and
    /// each version that is in service again. A task that runs now keeps its
    /// code until it ends. When the read of the runs fails, each version stays
    /// until the next pass.
    pub(super) async fn drop_finished_versions(&self) {
        let held: Vec<WorkflowPackageId> = self.earlier_versions.lock().keys().copied().collect();
        if held.is_empty() {
            return;
        }
        let open = match self.registry.versions_with_open_runs(&held).await {
            Ok(open) => open,
            Err(e) => {
                warn!(
                    "Could not read the runs of {} earlier package version(s); they stay \
                     loaded until the next pass: {}",
                    held.len(),
                    e
                );
                return;
            }
        };
        let in_service = self.loaded_packages.read().await;
        for id in held {
            if open.contains(&id) && !in_service.contains_key(&id) {
                continue;
            }
            let dropped = self.earlier_versions.lock().remove(&id);
            if let Some(version) = dropped
                && !in_service.contains_key(&id)
            {
                info!(
                    "Unloaded the tasks of {} v{}: no open run uses that version",
                    version.metadata.package_name, version.metadata.version
                );
            }
        }
    }

    /// Loads the tasks of the version `package_id` from its row into the
    /// store. It registers nothing else of the version.
    ///
    /// The tasks register in a runtime of their own, because the version in
    /// service has the same task names.
    ///
    /// Errors: `RegistryError::RegistrationFailed` when this process runs no
    /// package code, when the version is no longer built, or when a load phase
    /// fails.
    async fn load_earlier_version(
        &self,
        package_id: WorkflowPackageId,
    ) -> Result<(), RegistryError> {
        let failed = |message: &str| RegistryError::RegistrationFailed {
            message: message.to_string(),
        };
        if self.config.package_load_mode != PackageLoadMode::InProcess {
            return Err(failed("this process runs no package code"));
        }
        if self.loaded_packages.read().await.contains_key(&package_id) {
            return Err(failed("the version has no such task"));
        }
        let version = self
            .registry
            .get_workflow_version(package_id)
            .await?
            .ok_or_else(|| failed("the version is no longer built, or was deleted"))?;
        let metadata = version.metadata.clone();
        self.check_load_signature(&metadata, &version.package_data)
            .await?;
        let signature = self.loaded_signatures.write().await.remove(&package_id);

        let runtime = Arc::new(Runtime::empty().scoped_to_tenant(&self.config.default_tenant_id));
        self.with_runtime_of_its_own(runtime.clone())?
            .load_tasks_only(version)
            .await?;
        let tasks: HashMap<_, _> = runtime
            .task_namespaces()
            .into_iter()
            .filter_map(|ns| {
                let constructor = runtime.task_constructor(&ns)?;
                Some((ns, constructor))
            })
            .collect();
        info!(
            "Loaded {} task(s) of {} v{} for the runs that started on that version",
            tasks.len(),
            metadata.package_name,
            metadata.version
        );
        self.store_earlier_version(EarlierVersion {
            metadata,
            signature,
            tasks,
            last_used: Instant::now(),
        });
        Ok(())
    }

    /// A reconciler with the registry and the settings of this one, that loads
    /// into `runtime`. It has no graph scheduler and no registrar. It shares
    /// the open libraries, because no library may close.
    fn with_runtime_of_its_own(&self, runtime: Arc<Runtime>) -> Result<Self, RegistryError> {
        let libraries = self.package_loader.handle_cache();
        let mut own = Self::new(
            self.registry.clone(),
            self.config.clone(),
            self.shutdown_rx.clone(),
        )?
        .with_runtime(runtime);
        own.package_loader = PackageLoader::with_handle_cache(libraries.clone())?;
        own.task_registrar = TaskRegistrar::with_handle_cache(libraries)?;
        Ok(own)
    }
}
