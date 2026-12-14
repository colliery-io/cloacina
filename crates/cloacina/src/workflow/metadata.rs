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

//! Workflow metadata and versions.
//!
//! This module holds the `WorkflowMetadata` struct. It keeps the version,
//! the timestamps and the tags of a workflow.

use chrono::{DateTime, Utc};
use std::collections::HashMap;

/// Metadata information for a Workflow.
///
/// Contains the version, the creation timestamp and arbitrary tags, which
/// help you sort and manage workflow instances.
///
/// # Fields
///
/// * `created_at`: `DateTime<Utc>` - The creation time of the workflow
/// * `version`: String - Content-based version hash
/// * `description`: `Option<String>` - Optional human-readable description
/// * `tags`: `HashMap<String, String>` - Arbitrary key-value tags
/// * `priority`: `Option<u8>` - Declared priority of the workflow
///
/// # Implementation Details
///
/// `Workflow::calculate_version` calculates the version field from:
/// - Workflow topology (task IDs and dependencies)
/// - Task definitions (code fingerprints and trigger rules)
/// - Workflow configuration (name, tenant, package, description, tags, priority)
///
/// # Examples
///
/// ```rust
/// use cloacina::WorkflowMetadata;
/// use std::collections::HashMap;
///
/// let mut metadata = WorkflowMetadata::default();
/// metadata.version = "a1b2c3d4".to_string();
/// metadata.description = Some("Production ETL workflow".to_string());
/// metadata.tags.insert("team".to_string(), "data-engineering".to_string());
/// ```
#[derive(Debug, Clone)]
pub struct WorkflowMetadata {
    /// The creation time of the workflow
    pub created_at: DateTime<Utc>,
    /// Content-based version hash
    pub version: String,
    /// Optional human-readable description
    pub description: Option<String>,
    /// Arbitrary key-value tags
    pub tags: HashMap<String, String>,
    /// The priority of the workflow, 0 (the highest) to 10 (CLOACINA-T-1045).
    /// `None` is the default priority, 5.
    pub priority: Option<u8>,
}

impl Default for WorkflowMetadata {
    fn default() -> Self {
        Self {
            created_at: Utc::now(),
            version: String::new(), // Will be auto-calculated
            description: None,
            tags: HashMap::new(),
            priority: None,
        }
    }
}
