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

//! `cloacinactl trigger <verb>`: list, inspect, pause, resume and fire the
//! triggers of the tenant on the server.

use clap::{Args, Subcommand};

use crate::GlobalOpts;
use crate::nouns::config::CloacinaConfig;
use crate::shared::client::CliClient;
use crate::shared::client_ctx::ClientContext;
use crate::shared::error::CliError;
use crate::shared::render;

#[derive(Args)]
pub(crate) struct TriggerCmd {
    #[command(subcommand)]
    verb: TriggerVerb,
}

#[derive(Subcommand)]
enum TriggerVerb {
    List {
        /// Maximum number of rows to return (server-side cap: 1000).
        #[arg(long, default_value = "100")]
        limit: u32,
        /// Offset into the result set for pagination.
        #[arg(long, default_value = "0")]
        offset: u32,
    },
    Inspect {
        name: String,
    },
    /// Stop a trigger firing, without disabling or deleting it.
    ///
    /// In-flight executions are unaffected — this only gates NEW ones. After
    /// the resume, the catch-up policy decides about the missed fires.
    Pause {
        /// Trigger name, or the workflow name it fires.
        name: String,
    },
    /// Re-arm a paused trigger on its normal schedule.
    Resume {
        /// Trigger name, or the workflow name it fires.
        name: String,
    },
    /// Fire a trigger by hand, fanning out to every subscribed workflow.
    ///
    /// The started executions are marked `manual` so they are distinguishable
    /// from scheduled ones. The server does not start a paused workflow:
    /// `skipped_paused` names it. `not_started` names each other workflow that
    /// did not start, with the reason. A fire that starts no workflow is an
    /// error.
    Fire {
        /// Trigger name.
        name: String,
        /// Optional event payload merged into each fired workflow's context,
        /// as JSON. Validated against the trigger's declared pass-through
        /// schema when its subscribers declare one.
        #[arg(long = "event", value_name = "JSON")]
        event: Option<String>,
    },
}

impl TriggerCmd {
    pub(crate) async fn run(self, globals: &GlobalOpts) -> Result<(), CliError> {
        let config = CloacinaConfig::load(&globals.home.join("config.toml"))?;
        let ctx = ClientContext::resolve(globals, &config).map_err(CliError::Other)?;
        let output = ctx.output;
        let client = CliClient::new(ctx)?;
        let tenant = client.ctx().tenant_segment().to_string();
        match self.verb {
            TriggerVerb::List { limit, offset } => {
                let body: serde_json::Value = client
                    .get(&format!(
                        "/v1/tenants/{tenant}/triggers?limit={limit}&offset={offset}"
                    ))
                    .await?;
                render::list(&body, output)
            }
            TriggerVerb::Inspect { name } => {
                let body: serde_json::Value = client
                    .get(&format!("/v1/tenants/{tenant}/triggers/{name}"))
                    .await?;
                render::object(&body, output)
            }
            TriggerVerb::Pause { name } => {
                let body: serde_json::Value = client
                    .post(
                        &format!("/v1/tenants/{tenant}/triggers/{name}/pause"),
                        &serde_json::json!({}),
                    )
                    .await?;
                render::object(&body, output)
            }
            TriggerVerb::Resume { name } => {
                let body: serde_json::Value = client
                    .post(
                        &format!("/v1/tenants/{tenant}/triggers/{name}/resume"),
                        &serde_json::json!({}),
                    )
                    .await?;
                render::object(&body, output)
            }
            TriggerVerb::Fire { name, event } => {
                // Same convention as `accumulator inject`: parse as JSON, fall
                // back to a JSON string, so `--event hello` works unquoted.
                let payload = event.map(|raw| {
                    serde_json::from_str::<serde_json::Value>(&raw)
                        .unwrap_or(serde_json::Value::String(raw))
                });
                let body = serde_json::json!({ "event": payload });
                let resp: serde_json::Value = client
                    .post(&format!("/v1/tenants/{tenant}/triggers/{name}/fire"), &body)
                    .await?;
                render::object(&resp, output)
            }
        }
    }
}
