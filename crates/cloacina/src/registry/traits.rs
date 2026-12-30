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

//! The core traits of the workflow registry.
//!
//! These traits let a registry use any storage backend, and give each
//! registry implementation the same operations.

use async_trait::async_trait;

use crate::registry::error::RegistryError;
use crate::registry::types::{LoadedWorkflow, WorkflowMetadata, WorkflowPackageId};
pub use cloacina_storage::registry::backend::RegistryStorage;

/// A package whose stored signature passed the load check
/// ([`WorkflowRegistry::verify_package_signature`]).
#[derive(Debug, Clone)]
pub struct LoadSignature {
    /// SHA-256 hex of the package bytes.
    pub package_hash: String,
    /// Fingerprint of the key that signed the package.
    pub signer_fingerprint: String,
    /// The `org_id` whose trusted keys hold the key of the signer.
    pub trusted_by: crate::UniversalUuid,
}

/// Why a package did not pass the load check.
#[derive(Debug, Clone)]
pub struct LoadSignatureRefusal {
    /// A fixed code for the audit log: `missing_signature`,
    /// `untrusted_signer`, `revoked_signer`, `invalid_signature`.
    pub code: &'static str,
    /// The reason, for the log and the load error.
    pub reason: String,
}

/// The marker that tells the reconciler that someone revoked a trusted key
/// (CLOACINA-T-1119). The reconciler reads it on each pass.
///
/// It holds the number of revoked trusted keys of the `org_ids` that count,
/// and the latest `revoked_at` among them. Any revoke under one of these IDs
/// changes it. CLOACINA-T-1151: the keys of a child `org_id` that a trust
/// access control list (ACL) trusts also count, and so do the revoked ACLs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignerRevokeMarker {
    /// The number of revoked trusted keys of the `org_ids`, and of each child
    /// `org_id` that they trust through a trust ACL.
    pub revoked_keys: usize,
    /// The number of revoked trust ACLs of the `org_ids`.
    pub revoked_trust_acls: usize,
    /// The latest revoke among them.
    pub last_revoked_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// A package version that the check after a revoke looks at
/// (CLOACINA-T-1745). See [`WorkflowRegistry::versions_in_use`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionInUse {
    /// The package row.
    pub id: WorkflowPackageId,
    /// The package name.
    pub package_name: String,
    /// The package version.
    pub version: String,
    /// The workflow of the version. It is `None` for a version that another
    /// one replaced: a run of the workflow with no pin is not a run of it.
    pub workflow_name: Option<String>,
    /// SHA-256 hex of the package bytes, which the signature is for.
    pub package_hash: String,
}

/// The main trait of the workflow registry.
///
/// `WorkflowRegistry` defines the core operations on packaged workflows. An
/// implementation keeps the binary storage and the metadata in agreement.
///
/// # Implementation Notes
///
/// - Validate a package before you register it.
/// - Keep the task namespaces of packages apart.
/// - Give a clear result when a version conflicts with a stored one.
/// - On unregister, remove all that the package left.
///
/// # Examples
///
/// ```rust,no_run
/// use cloacina::registry::WorkflowRegistry;
/// use std::fs;
///
/// # async fn example(mut registry: impl WorkflowRegistry) -> Result<(), Box<dyn std::error::Error>> {
/// // Register a new workflow from file
/// let package_data = fs::read("analytics.cloacina")?;
/// let id = registry.register_workflow(package_data).await?;
///
/// // List all workflows
/// let workflows = registry.list_workflows().await?;
/// for workflow in workflows {
///     println!("{} v{}", workflow.package_name, workflow.version);
/// }
///
/// // Unregister a specific version
/// registry.unregister_workflow("analytics", "1.0.0").await?;
/// # Ok(())
/// # }
/// ```
#[async_trait]
pub trait WorkflowRegistry: Send + Sync {
    /// Registers a packaged workflow from binary data.
    ///
    /// The operation:
    /// 1. Unpacks the package and reads its manifest (`package.toml`).
    /// 2. Validates the package.
    /// 3. Stores the binary data in the registry storage.
    /// 4. Stores the metadata (a database row or a file in a watch directory).
    ///
    /// The registry does not load or register the tasks here. The reconciler
    /// loads them later.
    ///
    /// # Arguments
    ///
    /// * `package_data` - The raw binary data of the `.cloacina` package file
    ///
    /// # Returns
    ///
    /// * `Ok(WorkflowPackageId)` - The unique identifier of the registered package
    /// * `Err(RegistryError)` - The registration failed
    ///
    /// # Errors
    ///
    /// - `RegistryError::PackageExists` - The package name and version exist already
    /// - `RegistryError::ValidationError` - The package validation failed
    /// - `RegistryError::Storage` - A storage operation failed
    async fn register_workflow(
        &mut self,
        package_data: Vec<u8>,
    ) -> Result<WorkflowPackageId, RegistryError>;

