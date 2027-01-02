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

//! Workflow registry types.

use serde::{Deserialize, Serialize};

/// `201 Created` body for a workflow package upload
/// (`POST /tenants/{tenant_id}/workflows`, multipart).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct WorkflowUploadedResponse {
    /// UUID of the registered package.
    pub package_id: String,
    /// The tenant of the package.
    pub tenant_id: String,
    /// The highest priority that the executions of this package may get, as
    /// its publisher may set now. A workflow or task that declares a higher
    /// priority (a smaller number) in its code runs at this one. Absent in an
    /// answer from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_limit: Option<u8>,
    /// Present when the limit is below the highest priority. It is one
    /// sentence that gives the limit and the reason. `cloacinactl` prints it
    /// as a warning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_notice: Option<String>,
}

/// Query of the workflow list (`GET /tenants/{tenant_id}/workflows`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::IntoParams))]
#[cfg_attr(feature = "openapi", into_params(parameter_in = Query))]
pub struct ListWorkflowsQuery {
    /// `true` adds the packages that have no version in service: the first
    /// version waits for its build, is in the build, or failed. Each such row
    /// has its state in `build_status`. Default `false`: the list has only
    /// the packages in service.
    #[serde(default)]
    pub include_unbuilt: bool,
}

/// One row in the workflow list (`GET /tenants/{tenant_id}/workflows`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct WorkflowSummary {
    /// Package UUID.
    pub id: String,
    /// The name of the package.
    pub package_name: String,
    /// Executable workflow name (the identifier for an execute). Under the
    /// standard convention it is not the same as `package_name` (package
    /// `demo-slow-rust` → workflow `demo_slow_workflow`). It is `package_name`
    /// for a package that is older than the stored workflow name.
    pub workflow_name: String,
    /// The version of the package.
    pub version: String,
    /// The description of the package, from its metadata. `null` when the
    /// package has none.
    pub description: Option<String>,
    /// IDs of the tasks in this package.
    pub tasks: Vec<String>,
    /// RFC 3339 timestamp.
    pub created_at: String,
    /// True when an operator paused this workflow. A paused workflow refuses
    /// new executions until an operator resumes it.
    #[serde(default)]
    pub paused: bool,
    /// Who uploaded the package: the login identity, or the name of the API
    /// key. The server reads it from the audit record. `null` for a package
    /// that is older than the audit record.
    #[serde(default)]
    pub uploaded_by: Option<String>,
    /// The plugin interface version of the build of the package. Absent for a
    /// Python package with no native provider, and for a build with no recorded
    /// interface yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_interface_version: Option<u32>,
    /// Present when the package needs a new publish. A release before 0.16.0
    /// stored the version, and it does not run. Or its build has another
    /// plugin interface than the one this release loads, and the rebuild from
    /// kept source did not change that. Absent when it needs nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_new_build: Option<NeedsNewBuild>,
    /// The build state of the row: `success` for a package in service. A row
    /// that `include_unbuilt` adds has `pending`, `building` or `failed`, and
    /// the server has not loaded its workflow. Absent in an answer from an
    /// older server, where each row is in service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_status: Option<String>,
    /// What the last load of a built package gave. `loaded`: it passed.
    /// `waiting`: no server has loaded the package yet. `failed`: the last try
    /// of a server failed, and that server tries again.
    ///
    /// A `failed` package still runs on a server that loaded it. Absent for a row
    /// with no build, and in an answer from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_status: Option<String>,
    /// Why the last load failed. Absent when `load_status` is not `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_error: Option<String>,
}

/// Why a package needs a new publish.
///
/// A minor release can change the plugin interface. Then a Rust package with
/// a build for the old interface does not run on the new agents. The compiler
/// rebuilds it once from its kept source. When the package pins the old minor
/// (in Cargo.toml or Cargo.lock), the rebuild has the old interface again.
/// The team changes the `cloacina` pin to the new minor and publishes again.
/// Until then, the package stays in service: agents of the old interface
/// still run it during a roll.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct NeedsNewBuild {
    /// The reason and the action to take.
    pub reason: String,
    /// The plugin interface version of the build of the package. Absent when
    /// the server cannot read it from the library; `reason` then says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built_for: Option<u32>,
    /// The plugin interface version this release loads.
    pub current: u32,
}

/// One package that needs a new publish, in the list across tenants
/// (`GET /v1/packages/needs-new-build`, platform admin).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PackageNeedingNewBuild {
    /// The tenant of the package.
    pub tenant_id: String,
    /// Package UUID.
    pub id: String,
    /// The name of the package.
    pub package_name: String,
    /// The version of the package.
    pub version: String,
    /// The plugin interface version of the build of the package. Absent when
    /// the server does not know it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built_for: Option<u32>,
    /// The plugin interface version this release loads.
    pub current: u32,
    /// The reason and the action to take.
    pub reason: String,
}

