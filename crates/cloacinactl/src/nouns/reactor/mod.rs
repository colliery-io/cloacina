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

//! `cloacinactl reactor <verb>`: the reactors of the server and their health
//! (CLOACINA-T-1736), and operator actions on them (CLOACINA-T-0751).
//!
//! It uses `GET /v1/health/reactors` and
//! `POST /v1/health/reactors/{name}/fire`. An operator can inject one
//! event into a running computation graph, for a manual check. The operator
//! does not write raw boundary bytes. The server encodes the typed JSON
//! inputs to the boundary format.

use std::collections::HashMap;

use clap::{Args, Subcommand};

use crate::nouns::config::CloacinaConfig;
use crate::shared::client::CliClient;
use crate::shared::client_ctx::ClientContext;
use crate::shared::error::CliError;
use crate::shared::render;
use crate::{GlobalOpts, OutputFormat};

#[derive(Args)]
pub(crate) struct ReactorCmd {
    #[command(subcommand)]
    verb: ReactorVerb,
}

#[derive(Subcommand)]
enum ReactorVerb {
    /// List the reactors with their health, and the reason when a reactor cannot run.
    List,
    /// Force-fire a reactor with its CURRENT cache (no input injected).
    ForceFire {
        /// Reactor name.
        name: String,
    },
    /// Fire a reactor after replacing its cache with typed inputs.
    ///
    /// Each `--input` is `source=<json>`; the JSON value is serialized to the
    /// boundary encoding server-side. Full-replace only (no partial merge).
    Fire {
        /// Reactor name.
        name: String,
        /// Per-source typed input as `source=<json>` (repeatable). Example:
        /// `--input prices='{"sym":"ABC","px":12.5}'`.
        #[arg(long = "input", value_name = "SOURCE=JSON", required = true)]
        inputs: Vec<String>,
    },
}

impl ReactorCmd {
    pub(crate) async fn run(self, globals: &GlobalOpts) -> Result<(), CliError> {
        let config = CloacinaConfig::load(&globals.home.join("config.toml"))?;
        let ctx = ClientContext::resolve(globals, &config).map_err(CliError::Other)?;
        let output = ctx.output;
        let client = CliClient::new(ctx)?;

        match self.verb {
            ReactorVerb::List => {
                let body: serde_json::Value = client.get("/v1/health/reactors").await?;
                if !matches!(output, OutputFormat::Table) {
                    return render::list(&body, output);
                }
                let items = body.get("items").and_then(|v| v.as_array());
                print!("{}", list_text(items.map_or(&[], Vec::as_slice)));
                Ok(())
            }
            ReactorVerb::ForceFire { name } => {
                let body = serde_json::json!({ "mode": "force_fire" });
                let resp: serde_json::Value = client
                    .post(&format!("/v1/health/reactors/{name}/fire"), &body)
                    .await?;
                render::object(&resp, output)
            }
            ReactorVerb::Fire { name, inputs } => {
                let parsed = parse_inputs(&inputs)?;
                let body = serde_json::json!({
                    "mode": "fire_with",
                    "inputs": parsed,
                });
                let resp: serde_json::Value = client
                    .post(&format!("/v1/health/reactors/{name}/fire"), &body)
                    .await?;
                render::object(&resp, output)
            }
        }
    }
}

/// The table of the reactors. The last known health of a stale reactor and the
/// reason of a reactor that cannot run are under its row, in full.
fn list_text(items: &[serde_json::Value]) -> String {
    use serde_json::Value;
    if items.is_empty() {
        return "No reactors.\n".to_string();
    }
    let headers = ["NAME", "HEALTH", "FIRES", "OWNER", "EPOCH", "REPORTED"].map(str::to_string);
    // A reactor in the server process has no owner, epoch or report.
    let cell = |value: &Value| match value {
        Value::Null => "-".to_string(),
        value => render::cell_text(value),
    };
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|item| {
            let health = &item["health"];
            vec![
                render::cell_text(&item["name"]),
                health["state"].as_str().unwrap_or("-").to_string(),
                render::cell_text(&item["fires"]),
                cell(&item["owner_agent_id"]),
                cell(&item["epoch"]),
                cell(&item["reported_at"]),
            ]
        })
        .collect();
    let table = render::table_text(&headers, &rows, render::cell_limit());
    let mut lines = table.lines();
    let mut out = format!("{}\n", lines.next().unwrap_or_default());
    for (line, item) in lines.zip(items) {
        out.push_str(&format!("{line}\n"));
        // A stale report has the last health in `last`.
        let health = &item["health"];
        if let Some(last) = health["last"]["state"].as_str() {
            out.push_str(&format!("  last known health: {last}\n"));
        }
        let reason = [&health["error"], &health["last"]["error"]]
            .into_iter()
            .find_map(Value::as_str);
        if let Some(reason) = reason {
            out.push_str(&format!("  reason: {reason}\n"));
        }
        if let Some(at) = health["next_try_at"].as_str() {
            out.push_str(&format!("  next try: {at}\n"));
        }
    }
    out
}

