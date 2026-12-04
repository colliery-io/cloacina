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

//! `cloacina-provider-slack` (CLOACINA-T-1336, COLLIERY-I-0698): post a
//! message to Slack from a workflow.
//!
//! * `post_message` (task): posts text, and optional blocks, to a channel
//!   through the Slack Web API method `chat.postMessage`. The context gets
//!   the `channel` and the `ts` of the message.
//!
//! The member is built for `wasm32-wasip3` on the shared HTTP base: each call
//! goes through the member's `http` grant. The bot token is the credential
//! `SLACK_<CONNECTION>_TOKEN`, read through the member's `env` grant. Nothing
//! is retried in the member: the retry policy of the task decides. A 429 is
//! not retried, unless `retry_on_429` is `true`: then the task is retried
//! after the `Retry-After` wait (CLOACINA-T-1354).
//!
//! On the host (the `emit_manifest` build) only the structs and the manifest
//! are used; the member body is for the wasm build.

#![allow(dead_code)]
#![allow(unexpected_cfgs)]

pub mod spec;

use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};

/// Posts a message to a Slack channel.
#[constructor(
    kind = task,
    name = "post_message",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Posts a message to a Slack channel and puts `channel` and `ts` in the context.",
    author = "CLOACINA-T-1336"
)]
pub struct PostMessage {
    /// The connection name of the token: `SLACK_<CONNECTION>_TOKEN`.
    #[config]
    connection: String,
    /// The base URL of the Slack Web API. Empty: `https://slack.com/api`.
    #[config]
    api_url: String,
    /// The channel ID (for example `C0123456789`) or name.
    #[config]
    channel: String,
    /// The message text. The param `message_text` replaces it.
    #[config]
    text: String,
    /// The time limit in milliseconds. 0: the host's default.
    #[config]
    timeout_ms: u64,
    /// `true`: a 429 answer fails the task with a retry after the
    /// `Retry-After` wait (the retry policy still decides). `false`: a 429
    /// fails the task with no retry.
    #[config(default = false)]
    retry_on_429: bool,
    /// Replaces `text` for one run.
    #[param(optional)]
    message_text: Option<String>,
    /// Block Kit blocks: a JSON array, or a string that holds one.
    #[param(optional)]
    message_blocks: Option<serde_json::Value>,
}

impl PostMessage {
    #[cfg(all(target_arch = "wasm32", target_env = "p3"))]
    async fn execute(&self) -> Result<(), ConstructorError> {
        use cloacina_constructor_contract::{credentials, http};

        let url = spec::endpoint(&self.api_url)?;
        let text = self.message_text.as_deref().unwrap_or(&self.text);
        let blocks = match &self.message_blocks {
            Some(value) => spec::blocks_param(value)?,
            None => None,
        };
        let body = spec::message_body(&self.channel, text, blocks)?;
        let token = credentials::read(spec::PROVIDER, &self.connection, spec::TOKEN_KEY)?;

        let mut request = http::Request::new("POST", url)
            .header("Content-Type", "application/json; charset=utf-8")
            .header("Authorization", format!("Bearer {token}"))
            .body(body.to_string().into_bytes());
        if self.timeout_ms > 0 {
            request = request.timeout(std::time::Duration::from_millis(self.timeout_ms));
        }

        let response = http::send(request).await?;
        response
            .error_for_status()
            .map_err(|e| e.into_constructor_error(self.retry_on_429))?;
        let posted = spec::read_answer(&response.label, response.body.as_bytes().unwrap_or(&[]))?;
        self.set("channel", posted.channel);
        self.set("ts", posted.ts);
        Ok(())
    }

    #[cfg(not(all(target_arch = "wasm32", target_env = "p3")))]
    async fn execute(&self) -> Result<(), ConstructorError> {
        Err(ConstructorError::msg(
            "`post_message` runs in the wasm32-wasip3 build",
        ))
    }
}

constructor_provider!(
    contract = cloacina_constructor_contract,
    task = [PostMessage],
);
