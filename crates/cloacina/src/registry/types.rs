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

//! Data types for the workflow registry system.
//!
//! This module defines the core data structures used throughout the registry,
//! including workflow metadata, package information, and identifiers.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Unique identifier for a workflow package.
///
/// This ID is used to reference a specific registered workflow package
/// in both the metadata and binary storage systems.
pub type WorkflowPackageId = Uuid;

/// Metadata for a registered workflow package.
///
/// This structure contains all the descriptive information about a workflow
/// package, stored in the `workflow_packages` table. It includes both
/// user-provided metadata and system-generated information.
///
/// # Examples
///
/// ```rust
/// use cloacina::registry::WorkflowMetadata;
/// use uuid::Uuid;
/// use chrono::Utc;
///
/// let metadata = WorkflowMetadata {
///     id: Uuid::new_v4(),
///     registry_id: Uuid::new_v4(),
///     package_name: "analytics_pipeline".to_string(),
///     workflow_name: "analytics_workflow".to_string(),
///     version: "1.0.0".to_string(),
///     description: Some("Customer analytics workflow".to_string()),
///     author: Some("Data Team".to_string()),
///     tasks: vec!["extract_data".to_string(), "transform_data".to_string()],
///     task_graph: vec![],
///     schedules: vec!["daily_analytics".to_string()],
///     created_at: Utc::now(),
///     updated_at: Utc::now(),
///     paused: false,
///     declared_params: vec![],
///     declared_surfaces: vec![],
///     workflow_triggers: vec![],
/// };
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkflowMetadata {
    /// Unique identifier for this workflow package
    pub id: WorkflowPackageId,

    /// Foreign key to the workflow_registry table
    pub registry_id: Uuid,

    /// Name of the workflow package (e.g., "analytics_pipeline")
    pub package_name: String,

    /// Name of the executable workflow inside the package (e.g.,
    /// "analytics_workflow"). This is the identifier the runner registry is
    /// keyed by and is what callers must use to execute the workflow. It often
    /// differs from `package_name` (package `demo-slow-rust` →
    /// workflow `demo_slow_workflow`). (CLOACI-T-0671)
    pub workflow_name: String,

    /// Semantic version of the package (e.g., "1.0.0")
    pub version: String,

    /// Optional human-readable description
    pub description: Option<String>,

    /// Optional author information
    pub author: Option<String>,

    /// List of task IDs included in this package
    pub tasks: Vec<String>,

    /// The task dependency graph: one node per task with its upstream
    /// dependencies, so consumers (the UI) can render the full DAG. Derived
    /// from the persisted package metadata's task list. Empty for packages
    /// predating task-graph persistence. (CLOACI-T-0663)
    #[serde(default)]
    pub task_graph: Vec<WorkflowTaskNode>,

    /// List of schedule names defined in this package
    pub schedules: Vec<String>,

    /// When this package was registered
    pub created_at: DateTime<Utc>,

    /// When this package metadata was last updated
    pub updated_at: DateTime<Utc>,

    /// Whether this workflow is paused (CLOACI-T-0749). When true, new
    /// executions are refused at the execute chokepoint. Defaults to false for
    /// older serialized data and non-DB registry backends.
    #[serde(default)]
    pub paused: bool,

    /// CLOACI-I-0128: declared input params (named, JSON-Schema-typed slots) the
    /// workflow accepts at execute time. Empty when the workflow declares none
    /// or predates the input-interface entrypoint.
    #[serde(default)]
    pub declared_params: Vec<cloacina_api_types::InputSlot>,

    /// CLOACI-I-0128 (T-0758): declared input interfaces of the package's
    /// non-workflow injectable surfaces (graphs/reactors/accumulators), used to
    /// validate operator injections. Empty when none are declared.
    #[serde(default)]
    pub declared_surfaces: Vec<cloacina_api_types::DeclaredSurface>,

    /// CLOACI-T-0777: trigger names this workflow subscribes to, from
    /// `#[workflow(triggers = […])]`. A manual trigger fire fans out to every
    /// workflow whose list includes the fired trigger — this is the runtime
    /// source of truth for that fan-out (schedules carry only the trigger's
    /// primary `on` workflow). Empty when the workflow subscribes to none.
    #[serde(default)]
    pub workflow_triggers: Vec<String>,
}

/// A single source file extracted from a package's retained `.cloacina`
/// archive for read-only display (CLOACI-T-0750).
///
/// `path` is relative to the package source root (e.g. `"src/lib.rs"`,
/// `"package.toml"`) and always uses forward slashes. Only UTF-8 text files
/// are represented; binary and oversized files are omitted by the extractor.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkflowSourceFile {
    /// Path relative to the package source root, using forward slashes.
    pub path: String,

    /// UTF-8 file contents.
    pub contents: String,
}

