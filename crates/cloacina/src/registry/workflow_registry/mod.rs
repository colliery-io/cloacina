/*
 *  Copyright 2025-2026 Colliery Software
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

//! The complete implementation of the workflow registry.
//!
//! `WorkflowRegistryImpl` joins the parts of the registry into one system for
//! packaged workflows: storage, loading, validation and task registration.

#[macro_use]
mod database;
pub mod filesystem;
mod upload;

pub use database::{
    BuildQueueStats, ClaimedBuild, InspectedPackage, InterfaceCheck, InterfaceRebuild,
    InterfaceStatus, LoadState, PackageNeedingNewBuild, PackageVersionDelete, PinnedPackage,
    ReconcilerStats, StoredDescription, UndescribedPackage, build_queue_stats, building_build_ids,
    claim_next_build, fail_building_build, maintenance_build_limits, oldest_pending_build_at,
    reconciler_stats, release_build,
};

pub use upload::{PublishedPackage, check_archive, check_version};

use async_trait::async_trait;
use fidius_catalog::{CatalogError, Digest};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Weak};
use uuid::Uuid;

use crate::database::Database;
use crate::dispatcher::Dispatcher;
use crate::registry::error::RegistryError;
use crate::registry::loader::TaskRegistrar;
use crate::registry::traits::{
    LoadSignature, LoadSignatureRefusal, RegistryStorage, WorkflowRegistry,
};
use crate::registry::types::{
    LoadedWorkflow, WorkflowMetadata, WorkflowPackageId, WorkflowSourceFile,
};
use crate::security::{Author, AuthorTrust, VerificationError};
use crate::task::TaskNamespace;

/// The size limit of one file when the registry extracts source for display
/// (CLOACINA-T-0750). The registry leaves out a larger file, and the API does
/// not send it. Workflow source files are small. A generous limit stops a
/// bad archive from making a very large response.
const MAX_SOURCE_FILE_BYTES: u64 = 1024 * 1024;

/// The complete implementation of the workflow registry.
///
/// It joins a storage backend, package loading, validation and task
/// registration. It manages packaged workflows through their full life.
pub struct WorkflowRegistryImpl<S: RegistryStorage> {
    /// The storage backend of the binary data
    pub(super) storage: S,
    /// The database that stores the metadata
    pub(super) database: Database,
    /// The task registrar for the global task registry
    registrar: TaskRegistrar,
    /// A map from a package ID to its registered task namespaces, for cleanup
    pub(super) loaded_packages: HashMap<Uuid, Vec<TaskNamespace>>,
    /// CLOACINA-T-1372: when `true`, the registration refuses a package
    /// whose `[metadata] source` has `dirty = true`.
    refuse_dirty: bool,
    /// CLOACINA-T-1485: the operator's default and cap of the build limits.
    /// `None`: no cap; the registry checks only that `[metadata.build]` reads.
    build_policy: Option<cloacina_workflow_plugin::BuildPolicy>,
    /// CLOACINA-T-1748: gets the dispatches that a cancel of the runs of a
    /// package ended. `None`: this process sends no task out. Weak: the
    /// executor of the dispatcher holds the reconciler, which holds this
    /// registry.
    dispatcher: Option<Weak<dyn Dispatcher>>,
    /// Who can sign a package that this registry takes, and if it needs a
    /// signature.
    author_trust: AuthorTrust,
}

/// How many runs of a package one transaction cancels. Other writers wait for
/// one batch at most.
const CANCEL_BATCH: usize = 50;

impl<S: RegistryStorage> WorkflowRegistryImpl<S> {
    /// CLOACINA-T-1748: the dispatcher of the runner. The cancel of the runs
    /// of a package gives it the dispatches that must stop.
    /// The registry does not keep the dispatcher alive.
    pub fn with_dispatcher(mut self, dispatcher: Option<&Arc<dyn Dispatcher>>) -> Self {
        self.dispatcher = dispatcher.map(Arc::downgrade);
        self
    }

    /// CLOACINA-T-1372: makes the registration refuse a package from a
    /// working tree with uncommitted changes (`[metadata] source` with
    /// `dirty = true`). It is off by default. The server sets it from the
    /// setting `refuse_dirty_packages` of the tenant.
    pub fn refuse_dirty_packages(mut self, refuse: bool) -> Self {
        self.refuse_dirty = refuse;
        self
    }

    /// Refuses at registration a package whose `[metadata.build]` asks for
    /// more than the cap of `policy`, or whose build request is above its
    /// limit (CLOACINA-T-1485). The server sets the policy when it runs tenant
    /// builds.
    pub fn build_policy(mut self, policy: Option<cloacina_workflow_plugin::BuildPolicy>) -> Self {
        self.build_policy = policy;
        self
    }

    /// Sets who can sign a package that this registry takes, and if a package
    /// needs a signature (CLOACINA-T-1780). With no call, a package needs none,
    /// and the registry refuses each signed package, because it trusts no key.
    pub fn author_trust(mut self, trust: AuthorTrust) -> Self {
        self.author_trust = trust;
        self
    }

    /// Creates a workflow registry implementation.
    ///
    /// # Arguments
    ///
    /// * `storage` - The storage backend of the binary workflow data
    /// * `database` - The database that stores the metadata
    ///
    /// # Returns
    ///
    /// * `Ok(WorkflowRegistryImpl)` - The new registry
    /// * `Err(RegistryError)` - The creation failed
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Loader` when the task registrar cannot make its
    /// temporary directory.
    pub fn new(storage: S, database: Database) -> Result<Self, RegistryError> {
        let registrar = TaskRegistrar::new().map_err(RegistryError::Loader)?;

        let author_trust = AuthorTrust {
            org_ids: Vec::new(),
            database: database.clone(),
            required: false,
        };
        Ok(Self {
            storage,
            database,
            registrar,
            loaded_packages: HashMap::new(),
            refuse_dirty: false,
            build_policy: None,
            dispatcher: None,
            author_trust,
        })
    }

    /// `true` when the package has a bundled native provider
    /// (CLOACINA-T-1734). The library of such a provider loads only on an agent
    /// with the plugin interface of the build.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the query fails.
    pub async fn has_native_provider(&self, package_id: Uuid) -> Result<bool, RegistryError> {
        crate::dal::DAL::new(self.database.clone())
            .workflow_packages()
            .has_native_provider(package_id)
            .await
    }

    /// Stores the constructor providers that a build packed for a package
    /// (CLOACINA-T-0836). Each provider gets one `package_providers` row. The
    /// row holds the packed `.cloacina` archive that the reconciler unpacks
    /// at load. The compiler calls it after a successful build that found
    /// provider references. `providers` is
    /// `(provider_name, provider_version, runtime, archive_bytes)`, and
    /// `runtime` is `"wasm"` or `"native"`.
    ///
    /// CLOACINA-T-0908: `target_triple` is `None` for the PRIMARY compile. It
    /// is `Some(triple)` for the rebuild of a compiler for one target. The
    /// rows of a triple sit beside the primary rows. Thus a compile for a
    /// second architecture never writes over the primary.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the write of a provider row fails.
    pub async fn store_package_providers(
        &self,
        package_name: &str,
        version: &str,
        target_triple: Option<&str>,
        providers: Vec<(String, String, String, Vec<u8>)>,
    ) -> Result<(), RegistryError> {
        use sha2::{Digest, Sha256};
        let dal = crate::dal::DAL::new(self.database.clone());
        for (provider_name, provider_version, runtime, archive) in providers {
            let mut hasher = Sha256::new();
            hasher.update(&archive);
            let content_hash = hex::encode(hasher.finalize());
            dal.workflow_packages()
                .upsert_provider(
                    package_name,
                    version,
                    None,
                    &provider_name,
                    &provider_version,
                    &content_hash,
                    archive,
                    &runtime,
                    target_triple,
                )
                .await?;
        }
        Ok(())
    }

    /// CLOACINA-T-1073: stores what a compiler vendored for a Python package
    /// version. `sets` holds one archive for each platform. They replace the
    /// sets of the version. `python_platforms` names the platforms where the
    /// package can run. The registry writes it to the metadata of the row,
    /// for dispatch.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the write of the vendored sets or of the
    /// platforms fails.
    pub async fn store_python_vendor(
        &self,
        package_id: Uuid,
        package_name: &str,
        version: &str,
        sets: Vec<(String, Vec<u8>)>,
        python_platforms: Option<Vec<String>>,
    ) -> Result<(), RegistryError> {
        use sha2::{Digest, Sha256};
        let dal = crate::dal::DAL::new(self.database.clone());
        let rows = sets
            .into_iter()
            .map(|(platform, archive)| {
                let mut hasher = Sha256::new();
                hasher.update(&archive);
                (platform, hex::encode(hasher.finalize()), archive)
            })
            .collect();
        dal.workflow_packages()
            .replace_python_vendor_artifacts(package_name, version, rows)
            .await?;
        dal.workflow_packages()
            .set_python_platforms(package_id, python_platforms)
            .await
    }

    /// CLOACINA-T-1073: removes the vendored sets of a Python package
    /// version. It is for a build that vendors nothing: the package has its
    /// own `vendor/`, or no dependencies. A set of an earlier upload of the
    /// same version must not reach a loader. The metadata of the row does not
    /// change.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the write of the vendored sets fails.
    pub async fn clear_python_vendor(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<(), RegistryError> {
        let dal = crate::dal::DAL::new(self.database.clone());
        dal.workflow_packages()
            .replace_python_vendor_artifacts(package_name, version, Vec::new())
            .await
    }

    /// CLOACINA-T-1073: the platforms of the vendored sets that a compiler
    /// stored for a Python package version.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the database query fails.
    pub async fn python_vendor_platforms(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<Vec<String>, RegistryError> {
        let dal = crate::dal::DAL::new(self.database.clone());
        dal.workflow_packages()
            .python_vendor_platforms(package_name, version)
            .await
    }

    // ========================================================================
    // Public convenience methods for tests and direct usage
    // ========================================================================

    /// Registers a workflow package. It is an alias of the trait method
    /// `register_workflow`, and does the same.
    ///
    /// # Errors
    ///
    /// Returns the errors of `register_workflow`.
    pub async fn register_workflow_package(
        &mut self,
        package_data: Vec<u8>,
    ) -> Result<Uuid, RegistryError> {
        // Use the trait implementation directly
        WorkflowRegistry::register_workflow(self, package_data).await
    }

    /// Gets the source archive bytes of a package that the compiler claimed.
    /// This method does *not* filter by `build_status = 'success'`, as
    /// `get_workflow_package_by_id` does. The compiler must read the source
    /// of rows in the `building` state, and the filter of the reconciler
    /// hides them. The method still leaves out superseded rows.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the read of the row or of the storage
    /// fails. Returns `RegistryError::Internal` when the row exists but the
    /// storage has no archive.
    pub async fn get_source_for_build(
        &self,
        package_id: Uuid,
    ) -> Result<Option<(WorkflowMetadata, Vec<u8>)>, RegistryError> {
        let Some(ins) = self.inspect_package_by_id(package_id).await? else {
            return Ok(None);
        };
        let archive = self.read_archive(&ins.content_hash, &ins.metadata).await?;
        Ok(Some((ins.metadata, archive)))
    }

    /// Extracts the source files that a person can read from the kept
    /// `.cloacina` archive of a package, for read-only display (CLOACINA-T-0750).
    ///
    /// The registry storage always keeps the original source tree, whatever
    /// the build status. The compiler unpacks it to build. Thus this method
    /// also works for `building` and `failed` rows, not only `success`.
    ///
    /// It unpacks the archive in a temporary directory. It returns each UTF-8
    /// text file: the path from the source root, and the contents. It skips
    /// binary files and files larger than `MAX_SOURCE_FILE_BYTES`. Returns
    /// `None` when no package for `package_id` exists.
    ///
    /// # Errors
    ///
    /// Returns the errors of `get_source_for_build`. Returns
    /// `RegistryError::Internal` when the extraction task panics, or when the
    /// function cannot make the temporary files. Returns `RegistryError::ValidationError`
    /// when the archive does not unpack.
    pub async fn get_workflow_source(
        &self,
        package_id: Uuid,
    ) -> Result<Option<(WorkflowMetadata, Vec<WorkflowSourceFile>)>, RegistryError> {
        let (metadata, archive_bytes) = match self.get_source_for_build(package_id).await? {
            Some(pair) => pair,
            None => return Ok(None),
        };

        // Unpacking (bzip2 + tar + filesystem walk) is blocking work; keep it
        // off the async runtime's worker threads.
        let files = tokio::task::spawn_blocking(move || extract_source_files(&archive_bytes))
            .await
            .map_err(|e| {
                RegistryError::Internal(format!("source extraction task panicked: {}", e))
            })??;

        Ok(Some((metadata, files)))
    }

    /// Tells if the workflow with the name `name` (its executable
    /// `workflow_name` or its `package_name`) has its pause flag set
    /// (CLOACINA-T-0749). An unknown workflow counts as not paused. The executor
    /// then finds the name or reports "not found". The execute chokepoint uses
    /// it to refuse new executions.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the list of the workflows fails.
    pub async fn is_workflow_paused(&self, name: &str) -> Result<bool, RegistryError> {
        let workflows = self.list_workflows().await?;
        Ok(workflows
            .into_iter()
            .find(|w| w.workflow_name == name || w.package_name == name)
            .map(|w| w.paused)
            .unwrap_or(false))
    }

    /// The declared input params of the workflow with the name `name` (its
    /// `workflow_name` or its `package_name`). Empty when the workflow is
    /// unknown or declares none (COLLIERY-I-0127). The execute chokepoint
    /// validates the given context against these params.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the list of the workflows fails.
    pub async fn get_workflow_declared_params(
        &self,
        name: &str,
    ) -> Result<Vec<cloacina_api_types::InputSlot>, RegistryError> {
        let workflows = self.list_workflows().await?;
        Ok(workflows
            .into_iter()
            .find(|w| w.workflow_name == name || w.package_name == name)
            .map(|w| w.declared_params)
            .unwrap_or_default())
    }

    /// Tells if the registry of THIS tenant holds a workflow with the name
    /// `name` (its `workflow_name` or its `package_name`) (CLOACINA-T-0901).
    /// The execute chokepoint uses it to refuse an execution across tenants.
    /// A tenant must not run a workflow that it never installed. Another
    /// tenant can load the same name into the shared `Runtime` of the
    /// process, and that must not be enough.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the list of the workflows fails.
    pub async fn workflow_exists(&self, name: &str) -> Result<bool, RegistryError> {
        let workflows = self.list_workflows().await?;
        Ok(workflows
            .iter()
            .any(|w| w.workflow_name == name || w.package_name == name))
    }

    /// Why the last load of the workflow with the name `name` (its
    /// `workflow_name` or its `package_name`) failed (CLOACINA-T-1665). `None`
    /// when it passed, or when this registry does not hold the workflow.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when a read of the registry fails.
    pub async fn load_error_of_workflow(
        &self,
        name: &str,
    ) -> Result<Option<String>, RegistryError> {
        let workflows = self.list_workflows().await?;
        let Some(workflow) = workflows
            .iter()
            .find(|w| w.workflow_name == name || w.package_name == name)
        else {
            return Ok(None);
        };
        Ok(self
            .load_states()
            .await?
            .remove(&workflow.id)
            .and_then(|state| state.load_error))
    }

    /// The package of the workflow with the name `name` (its `workflow_name`
    /// or its `package_name`). `None` when this registry does not hold it
    /// (CLOACINA-T-1134).
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the list of the workflows fails.
    pub async fn package_of_workflow(&self, name: &str) -> Result<Option<String>, RegistryError> {
        let workflows = self.list_workflows().await?;
        Ok(workflows
            .into_iter()
            .find(|w| w.workflow_name == name || w.package_name == name)
            .map(|w| w.package_name))
    }

    /// The names of the workflows that subscribe to `trigger_name` through
    /// `#[workflow(triggers = […])]` (CLOACINA-T-0777). A manual fire of the
    /// trigger fires all of them. The schedules table holds only the primary
    /// `on` workflow of the trigger. A subscription can be in another package,
    /// so this method reads the subscriptions from the package metadata.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the list of the workflows fails.
    pub async fn find_trigger_subscribers(
        &self,
        trigger_name: &str,
    ) -> Result<Vec<String>, RegistryError> {
        let workflows = self.list_workflows().await?;
        let mut seen = std::collections::HashSet::new();
        Ok(workflows
            .into_iter()
            .filter(|w| w.workflow_triggers.iter().any(|t| t == trigger_name))
            .map(|w| w.workflow_name)
            .filter(|name| seen.insert(name.clone()))
            .collect())
    }

    /// The declared input slots of a surface other than a workflow
    /// (`kind` = `"graph"` / `"reactor"` / `"accumulator"`) with the name
    /// `name`. The method scans all registered packages. Empty when the
    /// surface is unknown or declares no typed interface (COLLIERY-I-0127
    /// CLOACINA-T-0758). The fire and inject endpoints of the operator validate
    /// payloads against these slots (Task E).
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the list of the workflows fails.
    pub async fn find_surface_input_slots(
        &self,
        kind: &str,
        name: &str,
    ) -> Result<Vec<cloacina_api_types::InputSlot>, RegistryError> {
        let workflows = self.list_workflows().await?;
        for w in workflows {
            for surface in w.declared_surfaces {
                if surface.kind == kind && surface.name == name {
                    return Ok(surface.slots);
                }
            }
        }
        Ok(Vec::new())
    }

    /// The `package_name` of the registered package that declares the surface
    /// (`kind` = `"graph"` / `"reactor"` / `"accumulator"`) with the name
    /// `name` (CLOACINA-T-0773). The method scans all registered packages. The
    /// graph health endpoint uses it to tell the UI which package source
    /// defines the nodes of a graph. The node code is then one `…/source`
    /// fetch away. `None` when no package declares the surface (e.g. a graph
    /// with no typed interface). A match on the reactor or on any accumulator
    /// gives the package.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the list of the workflows fails.
    pub async fn find_package_for_surface(
        &self,
        kind: &str,
        name: &str,
    ) -> Result<Option<String>, RegistryError> {
        let workflows = self.list_workflows().await?;
        for w in workflows {
            for surface in &w.declared_surfaces {
                if surface.kind == kind && surface.name == name {
                    return Ok(Some(w.package_name.clone()));
                }
            }
        }
        Ok(None)
    }

    /// The declared input slot of the accumulator with the name `name`
    /// (COLLIERY-I-0127 CLOACINA-T-0758). The graph or reactor surface holds the boundary
    /// type of an accumulator as a slot for each source. Thus this method
    /// scans the slots of all surfaces for a matching name. `None` when the
    /// accumulator is unknown or has no type. The accumulator inject endpoint
    /// validates the pushed event against this slot (Task E).
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the list of the workflows fails.
    pub async fn find_accumulator_input_slot(
        &self,
        name: &str,
    ) -> Result<Option<cloacina_api_types::InputSlot>, RegistryError> {
        let workflows = self.list_workflows().await?;
        for w in workflows {
            for surface in w.declared_surfaces {
                if let Some(slot) = surface.slots.into_iter().find(|s| s.name == name) {
                    return Ok(Some(slot));
                }
            }
        }
        Ok(None)
    }

    /// Pauses or resumes the workflow with the name `name` (CLOACINA-T-0749).
    /// It finds `name` in the list of active packages (by `workflow_name` or
    /// `package_name`) and sets its `paused` flag. Returns the ID of the
    /// package, or `None` when no active workflow matches. The flag holds for
    /// the versions that come after (CLOACINA-T-1698).
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the list of the workflows or the update of
    /// the flag fails.
    pub async fn set_workflow_paused(
        &self,
        name: &str,
        paused: bool,
    ) -> Result<Option<Uuid>, RegistryError> {
        // A new version can become active between the read and the write. The
        // write then changes nothing, and the new version gets the flag.
        loop {
            let workflows = self.list_workflows().await?;
            let Some(target) = workflows
                .into_iter()
                .find(|w| w.workflow_name == name || w.package_name == name)
            else {
                return Ok(None);
            };
            if self.set_package_paused(target.id, paused).await? {
                return Ok(Some(target.id));
            }
        }
    }

    /// Gets a workflow package by its UUID.
    ///
    /// Returns the package metadata and the binary data, when the package
    /// exists.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the read of the row or of the storage
    /// fails. Returns `RegistryError::Internal` when the row exists but the
    /// storage has no archive.
    pub async fn get_workflow_package_by_id(
        &self,
        package_id: Uuid,
    ) -> Result<Option<(WorkflowMetadata, Vec<u8>)>, RegistryError> {
        let Some((content_hash, metadata, _compiled)) =
            self.get_package_metadata_by_id(package_id).await?
        else {
            return Ok(None);
        };
        let archive = self.read_archive(&content_hash, &metadata).await?;
        Ok(Some((metadata, archive)))
    }

    /// Gets a workflow package by name and version.
    ///
    /// Returns the package metadata and the binary data, when the package
    /// exists.
    ///
    /// # Errors
    ///
    /// Returns the errors of `get_workflow`.
    pub async fn get_workflow_package_by_name(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<Option<(WorkflowMetadata, Vec<u8>)>, RegistryError> {
        // Use the trait implementation and convert the result
        match self.get_workflow(package_name, version).await? {
            Some(loaded) => Ok(Some((loaded.metadata, loaded.package_data))),
            None => Ok(None),
        }
    }

    /// Tells if a package with this ID exists.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the read of the row fails.
    pub async fn exists_by_id(&self, package_id: Uuid) -> Result<bool, RegistryError> {
        Ok(self.get_package_metadata_by_id(package_id).await?.is_some())
    }

    /// Tells if a package with this name and version exists.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the read of the row fails.
    pub async fn exists_by_name(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<bool, RegistryError> {
        Ok(self
            .get_package_metadata(package_name, version)
            .await?
            .is_some())
    }

    /// Lists all packages of the registry.
    ///
    /// Returns the metadata of each registered package.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the list of the packages fails.
    pub async fn list_packages(&self) -> Result<Vec<WorkflowMetadata>, RegistryError> {
        self.list_all_packages().await
    }

    /// Unregisters a workflow package by ID.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the read or the delete of the row fails.
    /// The delete fails, for example, while an execution has a pin on the version.
    /// Returns `RegistryError::Loader` when the unregister of the tasks fails. The
    /// function also fails when the delete of the stored archive fails.
    pub async fn unregister_workflow_package_by_id(
        &mut self,
        package_id: Uuid,
    ) -> Result<(), RegistryError> {
        // Get the hash of the archive, to delete it at the end
        let (content_hash, _metadata, _compiled) =
            match self.get_package_metadata_by_id(package_id).await? {
                Some(data) => data,
                None => return Ok(()), // Idempotent - already doesn't exist
            };

        // Delete the row and its built artifacts first (CLOACINA-T-1098): a
        // delete refused because an execution is pinned to the version leaves
        // the loaded tasks in place.
        self.delete_package_metadata_by_id(package_id).await?;

        // Unregister tasks from global registry
        if let Some(_namespaces) = self.loaded_packages.remove(&package_id) {
            self.registrar
                .unregister_package_tasks(&package_id.to_string())
                .map_err(RegistryError::Loader)?;
        }

        self.delete_archive(&content_hash).await
    }

    /// Unregisters a workflow package by name and version.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the read of the row fails. It also returns
    /// the errors of `unregister_workflow`.
    pub async fn unregister_workflow_package_by_name(
        &mut self,
        package_name: &str,
        version: &str,
    ) -> Result<(), RegistryError> {
        // Check if package exists first
        if self
            .get_package_metadata(package_name, version)
            .await?
            .is_none()
        {
            return Ok(()); // Idempotent - already doesn't exist
        }

        // Use the trait implementation
        self.unregister_workflow(package_name, version).await
    }

    /// Deletes a package name and version in any build state. The delete
    /// route uses this rule (CLOACINA-T-1122). See [`PackageVersionDelete`]
    /// for the outcomes. On `Removed`, the method also deletes the stored
    /// archive of each removed row.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::PackageInUse` while an execution that has not
    /// finished has a pin on the version. Returns a [`RegistryError`] when the
    /// delete of the rows or of a stored archive fails.
    pub async fn delete_package_version(
        &mut self,
        package_name: &str,
        version: &str,
    ) -> Result<PackageVersionDelete, RegistryError> {
        let outcome = self.delete_version_rows(package_name, version).await?;
        if let PackageVersionDelete::Removed {
            package_ids,
            content_hashes,
        } = &outcome
        {
            for id in package_ids {
                if self.loaded_packages.remove(id).is_some() {
                    self.registrar
                        .unregister_package_tasks(&id.to_string())
                        .map_err(RegistryError::Loader)?;
                }
            }
            for content_hash in content_hashes {
                self.delete_archive(content_hash).await?;
            }
        }
        Ok(outcome)
    }

    /// The bytes of the archive of a package version. `content_hash` is their
    /// SHA-256.
    async fn read_archive(
        &self,
        content_hash: &str,
        metadata: &WorkflowMetadata,
    ) -> Result<Vec<u8>, RegistryError> {
        let missing = || {
            RegistryError::Internal(format!(
                "The archive of {} v{} is not in the package catalog. A release before 0.16.0 \
                 stored it. Upload the package again with a new version number.",
                metadata.package_name, metadata.version
            ))
        };
        let Ok(digest) = digest_of(content_hash) else {
            return Err(missing());
        };
        match self.storage.get(&digest).await {
            Ok(bytes) => Ok(bytes.into()),
            Err(CatalogError::BlobNotFound(_)) => Err(missing()),
            Err(e) => Err(e.into()),
        }
    }

    /// Which keys count for a package that is stored: those of `org_ids` in
    /// `trust_database`, or in the database of this registry.
    fn load_trust(
        &self,
        org_ids: &[crate::UniversalUuid],
        trust_database: Option<&Database>,
    ) -> AuthorTrust {
        AuthorTrust {
            org_ids: org_ids.to_vec(),
            database: trust_database.unwrap_or(&self.database).clone(),
            required: true,
        }
    }

    /// Deletes the archive of a removed version. An upload puts its archive
    /// first, and its version after that. So the archive of a version that was
    /// uploaded a short time ago stays, because an upload of the same bytes
    /// can run now.
    async fn delete_archive(&self, content_hash: &str) -> Result<(), RegistryError> {
        if let Ok(digest) = digest_of(content_hash) {
            self.storage.delete_older(&digest, MAX_UPLOAD_TIME).await?;
        }
        Ok(())
    }
}

/// More time than an upload needs from its archive to its version.
const MAX_UPLOAD_TIME: std::time::Duration = std::time::Duration::from_secs(3600);

/// The digest of the archive that has the SHA-256 `content_hash`.
fn digest_of(content_hash: &str) -> Result<Digest, CatalogError> {
    format!("sha256:{content_hash}").parse()
}

#[async_trait]
impl<S: RegistryStorage> WorkflowRegistry for WorkflowRegistryImpl<S> {
    async fn register_workflow(
        &mut self,
        package_data: Vec<u8>,
    ) -> Result<WorkflowPackageId, RegistryError> {
        Ok(self.publish_package(package_data).await?.id)
    }

    async fn get_workflow(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<Option<LoadedWorkflow>, RegistryError> {
        // Success rows only
        let Some((row, package_metadata)) =
            self.get_package_metadata(package_name, version).await?
        else {
            return Ok(None);
        };
        let workflow_metadata = WorkflowMetadata {
            id: Uuid::new_v4(), // This should be the actual package ID from the database
            registry_id: row.registry_id.0,
            workflow_name: if package_metadata.workflow_name.is_empty() {
                package_metadata.package_name.clone()
            } else {
                package_metadata.workflow_name.clone()
            },
            package_name: package_metadata.package_name.clone(),
            version: package_metadata.version.clone(),
            description: package_metadata.description.clone(),
            author: package_metadata.author.clone(),
            tasks: package_metadata
                .tasks
                .iter()
                .map(|t| t.local_id.clone())
                .collect(),
            task_graph: database::build_task_graph(&package_metadata),
            schedules: Vec::new(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            // This load path is for execution, not the pause gate; the gate
            // reads paused via the list/inspect paths. (CLOACINA-T-0749)
            paused: false,
            declared_params: package_metadata.declared_params.clone(),
            declared_surfaces: package_metadata.declared_surfaces.clone(),
            workflow_triggers: package_metadata.workflow_triggers.clone(),
        };

        let package_data = self
            .read_archive(&row.content_hash, &workflow_metadata)
            .await?;
        Ok(Some(LoadedWorkflow {
            metadata: workflow_metadata,
            package_data,
            compiled_data: row.compiled_data.map(|bytes| bytes.into_inner()),
        }))
    }

    async fn get_workflow_version(
        &self,
        package_id: Uuid,
    ) -> Result<Option<LoadedWorkflow>, RegistryError> {
        let Some((content_hash, metadata, compiled_data)) =
            self.get_built_version(package_id, true).await?
        else {
            return Ok(None);
        };
        let package_data = self.read_archive(&content_hash, &metadata).await?;
        Ok(Some(LoadedWorkflow {
            metadata,
            package_data,
            compiled_data,
        }))
    }

    async fn versions_with_open_runs(
        &self,
        package_ids: &[Uuid],
    ) -> Result<std::collections::HashSet<Uuid>, RegistryError> {
        crate::dal::DAL::new(self.database.clone())
            .workflow_packages()
            .versions_with_open_runs(package_ids)
            .await
    }

    async fn list_workflows(&self) -> Result<Vec<WorkflowMetadata>, RegistryError> {
        self.list_all_packages().await
    }

    async fn persist_task_graph(
        &self,
        package_id: crate::registry::types::WorkflowPackageId,
        tasks: Vec<(String, Vec<String>)>,
    ) -> Result<(), RegistryError> {
        self.persist_task_graph_db(package_id, tasks).await
    }

    async fn unregister_workflow(
        &mut self,
        package_name: &str,
        version: &str,
    ) -> Result<(), RegistryError> {
        // 1. Get package metadata to find the package ID
        let (row, _) = self
            .get_package_metadata(package_name, version)
            .await?
            .ok_or_else(|| RegistryError::PackageNotFound {
                package_name: package_name.to_string(),
                version: version.to_string(),
            })?;

        // 2. Delete the row and its built artifacts (CLOACINA-T-1098). First,
        //    so a delete refused because an execution is pinned to the version
        //    leaves the loaded tasks in place.
        self.delete_package_metadata(package_name, version).await?;

        // 3. Unregister tasks from global registry
        if self.loaded_packages.remove(&row.id.0).is_some() {
            self.registrar
                .unregister_package_tasks(&row.id.0.to_string())
                .map_err(RegistryError::Loader)?;
        }

        // 4. Delete the archive
        self.delete_archive(&row.content_hash).await
    }

    /// The load check (CLOACINA-T-1062). It reads `package.sig` and the package
    /// digest from the archive. It reads the trusted keys from
    /// `trust_database`, or from the database of this registry when there is
    /// none.
    async fn verify_package_signature(
        &self,
        package_data: &[u8],
        org_ids: &[crate::UniversalUuid],
        trust_database: Option<&crate::Database>,
    ) -> Result<Result<LoadSignature, LoadSignatureRefusal>, RegistryError> {
        let bytes = package_data.to_vec();
        let (digest, signature) = upload::signed_content(bytes).await?;
        let checked = self
            .load_trust(org_ids, trust_database)
            .check(&digest, signature.as_deref())
            .await;
        load_signature_answer(&crate::crypto::compute_package_hash(package_data), checked)
    }

    /// CLOACINA-T-0905 (more than one architecture): finds the artifact of one
    /// version for one target. It reads `package_artifacts` (stored with no
    /// tenant) for the cdylib of exactly `(package, version, target_triple)`.
    /// The reconciler prefers it to the primary `compiled_data`. Thus each
    /// agent loads the build for its own architecture.
    async fn get_compiled_data_for_target(
        &self,
        package_name: &str,
        version: &str,
        target_triple: &str,
    ) -> Result<Option<Vec<u8>>, RegistryError> {
        let dal = crate::dal::DAL::new(self.database.clone());
        dal.workflow_packages()
            .get_artifact_data_for_target(package_name, version, target_triple)
            .await
    }

    /// CLOACINA-T-1073: the vendored set that a compiler stored for a Python
    /// package version and `platform`.
    async fn get_python_vendor(
        &self,
        package_name: &str,
        version: &str,
        platform: &str,
    ) -> Result<Option<Vec<u8>>, RegistryError> {
        let dal = crate::dal::DAL::new(self.database.clone());
        dal.workflow_packages()
            .get_python_vendor_artifact(package_name, version, platform)
            .await
    }

    /// The constructor providers in a package (CLOACINA-T-0836). It reads
    /// `package_providers`, stored with no tenant like the artifacts per
    /// target. It returns the packed archive of each provider, and the
    /// reconciler unpacks it.
    ///
    /// CLOACINA-T-0908: the method picks the rows for the architecture of THIS
    /// host. For each provider, it prefers the `host_target_triple()` row (a
    /// NATIVE rebuild for one architecture). Else it takes the primary build
    /// (NULL triple). It never returns the bytes of another architecture.
    async fn get_package_providers(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<Vec<(String, Vec<u8>)>, RegistryError> {
        let dal = crate::dal::DAL::new(self.database.clone());
        let rows = dal
            .workflow_packages()
            .get_providers_for_package(package_name, version, None)
            .await?;
        let triple = cloacina_fleet_protocol::host_target_triple();
        let selected =
            crate::dal::unified::workflow_packages::select_provider_rows_for_target(rows, &triple);
        Ok(selected
            .into_iter()
            .map(|r| {
                tracing::debug!(
                    provider = %r.provider_name,
                    runtime = %r.runtime,
                    triple = %r.target_triple.as_deref().unwrap_or("primary"),
                    "selected bundled provider row for this host"
                );
                (r.provider_name, r.provider_data.into_inner())
            })
            .collect())
    }

    /// CLOACINA-T-0835: sets the package back to `pending`. The compiler then
    /// rebuilds it from the kept source, because the artifact is stale.
    async fn request_recompile(
        &self,
        package_id: crate::registry::types::WorkflowPackageId,
    ) -> Result<bool, RegistryError> {
        self.request_recompile(package_id).await
    }

    async fn request_interface_rebuild(
        &self,
        package_id: crate::registry::types::WorkflowPackageId,
        built_for: Option<u32>,
        reason: &str,
    ) -> Result<InterfaceRebuild, RegistryError> {
        self.request_interface_rebuild(package_id, built_for, reason)
            .await
    }

    async fn refuse_package(
        &self,
        package_id: crate::registry::types::WorkflowPackageId,
        reason: &str,
    ) -> Result<bool, RegistryError> {
        self.refuse_package(package_id, reason).await
    }

    async fn return_to_earlier_version(
        &self,
        failed: crate::registry::types::WorkflowPackageId,
        earlier: crate::registry::types::WorkflowPackageId,
        reason: &str,
    ) -> Result<bool, RegistryError> {
        self.return_to_package_version(failed, earlier, reason)
            .await
    }

    async fn record_load(
        &self,
        package_id: Uuid,
        error: Option<&str>,
    ) -> Result<(), RegistryError> {
        self.record_package_load(package_id, error).await
    }

    async fn versions_with_load_error(
        &self,
    ) -> Result<std::collections::HashSet<Uuid>, RegistryError> {
        Ok(self
            .load_states()
            .await?
            .into_iter()
            .filter(|(_, state)| state.load_error.is_some())
            .map(|(id, _)| id)
            .collect())
    }

    async fn version_in_service_before(
        &self,
        package_id: Uuid,
    ) -> Result<Option<WorkflowMetadata>, RegistryError> {
        self.version_loaded_before(package_id).await
    }

    async fn get_package_description(
        &self,
        package_id: crate::registry::types::WorkflowPackageId,
    ) -> Result<Option<StoredDescription>, RegistryError> {
        self.get_package_description(package_id).await
    }

    /// CLOACINA-T-1119: reads the trusted keys of `trust_database`, or of the
    /// database of this registry when there is none.
    async fn signer_revoke_marker(
        &self,
        org_ids: &[crate::UniversalUuid],
        trust_database: Option<&crate::Database>,
    ) -> Result<Option<crate::registry::traits::SignerRevokeMarker>, RegistryError> {
        let trust = trust_database.unwrap_or(&self.database).clone();
        let key_manager = crate::security::DbKeyManager::new(crate::dal::DAL::new(trust));
        let marker = key_manager
            .revoked_key_marker(org_ids)
            .await
            .map_err(|e| RegistryError::Internal(format!("revoke marker: {e}")))?;
        Ok(Some(crate::registry::traits::SignerRevokeMarker {
            revoked_keys: marker.revoked_keys,
            revoked_trust_acls: marker.revoked_trust_acls,
            last_revoked_at: marker.last_revoked_at.map(|t| t.0),
        }))
    }

    async fn recheck_package_signature(
        &self,
        package_hash: &str,
        org_ids: &[crate::UniversalUuid],
        trust_database: Option<&crate::Database>,
    ) -> Result<Result<LoadSignature, LoadSignatureRefusal>, RegistryError> {
        let Some((digest, signature)) = self.stored_signature(package_hash).await? else {
            // The archive has a different signature now, or the version is gone.
            return Ok(Err(LoadSignatureRefusal {
                code: "missing_signature",
                reason: "the catalog has no version with this archive".to_string(),
                revoked_signer: None,
            }));
        };
        let checked = self
            .load_trust(org_ids, trust_database)
            .check(&digest, signature.as_deref())
            .await;
        load_signature_answer(package_hash, checked)
    }

    async fn versions_in_use(
        &self,
    ) -> Result<Vec<crate::registry::traits::VersionInUse>, RegistryError> {
        self.versions_in_use().await
    }

    async fn cancel_package_runs(
        &self,
        package_name: &str,
        version: &str,
        workflow_name: Option<&str>,
        reason: &str,
    ) -> Result<usize, RegistryError> {
        // At a start, a pass can run before the server registers its executor.
        // A cancel then ends the dispatches in the database, and no agent
        // hears of it. The next pass does the cancel (CLOACINA-T-1748).
        let dispatcher = match &self.dispatcher {
            Some(dispatcher) => Some(dispatcher.upgrade().ok_or_else(|| {
                RegistryError::Internal(
                    "cancel the runs of a package: the runner has stopped".to_string(),
                )
            })?),
            None => None,
        };
        if let Some(dispatcher) = &dispatcher {
            let executor = dispatcher.resolve_executor_key("");
            if !dispatcher.has_executor(&executor) {
                return Err(RegistryError::Internal(format!(
                    "cancel the runs of a package: the executor '{executor}' is not \
                     registered yet"
                )));
            }
        }
        let failed = |e| RegistryError::Database(format!("cancel the runs of a package: {e}"));
        let dal = crate::dal::DAL::new(self.database.clone());
        let runs = dal.workflow_execution();
        let open = runs
            .open_package_runs(package_name, version, workflow_name)
            .await
            .map_err(failed)?;
        let mut cancelled = 0;
        for batch in open.chunks(CANCEL_BATCH) {
            let outcomes = runs
                .cancel_package_runs(batch, package_name, version, reason)
                .await
                .map_err(failed)?;
            cancelled += outcomes.iter().filter(|run| run.cancelled).count();
            let stopped: Vec<_> = outcomes
                .into_iter()
                .flat_map(|run| run.stopped_dispatches)
                .collect();
            if let Some(dispatcher) = &dispatcher
                && !stopped.is_empty()
            {
                dispatcher.stop_dispatches(&stopped, reason).await;
            }
        }
        Ok(cancelled)
    }

    async fn write_audit_event(
        &self,
        event: crate::dal::unified::audit_events::NewAuditEvent,
        trust_database: Option<&crate::Database>,
    ) -> Result<(), RegistryError> {
        let database = trust_database.unwrap_or(&self.database).clone();
        crate::dal::DAL::new(database)
            .audit_events()
            .insert(event)
            .await
            .map_err(|e| RegistryError::Database(format!("audit row: {e}")))
    }
}

/// Turns the result of a check of an author into the answer of the load check
/// (CLOACINA-T-1062, CLOACINA-T-1119). `Ok(Ok)` is a package that passes.
/// `Ok(Err)` is a package that does not pass, with its code. `Err` is a check
/// that could not run.
fn load_signature_answer(
    package_hash: &str,
    checked: Result<Author, VerificationError>,
) -> Result<Result<LoadSignature, LoadSignatureRefusal>, RegistryError> {
    let error = match checked {
        Ok(author) => {
            return Ok(Ok(LoadSignature {
                package_hash: package_hash.to_string(),
                signer_fingerprint: author.fingerprint,
                trusted_by: author.trusted_by,
            }));
        }
        Err(error) => error,
    };
    let reason = error.to_string();
    let (code, revoked_signer) = match error {
        VerificationError::SignatureNotFound => ("missing_signature", None),
        VerificationError::UntrustedSigner => ("untrusted_signer", None),
        VerificationError::RevokedSigner { fingerprint } => ("revoked_signer", Some(fingerprint)),
        VerificationError::MalformedSignature(_) => ("invalid_signature", None),
        VerificationError::Keys(_) => {
            return Err(RegistryError::Internal(format!(
                "signature check failed: {reason}"
            )));
        }
    };
    Ok(Err(LoadSignatureRefusal {
        code,
        reason,
        revoked_signer,
    }))
}

/// Unpacks a `.cloacina` source archive in a temporary directory. Then it
/// collects the UTF-8 text files for display (CLOACINA-T-0750). It skips
/// binary files, files over the size limit and files that it cannot read.
/// It sorts the result by path. The `TempDir` guard removes the temporary
/// directory at the end of the function.
fn extract_source_files(archive_bytes: &[u8]) -> Result<Vec<WorkflowSourceFile>, RegistryError> {
    let work_dir = tempfile::TempDir::new()
        .map_err(|e| RegistryError::Internal(format!("Failed to create temp dir: {}", e)))?;
    let archive_path = work_dir.path().join("pkg.cloacina");
    std::fs::write(&archive_path, archive_bytes)
        .map_err(|e| RegistryError::Internal(format!("Failed to write archive: {}", e)))?;
    let extract_dir = work_dir.path().join("source");
    std::fs::create_dir_all(&extract_dir)
        .map_err(|e| RegistryError::Internal(format!("Failed to create extract dir: {}", e)))?;

    let source_dir =
        cloacina_workflow_plugin::unpack_limit::unpack_package(&archive_path, &extract_dir)
            .map_err(|e| RegistryError::ValidationError {
                reason: format!("Failed to unpack source archive: {}", e),
            })?;

    let mut files = Vec::new();
    collect_source_files(&source_dir, &source_dir, &mut files)?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// Walks `dir` and its subdirectories. It adds each UTF-8 text file to
/// `out`, with its path from `root`. It skips binary files, files over the
/// size limit and files that it cannot read, with no error. Thus one odd
/// file never fails the whole request.
fn collect_source_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<WorkflowSourceFile>,
) -> Result<(), RegistryError> {
    let entries = std::fs::read_dir(dir)
        .map_err(|e| RegistryError::Internal(format!("Failed to read source dir: {}", e)))?;
    for entry in entries {
        let entry = entry
            .map_err(|e| RegistryError::Internal(format!("Failed to read dir entry: {}", e)))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|e| RegistryError::Internal(format!("Failed to stat dir entry: {}", e)))?;

        if file_type.is_dir() {
            collect_source_files(root, &path, out)?;
        } else if file_type.is_file() {
            // Skip oversized files without reading them into memory.
            if let Ok(meta) = entry.metadata()
                && meta.len() > MAX_SOURCE_FILE_BYTES
            {
                continue;
            }
            // Only surface valid UTF-8; binary files are skipped.
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let Ok(contents) = String::from_utf8(bytes) else {
                continue;
            };
            let rel = path.strip_prefix(root).unwrap_or(&path);
            out.push(WorkflowSourceFile {
                path: rel.to_string_lossy().replace('\\', "/"),
                contents,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::dal::FileBlobStore;
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_registry_creation() {
        let temp_dir = TempDir::new().unwrap();
        let _storage = FileBlobStore::new(temp_dir.path()).unwrap();

        // Note: This test would need a proper database setup
        // For now, we'll just test the storage creation part
        assert!(temp_dir.path().exists());
    }

    #[test]
    fn test_registry_metrics() {
        let temp_dir = TempDir::new().unwrap();
        let _storage = FileBlobStore::new(temp_dir.path()).unwrap();

        // This would need a database for full testing
        // For now just test that we can create the storage
        assert!(temp_dir.path().exists());
    }
    // ────────────────────────────────────────────────────────────────────
    // CLOACINA-T-1018: the upload path, with real `.cloacina` archives.
    // ────────────────────────────────────────────────────────────────────

    /// Packs a minimal Rust source package: a manifest and one source file.
    #[cfg(feature = "sqlite")]
    fn pack_source(name: &str, version: &str, body: &str) -> Vec<u8> {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("pkg");
        std::fs::create_dir_all(src.join("src")).unwrap();
        std::fs::write(
            src.join("package.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"{version}\"\n\
                 interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
                 extension = \"cloacina\"\n\n[metadata]\nlanguage = \"rust\"\n"
            ),
        )
        .unwrap();
        std::fs::write(src.join("src/lib.rs"), body).unwrap();
        let out = dir.path().join("out.cloacina");
        fidius_core::package::pack_package(&src, Some(&out)).unwrap();
        std::fs::read(&out).unwrap()
    }

    #[cfg(feature = "sqlite")]
    async fn sqlite_registry() -> super::WorkflowRegistryImpl<crate::dal::PackageBlobStore> {
        let db = crate::database::test_database().await;
        let storage = crate::dal::PackageBlobStore::new(db.clone());
        super::WorkflowRegistryImpl::new(storage, db).unwrap()
    }

    /// Scenario 3 of CLOACINA-T-1026 at the registry. An upload does not
    /// retire the version in service. A failed build leaves that version in
    /// service. Uploads of the same bytes are idempotent while the build
    /// waits. After the build failed, the registry refuses the same bytes
    /// (CLOACINA-T-1611).
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_upload_keeps_active_version_until_build_succeeds() {
        use crate::registry::traits::WorkflowRegistry as _;

        let mut registry = sqlite_registry().await;
        let v1 = pack_source("team-jobs", "1.0.0", "// one\n");
        let v2 = pack_source("team-jobs", "2.0.0", "// two, does not compile\n");
        let v3 = pack_source("team-jobs", "3.0.0", "// three\n");

        let id_v1 = registry.register_workflow(v1.clone()).await.unwrap();
        // The same bytes while the build waits: the same row.
        assert_eq!(registry.register_workflow(v1.clone()).await.unwrap(), id_v1);
        registry
            .claim_next_build()
            .await
            .unwrap()
            .expect("claim v1");
        registry
            .mark_build_success(id_v1, Vec::new())
            .await
            .unwrap();
        assert_eq!(registry.list_workflows().await.unwrap()[0].id, id_v1);

        // Version 2 is uploaded: version 1 stays the one in service.
        let id_v2 = registry.register_workflow(v2.clone()).await.unwrap();
        assert_ne!(id_v2, id_v1);
        let active = registry.list_workflows().await.unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, id_v1);
        assert_eq!(active[0].version, "1.0.0");

        // Its build fails: version 1 is still in service.
        registry
            .claim_next_build()
            .await
            .unwrap()
            .expect("claim v2");
        registry
            .mark_build_failed(id_v2, "error: expected item")
            .await
            .unwrap();
        let active = registry.list_workflows().await.unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, id_v1);
        // The same failed bytes again: refused each time, with the version
        // to raise. No new row and no new build.
        for _ in 0..2 {
            let err = registry.register_workflow(v2.clone()).await.unwrap_err();
            assert!(
                matches!(&err, crate::registry::error::RegistryError::PackageExists { version, .. } if version == "2.0.0"),
                "{err}"
            );
            assert!(err.to_string().contains("Raise the version"), "{err}");
        }
        assert!(registry.claim_next_build().await.unwrap().is_none());
        let versions = registry.list_package_versions("team-jobs").await.unwrap();
        assert_eq!(versions.len(), 2);

        // Version 3 is uploaded, then the caller uploads the bytes of version 1
        // again: the candidate is abandoned and version 1 stays.
        let id_v3 = registry.register_workflow(v3).await.unwrap();
        assert_eq!(registry.register_workflow(v1).await.unwrap(), id_v1);
        assert!(registry.claim_next_build().await.unwrap().is_none());
        let versions = registry.list_package_versions("team-jobs").await.unwrap();
        assert_eq!(versions.len(), 3);
        let v3_row = versions.iter().find(|v| v.id == id_v3).unwrap();
        assert!(v3_row.superseded && !v3_row.active);
        // CLOACINA-T-1173: it was never built, and it says why.
        assert_eq!(v3_row.build_status, "skipped");
        assert_eq!(
            v3_row.build_error.as_deref(),
            Some("superseded by version 1.0.0 (made active) before it was built")
        );
        let active: Vec<_> = versions.iter().filter(|v| v.active).collect();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, id_v1);
    }

    /// CLOACINA-T-1098: the delete of a package version removes each built
    /// artifact: the Rust library of each target and each vendored Python set.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn deleting_a_package_version_removes_its_artifacts() {
        use crate::registry::traits::WorkflowRegistry as _;

        let mut registry = sqlite_registry().await;
        let id = registry
            .register_workflow(pack_source("t1098-jobs", "1.0.0", "// one\n"))
            .await
            .unwrap();
        registry
            .claim_next_build()
            .await
            .unwrap()
            .expect("claim the build");
        registry.mark_build_success(id, Vec::new()).await.unwrap();

        // What the compilers store for the version: a library for a second
        // target, and a vendored set per platform.
        let dal = crate::dal::DAL::new(registry.database.clone());
        dal.workflow_packages()
            .upsert_artifact(
                "t1098-jobs",
                "1.0.0",
                None,
                "aarch64-unknown-linux-gnu",
                "digest-lib",
                vec![1, 2, 3],
            )
            .await
            .unwrap();
        registry
            .store_python_vendor(
                id,
                "t1098-jobs",
                "1.0.0",
                vec![
                    ("x86_64-linux".to_string(), vec![4, 5]),
                    ("aarch64-linux".to_string(), vec![6, 7]),
                ],
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            dal.workflow_packages()
                .get_artifact_triples_for_package("t1098-jobs", "1.0.0")
                .await
                .unwrap()
                .len(),
            3
        );

        registry
            .unregister_workflow("t1098-jobs", "1.0.0")
            .await
            .unwrap();

        assert!(
            registry
                .list_package_versions("t1098-jobs")
                .await
                .unwrap()
                .is_empty(),
            "the package row is gone"
        );
        let left = dal
            .workflow_packages()
            .get_artifact_triples_for_package("t1098-jobs", "1.0.0")
            .await
            .unwrap();
        assert!(
            left.is_empty(),
            "artifacts of a deleted version are left: {left:?}"
        );
        assert!(
            dal.workflow_packages()
                .get_build_by_content_hash("digest-lib")
                .await
                .unwrap()
                .is_none(),
            "an agent can still fetch the library of a deleted version by digest"
        );
    }

    // ────────────────────────────────────────────────────────────────────
    // CLOACINA-T-1097: a Python package the compiler cannot build is refused
    // at upload, by the compiler's own lock checks.
    // ────────────────────────────────────────────────────────────────────

    #[cfg(feature = "sqlite")]
    const HASH: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000001";

    /// Packs a minimal Python source package. `files` holds extra files, by
    /// path from the package root.
    #[cfg(feature = "sqlite")]
    fn pack_python(name: &str, files: &[(&str, &str)]) -> Vec<u8> {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("pkg");
        std::fs::create_dir_all(src.join("workflow/demo")).unwrap();
        std::fs::write(
            src.join("package.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\
                 interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
                 extension = \"cloacina\"\n\n[metadata]\nlanguage = \"python\"\n\
                 workflow_name = \"demo\"\nentry_module = \"demo.tasks\"\n"
            ),
        )
        .unwrap();
        std::fs::write(src.join("workflow/demo/__init__.py"), "").unwrap();
        std::fs::write(src.join("workflow/demo/tasks.py"), "# tasks\n").unwrap();
        for (path, text) in files {
            let path = src.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let out = dir.path().join("out.cloacina");
        fidius_core::package::pack_package(&src, Some(&out)).unwrap();
        std::fs::read(&out).unwrap()
    }

    #[cfg(feature = "sqlite")]
    const PYPROJECT_SIX: &str =
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\ndependencies = [\"six>=1.16\"]\n";

    /// Registers `bytes`. Expects the refusal of CLOACINA-T-1097, and no part
    /// of the package in the registry or the build queue.
    #[cfg(feature = "sqlite")]
    async fn expect_not_locked(name: &str, bytes: Vec<u8>) -> String {
        use crate::registry::traits::WorkflowRegistry as _;

        let mut registry = sqlite_registry().await;
        let err = registry.register_workflow(bytes).await.unwrap_err();
        let reason = match err {
            super::RegistryError::PythonDependenciesNotLocked { reason } => reason,
            other => panic!("expected PythonDependenciesNotLocked, got {other:?}"),
        };
        assert!(
            registry
                .list_package_versions(name)
                .await
                .unwrap()
                .is_empty(),
            "a refused upload must store no row"
        );
        assert!(registry.claim_next_build().await.unwrap().is_none());
        reason
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn python_upload_with_dependencies_and_no_lock_is_refused() {
        let reason = expect_not_locked(
            "py-nolock",
            pack_python("py-nolock", &[("pyproject.toml", PYPROJECT_SIX)]),
        )
        .await;
        assert!(reason.contains("requirements.lock"), "{reason}");
        assert!(reason.contains("cloacinactl package build"), "{reason}");
        assert!(reason.contains("six"), "{reason}");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn python_upload_with_a_lock_option_line_is_refused_with_its_line() {
        let lock = format!(
            "# locked\n--index-url https://example.invalid/simple\nsix==1.17.0 --hash={HASH}\n"
        );
        let reason = expect_not_locked(
            "py-opt",
            pack_python(
                "py-opt",
                &[
                    ("pyproject.toml", PYPROJECT_SIX),
                    ("requirements.lock", &lock),
                ],
            ),
        )
        .await;
        assert!(reason.contains("line 2"), "{reason}");
        assert!(reason.contains("--index-url"), "{reason}");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn python_upload_with_a_lock_url_is_refused_with_its_line() {
        let lock = "six @ https://example.invalid/six-1.17.0-py2.py3-none-any.whl\n";
        let reason = expect_not_locked(
            "py-url",
            pack_python(
                "py-url",
                &[
                    ("pyproject.toml", PYPROJECT_SIX),
                    ("requirements.lock", lock),
                ],
            ),
        )
        .await;
        assert!(reason.contains("line 1"), "{reason}");
        assert!(reason.contains("not a pinned version"), "{reason}");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn python_upload_with_a_pin_with_no_hash_is_refused_with_its_line() {
        let lock = "# locked\n\nsix==1.17.0\n";
        let reason = expect_not_locked(
            "py-nohash",
            pack_python(
                "py-nohash",
                &[
                    ("pyproject.toml", PYPROJECT_SIX),
                    ("requirements.lock", lock),
                ],
            ),
        )
        .await;
        assert!(reason.contains("line 3"), "{reason}");
        assert!(reason.contains("no `--hash`"), "{reason}");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn python_upload_with_a_dependency_not_pinned_is_refused() {
        let pyproject = "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n\
                         dependencies = [\"six>=1.16\", \"PyYAML\"]\n";
        let lock = format!("six==1.17.0 --hash={HASH}\n");
        let reason = expect_not_locked(
            "py-stale",
            pack_python(
                "py-stale",
                &[("pyproject.toml", pyproject), ("requirements.lock", &lock)],
            ),
        )
        .await;
        assert!(reason.contains("`pyyaml`"), "{reason}");
    }

    /// The registry accepts a package with `vendor/`, a package with no
    /// dependencies, and a package with a good lock file. Each one waits for
    /// its build.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn python_uploads_the_compiler_can_build_are_accepted() {
        use crate::registry::traits::WorkflowRegistry as _;

        let lock = format!("# locked\nsix==1.17.0 \\\n    --hash={HASH}\n");
        let cases: Vec<(&str, Vec<u8>)> = vec![
            (
                "py-vendored",
                pack_python(
                    "py-vendored",
                    &[
                        ("pyproject.toml", PYPROJECT_SIX),
                        ("vendor/x86_64-linux/six.py", "# six\n"),
                    ],
                ),
            ),
            ("py-nodeps", pack_python("py-nodeps", &[])),
            (
                "py-nodeps-pyproject",
                pack_python(
                    "py-nodeps-pyproject",
                    &[(
                        "pyproject.toml",
                        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n",
                    )],
                ),
            ),
            (
                "py-locked",
                pack_python(
                    "py-locked",
                    &[
                        ("pyproject.toml", PYPROJECT_SIX),
                        ("requirements.lock", &lock),
                    ],
                ),
            ),
        ];
        for (name, bytes) in cases {
            let mut registry = sqlite_registry().await;
            let id = registry
                .register_workflow(bytes)
                .await
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            let claimed = registry
                .claim_next_build()
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{name}: no build queued"));
            assert_eq!(claimed.id, id, "{name}");
        }
    }
}