/// `DELETE /tenants/{tenant_id}/workflows/{name}/{version}` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct WorkflowDeletedResponse {
    /// Always `"deleted"`.
    pub status: String,
    /// The name of the package that the call deleted.
    pub package_name: String,
    /// The version that the call deleted.
    pub version: String,
}

/// One node in the task dependency graph of a workflow: a task and the ids of
/// the tasks it depends on. The UI draws these as a DAG shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct WorkflowTaskNode {
    /// Local task id (the node id), e.g. `"validate"`.
    pub id: String,
    /// Local ids of the tasks this task depends on (its incoming edges).
    pub dependencies: Vec<String>,
    /// Optional human-readable task description.
    pub description: Option<String>,
    /// The "what": a short summary that the build parses from the doc
    /// comment or docstring of the task. `None` when the task has no doc.
    #[serde(default)]
    pub doc_what: Option<String>,
    /// The "why": the rationale that the build parses from the doc comment or
    /// docstring. `None` when the task has no doc.
    #[serde(default)]
    pub doc_why: Option<String>,
}

/// One source file from the kept `.cloacina` archive of a workflow package.
/// The server shows it read-only.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct WorkflowSourceFile {
    /// Path relative to the package source root, using forward slashes
    /// (e.g. `"src/lib.rs"`, `"package.toml"`).
    pub path: String,
    /// Best-effort language id from the file extension (`"rust"`, `"python"`,
    /// `"toml"`, …), for syntax highlighting. `None` when the server does not
    /// know the extension.
    pub language: Option<String>,
    /// UTF-8 file contents.
    pub contents: String,
}

/// `GET /tenants/{tenant_id}/workflows/{name}/source` response: the original
/// source in the kept `.cloacina` archive of the package, read-only. The
/// source does not depend on the build state. Thus a package that builds, or
/// that failed to build, also has it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct WorkflowSourceResponse {
    /// The tenant of the package.
    pub tenant_id: String,
    /// Package UUID.
    pub id: String,
    /// The name of the package.
    pub package_name: String,
    /// Executable workflow name (see `WorkflowSummary::workflow_name`).
    pub workflow_name: String,
    /// The version of the package.
    pub version: String,
    /// Source files in the package, sorted by path. The list does not contain
    /// binary files or files that are too large.
    pub files: Vec<WorkflowSourceFile>,
}

/// `GET /tenants/{tenant_id}/workflows/{name}` and
/// `GET /tenants/{tenant_id}/workflows/{name}/versions/{version}` response: the
/// summary fields and the real build state (pending/building/failed/success).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct WorkflowDetail {
    /// The tenant of the package.
    pub tenant_id: String,
    /// Package UUID.
    pub id: String,
    /// The name of the package.
    pub package_name: String,
    /// Executable workflow name (the identifier for an execute). Under the
    /// standard convention it is not the same as `package_name` (package
    /// `demo-slow-rust` → workflow `demo_slow_workflow`). It is `package_name`
    /// for a package that is older than the stored workflow name.
    pub workflow_name: String,
    /// The version of the package.
    pub version: String,
    /// The description of the package, from its metadata. `null` when the
    /// package has none.
    pub description: Option<String>,
    /// The author's doc of the workflow, in markdown: the doc comment or
    /// docstring that the build reads from the package source. `None` when
    /// the workflow has no doc, or a build before workflow docs made its
    /// package.
    #[serde(default)]
    pub workflow_doc: Option<String>,
    /// IDs of the tasks in this package.
    pub tasks: Vec<String>,
    /// The task dependency graph (nodes and their upstream dependencies), to
    /// draw the full DAG shape of the workflow. Empty for a package that is
    /// older than the stored task graph.
    #[serde(default)]
    pub task_graph: Vec<WorkflowTaskNode>,
    /// RFC 3339 timestamp.
    pub created_at: String,
    /// The build state of the package: `pending`, `building`, `success`,
    /// `failed` or `skipped`.
    pub build_status: String,
    /// The error of the last build, when the build failed or the server refused
    /// the package.
    pub build_error: Option<String>,
    /// Why a package has no build yet. For a `pending` package it tells how
    /// long the package has waited, and for what. That is the compiler of its
    /// tenant, or a server that starts the builds itself. On such a server a
    /// `building` package has a reason too, when its build does not start or
    /// does not report. Absent in the first minute after the upload, for a
    /// build that reports, and for a version that a newer one replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_reason: Option<String>,
    /// Why the compiler could not write the metadata document of this built
    /// package. A package has it when its build is older than the document
    /// and the compiler cannot describe it from its stored build. Absent when
    /// the compiler described the package, or has not tried yet. A package
    /// whose describe fails during a build has `build_status` `failed` and
    /// the reason in `build_error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub describe_error: Option<String>,
    /// Why the server does not load this built package. It is the reason of the
    /// last failed load (`load_error`), or the metadata document. A server that
    /// loads packages only from their metadata does not load a package with no
    /// metadata document. It waits for the compiler of the tenant to describe
    /// it, or the compiler could not (`describe_error`). Absent when the last
    /// load passed, and for a package with no build. A package that the server
    /// refuses has `build_status` `failed` and the reason in `build_error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_loaded_reason: Option<String>,
    /// As in [`WorkflowSummary::load_status`]. For a version that is not in
    /// service, it is `failed` or absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_status: Option<String>,
    /// Why the last load failed. Absent when `load_status` is not `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_error: Option<String>,
    /// True when an operator paused this workflow. A paused workflow refuses
    /// new executions until an operator resumes it.
    #[serde(default)]
    pub paused: bool,
    /// The declared input params (named, JSON-Schema-typed slots) that the
    /// workflow accepts at execute time. Empty when the workflow declares
    /// none. The UI makes a typed execute form from them, and the server
    /// validates the context with them.
    #[serde(default)]
    pub declared_params: Vec<crate::InputSlot>,
    /// Who uploaded the package: the login identity, or the name of the API
    /// key. The server reads it from the audit record. `null` for a package
    /// that is older than the audit record.
    #[serde(default)]
    pub uploaded_by: Option<String>,
    /// As in [`WorkflowSummary::plugin_interface_version`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_interface_version: Option<u32>,
    /// As in [`WorkflowSummary::needs_new_build`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_new_build: Option<NeedsNewBuild>,
    /// The workflow priority that its code declares (`asked`, 5 when it
    /// declares none). Also the one that its executions get now (`given`):
    /// `asked`, held to the limit of the publisher at this time. Absent for a
    /// package with no build yet, and in the detail of one version
    /// (`.../versions/{version}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<crate::priority::PriorityGrant>,
    /// Present when `given` is lower than `asked`. It says what the code
    /// asks for, what the server gives, and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_notice: Option<String>,
    /// Where this version came from. Absent when its `package.toml` has no
    /// source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PackageSource>,
}

