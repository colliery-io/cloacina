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

//! # Workflow Registry
//!
//! This module stores packages and loads their workflows at run time.
//! A package is a `.cloacina` source archive that `cloacinactl package pack`
//! makes. The registry keeps each package with its version and its tenant.
//!
//! ## Architecture
//!
//! The registry uses two tables:
//! - `workflow_registry`: the bytes of each package archive, by id.
//! - `workflow_packages`: the metadata of each package, with a foreign key to `workflow_registry`.
//!
//! With this split, a metadata query does not read the archive bytes.
//! The archive bytes can also move to a different store later.
//!
//! ## Key Components
//!
//! - [`traits`]: the traits of the registry and of its storage.
//! - [`types`]: the data types for packages, workflows and metadata.
//! - [`error`]: the error types of the registry.
//! - [`storage`]: the storage backends (database and filesystem).
//!
//! ## Usage Example
//!
//! ```rust,no_run
//! use cloacina::dal::UnifiedRegistryStorage;
//! use cloacina::database::Database;
//! use cloacina::registry::{WorkflowRegistry, WorkflowRegistryImpl};
//!
//! # async fn example(database: Database) -> Result<(), Box<dyn std::error::Error>> {
//! // Create storage backend (the database or the filesystem)
//! let storage = UnifiedRegistryStorage::new(database.clone());
//! // or: let storage = cloacina::dal::FilesystemRegistryStorage::new("/var/lib/cloacina/registry")?;
//!
//! // Create registry with chosen storage
//! let mut registry = WorkflowRegistryImpl::new(storage, database)?;
//!
//! // Register a packaged workflow: the bytes of a `.cloacina` archive
//! let package_data = std::fs::read("analytics.cloacina")?;
//! let package_id = registry.register_workflow(package_data).await?;
//!
//! // List registered workflows
//! let workflows = registry.list_workflows().await?;
//!
//! // Load and execute
//! let loaded = registry.get_workflow("analytics", "1.0.0").await?;
//! # Ok(())
//! # }
//! ```

mod dal_ext;
pub mod loader;
pub mod package_description;
pub mod placement_check;
pub mod plugin_interface;
pub mod reconciler;
pub mod storage;
pub mod traits;
pub mod types;
pub mod workflow_registry;

// Re-export commonly used types
pub use cloacina_storage::registry::error;
pub use dal_ext::{PackageTaskSettings, RegistryDal, VersionTaskSettings};
pub use error::{LoaderError, RegistryError, StorageError};
pub use loader::{PackageLoader, TaskRegistrar};
pub use package_description::{PACKAGE_DESCRIPTION_VERSION, PackageDescription, TaskDescription};
pub use placement_check::{
    PlacedTask, TaskPlacementCheck, register_task_placement_check, task_placement_check,
};
pub use reconciler::{
    CronWorkflowRegistrar, PackageLoadMode, PackageStatusDetail, ReactorSubscriptionRegistrar,
    ReconcileNow, ReconcileResult, ReconcilerConfig, ReconcilerStatus, RegistryReconciler,
    TriggerSchedule,
};
pub use traits::{
    LoadSignature, LoadSignatureRefusal, RegistryStorage, SignerRevokeMarker, VersionInUse,
    WorkflowRegistry,
};
pub use types::{LoadedWorkflow, WorkflowMetadata, WorkflowPackageId, WorkflowSourceFile};
pub use workflow_registry::WorkflowRegistryImpl;
pub use workflow_registry::filesystem::FilesystemWorkflowRegistry;
