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

//! Core trait definitions for the workflow registry system.
//!
//! This module defines the fundamental traits that enable pluggable storage
//! backends and consistent registry operations across different implementations.

use async_trait::async_trait;

use crate::models::workflow_packages::StorageType;
use crate::registry::error::{RegistryError, StorageError};
use crate::registry::types::{LoadedWorkflow, WorkflowMetadata, WorkflowPackageId};

/// A package whose stored signature passed the load check
/// ([`WorkflowRegistry::verify_package_signature`]).
#[derive(Debug, Clone)]
pub struct LoadSignature {
    /// SHA-256 hex of the package bytes.
    pub package_hash: String,
    /// Fingerprint of the key that signed the package.
    pub signer_fingerprint: String,
    /// The organization whose trusted keys hold the signer's key.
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

/// What the reconciler reads on each pass to learn that a trusted key was
/// revoked (CLOACINA-T-1119): the number of revoked trusted keys of the
/// organizations whose keys count, and the latest `revoked_at` among them.
/// Any revoke in one of them changes it. CLOACINA-T-1151: the keys of a child
/// org trusted through a trust ACL count too, and so do the revoked ACLs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignerRevokeMarker {
    /// How many trusted keys of the organizations, and of the child orgs
    /// they trust through a trust ACL, are revoked.
    pub revoked_keys: usize,
    /// How many trust ACLs of the organizations are revoked.
    pub revoked_trust_acls: usize,
    /// The latest revoke among them.
    pub last_revoked_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Main trait for workflow registry operations.
///
/// The `WorkflowRegistry` trait defines the core operations for managing
/// packaged workflows. Implementations handle the coordination between
/// binary storage and metadata management.
///
/// # Implementation Notes
///
/// - Implementations should validate packages before registration
/// - Task namespace isolation must be maintained
/// - Version conflicts should be handled gracefully
/// - Cleanup should be thorough when unregistering workflows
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
    /// Register a new packaged workflow from binary data.
    ///
    /// This operation:
    /// 1. Extracts metadata from the binary package data
    /// 2. Validates the package structure and metadata
    /// 3. Stores the binary data in registry storage
    /// 4. Stores metadata in the database
    /// 5. Registers tasks with the global task registry
    ///
    /// # Arguments
    ///
    /// * `package_data` - Raw binary data of the .cloacina package file
    ///
    /// # Returns
    ///
    /// * `Ok(WorkflowPackageId)` - Unique identifier for the registered package
    /// * `Err(RegistryError)` - If registration fails
    ///
    /// # Errors
    ///
    /// - `RegistryError::PackageExists` - If package/version already exists
    /// - `RegistryError::ValidationError` - If package validation fails
    /// - `RegistryError::StorageError` - If storage operations fail
    /// - `RegistryError::Loader` - If metadata extraction fails
    async fn register_workflow(
        &mut self,
        package_data: Vec<u8>,
    ) -> Result<WorkflowPackageId, RegistryError>;

