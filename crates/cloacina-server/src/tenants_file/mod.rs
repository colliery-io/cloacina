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

//! The tenants file (CLOACINA-T-1512, design CLOACINA-D-0023, sections 3.1
//! and 3.2). One YAML file declares the tenants, their agent pools, the pool
//! Secrets, the workflow secrets and the members.
//!
//! - [`format`](mod@format): the types of the file.
//! - [`validate`]: the check of the whole file. One error refuses the whole
//!   file, and the result lists every error with its place.
//! - [`watch`]: the read of the file by its digest, at start and on each
//!   poll (CLOACINA-T-1515).
//! - [`reconcile`]: the apply of a valid file to the database
//!   (CLOACINA-T-1515).
//! - [`guard`]: the refusal of an API write to a field that the file
//!   declares (CLOACINA-T-1516).
//!
//! `cloacina-server check-tenants-file PATH` runs the check with no
//! database and no cluster, for CI.

pub mod format;
pub mod guard;
pub mod reconcile;
pub mod validate;
pub mod watch;

#[cfg(test)]
mod tests;

use std::path::Path;

use crate::actuator::kubernetes::AgentResources;

pub use format::{API_VERSION, KIND, TenantEntry, TenantMember, TenantsFile, WorkflowSecret};
pub use validate::{FileError, parse_and_validate};

/// Read the file at `path` and check it. `defaults` are the server-wide agent
/// resources, as for `PUT .../pools/{pool}`. When the function cannot read
/// the file, the result is one error.
///
/// # Errors
///
/// Returns one `FileError` when the read of the file fails. Returns the errors
/// of [`parse_and_validate`] when the file is not valid.
pub fn check_file(path: &Path, defaults: &AgentResources) -> Result<TenantsFile, Vec<FileError>> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        vec![FileError::new(
            "(file)",
            format!("cannot read '{}': {e}", path.display()),
        )]
    })?;
    parse_and_validate(&text, defaults)
}
