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
//!
//! Then it writes the [`crate::sources::Handoff`] for the build container,
//! which runs after it. See [`crate::sources`] for why the two are separate
//! containers.

use std::path::{Path, PathBuf};

use cloacina::dal::unified::workflow_registry_storage::UnifiedRegistryStorage;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use tracing::info;

use crate::config::CompilerConfig;
use crate::sources::{PackageSources, private_cargo_home, without_login};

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
    let mut env = sources.write_files(&fetch.private_dir)?;
    // With a credential, a fresh cargo home: the shared one is on the cache
    // volume, where the code of an earlier build can write a cargo or git
    // setting that runs a program.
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

    let unpacked = crate::build::unpack_claimed(registry, package_id, config).await?;
    if unpacked.language == "python" {
        // A per-target compiler vendors nothing (see the build).
        if config.build_target.is_none() {
            fetch_wheels(&unpacked, config, &env, sources).await?;
        }
    } else {
        // With a credential, cargo runs in the private folder, so it reads no
        // configuration file of the package.
        let outside: Option<&Path> = credentials.then_some(fetch.private_dir.as_path());
        crate::build::fetch_crates(package_id, &unpacked.source_dir, config, &env, outside).await?;
    }
    sources.handoff(cargo_home).write(&fetch.fetch_dir)?;
    info!(%package_id, "fetch step done");
    Ok(())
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