    /// Retrieve a specific workflow package by name and version.
    ///
    /// This operation:
    /// 1. Queries metadata from the database
    /// 2. Retrieves binary data from storage if found
    /// 3. Returns both metadata and binary for loading
    ///
    /// # Arguments
    ///
    /// * `package_name` - Name of the workflow package
    /// * `version` - Specific version to retrieve
    ///
    /// # Returns
    ///
    /// * `Ok(Some(LoadedWorkflow))` - If the workflow exists
    /// * `Ok(None)` - If no matching workflow is found
    /// * `Err(RegistryError)` - If retrieval fails
    async fn get_workflow(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<Option<LoadedWorkflow>, RegistryError>;

    /// List all registered workflows in the registry.
    ///
    /// Returns metadata for all workflows without loading binary data.
    /// This enables efficient browsing of available workflows.
    ///
    /// # Returns
    ///
    /// * `Ok(Vec<WorkflowMetadata>)` - List of all workflow metadata
    /// * `Err(RegistryError)` - If listing fails
    ///
    /// # Performance Note
    ///
    /// This operation only queries the metadata table, not the binary storage,
    /// making it efficient even with many registered workflows.
    async fn list_workflows(&self) -> Result<Vec<WorkflowMetadata>, RegistryError>;

    /// Unregister a workflow package from the registry.
    ///
    /// This operation:
    /// 1. Unregisters all tasks from the global task registry
    /// 2. Removes metadata from the database
    /// 3. Deletes binary data from storage (via cascade)
    /// 4. Cleans up any active schedules
    ///
    /// # Arguments
    ///
    /// * `package_name` - Name of the workflow package
    /// * `version` - Specific version to unregister
    ///
    /// # Returns
    ///
    /// * `Ok(())` - If unregistration succeeds
    /// * `Err(RegistryError)` - If unregistration fails
    ///
    /// # Errors
    ///
    /// - `RegistryError::PackageNotFound` - If package/version doesn't exist
    /// - `RegistryError::InUse` - If workflow has active executions
    async fn unregister_workflow(
        &mut self,
        package_name: &str,
        version: &str,
    ) -> Result<(), RegistryError>;

    /// Check whether a `package_signatures` row exists for the given
    /// SHA-256 hash (CLOACI-T-0571). It says nothing about who signed: the
    /// reconciler's check at load is
    /// [`Self::verify_package_signature`]. Implementations that don't have
    /// a signature backing store return `Ok(false)`.
    ///
    /// # Arguments
    ///
    /// * `package_hash` — hex-encoded SHA-256 of the package source archive.
    async fn find_signature(&self, package_hash: &str) -> Result<bool, RegistryError> {
        // Default impl: no signature store. Implementations backed by the
        // unified DB schema override this to query `package_signatures`.
        let _ = package_hash;
        Ok(false)
    }

    /// Verify the stored signature of a package for a load (CLOACINA-T-1062).
    /// The reconciler calls it when `require_signatures` is on.
    ///
    /// The package passes when a `package_signatures` row for its bytes was
    /// stored for one of `org_ids`, the signer's key is a live trusted key
    /// of one of them (asked in order), and the signature verifies.
    /// `trust_database` is where the trusted keys are; `None` means the
    /// registry's own database. `Ok(Err(reason))` is a package that does not
    /// pass; `Err` is a check that could not run. Implementations with no
    /// signature store refuse every package.
    ///
    /// # Arguments
    ///
    /// * `package_data` — the bytes of the package source archive.
    /// * `org_ids` — the organizations whose trusted keys count, in order.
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

    /// CLOACI-T-0905 (multi-arch): the compiled cdylib for `(package, version)`
    /// built for `target_triple`, or `None` when no per-target artifact exists.
    ///
    /// The reconciler prefers this over the primary `compiled_data` so an agent on
    /// a different arch than the compiler host loads ITS OWN arch's cdylib (per-
    /// target builds come from the compiler's `run_per_target` scan, T-0780).
    /// `target_triple` uses the same `{arch}-{os}` format as
    /// [`host_target_triple`](crate::fleet::protocol::host_target_triple) — the
    /// string both the compiler stamping and the fleet's fail-closed comparison
    /// already share.
    ///
    /// Default impl returns `Ok(None)` (no per-target store — filesystem,
    /// in-memory, mocks), which makes callers fall back to the primary build.
    async fn get_compiled_data_for_target(
        &self,
        package_name: &str,
        version: &str,
        target_triple: &str,
    ) -> Result<Option<Vec<u8>>, RegistryError> {
        let _ = (package_name, version, target_triple);
        Ok(None)
    }

    /// CLOACINA-T-1073: the archive of the dependencies a compiler vendored
    /// for a Python package version and `platform` (`{arch}-{os}`), or `None`
    /// when there is none: the package ships its own `vendor/` folder, has no
    /// dependencies, or the compiler did not vendor for this platform. The
    /// loader unpacks it into `vendor/<platform>/` of the staged package.
    ///
    /// Default impl returns `Ok(None)` (filesystem, in-memory, mocks).
    async fn get_python_vendor(
        &self,
        package_name: &str,
        version: &str,
        platform: &str,
    ) -> Result<Option<Vec<u8>>, RegistryError> {
        let _ = (package_name, version, platform);
        Ok(None)
    }

    /// Persist a workflow's task list (local ids + dependency edges) into the
    /// stored package metadata.
    ///
    /// This exists for the **Python** load path: Python packages produce no
    /// cdylib, so the cdylib-based metadata extraction in `mark_build_success`
    /// never runs and the row's `tasks` stay empty. The reconciler captures the
    /// task graph from the scoped Runtime at load time and calls this to write
    /// it back, so the API/UI can show the task DAG the same way Rust packages
    /// do. (CLOACI-T-0672)
    ///
    /// # Arguments
    /// * `package_id` — the workflow package row id.
    /// * `tasks` — `(local_task_id, [dependency_local_ids])` per task.
    ///
    /// Default impl is a no-op for registries that don't persist metadata
    /// (filesystem, in-memory, mocks).
    async fn persist_task_graph(
        &self,
        package_id: WorkflowPackageId,
        tasks: Vec<(String, Vec<String>)>,
    ) -> Result<(), RegistryError> {
        let _ = (package_id, tasks);
        Ok(())
    }

    /// Fetch the bundled constructor **providers** stored for a package
    /// (CLOACI-T-0836): `(provider_name, packed provider archive bytes)` pairs the
    /// reconciler unpacks into a `providers/` tree before resolving the package's
    /// `constructor!` nodes. Empty for packages that use no constructors.
    ///
    /// Default impl: no provider store (filesystem, in-memory, mocks).
    /// Implementations backed by the unified DB schema override this to query
    /// `package_providers`.
    async fn get_package_providers(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<Vec<(String, Vec<u8>)>, RegistryError> {
        let _ = (package_name, version);
        Ok(Vec::new())
    }

    /// CLOACI-T-0835: ask the compiler to REBUILD this package from its
    /// retained source, because its compiled artifact is stale (built against
    /// an older plugin ABI / interface version than this host expects).
    ///
    /// Returns `true` when a rebuild was actually scheduled. Default impl: not
    /// supported (`false`) — registries without a build pipeline (filesystem,
    /// in-memory, mocks) can't recompile. The unified-DB registry overrides
    /// this to flip `build_status` back to `pending` for the compiler to claim.
    async fn request_recompile(
        &self,
        package_id: WorkflowPackageId,
    ) -> Result<bool, RegistryError> {
        let _ = package_id;
        Ok(false)
    }

    /// CLOACINA-T-1085: the one rebuild from kept source per package per
    /// plugin interface version, recorded on the row. A library of another
    /// interface (or fidius ABI) failed to load in this process. The first
    /// time for this build's interface the row goes back to `pending` for the
    /// compiler; after that it is marked as needing a new publish with
    /// `reason`, and no rebuild is asked for. `built_for` is the interface
    /// the library was built for, when the load error names it.
    ///
    /// Default impl: not supported (`Unchanged`), for registries with no
    /// build pipeline.
    async fn request_interface_rebuild(
        &self,
        package_id: WorkflowPackageId,
        built_for: Option<u32>,
        reason: &str,
    ) -> Result<crate::registry::workflow_registry::InterfaceRebuild, RegistryError> {
        let _ = (package_id, built_for, reason);
        Ok(crate::registry::workflow_registry::InterfaceRebuild::Unchanged)
    }

    /// CLOACINA-T-1027: record that a built package is refused at load, with
    /// the reason, where the publisher reads a failed build: build status
    /// `failed` and `build_error`.
    ///
    /// Used for a package whose task names an agent pool the tenant does not
    /// have, or requests more than one agent of its pool can hold. A refused
    /// package is not offered for loading again. The publisher fixes the task
    /// or the pool and publishes again.
    ///
    /// Returns `true` when the row was changed. Default impl: not supported
    /// (`false`), for registries with no build status.
    async fn refuse_package(
        &self,
        package_id: WorkflowPackageId,
        reason: &str,
    ) -> Result<bool, RegistryError> {
        let _ = (package_id, reason);
        Ok(false)
    }

    /// CLOACINA-T-1230: whether each package this registry lists has a row
    /// in the runner's `workflow_packages` table. The reconciler records the
    /// package version of a loaded task only then: an execution is pinned to
    /// that row (CLOACINA-T-1137), and a pin to a row that does not exist
    /// stops the execution. Default: `true`. The filesystem registry of
    /// `cloacinactl daemon` keeps no rows.
    fn keeps_package_rows(&self) -> bool {
        true
    }

    /// CLOACINA-T-1075: the metadata document the compiler stored for a
    /// package row (CLOACINA-T-1074), with the reason of a failed describe.
    /// `None` when the row does not exist.
    ///
    /// The reconciler reads it to load a package without its code
    /// ([`PackageLoadMode::MetadataOnly`](crate::registry::PackageLoadMode)).
    /// Default impl: no document store (filesystem, in-memory, mocks), so no
    /// package loads in that mode.
    async fn get_package_description(
        &self,
        package_id: WorkflowPackageId,
    ) -> Result<Option<crate::registry::workflow_registry::StoredDescription>, RegistryError> {
        let _ = package_id;
        Ok(None)
    }

    /// CLOACINA-T-1119: the revoke marker of the trusted keys of `org_ids`,
    /// read from `trust_database` (`None`: the registry's own database).
    /// `Ok(None)`: this registry stores no keys, and the reconciler checks
    /// no loaded package again. Default impl: `Ok(None)`.
    async fn signer_revoke_marker(
        &self,
        org_ids: &[crate::UniversalUuid],
        trust_database: Option<&crate::Database>,
    ) -> Result<Option<SignerRevokeMarker>, RegistryError> {
        let _ = (org_ids, trust_database);
        Ok(None)
    }

    /// CLOACINA-T-1119: the check of a loaded package again, by the hash the
    /// load check computed, after a key was revoked. The same rules as
    /// [`Self::verify_package_signature`]. `Err` is a check that could not
    /// run, and refuses nothing. Default impl: a check that cannot run.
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

    /// CLOACINA-T-1119: cancel the runs of a package version that have not
    /// ended: the executions pinned to `(package_name, version)`, and the
    /// executions of `workflow_name` not yet pinned to any version of the
    /// package. Each ends `Cancelled` with `reason` as its error. Returns how
    /// many were cancelled. Default impl: none.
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

    /// CLOACINA-T-1119: append an audit row to the audit record in
    /// `trust_database` (`None`: the registry's own database). Default impl:
    /// no audit record.
    async fn write_audit_event(
        &self,
        event: crate::dal::unified::audit_events::NewAuditEvent,
        trust_database: Option<&crate::Database>,
    ) -> Result<(), RegistryError> {
        let _ = (event, trust_database);
        Ok(())
    }
}

/// Trait for binary storage backends.
///
/// The `RegistryStorage` trait provides a simple key-value interface for
/// storing workflow binary data. This abstraction enables different storage
/// backends (PostgreSQL, object storage, filesystem) to be used interchangeably.
///
/// # Implementation Notes
///
/// - Storage should be content-addressable where possible
/// - Binary integrity should be verified
/// - Cleanup should be atomic with metadata deletion
///
/// # Examples
///
/// ```rust,no_run
/// use cloacina::registry::RegistryStorage;
///
/// # async fn example(mut storage: impl RegistryStorage) -> Result<(), Box<dyn std::error::Error>> {
/// // Store binary data
/// let data = std::fs::read("workflow.so")?;
/// let id = storage.store_binary(data).await?;
///
/// // Retrieve binary data
/// if let Some(data) = storage.retrieve_binary(&id).await? {
///     println!("Retrieved {} bytes", data.len());
/// }
///
/// // Delete when no longer needed
/// storage.delete_binary(&id).await?;
/// # Ok(())
/// # }
/// ```
#[async_trait]
pub trait RegistryStorage: Send + Sync {
    /// Store binary workflow data in the storage backend.
    ///
    /// # Arguments
    ///
    /// * `data` - Raw binary data (.so file contents)
    ///
    /// # Returns
    ///
    /// * `Ok(String)` - Unique identifier for retrieving the data
    /// * `Err(StorageError)` - If storage fails
    ///
    /// # Implementation Note
    ///
    /// The returned ID should be suitable for use as a foreign key
    /// in the workflow_packages table.
    async fn store_binary(&mut self, data: Vec<u8>) -> Result<String, StorageError>;

    /// Retrieve binary workflow data from storage.
    ///
    /// # Arguments
    ///
    /// * `id` - Unique identifier from store_binary
    ///
    /// # Returns
    ///
    /// * `Ok(Some(Vec<u8>))` - Binary data if found
    /// * `Ok(None)` - If no data exists for the given ID
    /// * `Err(StorageError)` - If retrieval fails
    async fn retrieve_binary(&self, id: &str) -> Result<Option<Vec<u8>>, StorageError>;

    /// Delete binary workflow data from storage.
    ///
    /// # Arguments
    ///
    /// * `id` - Unique identifier from store_binary
    ///
    /// # Returns
    ///
    /// * `Ok(())` - If deletion succeeds (or data doesn't exist)
    /// * `Err(StorageError)` - If deletion fails
    ///
    /// # Note
    ///
    /// Implementations should be idempotent - deleting non-existent
    /// data should succeed silently.
    async fn delete_binary(&mut self, id: &str) -> Result<(), StorageError>;

    /// Returns the storage type for this backend.
    ///
    /// This is used to record where the binary data is stored
    /// in the workflow_packages metadata table.
    ///
    /// # Returns
    ///
    /// * `StorageType::Database` - For database-backed storage (PostgreSQL, SQLite)
    /// * `StorageType::Filesystem` - For filesystem-backed storage
    fn storage_type(&self) -> StorageType;
}
