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

//! `cloacinactl tenants-file <verb>` (CLOACINA-T-1515): the state of the
//! tenants file of the server.

use clap::{Args, Subcommand};
use serde_json::Value;

use crate::nouns::config::CloacinaConfig;
use crate::shared::client::CliClient;
use crate::shared::client_ctx::ClientContext;
use crate::shared::error::CliError;
use crate::shared::render;
use crate::{GlobalOpts, OutputFormat};

#[derive(Args)]
pub(crate) struct TenantsFileCmd {
    #[command(subcommand)]
    verb: TenantsFileVerb,
}

#[derive(Subcommand)]
enum TenantsFileVerb {
    /// The state of the tenants file: the last applied file, the errors,
    /// and each declared and undeclared tenant and pool (platform admin
    /// key).
    Status,
}

impl TenantsFileCmd {
    pub(crate) async fn run(self, globals: &GlobalOpts) -> Result<(), CliError> {
        let config = CloacinaConfig::load(&globals.home.join("config.toml"))?;
        let ctx = ClientContext::resolve(globals, &config).map_err(CliError::Other)?;
        let output = ctx.output;
        let client = CliClient::new(ctx)?;
        match self.verb {
            TenantsFileVerb::Status => {
                let body: Value = client.get("/v1/tenants-file").await?;
                match output {
                    OutputFormat::Table => {
                        print!("{}", status_table(&body));
                        Ok(())
                    }
                    other => render::object(&body, other),
                }
            }
        }
    }
}

/// The text of `status` in table mode: the state, one error per line, and
/// a table of the declarations.
fn status_table(body: &Value) -> String {
    let text = |key: &str| body.get(key).and_then(Value::as_str).unwrap_or("-");
    let mut out = String::new();
    let configured = body
        .get("configured")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    out.push_str(&format!(
        "file:            {}\n",
        if configured { text("path") } else { "(none)" }
    ));
    if let Some(poll) = body.get("poll_seconds").and_then(Value::as_u64) {
        out.push_str(&format!("poll:            {poll}s\n"));
    }
    out.push_str(&format!("outcome:         {}\n", text("outcome")));
    out.push_str(&format!("last read:       {}\n", text("last_read_digest")));
    out.push_str(&format!("applied digest:  {}\n", text("applied_digest")));
    out.push_str(&format!("applied at:      {}\n", text("applied_at")));
    let errors = body
        .get("errors")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !errors.is_empty() {
        out.push_str(&format!("errors ({}):\n", text("errors_digest")));
        for e in &errors {
            out.push_str(&format!("  {}\n", e.as_str().unwrap_or_default()));
        }
    }
    let rows = body
        .get("declarations")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    out.push('\n');
    if rows.is_empty() {
        out.push_str("No declarations.\n");
        return out;
    }
    let cell = |row: &Value, key: &str| {
        row.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let table: Vec<[String; 4]> = rows
        .iter()
        .map(|r| {
            [
                cell(r, "tenant_id"),
                cell(r, "pool"),
                cell(r, "status"),
                cell(r, "file_digest").chars().take(12).collect(),
            ]
        })
        .collect();
    let header = ["TENANT", "POOL", "STATUS", "DIGEST"];
    let widths: Vec<usize> = (0..4)
        .map(|i| {
            table
                .iter()
                .map(|r| r[i].len())
                .chain(std::iter::once(header[i].len()))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |cols: [&str; 4]| {
        let mut l = String::new();
        for (i, c) in cols.iter().enumerate() {
            l.push_str(&format!("{:<w$}  ", c, w = widths[i]));
        }
        format!("{}\n", l.trim_end())
    };
    out.push_str(&line(header));
    for r in &table {
        out.push_str(&line([&r[0], &r[1], &r[2], &r[3]]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_table_lists_state_errors_and_declarations() {
        let body = serde_json::json!({
            "configured": true,
            "path": "/etc/cloacina/tenants/tenants.yaml",
            "poll_seconds": 30,
            "last_read_digest": "bbbb",
            "applied_digest": "aaaa",
            "applied_at": "2026-12-12T00:00:00+00:00",
            "outcome": "refused",
            "errors": ["tenants[0]: bad"],
            "errors_digest": "bbbb",
            "declarations": [
                { "tenant_id": "payments", "status": "declared", "file_digest": "aaaaaaaaaaaaaaaaaaaa" },
                { "tenant_id": "payments", "pool": "gpu", "status": "undeclared" }
            ]
        });
        let text = status_table(&body);
        assert!(text.contains("file:            /etc/cloacina/tenants/tenants.yaml\n"));
        assert!(text.contains("poll:            30s\n"));
        assert!(text.contains("outcome:         refused\n"));
        assert!(text.contains("errors (bbbb):\n  tenants[0]: bad\n"));
        assert!(
            text.contains("TENANT    POOL  STATUS      DIGEST\n"),
            "{text}"
        );
        assert!(
            text.contains("payments        declared    aaaaaaaaaaaa\n"),
            "{text}"
        );
        assert!(text.contains("payments  gpu   undeclared\n"), "{text}");
    }

    #[test]
    fn a_server_with_no_tenants_file_says_so() {
        let body = serde_json::json!({ "configured": false, "outcome": "none" });
        let text = status_table(&body);
        assert!(text.starts_with("file:            (none)\n"), "{text}");
        assert!(text.ends_with("No declarations.\n"), "{text}");
    }
}
