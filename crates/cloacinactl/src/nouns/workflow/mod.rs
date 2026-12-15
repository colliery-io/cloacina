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

//! `cloacinactl workflow <verb>`.

use clap::{Args, Subcommand};
use std::path::PathBuf;

use crate::GlobalOpts;
use crate::nouns::config::CloacinaConfig;
use crate::shared::client::CliClient;
use crate::shared::client_ctx::ClientContext;
use crate::shared::error::CliError;
use crate::shared::render;

#[derive(Args)]
pub(crate) struct WorkflowCmd {
    #[command(subcommand)]
    verb: WorkflowVerb,
}

#[derive(Subcommand)]
enum WorkflowVerb {
    /// List all registered workflows.
    List {
        #[arg(long)]
        package: Option<String>,
    },
    /// Show tasks, deps, trigger rules, and schedules for a workflow.
    Inspect { name: String },
    /// Kick off an execution.
    Run {
        name: String,
        /// Context JSON file path, or `-` for stdin.
        #[arg(long)]
        context: Option<String>,
        /// The workflow priority of this run: 0 (the highest) to 10. The
        /// default is what the workflow declares, or 5. A priority above
        /// what your key may set is lowered to your limit, with a warning.
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..=10))]
        priority: Option<u8>,
    },
}

impl WorkflowCmd {
    pub(crate) async fn run(self, globals: &GlobalOpts) -> Result<(), CliError> {
        let config = CloacinaConfig::load(&globals.home.join("config.toml"))?;
        let ctx = ClientContext::resolve(globals, &config).map_err(CliError::Other)?;
        let output = ctx.output;
        let client = CliClient::new(ctx)?;
        let tenant = client.ctx().tenant_segment().to_string();
        match self.verb {
            WorkflowVerb::List { package } => {
                let body: serde_json::Value = client
                    .get(&format!("/v1/tenants/{tenant}/workflows"))
                    .await?;
                // CLOACINA-T-0594 unified envelope: the array is under `items`. Reading
                // the old `workflows` key returned the whole envelope object,
                // which is not an array — silently dropping the `--package`
                // filter. Extract `items`, then filter.
                let items: Vec<serde_json::Value> = body
                    .get("items")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let filtered = match package {
                    Some(pat) => serde_json::Value::Array(
                        items
                            .into_iter()
                            .filter(|v| {
                                v.get("package_name")
                                    .and_then(|n| n.as_str())
                                    .map(|n| n.contains(&pat))
                                    .unwrap_or(false)
                            })
                            .collect(),
                    ),
                    None => serde_json::Value::Array(items),
                };
                render::list(&filtered, output)
            }
            WorkflowVerb::Inspect { name } => {
                let body: serde_json::Value = client
                    .get(&format!("/v1/tenants/{tenant}/workflows/{name}"))
                    .await?;
                render::object(&body, output)
            }
            WorkflowVerb::Run {
                name,
                context,
                priority,
            } => {
                // The execute endpoint expects the context nested under a
                // `context` key (`ExecuteRequest { context: Option<Value> }`);
                // posting the bare file JSON makes the server silently drop it
                // ("Skipping insertion of empty context"). Wrap it here.
                let ctx = load_context(context.as_deref())?;
                let mut body = serde_json::json!({ "context": ctx });
                if let Some(priority) = priority {
                    body["priority"] = serde_json::json!(priority);
                }
                let resp: serde_json::Value = client
                    .post(
                        &format!("/v1/tenants/{tenant}/workflows/{name}/execute"),
                        &body,
                    )
                    .await?;
                // CLOACINA-T-1045: a lowered priority is a warning on
                // stderr, not a quiet field of the answer.
                if let Some(notice) = priority_warning(&resp) {
                    eprintln!("{notice}");
                }
                if let Some(id) = resp
                    .get("execution_id")
                    .or_else(|| resp.get("id"))
                    .and_then(|v| v.as_str())
                {
                    println!("{id}");
                } else {
                    render::object(&resp, output)?;
                }
                Ok(())
            }
        }
    }
}

/// The warning line for an execution with a lower priority than it asked
/// for. It is the `priority_notice` of the server, with a `warning:` prefix.
/// `None` when the answer has no notice.
fn priority_warning(response: &serde_json::Value) -> Option<String> {
    response
        .get("priority_notice")
        .and_then(|notice| notice.as_str())
        .map(|notice| format!("warning: {notice}"))
}

fn load_context(source: Option<&str>) -> Result<serde_json::Value, CliError> {
    match source {
        None => Ok(serde_json::json!({})),
        Some("-") => {
            let mut buf = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf).map_err(CliError::Io)?;
            serde_json::from_str(&buf).map_err(|e| CliError::UserError(e.to_string()))
        }
        Some(path) => {
            let buf = std::fs::read_to_string(PathBuf::from(path)).map_err(CliError::Io)?;
            serde_json::from_str(&buf).map_err(|e| CliError::UserError(e.to_string()))
        }
    }
}
