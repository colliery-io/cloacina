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

//! `cloacinactl compiler status`: probe the `/v1/status` of the compiler and
//! print its state.

use anyhow::Result;
use std::time::Duration;

use crate::nouns::config::CloacinaConfig;
use crate::{GlobalOpts, OutputFormat};

/// `cloacinactl compiler status`: run the probe. Then exit with code 2 when
/// the compiler is not healthy.
pub(crate) async fn run(globals: &GlobalOpts, addr: Option<&str>) -> Result<()> {
    if !probe(globals, addr).await? {
        std::process::exit(2);
    }
    Ok(())
}

/// The base URL of the compiler to probe: `--addr`, else
/// `[compiler].local_addr` of `config.toml` (CLOACINA-T-1612). A profile
/// names a server; it has no compiler address.
pub(crate) fn probe_base_url(config: &CloacinaConfig, addr: Option<&str>) -> String {
    compiler_base_url(addr.unwrap_or(&config.compiler.local_addr))
}

/// What to do when the compiler does not answer.
pub(crate) const UNREACHABLE_HINT: &str = "the address is `[compiler].local_addr` of config.toml \
     (default 127.0.0.1:9000), not a setting of the profile. Give the address of the compiler \
     with `--addr <ADDR>`: the `--bind` of `compiler start`";

/// Print the state of the compiler. `Ok(true)`: `/v1/status` answered with a
/// success status. `Ok(false)`: it did not answer, or it answered with an
/// error status. It does not exit (CLOACINA-T-1203).
pub(crate) async fn probe(globals: &GlobalOpts, addr: Option<&str>) -> Result<bool> {
    let config = CloacinaConfig::load(&globals.home.join("config.toml"))?;
    let base = probe_base_url(&config, addr);
    let url = format!("{}/v1/status", base);

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;

    let response = match client.get(&url).send().await {
        Ok(r) => r,
        Err(e) => {
            match globals.effective_output() {
                OutputFormat::Json => println!(
                    "{}",
                    serde_json::json!({
                        "reachable": false,
                        "endpoint": url,
                        "error": format!("{e:#}"),
                        "hint": UNREACHABLE_HINT,
                    })
                ),
                _ => {
                    println!("compiler:   {base}");
                    println!("  reachable: no ({e:#})");
                    println!("  hint:      {UNREACHABLE_HINT}");
                }
            }
            return Ok(false);
        }
    };

    if !response.status().is_success() {
        println!("compiler:   {base}");
        println!(
            "  reachable: yes, but status HTTP {}",
            response.status().as_u16()
        );
        return Ok(false);
    }

    let body: serde_json::Value = response.json().await.unwrap_or(serde_json::json!({}));

    match globals.effective_output() {
        OutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(&body)?);
        }
        _ => {
            println!("compiler:   {base}");
            println!("  endpoint:  {url}");
            print!("{}", status_text(&body));
        }
    }
    Ok(true)
}

/// The table form of the status of a compiler. The counts are of the
/// packages of one tenant: a compiler builds the packages of one tenant
/// (CLOACINA-T-1612).
fn status_text(body: &serde_json::Value) -> String {
    let count = |key: &str| {
        body.get(key)
            .map(|v| v.to_string())
            .unwrap_or_else(|| "?".into())
    };
    let mut out = String::new();
    // CLOACINA-T-1626: a compiler that does not build yet (it waits for its
    // schema) has no counts. It gives its state and the cause.
    let has_counts = body.get("pending").is_some();
    if let Some(tenant) = body.get("tenant").and_then(|v| v.as_str()) {
        if has_counts {
            out.push_str(&format!(
                "  tenant:    {tenant} (the counts are of this tenant only)\n"
            ));
        } else {
            out.push_str(&format!("  tenant:    {tenant}\n"));
        }
    }
    let state = body.get("status").and_then(|v| v.as_str());
    if let Some(state) = state.filter(|state| *state != "ok") {
        out.push_str(&format!("  status:    {state}\n"));
        if let Some(error) = body.get("error").and_then(|v| v.as_str()) {
            out.push_str(&format!("  error:     {error}\n"));
        }
        if !has_counts {
            return out;
        }
    }
    out.push_str(&format!("  pending:   {}\n", count("pending")));
    out.push_str(&format!("  building:  {}\n", count("building")));
    out.push_str(&format!(
        "  last OK:   {}\n",
        fmt_ts(body, "last_success_at")
    ));
    out.push_str(&format!(
        "  last FAIL: {}\n",
        fmt_ts(body, "last_failure_at")
    ));
    out.push_str(&format!("  heartbeat: {}\n", fmt_ts(body, "heartbeat_at")));
    out
}

fn fmt_ts(body: &serde_json::Value, key: &str) -> String {
    match body.get(key).and_then(|v| v.as_str()) {
        Some(s) => s.to_string(),
        None => "—".to_string(),
    }
}

pub(crate) fn compiler_base_url(local_addr: &str) -> String {
    if local_addr.starts_with("http://") || local_addr.starts_with("https://") {
        local_addr.trim_end_matches('/').to_string()
    } else {
        format!("http://{}", local_addr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLOACINA-T-1612: `--addr` wins over `[compiler].local_addr`.
    #[test]
    fn the_address_flag_wins_over_the_config() {
        let config = CloacinaConfig::default();
        assert_eq!(probe_base_url(&config, None), "http://127.0.0.1:9000");
        assert_eq!(
            probe_base_url(&config, Some("127.0.0.1:19016")),
            "http://127.0.0.1:19016"
        );
        assert_eq!(
            probe_base_url(&config, Some("http://compiler.example.com:9000/")),
            "http://compiler.example.com:9000"
        );
        assert!(UNREACHABLE_HINT.contains("--addr"));
    }

    /// CLOACINA-T-1612: the status names the tenant of the counts.
    #[test]
    fn the_status_text_names_the_tenant_of_the_counts() {
        let body = serde_json::json!({"tenant": "acme", "pending": 0, "building": 1});
        assert_eq!(
            status_text(&body),
            "  tenant:    acme (the counts are of this tenant only)\n\
             \x20 pending:   0\n\
             \x20 building:  1\n\
             \x20 last OK:   —\n\
             \x20 last FAIL: —\n\
             \x20 heartbeat: —\n"
        );
        // A compiler from before the field.
        assert!(!status_text(&serde_json::json!({"pending": 0})).contains("tenant"));
    }

    /// CLOACINA-T-1626: a compiler that waits for its schema has no counts.
    /// The text gives its state and the cause.
    #[test]
    fn the_status_text_shows_a_compiler_that_waits_for_its_schema() {
        let body = serde_json::json!({
            "status": "waiting_for_schema",
            "tenant": "acme",
            "error": "the schema 'acme' of --tenant-schema does not exist",
        });
        assert_eq!(
            status_text(&body),
            "  tenant:    acme\n\
             \x20 status:    waiting_for_schema\n\
             \x20 error:     the schema 'acme' of --tenant-schema does not exist\n"
        );
        // A compiler that builds has no status line.
        let ok = serde_json::json!({"status": "ok", "tenant": "acme", "pending": 0});
        assert!(!status_text(&ok).contains("status:"));
    }
}
