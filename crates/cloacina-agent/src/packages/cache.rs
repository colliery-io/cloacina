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

//! What the agent fetched for each digest, and the runtimes that this
//! process loaded. Both caches live for the life of the process.

use std::sync::Arc;

use cloacina_fleet_protocol::RefusalReason;

use super::fetch::{
    fetch_and_cache_artifact, fetch_source_archive, fetch_vendored_set, write_cache_file,
};
use super::providers::fetch_agent_providers;
use crate::session::ApiKey;
use crate::worker;

// ────────────────────────────────────────────────────────────────────
// Work-packet processing — OQ-6 + Tier-A stub.
// ────────────────────────────────────────────────────────────────────

/// Process-wide cache of the loaded runtimes of the packages, by artifact
/// digest (CLOACINA-T-0716). The process loads a package one time: `dlopen`
/// for Rust, a PyO3 import for Python. Each later packet of that package uses
/// the same `Runtime`. Python needs this: a second import of a module in a
/// live interpreter does nothing, so the `@task` decorators would not run
/// again. For Rust, the cache saves time.
static LOADED_RUNTIMES: std::sync::OnceLock<
    tokio::sync::Mutex<std::collections::HashMap<String, Arc<cloacina::Runtime>>>,
> = std::sync::OnceLock::new();

/// The process-wide cache of [`LOADED_RUNTIMES`].
pub(crate) fn loaded_runtimes()
-> &'static tokio::sync::Mutex<std::collections::HashMap<String, Arc<cloacina::Runtime>>> {
    LOADED_RUNTIMES.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()))
}

/// What the agent fetched for each digest (CLOACINA-T-1028). The agent does
/// the requests to the server; a worker process reads the files.
fn prepared_packages()
-> &'static tokio::sync::Mutex<std::collections::HashMap<String, worker::PreparedPackage>> {
    static CACHE: std::sync::OnceLock<
        tokio::sync::Mutex<std::collections::HashMap<String, worker::PreparedPackage>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Fetches what a job of this package needs into the cache directory, one
/// time for each digest. That is the library (Rust), or the source archive
/// and the vendored dependencies (Python), and the providers of the package.
pub(crate) async fn prepare_package(
    artifact: &cloacina_fleet_protocol::ArtifactRef,
    language: Option<&str>,
    http: &reqwest::Client,
    server: &str,
    api_key: &ApiKey,
    cache_dir: &std::path::Path,
) -> std::result::Result<worker::PreparedPackage, cloacina_fleet_protocol::AgentOutcome> {
    use cloacina_fleet_protocol::AgentOutcome::Refused;
    let digest = artifact.digest.clone();
    let is_python = language == Some("python");
    // The lock is held across the one-time fetch, so two packets of one
    // package do not fetch it twice.
    let mut prepared = prepared_packages().lock().await;
    if let Some(package) = prepared.get(&digest) {
        return Ok(package.clone());
    }
    let fetch_failed = |message: String| Refused {
        reason: RefusalReason::ArtifactFetchFailed,
        message,
    };
    let mut package = worker::PreparedPackage {
        digest: digest.clone(),
        library: None,
        source_archive: None,
        vendored_set: None,
        providers: worker::Providers::None,
    };
    if is_python {
        let archive_path = cache_dir.join(format!("pysrc-{digest}.cloacina"));
        if !archive_path.exists() {
            let archive = fetch_source_archive(http, server, api_key, &digest)
                .await
                .map_err(|e| fetch_failed(format!("python source fetch failed: {e}")))?;
            write_cache_file(&archive_path, &archive)
                .map_err(|e| fetch_failed(format!("write {archive_path:?}: {e}")))?;
        }
        package.source_archive = Some(archive_path);
        // CLOACINA-T-1073: the dependencies the compiler vendored for this
        // platform, when the server holds a set.
        let vendored = fetch_vendored_set(http, server, api_key, &digest)
            .await
            .map_err(|e| fetch_failed(format!("python vendored dependencies fetch failed: {e}")))?;
        if let Some(set) = vendored {
            let set_path = cache_dir.join(format!("pyvendor-{digest}.bin"));
            write_cache_file(&set_path, &set)
                .map_err(|e| fetch_failed(format!("write {set_path:?}: {e}")))?;
            package.vendored_set = Some(set_path);
        }
    } else {
        let library = fetch_and_cache_artifact(http, server, api_key, artifact, cache_dir)
            .await
            .map_err(|e| fetch_failed(format!("artifact fetch failed: {e}")))?;
        package.library = Some(library);
    }
    // CLOACINA-T-0838: the bundled constructor providers. A Python package
    // needs the answer before its import; a Rust package only when it
    // declares constructor nodes, which the load finds out.
    package.providers = match fetch_agent_providers(http, server, api_key, &digest, cache_dir).await
    {
        Ok(Some(root)) => worker::Providers::Staged(root),
        Ok(None) => worker::Providers::None,
        Err(e) if is_python => {
            return Err(Refused {
                reason: RefusalReason::RuntimeLoadFailed,
                message: e,
            });
        }
        Err(e) => worker::Providers::Failed(e),
    };
    prepared.insert(digest, package.clone());
    Ok(package)
}
