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

//! The fetch container of a build Job (CLOACINA-T-1484):
//! `--build-id <id> --fetch-only`.
//!
//! It reads the tenant's package sources and unpacks the source of the row.
//! Then it downloads what the build needs. For Rust, that is `cargo fetch`
//! of the whole graph, git dependencies included. For Python, that is the
//! wheels of the lock, into the `uv` cache. No code of the package runs here.
//! git, cargo and uv trust the server's extra CA file and the image's CA
//! store (CLOACINA-T-1497).
//!
//! Then it writes the [`crate::sources::Handoff`] for the build container,
//! which runs after it. See [`crate::sources`] for why the two are separate
//! containers.
//!
//! A maintenance build has the two containers too (CLOACINA-T-1496):
//! `--maintenance --fetch-only` fetches the crates of each package that the
//! interface pass may rebuild from kept source.

use std::path::{Path, PathBuf};

use cloacina::dal::unified::workflow_registry_storage::UnifiedRegistryStorage;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use tracing::{info, warn};

use crate::config::CompilerConfig;
use crate::sources::{
    PackageSources, private_cargo_home, system_ca_file, without_login, write_ca_bundle,
};

/// The folders of a fetch container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchOnly {
    /// The folders of the package sources Secrets (`--package-sources`), the
    /// operator's first. The fetch reads the first that holds files.
    pub sources: Vec<PathBuf>,
    /// A folder only this container mounts (`--fetch-private-dir`): the git,
    /// SSH and cargo files with credentials go there.
    pub private_dir: PathBuf,
    /// The folder the build container mounts too (`--fetch-dir`): the
    /// hand-off, and the cargo home of a fetch with credentials.
    pub fetch_dir: PathBuf,
}

/// Fetch what the build of `package_id` needs. An `Err` holds the reason the
/// row gets: it names the sources and never a credential.
pub(crate) async fn fetch_build(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    package_id: uuid::Uuid,
    config: &CompilerConfig,
    fetch: &FetchOnly,
) -> Result<(), String> {
    let sources = PackageSources::read_first(&fetch.sources)?;
    info!(%package_id, sources = ?sources, "fetch step: fetching with the package sources");
    fetch_with(registry, package_id, config, fetch, &sources)
        .await
        .map_err(|e| {
            format!(
                "the fetch step with {} failed: {}",
                sources.origin(),
                sources.redact(&e)
            )
        })
}

async fn fetch_with(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    package_id: uuid::Uuid,
    config: &CompilerConfig,
    fetch: &FetchOnly,
    sources: &PackageSources,
) -> Result<(), String> {
    let prepared = Prepared::new(fetch, sources)?;
    fetch_package(
        registry, package_id, config, fetch, sources, &prepared, true,
    )
    .await?;
    sources
        .handoff(prepared.cargo_home)
        .write(&fetch.fetch_dir)?;
    info!(%package_id, "fetch step done");
    Ok(())
}

/// The files and the environment of the fetch children, written once for
/// each fetch container.
struct Prepared {
    env: Vec<(String, String)>,
    /// The cargo home of a fetch with credentials.
    cargo_home: Option<PathBuf>,
    credentials: bool,
}

impl Prepared {
    fn new(fetch: &FetchOnly, sources: &PackageSources) -> Result<Self, String> {
        let mut env = sources.write_files(&fetch.private_dir)?;
        // CLOACINA-T-1497: the server's extra CA bundle, which the fetch
        // container mounts, in addition to the image's CA store.
        if let Some(bundle) = cloacina::registry::loader::extra_ca::installed() {
            env.extend(write_ca_bundle(
                &fetch.private_dir,
                system_ca_file().as_deref(),
                bundle.pem(),
            )?);
        }
        // With a credential, a fresh cargo home: the shared one is on the
        // cache volume, where the code of an earlier build can write a cargo
        // or git setting that runs a program.
        let credentials = sources.has_credentials();
        let cargo_home = if credentials {
            let home = private_cargo_home(&fetch.fetch_dir);
            std::fs::create_dir_all(&home)
                .map_err(|e| format!("cannot make the cargo home {}: {e}", home.display()))?;
            env.push((
                "CARGO_HOME".to_string(),
                home.to_string_lossy().into_owned(),
            ));
            Some(home)
        } else {
            None
        };
        Ok(Self {
            env,
            cargo_home,
            credentials,
        })
    }
}

