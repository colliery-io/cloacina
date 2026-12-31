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

//! The constructor providers that a package carries (CLOACINA-T-0838).
//!
//! The agent fetches them from the server and unpacks them under the cache
//! directory. The process that loads the package sets its provider search
//! path to them.

use crate::session::ApiKey;
use crate::worker;

/// Sets the provider search path of this process to the providers of the
/// package. With no providers, the function clears the path. Thus a package
/// does not resolve against the providers of a package loaded before.
pub(crate) fn use_providers(providers: &worker::Providers) -> std::result::Result<usize, String> {
    match providers {
        worker::Providers::Staged(root) => {
            cloacina::registry::loader::set_provider_search_path(root);
            Ok(1)
        }
        worker::Providers::None => {
            cloacina::registry::loader::clear_provider_search_path();
            Ok(0)
        }
        worker::Providers::Failed(e) => Err(e.clone()),
    }
}

/// CLOACINA-T-0838: fetches the CONSTRUCTOR PROVIDERS of the package from the
/// server, and unpacks them under `cache_dir`. The route is
/// `GET /v1/agent/providers/{digest}`: the fleet twin of the reconciler that
/// reads `package_providers`. The function leaves the staged tree in place:
/// loaded constructor nodes read their wasm components from it again for the
/// life of the process. The function does not change the search path of the
/// process: the process that loads the package sets it ([`use_providers`]).
/// `None`: the server has no providers for the package.
pub(crate) async fn fetch_agent_providers(
    http: &reqwest::Client,
    server: &str,
    api_key: &ApiKey,
    digest: &str,
    cache_dir: &std::path::Path,
) -> std::result::Result<Option<std::path::PathBuf>, String> {
    use base64::Engine as _;

    #[derive(serde::Deserialize)]
    struct ProviderEntry {
        name: String,
        data: String,
    }
    #[derive(serde::Deserialize)]
    struct ProvidersResponse {
        providers: Vec<ProviderEntry>,
    }

    // CLOACINA-T-0908: name our arch so the server hands us OUR per-arch build of
    // any native provider (falling back to the primary when none exists).
    let url = format!(
        "{}/v1/agent/providers/{}?target_triple={}",
        server,
        digest,
        cloacina_fleet_protocol::host_target_triple()
    );
    let resp = http
        .get(&url)
        .bearer_auth(api_key.current())
        .send()
        .await
        .map_err(|e| format!("providers fetch: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("providers fetch: HTTP {}", resp.status()));
    }
    let body: ProvidersResponse = resp
        .json()
        .await
        .map_err(|e| format!("providers decode: {}", e))?;

    if body.providers.is_empty() {
        return Ok(None);
    }

    let providers_root = cache_dir.join(format!("providers-{}", digest));
    std::fs::create_dir_all(&providers_root)
        .map_err(|e| format!("create providers dir {:?}: {}", providers_root, e))?;
    for entry in &body.providers {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&entry.data)
            .map_err(|e| format!("provider '{}' base64: {}", entry.name, e))?;
        let archive_path = providers_root.join(format!("{}.cloacina", entry.name));
        std::fs::write(&archive_path, bytes)
            .map_err(|e| format!("stage provider '{}': {}", entry.name, e))?;
        cloacina::registry::loader::unpack_provider_archive(&archive_path, &providers_root, &[])
            .map_err(|e| format!("unpack provider '{}': {}", entry.name, e))?;
    }
    Ok(Some(providers_root))
}