    /// Gets one workflow package by name and version.
    ///
    /// The operation:
    /// 1. Reads the metadata.
    /// 2. Reads the binary data from the storage, if the metadata exists.
    /// 3. Returns the metadata and the binary data for a load.
    ///
    /// # Arguments
    ///
    /// * `package_name` - The name of the workflow package
    /// * `version` - The version to get
    ///
    /// # Returns
    ///
    /// * `Ok(Some(LoadedWorkflow))` - The workflow exists
    /// * `Ok(None)` - No workflow matches
    /// * `Err(RegistryError)` - The read failed
    async fn get_workflow(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<Option<LoadedWorkflow>, RegistryError>;

    /// Reads the package version of the row `package_id`, also when another
    /// version replaced it (CLOACINA-T-1639). The reconciler loads the tasks
    /// of an earlier version with it, for a run with a pin to that version.
    ///
    /// `None` when the registry has no such row, or its build did not succeed.
    /// The default implementation returns `None`. It is for registries that
    /// keep no retired version.
    async fn get_workflow_version(
        &self,
        package_id: WorkflowPackageId,
    ) -> Result<Option<LoadedWorkflow>, RegistryError> {
        let _ = package_id;
        Ok(None)
    }

    /// Of the package versions `package_ids`, returns those with a pinned
    /// run that has not ended (CLOACINA-T-1639).
    ///
    /// The default implementation returns none. It is for registries with no
    /// version pins.
    async fn versions_with_open_runs(
        &self,
        package_ids: &[WorkflowPackageId],
    ) -> Result<std::collections::HashSet<WorkflowPackageId>, RegistryError> {
        let _ = package_ids;
        Ok(std::collections::HashSet::new())
    }

    /// Lists all registered workflows of the registry.
    ///
    /// Returns the metadata of each workflow, without the binary data.
    ///
    /// # Returns
    ///
    /// * `Ok(Vec<WorkflowMetadata>)` - The metadata of all workflows
    /// * `Err(RegistryError)` - The list failed
    ///
    /// # Performance Note
    ///
    /// The operation reads only the metadata, not the binary storage. It
    /// stays fast with many registered workflows.
    async fn list_workflows(&self) -> Result<Vec<WorkflowMetadata>, RegistryError>;

    /// Unregisters a workflow package from the registry.
    ///
    /// The operation:
    /// 1. Removes the metadata of the version.
    /// 2. Unregisters the tasks of the package from the global task registry.
    /// 3. Deletes the binary data from the storage.
    ///
    /// # Arguments
    ///
    /// * `package_name` - The name of the workflow package
    /// * `version` - The version to unregister
    ///
    /// # Returns
    ///
    /// * `Ok(())` - The package is no longer registered
    /// * `Err(RegistryError)` - The operation failed
    ///
    /// # Errors
    ///
    /// - `RegistryError::PackageNotFound` - The package name and version do not exist
    /// - `RegistryError::PackageInUse` - An execution that has not finished has a pin on the version
    async fn unregister_workflow(
        &mut self,
        package_name: &str,
        version: &str,
    ) -> Result<(), RegistryError>;

    /// Checks if a `package_signatures` row exists for the given SHA-256
    /// hash (CLOACINA-T-0571). The answer does not tell who signed. The
    /// reconciler checks the signature at load with
    /// [`Self::verify_package_signature`]. An implementation with no
    /// signature store returns `Ok(false)`.
    ///
    /// # Arguments
    ///
    /// * `package_hash` — the hex-encoded SHA-256 of the package source archive.
    async fn find_signature(&self, package_hash: &str) -> Result<bool, RegistryError> {
        // Default impl: no signature store. Implementations backed by the
        // unified DB schema override this to query `package_signatures`.
        let _ = package_hash;
        Ok(false)
    }

    /// Verifies the stored signature of a package for a load
    /// (CLOACINA-T-1062). The reconciler calls it when `require_signatures`
    /// is on.
    ///
    /// The package passes when three conditions are true:
    /// - a `package_signatures` row for its bytes names one of `org_ids`;
    /// - the key of the signer is a live trusted key of one of these IDs,
    ///   checked in order;
    /// - the signature verifies.
    ///
    /// `trust_database` holds the trusted keys. `None` means the own database
    /// of the registry. `Ok(Err(reason))` is a package that does not pass.
    /// `Err` is a check that could not run. An implementation with no
    /// signature store refuses every package.
    ///
    /// # Arguments
    ///
    /// * `package_data` — the bytes of the package source archive.
    /// * `org_ids` — the IDs whose trusted keys count, in order.
    /// * `trust_database` — the database that holds the trusted keys.
    async fn verify_package_signature(
        &self,
        package_data: &[u8],
        org_ids: &[crate::UniversalUuid],
        trust_database: Option<&crate::Database>,
    ) -> Result<Result<LoadSignature, LoadSignatureRefusal>, RegistryError> {
        let _ = (package_data, org_ids, trust_database);
        Ok(Err(LoadSignatureRefusal {
            code: "missing_signature",
            reason: "this registry stores no signatures".to_string(),
        }))
    }

    /// CLOACINA-T-0905 (more than one architecture): the compiled cdylib of
    /// `(package, version)` for `target_triple`. `None` when no artifact for
    /// that target exists.
    ///
    /// The reconciler prefers this artifact to the primary `compiled_data`.
    /// Thus an agent on an architecture other than the compiler host loads the
    /// cdylib of its own architecture. The compiler makes the builds per
    /// target in its `run_per_target` scan (CLOACINA-T-0780). `target_triple` has the
    /// `{arch}-{os}` format of
    /// [`host_target_triple`](cloacina_fleet_protocol::host_target_triple).
    /// The compiler stamp and the fail-closed comparison of the fleet use
    /// the same string.
    ///
    /// The default implementation returns `Ok(None)`: it has no store per
    /// target (filesystem, in-memory, mocks). The callers then use the primary
    /// build.
    async fn get_compiled_data_for_target(
        &self,
        package_name: &str,
        version: &str,
        target_triple: &str,
    ) -> Result<Option<Vec<u8>>, RegistryError> {
        let _ = (package_name, version, target_triple);
        Ok(None)
    }

    /// CLOACINA-T-1073: the archive of the dependencies that a compiler
    /// vendored for a Python package version and `platform` (`{arch}-{os}`).
    /// `None` when there is no archive. The package then has its own
    /// `vendor/` folder or no dependencies, or the compiler did not vendor for
    /// this platform. The loader unpacks the archive into
    /// `vendor/<platform>/` of the staged package.
    ///
    /// The default implementation returns `Ok(None)` (filesystem, in-memory,
    /// mocks).
    async fn get_python_vendor(
        &self,
        package_name: &str,
        version: &str,
        platform: &str,
    ) -> Result<Option<Vec<u8>>, RegistryError> {
        let _ = (package_name, version, platform);
        Ok(None)
    }

    /// Writes the task list of a workflow (local IDs and dependency edges)
    /// into the stored package metadata.
    ///
    /// The **Python** load path needs it. A Python package gives no cdylib,
    /// so the metadata extraction from the cdylib in `mark_build_success`
    /// does not run. The `tasks` of the row then stay empty. The reconciler
    /// reads the task graph from the scoped Runtime at load time. It calls
    /// this method to write the graph back. The API and the UI then show the
    /// task DAG as for a Rust package (CLOACINA-T-0672).
    ///
    /// # Arguments
    /// * `package_id` — the ID of the workflow package row.
    /// * `tasks` — `(local_task_id, [dependency_local_ids])` for each task.
    ///
    /// The default implementation does nothing. It is for registries that do
    /// not keep metadata (filesystem, in-memory, mocks).
    async fn persist_task_graph(
        &self,
        package_id: WorkflowPackageId,
        tasks: Vec<(String, Vec<String>)>,
    ) -> Result<(), RegistryError> {
        let _ = (package_id, tasks);
        Ok(())
    }

    /// Gets the constructor **providers** that the build packed into a package
    /// (CLOACINA-T-0836). Each item is `(provider_name, packed provider archive
    /// bytes)`. The reconciler unpacks them into a `providers/` tree. It then
    /// resolves the `constructor!` nodes of the package. The list is empty for
    /// a package with no constructors.
    ///
    /// The default implementation has no provider store (filesystem,
    /// in-memory, mocks). The implementations on the unified database schema
    /// override it and read `package_providers`.
    async fn get_package_providers(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<Vec<(String, Vec<u8>)>, RegistryError> {
        let _ = (package_name, version);
        Ok(Vec::new())
    }

    /// CLOACINA-T-0835: asks the compiler to REBUILD this package from its kept
    /// source. The compiled artifact is stale: its plugin ABI or interface
    /// version is older than the one this host expects.
    ///
    /// Returns `true` when the registry queued a rebuild. The default
    /// implementation returns `false`. A registry with no build queue
    /// (filesystem, in-memory, mocks) cannot recompile. The unified database
    /// registry sets `build_status` back to `pending`, and the compiler then
    /// claims the row.
    async fn request_recompile(
        &self,
        package_id: WorkflowPackageId,
    ) -> Result<bool, RegistryError> {
        let _ = package_id;
        Ok(false)
    }

    /// CLOACINA-T-1085: one rebuild from kept source for each package and
    /// plugin interface version. The row records it. A library of another
    /// interface (or fidius ABI) did not load in this process. The first
    /// time for the interface of this build, the row goes back to `pending`
    /// for the compiler. After that, the row gets the mark "needs a new
    /// publish" with `reason`, and no rebuild. `built_for` is the interface of
    /// the library, when the load error names it.
    ///
    /// The default implementation returns `Unchanged`. It is for registries
    /// with no build queue.
    async fn request_interface_rebuild(
        &self,
        package_id: WorkflowPackageId,
        built_for: Option<u32>,
        reason: &str,
    ) -> Result<crate::registry::workflow_registry::InterfaceRebuild, RegistryError> {
        let _ = (package_id, built_for, reason);
        Ok(crate::registry::workflow_registry::InterfaceRebuild::Unchanged)
    }

    /// CLOACINA-T-1027: records that the load refuses a built package, with
    /// the reason. The publisher reads it where a failed build shows: build
    /// status `failed` and `build_error`.
    ///
    /// The reconciler uses it for a package with a task that names an agent
    /// pool that the tenant does not have. It also uses it for a task that
    /// asks for more than one agent of its pool can hold. The registry does
    /// not offer a refused package for a load again. The publisher fixes the
    /// task or the pool and publishes again.
    ///
    /// Returns `true` when the row changed. The default implementation
    /// returns `false`. It is for registries with no build status.
    async fn refuse_package(
        &self,
        package_id: WorkflowPackageId,
        reason: &str,
    ) -> Result<bool, RegistryError> {
        let _ = (package_id, reason);
        Ok(false)
    }

    /// CLOACINA-T-1664: goes back to the version `earlier` of a package after
    /// the load of its active version `failed` failed. The registry retires
    /// `failed` with `reason`, and makes `earlier` active again, in one step.
    ///
    /// The reconciler uses it in the pass that unloaded `earlier` for
    /// `failed`. It then loads `earlier` again.
    ///
    /// Returns `true` when the registry went back. In three cases it
    /// returns `false` and changes nothing. `failed` is no longer the live
    /// version of its package. `earlier` cannot be active. A third version
    /// is active.
    ///
    /// The default implementation returns `false`. It is for registries
    /// that keep no retired version.
    async fn return_to_earlier_version(
        &self,
        failed: WorkflowPackageId,
        earlier: WorkflowPackageId,
        reason: &str,
    ) -> Result<bool, RegistryError> {
        let _ = (failed, earlier, reason);
        Ok(false)
    }

    /// Records what the load of a version gave (CLOACINA-T-1665): `error`,
    /// or a load that passed. Each server that loads the package calls it.
    ///
    /// The default implementation keeps no record.
    async fn record_load(
        &self,
        package_id: WorkflowPackageId,
        error: Option<&str>,
    ) -> Result<(), RegistryError> {
        let _ = (package_id, error);
        Ok(())
    }

    /// Returns the versions in service whose last load failed, as
    /// [`Self::record_load`] recorded it (CLOACINA-T-1665). A person who
    /// activates such a version removes its record. The reconciler then tries
    /// the load again at once.
    ///
    /// The default implementation returns none.
    async fn versions_with_load_error(
        &self,
    ) -> Result<std::collections::HashSet<WorkflowPackageId>, RegistryError> {
        Ok(std::collections::HashSet::new())
    }

    /// Returns the version that was in service before `package_id`, when no
    /// server has loaded `package_id` (CLOACINA-T-1665). After a restart, the
    /// reconciler does not know which version it had loaded.
    ///
    /// The default implementation returns `None`.
    async fn version_in_service_before(
        &self,
        package_id: WorkflowPackageId,
    ) -> Result<Option<WorkflowMetadata>, RegistryError> {
        let _ = package_id;
        Ok(None)
    }

    /// CLOACINA-T-1230: tells if each package that this registry lists has a
    /// row in the `workflow_packages` table of the runner. Only then does the
    /// reconciler record the package version of a loaded task. An execution
    /// pins that row (CLOACINA-T-1137), and a pin to a missing row stops the
    /// execution. Default: `true`. The filesystem registry of
    /// `cloacinactl daemon` keeps no rows.
    fn keeps_package_rows(&self) -> bool {
        true
    }

    /// CLOACINA-T-1075: the metadata document that the compiler stored for a
    /// package row (CLOACINA-T-1074), with the reason of a failed describe.
    /// `None` when the row does not exist.
    ///
    /// The reconciler reads it to load a package without its code
    /// ([`PackageLoadMode::MetadataOnly`](crate::registry::PackageLoadMode)).
    /// The default implementation has no document store (filesystem,
    /// in-memory, mocks). Thus no package loads in that mode.
    async fn get_package_description(
        &self,
        package_id: WorkflowPackageId,
    ) -> Result<Option<crate::registry::workflow_registry::StoredDescription>, RegistryError> {
        let _ = package_id;
        Ok(None)
    }

    /// CLOACINA-T-1119: the revoke marker of the trusted keys of `org_ids`.
    /// The registry reads it from `trust_database` (`None`: the own database
    /// of the registry). `Ok(None)`: this registry stores no keys, and the
    /// reconciler checks no loaded package again. The default implementation
    /// returns `Ok(None)`.
    async fn signer_revoke_marker(
        &self,
        org_ids: &[crate::UniversalUuid],
        trust_database: Option<&crate::Database>,
    ) -> Result<Option<SignerRevokeMarker>, RegistryError> {
        let _ = (org_ids, trust_database);
        Ok(None)
    }

    /// CLOACINA-T-1119: checks a loaded package again after a revoke of a
    /// key. It uses the hash that the load check computed. The rules are those
    /// of [`Self::verify_package_signature`]. `Err` is a check that could not
    /// run, and it refuses nothing. The default implementation is a check that
    /// cannot run.
    async fn recheck_package_signature(
        &self,
        package_hash: &str,
        org_ids: &[crate::UniversalUuid],
        trust_database: Option<&crate::Database>,
    ) -> Result<Result<LoadSignature, LoadSignatureRefusal>, RegistryError> {
        let _ = (package_hash, org_ids, trust_database);
        Err(RegistryError::Internal(
            "this registry stores no signatures".to_string(),
        ))
    }

    /// CLOACINA-T-1745: the package versions that a run can use. These are each
    /// version that no other version replaced, in each build state. A replaced
    /// version is one of them while a run with a pin to it has not ended. The check after a revoke
    /// goes over them. So it finds a version that this process did not load.
    ///
    /// The default implementation returns none. It is for registries that
    /// store no signatures.
    async fn versions_in_use(&self) -> Result<Vec<VersionInUse>, RegistryError> {
        Ok(Vec::new())
    }

    /// CLOACINA-T-1745: the fingerprint of a key that signed the package and
    /// had the trust of `org_ids` at some time. The caller asks it for a
    /// package with no live signer, so a revoke took the trust. `None`: the
    /// trust never was, and a person can still give it. The databases are
    /// those of [`Self::verify_package_signature`]. The default implementation
    /// returns `None`.
    async fn revoked_signer_of(
        &self,
        package_hash: &str,
        org_ids: &[crate::UniversalUuid],
        trust_database: Option<&crate::Database>,
    ) -> Result<Option<String>, RegistryError> {
        let _ = (package_hash, org_ids, trust_database);
        Ok(None)
    }

    /// CLOACINA-T-1119: cancels the executions of a package version that have
    /// not ended. These are the executions pinned to `(package_name, version)`.
    /// While no other version of the package is active, they are also the
    /// executions of `workflow_name` with no pin to a version of it yet. Each one ends
    /// `Cancelled`, with `reason` as its error.
    /// Returns the number of cancelled executions. The default implementation
    /// cancels none.
    async fn cancel_package_runs(
        &self,
        package_name: &str,
        version: &str,
        workflow_name: Option<&str>,
        reason: &str,
    ) -> Result<usize, RegistryError> {
        let _ = (package_name, version, workflow_name, reason);
        Ok(0)
    }

    /// CLOACINA-T-1119: appends an audit row to the audit record in
    /// `trust_database` (`None`: the own database of the registry). The
    /// default implementation keeps no audit record.
    async fn write_audit_event(
        &self,
        event: crate::dal::unified::audit_events::NewAuditEvent,
        trust_database: Option<&crate::Database>,
    ) -> Result<(), RegistryError> {
        let _ = (event, trust_database);
        Ok(())
    }
}
