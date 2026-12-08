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

//! Data types of the workflow registry.
//!
//! This module defines the data types that the registry uses: the metadata of
//! a workflow, the data of a package, and the identifiers.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The unique identifier of a workflow package.
///
/// The metadata store and the binary store use this ID to refer to one
/// registered workflow package.
pub type WorkflowPackageId = Uuid;

/// The metadata of a registered workflow package.
///
/// This structure holds the descriptive data of a workflow package from the
/// `workflow_packages` table. It holds metadata from the user and data that
/// the system makes.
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
    /// The unique identifier of this workflow package.
    pub id: WorkflowPackageId,

    /// The foreign key to the `workflow_registry` table.
    pub registry_id: Uuid,

    /// The name of the workflow package (for example, "analytics_pipeline").
    pub package_name: String,

    /// The name of the workflow in the package (for example,
    /// "analytics_workflow"). The runner registry uses this name as its key.
    /// A caller uses this name to execute the workflow. It often
    /// differs from `package_name` (package `demo-slow-rust` →
    /// workflow `demo_slow_workflow`). (CLOACINA-T-0671)
    pub workflow_name: String,

    /// The semantic version of the package (for example, "1.0.0").
    pub version: String,

    /// An optional description for a person to read.
    pub description: Option<String>,

    /// The optional author of the package.
    pub author: Option<String>,

    /// The IDs of the tasks in this package.
    pub tasks: Vec<String>,

    /// The task dependency graph: one node for each task, with its upstream
    /// dependencies. A consumer (the UI) uses it to draw the full DAG. The
    /// registry makes it from the task list of the stored package metadata.
    /// It is empty for a package that is older than this field. (CLOACINA-T-0663)
    #[serde(default)]
    pub task_graph: Vec<WorkflowTaskNode>,

    /// The names of the schedules that this package defines.
    pub schedules: Vec<String>,

    /// The time of the registration of this package.
    pub created_at: DateTime<Utc>,

    /// The time of the last update of this package metadata.
    pub updated_at: DateTime<Utc>,

    /// Tells if an operator paused this workflow (CLOACINA-T-0749). When it is true, the
    /// execute path refuses new executions. It is false for older serialized
    /// data and for registry backends that are not a database.
    #[serde(default)]
    pub paused: bool,

    /// COLLIERY-I-0127: the declared input params that the workflow accepts at
    /// execute time. Each param is a named slot with a JSON Schema type. It is
    /// empty when the workflow declares none, or is older than the input interface.
    #[serde(default)]
    pub declared_params: Vec<cloacina_api_types::InputSlot>,

    /// COLLIERY-I-0127 (CLOACINA-T-0758): the declared input interfaces of the other
    /// surfaces of the package that accept an injection (graphs, reactors,
    /// accumulators). The server uses them to validate an operator injection.
    /// It is empty when the package declares none.
    #[serde(default)]
    pub declared_surfaces: Vec<cloacina_api_types::DeclaredSurface>,

    /// CLOACINA-T-0777: the names of the triggers that this workflow subscribes
    /// to, from `#[workflow(triggers = […])]`. When a person fires a trigger,
    /// each workflow with that trigger in this list starts. This list is the
    /// source of truth for that fan-out at run time. A schedule holds only the
    /// primary `on` workflow of its trigger. It is empty when the workflow
    /// subscribes to no trigger.
    #[serde(default)]
    pub workflow_triggers: Vec<String>,
}

/// One source file from the retained `.cloacina` archive of a package,
/// for read-only display (CLOACINA-T-0750).
///
/// `path` is relative to the source root of the package (for example,
/// `"src/lib.rs"`, `"package.toml"`), and always uses forward slashes. This
/// type holds only UTF-8 text files. The extractor omits binary files and
/// files that are too large.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkflowSourceFile {
    /// The path relative to the source root of the package, with forward slashes.
    pub path: String,

    /// The UTF-8 contents of the file.
    pub contents: String,
}

