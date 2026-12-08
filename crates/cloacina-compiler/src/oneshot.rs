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

//! The one-shot modes of the compiler (CLOACINA-T-1408, COLLIERY-I-0705). A
//! build Job (Kubernetes) or a build container (Docker) runs one of them, and
//! then ends.
//!
//! - `--build-id <id>`: build the row that the server claimed, write the
//!   result, and end. The compiler does not claim: the server set the row to
//!   `building`. The compiler does not change a row in any other state.
//! - `--maintenance`: run the describe pass and the interface pass until both
//!   find nothing, then end.
//!
//! The exit code is 0 when the compiler writes the result, also a `failed`
//! result. It is also 0 when there is nothing to do. It is 1 when the
//! compiler cannot read or write the database. The server reads the row to
//! know the result of a build, not the exit code.

use std::sync::Arc;

use cloacina::dal::unified::workflow_registry_storage::UnifiedRegistryStorage;
use cloacina::registry::RegistryError;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use tracing::info;

use crate::config::CompilerConfig;
use crate::loopp::{OnTimeout, run_build_with_heartbeat, try_describe_pass, try_interface_pass};

/// The one-shot mode of a compiler run. The binary runs the claim loop when
/// it has no one-shot mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OneShot {
    /// `--build-id`: build this row, write the result, end.
    BuildId(uuid::Uuid),
    /// `--maintenance`: run the describe and interface passes, end.
    Maintenance,
}

/// How a `--build-id` run ended, when it wrote nothing wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildIdEnd {
    /// The build ran and its result is on the row.
    Built,
    /// The row is not `building`: another run wrote it, or the server set it
    /// back. The run wrote nothing.
    NotBuilding(String),
    /// No row has this id. The run wrote nothing.
    Gone,
}

/// Build one row that the server claimed (`--build-id`).
///
/// The row must be `building`. Else the function writes nothing. The build
/// runs with the heartbeat of the claim loop. A Job has no sweeper, so a
/// build past `--build-timeout-s` gets `failed` ("the build timed out after
/// N s"). It returns an error only when it cannot read the row or write the
/// result.
pub async fn run_build_id(
    registry: Arc<WorkflowRegistryImpl<UnifiedRegistryStorage>>,
    package_id: uuid::Uuid,
    config: &CompilerConfig,
) -> Result<BuildIdEnd, RegistryError> {
    match registry.build_status(package_id).await? {
        None => {
            info!(%package_id, "no package row has this id; nothing to do");
            Ok(BuildIdEnd::Gone)
        }
        Some(status) if status != "building" => {
            info!(%package_id, build_status = %status, "the row is not building; nothing to do");
            Ok(BuildIdEnd::NotBuilding(status))
        }
        Some(_) => {
            info!(%package_id, "building the claimed row");
            run_build_with_heartbeat(registry, package_id, config, OnTimeout::MarkFailed).await?;
            Ok(BuildIdEnd::Built)
        }
    }
}

/// The counts of a `--maintenance` run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MaintenanceEnd {
    /// The number of packages that the describe pass worked on, over all
    /// rounds.
    pub described: usize,
    /// The number of packages that the interface pass worked on, over all
    /// rounds.
    pub interface_checked: usize,
}

/// Run the describe pass and the interface pass until both find nothing
/// (`--maintenance`). Each pass writes a result on each row that it lists, so
/// the row leaves the list of that pass. The first database error stops the
/// run.
pub async fn run_maintenance(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    config: &CompilerConfig,
) -> Result<MaintenanceEnd, RegistryError> {
    let mut end = MaintenanceEnd::default();
    let mut round = 0usize;
    loop {
        round += 1;
        let described = try_describe_pass(registry, config)
            .await
            .map_err(|e| e.error)?;
        let checked = try_interface_pass(registry, config)
            .await
            .map_err(|e| e.error)?;
        end.described += described;
        end.interface_checked += checked;
        info!(
            round,
            described,
            interface_checked = checked,
            "maintenance round"
        );
        if described == 0 && checked == 0 {
            return Ok(end);
        }
    }
}
