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

//! `cloacinactl server status`: probe the `/health` of the server and print
//! its state.

use anyhow::{Context, Result};
use std::time::Duration;

use crate::GlobalOpts;
use crate::nouns::config::CloacinaConfig;
use crate::shared::client_ctx::ClientContext;

/// `cloacinactl server status`: run the probe. Then exit with code 2 when the
/// configuration names no server, or the server is not healthy.
pub(crate) async fn run(globals: &GlobalOpts) -> Result<()> {
    if !probe(globals).await? {
        std::process::exit(2);
    }
    Ok(())
}

/// Print the state of the server. `Ok(true)`: `/health` answered with a
/// success status. `Ok(false)`: the configuration names no server, or the
/// server did not answer, or it answered with an error status. It does not
/// exit, so the top-level `status` runs its other probes after it
/// (CLOACINA-T-1203).
pub(crate) async fn probe(globals: &GlobalOpts) -> Result<bool> {
    let config = CloacinaConfig::load(&globals.home.join("config.toml"))?;
    let ctx = match ClientContext::resolve(globals, &config) {
        Ok(c) => c,
        Err(e) => {
            println!("server:     unconfigured");
            println!("  {e:#}");
            return Ok(false);
        }
    };

    let health_url = format!("{}/health", ctx.server.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;

    let response = client
        .get(&health_url)
        .send()
        .await
        .with_context(|| format!("failed to reach {health_url}"));

    match response {
        Ok(r) if r.status().is_success() => {
            println!("server:     {}", ctx.server);
            println!("  reachable: yes (HTTP {})", r.status().as_u16());
            println!("  endpoint:  {health_url}");
            Ok(true)
        }
        Ok(r) => {
            println!("server:     {}", ctx.server);
            println!("  reachable: yes, but status HTTP {}", r.status().as_u16());
            Ok(false)
        }
        Err(e) => {
            println!("server:     {}", ctx.server);
            println!("  reachable: no ({e:#})");
            Ok(false)
        }
    }
}