/// One node in the task dependency graph of a workflow (CLOACINA-T-0663).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkflowTaskNode {
    /// The local task id (the node id), for example `"validate"`.
    pub id: String,

    /// The local ids of the tasks that this task depends on (its incoming edges).
    pub dependencies: Vec<String>,

    /// An optional description of the task for a person to read.
    pub description: Option<String>,

    /// CLOACINA-T-0752 "what": a short summary from the doc comment or the
    /// docstring of the task. It is `None` when the task has no doc.
    #[serde(default)]
    pub doc_what: Option<String>,

    /// CLOACINA-T-0752 "why": the rationale from the doc comment or the
    /// docstring of the task. It is `None` when the task has no doc.
    #[serde(default)]
    pub doc_why: Option<String>,
}

/// The package metadata from a `.cloacina` file.
///
/// This structure holds the metadata in the package file. `cloacinactl`
/// usually reads it when it packs the package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageMetadata {
    /// The package name from the workflow macro.
    pub package: String,

    /// The version from `Cargo.toml`.
    pub version: String,

    /// An optional description.
    pub description: Option<String>,

    /// The optional author from `Cargo.toml`.
    pub author: Option<String>,

    /// The build metadata.
    pub build_info: BuildInfo,

    /// The data of the tasks.
    pub tasks: Vec<TaskInfo>,

    /// The data of the schedules.
    pub schedules: Vec<ScheduleInfo>,
}

/// The build data in the package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildInfo {
    /// The version of the Rust compiler that built the package.
    pub rustc_version: String,

    /// The version of Cloacina that built the package.
    pub cloacina_version: String,

    /// The time of the build.
    pub build_timestamp: DateTime<Utc>,

    /// The target architecture.
    pub target: String,
}

/// The basic data of a task, from the package metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskInfo {
    /// The task identifier.
    pub id: String,

    /// The dependencies of the task.
    pub dependencies: Vec<String>,

    /// An optional description of the task.
    pub description: Option<String>,
}

/// The data of a schedule, from the package metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleInfo {
    /// The name of the schedule.
    pub name: String,

    /// The cron expression.
    pub cron: String,

    /// The workflow that the schedule executes.
    pub workflow: String,
}

/// A workflow package that is ready for registration.
///
/// This structure holds the package metadata and the raw bytes of the package.
#[derive(Debug)]
pub struct WorkflowPackage {
    /// The metadata from the package.
    pub metadata: PackageMetadata,

    /// The raw bytes of the package.
    pub package_data: Vec<u8>,
}

impl WorkflowPackage {
    /// Creates a workflow package from metadata and raw bytes.
    pub fn new(metadata: PackageMetadata, package_data: Vec<u8>) -> Self {
        Self {
            metadata,
            package_data,
        }
    }

    /// The entry point to load a workflow package from a `.cloacina` file.
    ///
    /// This function has no implementation: it panics with `todo!`.
    ///
    /// # Arguments
    ///
    /// * `path` - The path to the `.cloacina` package file.
    ///
    /// # Returns
    ///
    /// * `Ok(WorkflowPackage)` - The loaded package.
    /// * `Err(std::io::Error)` - A file operation failed.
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

/// A loaded workflow, with its metadata and its bytes.
///
/// The registry returns this structure when it gets a workflow. It holds all
/// the data that the runner needs to execute the workflow.
#[derive(Debug)]
pub struct LoadedWorkflow {
    /// The full metadata from the database.
    pub metadata: WorkflowMetadata,

    /// The source archive (`.cloacina`, a bzip2 tar) from the registry storage.
    pub package_data: Vec<u8>,

    /// The compiled cdylib bytes from the compiler.
    /// It is `None` for a pure-Python package, and `Some` for a Rust or mixed package.
    pub compiled_data: Option<Vec<u8>>,
}

impl LoadedWorkflow {
    /// Creates a loaded workflow.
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
