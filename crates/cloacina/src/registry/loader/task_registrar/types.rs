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

//! Types for the task metadata that dynamic libraries give.
//!
//! fidius-host does all the serialization and the FFI safety, so this module
//! has no raw FFI structs. It has only the owned types that hold the metadata
//! after the extraction.

/// Owned task metadata. It stays safe to use after the library unloads.
///
/// All fields own their data; they hold no raw pointers.
#[derive(Debug, Clone)]
pub(crate) struct OwnedTaskMetadata {
    /// Local task ID (for example "collect_data").
    pub local_id: String,
    /// JSON string of the task dependencies.
    pub dependencies_json: String,
    /// JSON string of the trigger rules of the task (conditional execution).
    /// `{"type":"Always"}` when the task has no condition (CLOACINA-T-0721).
    pub trigger_rules_json: String,
    /// True when the task takes a `TaskHandle` parameter (CLOACINA-T-0897). It
    /// gates the whole handle path of the executor. It is `false` for a
    /// package from a build before the field existed. That is correct: such a
    /// package cannot use a handle.
    pub requires_handle: bool,
    /// JSON string of the `RetryPolicy` of the task (CLOACINA-T-1014). An
    /// empty string means the default policy.
    pub retry_policy_json: String,
    /// The own time limit of the task in seconds (CLOACINA-T-1014). With
    /// `None`, the limit of the executor applies.
    pub timeout_seconds: Option<u64>,
    /// The agent pool, the CPU and memory requests and the inline mark of the
    /// task (CLOACINA-T-1027). The default declares nothing.
    pub placement: cloacina_workflow::TaskPlacement,
}

/// Owned collection of task metadata. It stays safe to use after the library
/// unloads.
///
/// All fields own their data; they hold no raw pointers.
#[derive(Debug, Clone)]
pub(crate) struct OwnedTaskMetadataCollection {
    /// Name of the workflow (for example "data_processing").
    pub workflow_name: String,
    /// Name of the package (for example "simple_demo").
    pub package_name: String,
    /// Owned task metadata for each task of the package.
    pub tasks: Vec<OwnedTaskMetadata>,
}
