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

//! The requests of the agent to the server for the files of a package, and
//! the writes of those files to the cache directory.

use crate::session::ApiKey;
use anyhow::{Context as _, Result};
use tracing::debug;

/// Fetches the package SOURCE archive (the uploaded `.cloacina`) by digest
/// from `GET /v1/agent/source/{digest}`. The agent uses it for Python
/// packages, which have no cdylib (CLOACINA-T-0716).
pub(crate) async fn fetch_source_archive(
    http: &reqwest::Client,
    server: &str,
    api_key: &ApiKey,
    digest: &str,
) -> Result<Vec<u8>> {
    let url = format!("{}/v1/agent/source/{}", server, digest);
    let resp = http
        .get(&url)
        .bearer_auth(api_key.current())
        .send()
        .await?
        .error_for_status()?;
    Ok(resp.bytes().await?.to_vec())
}

/// Fetches the dependencies that the compiler vendored for a Python package
/// and this agent's platform, from `GET /v1/agent/python-vendor/{digest}`
/// (CLOACINA-T-1073). `Ok(None)`: the server holds no set for this platform
/// (204), or the server is from before the route (404). Then the loader
/// refuses a package that pins dependencies and ships none.
pub(crate) async fn fetch_vendored_set(
    http: &reqwest::Client,
    server: &str,
    api_key: &ApiKey,
    digest: &str,
) -> Result<Option<Vec<u8>>> {
    let platform = cloacina::cloacina_workflow_plugin::python_env::host_platform();
    // A platform is `<arch>-<os>`: letters, digits, `_` and `-`.
    let url = format!(
        "{}/v1/agent/python-vendor/{}?platform={}",
        server, digest, platform
    );
    let resp = http.get(&url).bearer_auth(api_key.current()).send().await?;
    match resp.status() {
        reqwest::StatusCode::NO_CONTENT | reqwest::StatusCode::NOT_FOUND => Ok(None),
        _ => Ok(Some(resp.error_for_status()?.bytes().await?.to_vec())),
    }
}

/// Writes `bytes` to `path` through a temporary file and a rename, so a
/// reader never sees half a file.
pub(crate) fn write_cache_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// GETs the artifact from `/v1/agent/artifact/{digest}`, and caches it under
/// `cache_dir/<digest>.<ext>` by the content-addressed digest. Returns the
/// path. On a cache hit, the function makes no REST call.
// Cognitive complexity 26 (limit 25), 5 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn fetch_and_cache_artifact(
    http: &reqwest::Client,
    server: &str,
    api_key: &ApiKey,
    artifact: &cloacina_fleet_protocol::ArtifactRef,
    cache_dir: &std::path::Path,
) -> Result<std::path::PathBuf> {
    let ext = library_extension();
    let cached = cache_dir.join(format!("{}.{}", artifact.digest, ext));
    if cached.exists() {
        debug!(path = ?cached, digest = %artifact.digest, "artifact cache hit");
        return Ok(cached);
    }

    let url = if artifact.fetch_url.starts_with("http") {
        artifact.fetch_url.clone()
    } else {
        format!(
            "{}{}",
            server.trim_end_matches('/'),
            if artifact.fetch_url.starts_with('/') {
                artifact.fetch_url.clone()
            } else {
                format!("/{}", artifact.fetch_url)
            }
        )
    };
    debug!(url = %url, digest = %artifact.digest, "fetching artifact");

    let bytes = http
        .get(&url)
        .bearer_auth(api_key.current())
        .send()
        .await
        .with_context(|| format!("GET {}", url))?
        .error_for_status()
        .with_context(|| format!("HTTP error from {}", url))?
        .bytes()
        .await
        .with_context(|| format!("read body from {}", url))?;

    std::fs::create_dir_all(cache_dir)
        .with_context(|| format!("create cache dir {:?}", cache_dir))?;
    // Atomic write via tmp + rename so a concurrent reader never sees a
    // half-written file under the digest path.
    let tmp = cache_dir.join(format!("{}.{}.tmp", artifact.digest, ext));
    std::fs::write(&tmp, &bytes).with_context(|| format!("write tmp {:?}", tmp))?;
    std::fs::rename(&tmp, &cached).with_context(|| format!("rename {:?} -> {:?}", tmp, cached))?;
    debug!(path = ?cached, bytes = bytes.len(), "artifact cached");
    Ok(cached)
}

/// The file extension of a library on this system.
fn library_extension() -> &'static str {
    if cfg!(target_os = "macos") {
        "dylib"
    } else if cfg!(target_os = "windows") {
        "dll"
    } else {
        "so"
    }
}
