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
//! - `--build-id <id> --fetch-only` (CLOACINA-T-1484): the fetch container
//!   of a build Job. It fetches with the tenant's package sources and ends. A
//!   failed fetch writes `failed` on the row.
//! - `--build-id <id> --fetch-dir <dir>`: the build container that runs after
//!   it. It builds from what the fetch left, with no network fetch.
//! - `--maintenance --fetch-only` and `--maintenance --fetch-dir <dir>`
//!   (CLOACINA-T-1496): the two containers of a maintenance build. The fetch
//!   downloads the crates of each package that the interface pass may
//!   rebuild. The passes then run with no network fetch.
//!
//! The exit code of `--build-id` is [`BUILD_FAILED_EXIT`] (3) when the row
//! ends `failed`. Thus the build Job or the build container fails too
//! (CLOACINA-T-1503). It is 0 when the row ends `success`, and when there is
//! nothing to do. It is 1 when the compiler cannot read or write the
//! database. `--maintenance` ends with 0 or 1: the result of each package is
//! on its row. The server reads the row to know the result of a build, not
//! the exit code.

use std::path::PathBuf;
use std::sync::Arc;

use cloacina::dal::unified::workflow_registry_storage::UnifiedRegistryStorage;
use cloacina::registry::RegistryError;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use tracing::{info, warn};

use crate::config::CompilerConfig;
use crate::fetch::{FetchOnly, MaintenanceFetchEnd};
use crate::loopp::{OnTimeout, run_build_with_heartbeat, try_describe_pass, try_interface_pass};
use crate::sources::Handoff;

/// The one-shot mode of a compiler run. The binary runs the claim loop when
/// it has no one-shot mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OneShot {
    /// `--build-id`: build this row, write the result, end.
    BuildId(uuid::Uuid),
    /// `--build-id --fetch-only`: fetch for the build of this row, end
    /// (CLOACINA-T-1484).
    Fetch(uuid::Uuid, FetchOnly),
    /// `--build-id --fetch-dir`: build this row from what the fetch
    /// container left in the folder, write the result, end.
    BuildFetched(uuid::Uuid, PathBuf),
    /// `--maintenance`: run the describe and interface passes, end.
    Maintenance,
    /// `--maintenance --fetch-only`: fetch for each package that the
    /// interface pass may rebuild, end (CLOACINA-T-1496).
    MaintenanceFetch(FetchOnly),
    /// `--maintenance --fetch-dir`: run the two passes with what the fetch
    /// container left in the folder, end (CLOACINA-T-1496).
    MaintenanceFetched(PathBuf),
}

/// The exit code of a `--build-id` run whose row ends `failed`
/// (CLOACINA-T-1503). Exit 1 is a database error, and exit 2 is a wrong
/// argument.
pub const BUILD_FAILED_EXIT: u8 = 3;

/// How a `--build-id` run ended, when it wrote nothing wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildIdEnd {
    /// The build ran and wrote `success` on the row.
    Built,
    /// The build ran and wrote `failed` on the row (CLOACINA-T-1503).
    Failed,
    /// The fetch step ran (`--fetch-only`); the build container builds.
    Fetched,
    /// The fetch step failed and wrote `failed` on the row; the build
    /// container finds the row not `building` and builds nothing.
    FetchFailed,
    /// The row is not `building`: another run wrote it, or the server set it
    /// back. The run wrote nothing.
    NotBuilding(String),
    /// No row has this id. The run wrote nothing.
    Gone,
}

impl BuildIdEnd {
    /// The exit code of the run: [`BUILD_FAILED_EXIT`] when the row ends
    /// `failed`, else 0. A row that another run wrote `failed` counts too: a
    /// new pod of the same Job then ends as the first one did.
    pub fn exit_code(&self) -> u8 {
        match self {
            BuildIdEnd::Failed | BuildIdEnd::FetchFailed => BUILD_FAILED_EXIT,
            BuildIdEnd::NotBuilding(status) if status == "failed" => BUILD_FAILED_EXIT,
            _ => 0,
        }
    }
}

/// The end of a build that ran: [`BuildIdEnd::Failed`] when the row is
/// `failed` now, else [`BuildIdEnd::Built`].
async fn built_end(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    package_id: uuid::Uuid,
) -> Result<BuildIdEnd, RegistryError> {
    Ok(match registry.build_status(package_id).await?.as_deref() {
        Some("failed") => BuildIdEnd::Failed,
        _ => BuildIdEnd::Built,
    })
}

