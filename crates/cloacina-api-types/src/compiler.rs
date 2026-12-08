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

//! Status of the compiler and its build queue.

use serde::{Deserialize, Serialize};

/// State of the builds, from the build queue in the database. The compiler
/// reports the same rows on its own `/v1/status`. The server reads the rows
/// directly, so it makes no HTTP call to the compiler.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CompilerStatus {
    /// A summary of the queue. `"building"`: a build runs now.
    /// `"backlogged"`: packages wait, but none builds, so the compiler can be
    /// down. `"idle"`: nothing waits; the queue alone cannot show if the
    /// compiler is alive.
    pub status: String,
    /// Packages that wait for the compiler.
    pub pending: u64,
    /// Packages currently building.
    pub building: u64,
    /// Seconds since the compiler last claimed a build (its heartbeat in the
    /// database). It has a meaning only while a build runs.
    pub seconds_since_heartbeat: Option<u64>,
    /// RFC 3339 timestamp of the most recent successful build, if any.
    pub last_success_at: Option<String>,
    /// RFC 3339 timestamp of the most recent failed build, if any.
    pub last_failure_at: Option<String>,
}