/// `POST /tenants/{tenant_id}/workflows/{name}/pause` and `/resume` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct WorkflowPauseResponse {
    /// The tenant of the workflow.
    pub tenant_id: String,
    /// Package UUID of the affected workflow.
    pub id: String,
    /// The name in the request path (workflow or package name).
    pub name: String,
    /// `"paused"` or `"resumed"`.
    pub status: String,
    /// Current paused state after the operation.
    pub paused: bool,
}

/// One stored version of a package, in
/// `GET /tenants/{tenant_id}/workflows/{name}/versions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct WorkflowVersionSummary {
    /// Package UUID of this version.
    pub id: String,
    /// The name of the package.
    pub package_name: String,
    /// The version of this row.
    pub version: String,
    /// `true` for the version in service: built and not superseded. At most
    /// one version of a package is active.
    pub active: bool,
    /// `true` once another version replaced this one, or a newer upload
    /// replaced it before its build.
    pub superseded: bool,
    /// `pending`, `building`, `success`, `failed` or `skipped`. `skipped`: a
    /// newer version superseded this one before or during its build. It is
    /// final: the version never becomes active, and `build_error` says why. A
    /// later release can add a value: a client shows a value it does not
    /// know as it is.
    pub build_status: String,
    /// The error of the build, or the reason for `skipped`. Absent when the
    /// build had no error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_error: Option<String>,
    /// Why the compiler could not write the metadata document of this built
    /// version. Absent when the compiler described the version, or has not
    /// tried yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub describe_error: Option<String>,
    /// What the last load of this version gave. For the active version it is
    /// `loaded`, `waiting` (no server has loaded it yet) or `failed`. For
    /// another version it is `failed` or absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_status: Option<String>,
    /// Why the last load failed. When the server went back to an earlier
    /// version, the text names that version. Absent when `load_status` is not
    /// `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_error: Option<String>,
    /// What the build found in this version and did not refuse. An example is
    /// a computation graph of a Python package that does not run. Absent when
    /// there is none, and for a version that an older compiler built.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// SHA-256 of the uploaded archive.
    pub content_hash: String,
    /// Upload time (RFC 3339).
    pub created_at: String,
    /// Time the build succeeded (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compiled_at: Option<String>,
    /// Where this version came from. Absent when its `package.toml` has no
    /// source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PackageSource>,
}

/// Where a package version came from: `[metadata] source` of its
/// `package.toml` (CLOACINA-T-1372). `cloacinactl package pack` writes it
/// when it packs in a git checkout. Each field is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PackageSource {
    /// The remote URL of the repository, with no credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The commit that `cloacinactl package pack` packed the package from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The package folder from the repository root; `.` is the root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `true` when the working tree had changes with no commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirty: Option<bool>,
}

/// `POST /tenants/{tenant_id}/workflows/{name}/versions/{version}/activate`
/// response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct WorkflowVersionActivatedResponse {
    /// The tenant of the package.
    pub tenant_id: String,
    /// Package UUID of the version that is now active.
    pub id: String,
    /// The name of the package.
    pub package_name: String,
    /// The version that is now active.
    pub version: String,
    /// Always `"active"`.
    pub status: String,
}