/// `Some(end)` when the row is not there or not `building`: then a one-shot
/// run writes nothing.
async fn nothing_to_do(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    package_id: uuid::Uuid,
) -> Result<Option<BuildIdEnd>, RegistryError> {
    match registry.build_status(package_id).await? {
        None => {
            info!(%package_id, "no package row has this id; nothing to do");
            Ok(Some(BuildIdEnd::Gone))
        }
        Some(status) if status != "building" => {
            info!(%package_id, build_status = %status, "the row is not building; nothing to do");
            Ok(Some(BuildIdEnd::NotBuilding(status)))
        }
        Some(_) => Ok(None),
    }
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
    if let Some(end) = nothing_to_do(&registry, package_id).await? {
        return Ok(end);
    }
    info!(%package_id, "building the claimed row");
    run_build_with_heartbeat(
        Arc::clone(&registry),
        package_id,
        config,
        OnTimeout::MarkFailed,
    )
    .await?;
    built_end(&registry, package_id).await
}

/// The fetch container of a build Job (`--build-id --fetch-only`,
/// CLOACINA-T-1484). A failed fetch writes `failed` on the row. The reason
/// names the sources and no credential. The run then ends as a run that
/// wrote its result. It returns an error only when it cannot read the row or
/// write the result.
pub async fn run_fetch(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    package_id: uuid::Uuid,
    config: &CompilerConfig,
    fetch: &FetchOnly,
) -> Result<BuildIdEnd, RegistryError> {
    if let Some(end) = nothing_to_do(registry, package_id).await? {
        return Ok(end);
    }
    match crate::fetch::fetch_build(registry, package_id, config, fetch).await {
        Ok(()) => Ok(BuildIdEnd::Fetched),
        Err(reason) => {
            warn!(%package_id, %reason, "the fetch step failed");
            registry.mark_build_failed(package_id, &reason).await?;
            Ok(BuildIdEnd::FetchFailed)
        }
    }
}

/// The build container that runs after the fetch container
/// (`--build-id --fetch-dir`, CLOACINA-T-1484): [`run_build_id`] with the
/// settings of the hand-off ([`CompilerConfig::with_handoff`]).
pub async fn run_build_fetched(
    registry: Arc<WorkflowRegistryImpl<UnifiedRegistryStorage>>,
    package_id: uuid::Uuid,
    config: &CompilerConfig,
    fetch_dir: &std::path::Path,
) -> Result<BuildIdEnd, RegistryError> {
    if let Some(end) = nothing_to_do(&registry, package_id).await? {
        return Ok(end);
    }
    let config = match Handoff::read(fetch_dir) {
        Ok(handoff) => config.with_handoff(handoff),
        Err(reason) => {
            warn!(%package_id, %reason, "the build cannot use what the fetch step left");
            registry.mark_build_failed(package_id, &reason).await?;
            return Ok(BuildIdEnd::Failed);
        }
    };
    info!(%package_id, "building the claimed row from what the fetch step left");
    run_build_with_heartbeat(
        Arc::clone(&registry),
        package_id,
        &config,
        OnTimeout::MarkFailed,
    )
    .await?;
    built_end(&registry, package_id).await
}

/// The fetch container of a maintenance build (`--maintenance --fetch-only`,
/// CLOACINA-T-1496). It lists the packages with the query of the interface
/// pass, with no limit, so it fetches for each package that the pass may
/// rebuild. A failed fetch of one package goes into the hand-off. An `Err`
/// holds the reason when the fetch cannot read the list or write the
/// hand-off: the binary then ends with exit 1.
pub async fn run_maintenance_fetch(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    config: &CompilerConfig,
    fetch: &FetchOnly,
) -> Result<MaintenanceFetchEnd, String> {
    let packages = registry
        .list_packages_to_check_interface(i64::MAX)
        .await
        .map_err(|e| format!("the packages to check cannot be listed: {e}"))?;
    crate::fetch::fetch_maintenance(registry, &packages, config, fetch).await
}

/// The maintenance build container after the fetch container
/// (`--maintenance --fetch-dir`, CLOACINA-T-1496): [`run_maintenance`] with
/// the settings of the hand-off ([`CompilerConfig::with_handoff`]). An
/// `Err` holds the reason when the run cannot read the hand-off, or cannot
/// read or write the database.
pub async fn run_maintenance_fetched(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    config: &CompilerConfig,
    fetch_dir: &std::path::Path,
) -> Result<MaintenanceEnd, String> {
    let config = config.with_handoff(Handoff::read(fetch_dir)?);
    run_maintenance(registry, &config)
        .await
        .map_err(|e| format!("the database cannot be read or written: {e}"))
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