/// One node in a workflow's task dependency graph (CLOACI-T-0663).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkflowTaskNode {
    /// Local task id (the node id), e.g. `"validate"`.
    pub id: String,

    /// Local ids of the tasks this task depends on (its incoming edges).
    pub dependencies: Vec<String>,

    /// Optional human-readable task description.
    pub description: Option<String>,

    /// CLOACI-T-0752 "what" — short summary parsed from the task's
    /// doc-comment/docstring. `None` when undocumented.
    #[serde(default)]
    pub doc_what: Option<String>,

    /// CLOACI-T-0752 "why" — rationale parsed from the doc-comment/docstring.
    /// `None` when undocumented.
    #[serde(default)]
    pub doc_why: Option<String>,
}

/// Package metadata extracted from a .cloacina file.
///
/// This structure represents the metadata embedded in the packaged workflow
/// file itself, typically extracted during the packaging process by cloacina-ctl.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageMetadata {
    /// Package name from the workflow macro
    pub package: String,

    /// Version from Cargo.toml
    pub version: String,

    /// Optional description
    pub description: Option<String>,

    /// Optional author from Cargo.toml
    pub author: Option<String>,

    /// Build metadata
    pub build_info: BuildInfo,

    /// Task information
    pub tasks: Vec<TaskInfo>,

    /// Schedule information
    pub schedules: Vec<ScheduleInfo>,
}

/// Build information embedded in the package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildInfo {
    /// Rust compiler version used
    pub rustc_version: String,

    /// Cloacina version used
    pub cloacina_version: String,

    /// Build timestamp
    pub build_timestamp: DateTime<Utc>,

    /// Target architecture
    pub target: String,
}

/// Basic task information from package metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskInfo {
    /// Task identifier
    pub id: String,

    /// Task dependencies
    pub dependencies: Vec<String>,

    /// Optional task description
    pub description: Option<String>,
}

/// Schedule information from package metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleInfo {
    /// Schedule name
    pub name: String,

    /// Cron expression
    pub cron: String,

    /// Workflow to execute
    pub workflow: String,
}

/// A workflow package ready for registration.
///
/// This structure combines the extracted metadata with the raw binary
/// data of the compiled workflow .so file.
#[derive(Debug)]
pub struct WorkflowPackage {
    /// Metadata extracted from the package
    pub metadata: PackageMetadata,

    /// Raw binary data of the .so file
    pub package_data: Vec<u8>,
}

impl WorkflowPackage {
    /// Create a new workflow package from metadata and binary data.
    pub fn new(metadata: PackageMetadata, package_data: Vec<u8>) -> Self {
        Self {
            metadata,
            package_data,
        }
    }

    /// Load a workflow package from a .cloacina file.
    ///
    /// # Arguments
    ///
    /// * `path` - Path to the .cloacina package file
    ///
    /// # Returns
    ///
    /// * `Ok(WorkflowPackage)` - Successfully loaded package
    /// * `Err(std::io::Error)` - If file operations fail
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use cloacina::registry::WorkflowPackage;
    ///
    /// # fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let package = WorkflowPackage::from_file("analytics.cloacina")?;
    /// println!("Loaded package: {} v{}",
    ///     package.metadata.package,
    ///     package.metadata.version
    /// );
    /// # Ok(())
    /// # }
    /// ```
    pub fn from_file(_path: impl AsRef<std::path::Path>) -> Result<Self, std::io::Error> {
        // This will be implemented to use cloacina-ctl's extraction logic
        todo!("Implement using cloacina-ctl archive extraction")
    }
}

/// A loaded workflow with both metadata and binary data.
///
/// This structure is returned when retrieving a workflow from the registry,
/// containing all the information needed to execute the workflow.
#[derive(Debug)]
pub struct LoadedWorkflow {
    /// Full metadata from the database
    pub metadata: WorkflowMetadata,

    /// Source archive (.cloacina bzip2 tar) from registry storage
    pub package_data: Vec<u8>,

    /// Compiled cdylib bytes produced by the compiler service.
    /// `None` for pure-Python packages; `Some` for Rust/mixed packages.
    pub compiled_data: Option<Vec<u8>>,
}

impl LoadedWorkflow {
    /// Create a new loaded workflow.
    pub fn new(
        metadata: WorkflowMetadata,
        package_data: Vec<u8>,
        compiled_data: Option<Vec<u8>>,
    ) -> Self {
        Self {
            metadata,
            package_data,
            compiled_data,
        }
    }
}