/// Parse `source=<json>` pairs into a JSON map. The function parses the
/// value after the first `=` as JSON. When it is not valid JSON, the value
/// becomes a JSON string. So `--input note=hello` works with no quotes.
fn parse_inputs(pairs: &[String]) -> Result<HashMap<String, serde_json::Value>, CliError> {
    let mut map = HashMap::with_capacity(pairs.len());
    for pair in pairs {
        let (source, raw) = pair.split_once('=').ok_or_else(|| {
            CliError::Other(anyhow::anyhow!(
                "invalid --input '{pair}': expected SOURCE=JSON"
            ))
        })?;
        if source.is_empty() {
            return Err(CliError::Other(anyhow::anyhow!(
                "invalid --input '{pair}': empty source name"
            )));
        }
        let value = serde_json::from_str::<serde_json::Value>(raw)
            .unwrap_or_else(|_| serde_json::Value::String(raw.to_string()));
        map.insert(source.to_string(), value);
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLOACINA-T-1736: a reactor that cannot run shows the reason.
    #[test]
    fn the_list_has_the_reason_of_a_reactor_that_cannot_run() {
        let items = vec![
            serde_json::json!({
                "name": "rates_rx",
                "health": {
                    "state": "failed",
                    "error": "the import failed",
                    "failures": 2,
                    "next_try_at": "2027-01-15T08:00:04+00:00",
                },
                "fires": 0,
                "owner_agent_id": "agent-a",
                "epoch": 3,
                "reported_at": "2027-01-15T08:00:00+00:00",
            }),
            serde_json::json!({
                "name": "rx",
                "health": {"state": "live"},
                "fires": 12,
                "owner_agent_id": null,
                "epoch": null,
                "reported_at": null,
            }),
        ];
        assert_eq!(
            list_text(&items),
            "NAME      HEALTH  FIRES  OWNER    EPOCH  REPORTED\n\
             rates_rx  failed  0      agent-a  3      2027-01-15T08:00:00+00:00\n\
             \x20 reason: the import failed\n\
             \x20 next try: 2027-01-15T08:00:04+00:00\n\
             rx        live    12     -        -      -\n"
        );
        assert_eq!(list_text(&[]), "No reactors.\n");
    }

    /// CLOACINA-T-1384: a stale reactor shows its last known health.
    #[test]
    fn the_list_has_the_last_known_health_of_a_stale_reactor() {
        let stale = |last: serde_json::Value| {
            serde_json::json!({
                "name": "rx",
                "health": {
                    "state": "stale",
                    "reported_at": "2027-01-15T08:00:00+00:00",
                    "last": last,
                },
                "fires": 7,
                "owner_agent_id": "agent-a",
                "epoch": 2,
                "reported_at": "2027-01-15T08:00:00+00:00",
            })
        };
        let row = "NAME  HEALTH  FIRES  OWNER    EPOCH  REPORTED\n\
                   rx    stale   7      agent-a  2      2027-01-15T08:00:00+00:00\n";
        assert_eq!(
            list_text(&[stale(serde_json::json!({"state": "live"}))]),
            format!("{row}  last known health: live\n")
        );
        assert_eq!(
            list_text(&[stale(
                serde_json::json!({"state": "failed", "error": "the import failed"})
            )]),
            format!("{row}  last known health: failed\n  reason: the import failed\n")
        );
    }

    #[test]
    fn parse_inputs_parses_json_and_falls_back_to_string() {
        let pairs = vec![
            "a={\"x\":1}".to_string(),
            "b=42".to_string(),
            "c=hello".to_string(),
        ];
        let map = parse_inputs(&pairs).unwrap();
        assert_eq!(map["a"], serde_json::json!({"x": 1}));
        assert_eq!(map["b"], serde_json::json!(42));
        assert_eq!(map["c"], serde_json::json!("hello"));
    }

    #[test]
    fn parse_inputs_rejects_missing_equals() {
        let pairs = vec!["bad".to_string()];
        assert!(parse_inputs(&pairs).is_err());
    }
}
