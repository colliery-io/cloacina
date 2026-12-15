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

//! `cloacinactl accumulator <verb>`: operator actions on the accumulators in
//! the graph scheduler of the server (CLOACINA-T-0753).
//!
//! It uses `POST /v1/health/accumulators/{name}/inject`. An operator can push
//! one typed event into a running accumulator, for a manual check. The
//! operator does not write raw boundary bytes. It is the match of
//! `cloacinactl reactor fire` for accumulators. The server encodes the typed
//! JSON event to the boundary format.

use clap::{Args, Subcommand};

use crate::GlobalOpts;
use crate::nouns::config::CloacinaConfig;
use crate::shared::client::CliClient;
use crate::shared::client_ctx::ClientContext;
use crate::shared::error::CliError;
use crate::shared::render;

#[derive(Args)]
pub(crate) struct AccumulatorCmd {
    #[command(subcommand)]
    verb: AccumulatorVerb,
}

#[derive(Subcommand)]
enum AccumulatorVerb {
    /// Inject a single typed event into a running accumulator.
    ///
    /// `--event <json>` is the payload; it's parsed as JSON, or treated as a
    /// JSON string if it isn't valid JSON (so `--event hello` works unquoted).
    Inject {
        /// Accumulator name.
        name: String,
        /// Event payload as JSON. Example: `--event '{"sym":"ABC","px":12.5}'`.
        #[arg(long = "event", value_name = "JSON")]
        event: String,
    },
}

impl AccumulatorCmd {
    pub(crate) async fn run(self, globals: &GlobalOpts) -> Result<(), CliError> {
        let config = CloacinaConfig::load(&globals.home.join("config.toml"))?;
        let ctx = ClientContext::resolve(globals, &config).map_err(CliError::Other)?;
        let output = ctx.output;
        let client = CliClient::new(ctx)?;

        match self.verb {
            AccumulatorVerb::Inject { name, event } => {
                let value = serde_json::from_str::<serde_json::Value>(&event)
                    .unwrap_or_else(|_| serde_json::Value::String(event.clone()));
                let body = serde_json::json!({ "event": value });
                let resp: serde_json::Value = client
                    .post(&format!("/v1/health/accumulators/{name}/inject"), &body)
                    .await?;
                render::object(&resp, output)
            }
        }
    }
}