/// Fetch what the build of one package needs. `wheels`: also fetch the
/// wheels of a Python package. A maintenance build rebuilds no Python
/// package, so its fetch gets none.
async fn fetch_package(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    package_id: uuid::Uuid,
    config: &CompilerConfig,
    fetch: &FetchOnly,
    sources: &PackageSources,
    prepared: &Prepared,
    wheels: bool,
) -> Result<(), String> {
    let unpacked = crate::build::unpack_claimed(registry, package_id, config).await?;
    if unpacked.language == "python" {
        // A per-target compiler vendors nothing (see the build).
        if wheels && config.build_target.is_none() {
            fetch_wheels(&unpacked, config, &prepared.env, sources).await?;
        }
    } else {
        // With a credential, cargo runs in the private folder, so it reads no
        // configuration file of the package.
        let outside: Option<&Path> = prepared.credentials.then_some(fetch.private_dir.as_path());
        crate::build::fetch_crates(
            package_id,
            &unpacked.source_dir,
            config,
            &prepared.env,
            outside,
        )
        .await?;
    }
    Ok(())
}

/// What the fetch container of a maintenance build did (CLOACINA-T-1496).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MaintenanceFetchEnd {
    /// The packages whose fetch ran with success.
    pub fetched: usize,
    /// The packages whose fetch failed. The hand-off holds the reason of
    /// each.
    pub failed: usize,
}

/// The fetch container of a maintenance build (CLOACINA-T-1496):
/// `--maintenance --fetch-only`.
///
/// `packages` are the packages that the interface pass may rebuild from kept
/// source: the list of [`WorkflowRegistryImpl::list_packages_to_check_interface`],
/// the query of the pass itself. For each one, the fetch downloads the crates.
/// The pass rebuilds no Python package, so the fetch downloads no wheels.
///
/// A failed fetch of one package does not stop the others. The reason goes
/// into the hand-off. The interface pass then counts the failed fetch for
/// that package and sets its next try (CLOACINA-T-1499). When the fetch
/// cannot use the sources, it fetches for no package. The hand-off says why,
/// and the pass puts off each package and marks none. An `Err` holds the
/// reason when the fetch cannot write the hand-off.
// Cognitive complexity 32 (limit 25), 4 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn fetch_maintenance(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    packages: &[cloacina::registry::workflow_registry::InterfaceCheck],
    config: &CompilerConfig,
    fetch: &FetchOnly,
) -> Result<MaintenanceFetchEnd, String> {
    let ready = PackageSources::read_first(&fetch.sources).and_then(|sources| {
        let prepared = Prepared::new(fetch, &sources).map_err(|e| {
            format!(
                "the fetch step with {} failed: {}",
                sources.origin(),
                sources.redact(&e)
            )
        })?;
        Ok((sources, prepared))
    });
    let (sources, prepared) = match ready {
        Ok(ready) => ready,
        Err(reason) => {
            warn!(
                %reason,
                packages = packages.len(),
                "maintenance fetch: the package sources cannot be used; no package is fetched"
            );
            crate::sources::Handoff {
                sources_failed: Some(reason),
                ..Default::default()
            }
            .write(&fetch.fetch_dir)?;
            return Ok(MaintenanceFetchEnd::default());
        }
    };
    info!(sources = ?sources, packages = packages.len(), "maintenance fetch: fetching with the package sources");
    let mut handoff = sources.handoff(prepared.cargo_home.clone());
    let mut end = MaintenanceFetchEnd::default();
    for package in packages {
        let fetched = fetch_package(
            registry, package.id, config, fetch, &sources, &prepared, false,
        )
        .await
        .map_err(|e| {
            format!(
                "the fetch step with {} failed: {}",
                sources.origin(),
                sources.redact(&e)
            )
        });
        match fetched {
            Ok(()) => end.fetched += 1,
            Err(reason) => {
                warn!(
                    package_id = %package.id,
                    package_name = %package.package_name,
                    version = %package.version,
                    %reason,
                    "maintenance fetch: the fetch of a package failed"
                );
                handoff.fetch_failed.insert(package.id, reason);
                end.failed += 1;
            }
        }
    }
    handoff.write(&fetch.fetch_dir)?;
    info!(
        fetched = end.fetched,
        failed = end.failed,
        "maintenance fetch done"
    );
    Ok(end)
}

async fn fetch_wheels(
    unpacked: &crate::build::Unpacked,
    config: &CompilerConfig,
    env: &[(String, String)],
    sources: &PackageSources,
) -> Result<(), String> {
    let mut python = config.python.clone();
    python.source.index_url = sources.python_index_url().map(str::to_string);
    let index = python
        .source
        .index_url
        .as_deref()
        .map(without_login)
        .unwrap_or_else(|| "the default index (PyPI)".to_string());
    let policy = env
        .iter()
        .fold(crate::build::child_policy(config), |policy, (k, v)| {
            policy.env(k, v)
        });
    crate::python::fetch_package(
        &unpacked.meta.package_name,
        &unpacked.source_dir,
        unpacked.work.path(),
        &python,
        &policy,
    )
    .await
    .map_err(|e| format!("Python wheels from {index}: {e}"))
}
