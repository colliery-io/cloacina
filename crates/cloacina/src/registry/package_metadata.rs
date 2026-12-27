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

//! The metadata of a package, as the `metadata` column of its row stores it.

use serde::{Deserialize, Serialize};

/// The metadata of a workflow package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageMetadata {
    /// Package name.
    pub package_name: String,
    /// The workflow name that the package registers (the
    /// `#[workflow(name = "...")]` value). The runner and the cron scheduler
    /// run the workflow by this name. It is not the same as `package_name`
    /// (for example, package `demo-slow-rust` has workflow `demo_slow_workflow`).
    /// The registry stores it, so the API can show it and callers can run the
    /// workflow by it (CLOACINA-T-0671, CLOACINA-T-0663). `#[serde(default)]` lets older
    /// stored metadata without this field deserialize.
    #[serde(default)]
    pub workflow_name: String,
    /// Package version. The library gives no version, so [`PackageLoader`]
    /// sets "1.0.0".
    pub version: String,
    /// Package description.
    pub description: Option<String>,
    /// Package author.
    pub author: Option<String>,
    /// The tasks of this package.
    pub tasks: Vec<TaskMetadata>,
    /// Workflow graph data, if the package has it.
    pub graph_data: Option<serde_json::Value>,
    /// The CPU architecture. [`PackageLoader`] gives the architecture of the
    /// host that reads the library; it does not read it from the library.
    pub architecture: String,
    /// The required symbols of the library. [`PackageLoader`] always gives
    /// `fidius_get_registry`.
    pub symbols: Vec<String>,
    /// COLLIERY-I-0101, T-A: the names of the triggers that the workflow of this package
    /// subscribes to, from `#[workflow(triggers = […])]`. The reconciler binds
    /// each named trigger to the workflow at load time.
    #[serde(default)]
    pub workflow_triggers: Vec<String>,
    /// CLOACINA-T-1224: the reactors the workflow subscribes to, from
    /// `#[workflow(triggers = [reactor("name", when = "...")])]`. The
    /// reconciler writes their subscription rows at load.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflow_reactor_subscriptions: Vec<cloacina_workflow_plugin::ReactorSubscriptionDecl>,
    /// COLLIERY-I-0127, CLOACINA-T-0756: the declared workflow params from
    /// `#[workflow(params(...))]`. Each is a named input slot with a JSON Schema
    /// type. The loader reads them through the input-interface FFI entry point.
    /// Empty for packages that declare none or that are older than the entry
    /// point.
    #[serde(default)]
    pub declared_params: Vec<cloacina_api_types::InputSlot>,
    /// COLLIERY-I-0127, CLOACINA-T-0758: the declared input interfaces of the other
    /// injectable surfaces of the package (computation graphs, reactors,
    /// accumulators). The loader reads them from the same `get_input_interface`
    /// entry point. With them, the server checks an injection of an operator
    /// (reactor fire, accumulator inject) against the boundary types of the
    /// surface. Empty when the package declares none or is older than the
    /// entry point.
    #[serde(default)]
    pub declared_surfaces: Vec<cloacina_api_types::DeclaredSurface>,
    /// CLOACINA-T-0754: the raw doc parse of the compiler at build time (`what`
    /// and `why` for each local task id). The registry keeps it verbatim. A load
    /// path that makes the task list AFTER the build can then merge the docs
    /// again. The Python path is such a path: it has no cdylib, so the
    /// reconciler writes its `tasks` at load. A Rust package gets its docs in
    /// `tasks` at build; this map is the lasting source in both cases.
    ///
    /// Empty for a package with no docs, and for metadata older than the field.
    #[serde(default)]
    pub task_docs: std::collections::HashMap<String, TaskDocs>,
    /// CLOACINA-T-1048: the platforms that a Python package can run on, from
    /// `[metadata.vendored]` of its manifest at upload. A platform is
    /// `<arch>-<os>`, in the form that an agent reports for itself. `None`
    /// means any platform. That is a Rust package, a Python package with no
    /// vendored dependencies, or one whose vendored dependencies are pure
    /// Python. Fleet dispatch reads it through `DispatchPackage::python_platforms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub python_platforms: Option<Vec<String>>,
    /// CLOACINA-T-1372: the origin of the package, from `[metadata] source` of
    /// its manifest at upload. The build keeps it, because the merge of a build
    /// replaces only the fields that the code gives. `None`: the manifest has no
    /// source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<cloacina_api_types::PackageSource>,
}

/// The metadata of one task.
#[doc(hidden)] // Not API. Stays `pub`: it is the type of the public field `PackageMetadata::tasks`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskMetadata {
    /// Task index in the package.
    pub index: u32,
    /// Local task ID.
    pub local_id: String,
    /// Namespaced ID template.
    pub namespaced_id_template: String,
    /// Task dependencies as a list of local task IDs.
    pub dependencies: Vec<String>,
    /// Description for a person to read.
    pub description: String,
    /// Source location.
    pub source_location: String,
    /// CLOACINA-T-0752 "what": a short summary of what the task does. The
    /// compiler parses it from the doc comment or docstring of the author at
    /// build time. `None` when the task has no doc. `#[serde(default)]` lets
    /// older stored metadata deserialize.
    #[serde(default)]
    pub doc_what: Option<String>,
    /// CLOACINA-T-0752 "why": the reason for the task (why it exists, when it is
    /// important), from the doc comment or docstring. `None` when there is none.
    #[serde(default)]
    pub doc_why: Option<String>,
}

/// Structured "what and why" docs for one task (CLOACINA-T-0752). The compiler
/// parses them from the source of the author (Rust doc comments, Python
/// docstrings) and writes them over the stored [`TaskMetadata`]. The key is the
/// local id of the task.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskDocs {
    /// Short summary of what the task does.
    pub what: Option<String>,
    /// The reason: why the task exists, or when it is important.
    pub why: Option<String>,
}
