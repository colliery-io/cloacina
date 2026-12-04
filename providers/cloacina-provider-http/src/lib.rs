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

//! `cloacina-provider-http` (CLOACINA-T-1335, COLLIERY-I-0698): HTTP calls
//! and generic webhooks from a workflow.
//!
//! * `request` (task): sends one request and puts the status, the headers and
//!   the body in the context. A body over 1 MiB goes to a file under
//!   `output_dir`, and the context holds its path.
//! * `url_matches` (trigger): polls a URL and fires when the status equals
//!   `status`, or when the value at `json_pointer` equals `json_value`.
//!
//! The members are built for `wasm32-wasip3` on the shared HTTP base: each
//! call goes through the member's `http` grant. A `${KEY}` in `url` or in a
//! header value is the credential `HTTP_<CONNECTION>_<KEY>`, read through the
//! member's `env` grant. Nothing is retried in the member: the retry policy
//! of the task decides. A 429 answer to `request` is not retried, unless
//! `retry_on_429` is `true`: then the task is retried after the `Retry-After`
//! wait (CLOACINA-T-1354).
//!
//! On the host (the `emit_manifest` build) only the structs and the manifest
//! are used; the member bodies are for the wasm build.

#![allow(dead_code)]
#![allow(unexpected_cfgs)]

pub mod spec;

use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};

/// Sends one HTTP request and puts the response in the context.
#[constructor(
    kind = task,
    name = "request",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Sends one HTTP request and puts `status`, `headers` and the body in the context.",
    author = "CLOACINA-T-1335"
)]
pub struct Request {
    /// The connection name of the credentials: `HTTP_<CONNECTION>_<KEY>`.
    #[config]
    connection: String,
    /// The method, for example `GET` or `POST`.
    #[config]
    method: String,
    /// The URL. A `${KEY}` is replaced by a credential.
    #[config]
    url: String,
    /// One `Name: value` per line. A `${KEY}` in a value is replaced by a
    /// credential.
    #[config]
    headers: String,
    /// The request body. Empty: no body.
    #[config]
    body: String,
    /// The statuses from 400 to 599 that do not fail the task, split by
    /// commas.
    #[config]
    accepted_statuses: String,
    /// The time limit in milliseconds. 0: the host's default.
    #[config]
    timeout_ms: u64,
    /// The directory for a body over 1 MiB. Empty: a larger body fails.
    #[config]
    output_dir: String,
    /// `true`: a 429 answer fails the task with a retry after the
    /// `Retry-After` wait (the retry policy still decides). `false`: a 429
    /// fails the task with no retry.
    #[config(default = false)]
    retry_on_429: bool,
    /// Replaces `body`: a string is sent as it is, another JSON value as JSON.
    #[param(optional)]
    request_body: Option<serde_json::Value>,
    /// Replaces the path and the query of `url`. Starts with `/`.
    #[param(optional)]
    request_path: Option<String>,
}

impl Request {
    #[cfg(all(target_arch = "wasm32", target_env = "p3"))]
    async fn execute(&self) -> Result<(), ConstructorError> {
        use cloacina_constructor_contract::http::{self, Body};
        use std::collections::BTreeMap;

        let accepted = spec::parse_statuses(&self.accepted_statuses)?;
        let mut url = spec::expand(&self.url, &self.connection, "url")?;
        if let Some(path) = &self.request_path {
            url = spec::with_path(&url, path)?;
        }
        let mut request = http::Request::new(&self.method, url);
        for (name, value) in spec::parse_headers(&self.headers, &|text, what| {
            spec::expand(text, &self.connection, what)
        })? {
            request = request.header(name, value);
        }
        let body = match self.request_body.as_ref().and_then(spec::body_param) {
            Some(bytes) => bytes,
            None => self.body.as_bytes().to_vec(),
        };
        if !body.is_empty() {
            request = request.body(body);
        }
        if self.timeout_ms > 0 {
            request = request.timeout(std::time::Duration::from_millis(self.timeout_ms));
        }
        if !self.output_dir.is_empty() {
            request = request.large_body_dir(&self.output_dir);
        }

        let response = http::send(request).await?;
        if !accepted.contains(&response.status) {
            response
                .error_for_status()
                .map_err(|e| e.into_constructor_error(self.retry_on_429))?;
        }

        self.set("status", response.status);
        let headers: BTreeMap<String, String> = response.headers.iter().cloned().collect();
        self.set("headers", serde_json::json!(headers));
        self.set("body_len", response.body.len());
        match &response.body {
            Body::Inline(bytes) => {
                self.set("body", String::from_utf8_lossy(bytes).into_owned());
                if let Ok(json) = serde_json::from_slice::<serde_json::Value>(bytes) {
                    self.set("json", json);
                }
            }
            Body::File { path, .. } => self.set("body_path", path.display().to_string()),
        }
        Ok(())
    }

    #[cfg(not(all(target_arch = "wasm32", target_env = "p3")))]
    async fn execute(&self) -> Result<(), ConstructorError> {
        Err(ConstructorError::msg(
            "`request` runs in the wasm32-wasip3 build",
        ))
    }
}

/// Polls a URL and fires when the answer matches.
#[constructor(
    kind = trigger,
    name = "url_matches",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Polls a URL and fires when the status or a JSON value matches.",
    author = "CLOACINA-T-1335"
)]
pub struct UrlMatches {
    /// The connection name of the credentials: `HTTP_<CONNECTION>_<KEY>`.
    #[config]
    connection: String,
    /// The method, for example `GET`.
    #[config]
    method: String,
    /// The URL. A `${KEY}` is replaced by a credential.
    #[config]
    url: String,
    /// One `Name: value` per line, as for `request`.
    #[config]
    headers: String,
    /// The request body. Empty: no body.
    #[config]
    body: String,
    /// The time limit in milliseconds. 0: the host's default.
    #[config]
    timeout_ms: u64,
    /// The status to match. 0: not checked.
    #[config]
    status: u16,
    /// A JSON Pointer (RFC 6901) into the body, for example `/data/state`.
    /// Empty: not checked.
    #[config]
    json_pointer: String,
    /// The value at `json_pointer` to match: JSON text, or a string.
    #[config]
    json_value: String,
    /// `true`: fire once when the answer starts to match, not on each poll.
    #[config]
    once: bool,
}

impl UrlMatches {
    #[cfg(all(target_arch = "wasm32", target_env = "p3"))]
    async fn poll(&self) -> Result<bool, ConstructorError> {
        use cloacina_constructor_contract::http;

        spec::check_match_config(self.status, &self.json_pointer)?;
        let url = spec::expand(&self.url, &self.connection, "url")?;
        let mut request = http::Request::new(&self.method, url);
        for (name, value) in spec::parse_headers(&self.headers, &|text, what| {
            spec::expand(text, &self.connection, what)
        })? {
            request = request.header(name, value);
        }
        if !self.body.is_empty() {
            request = request.body(self.body.as_bytes().to_vec());
        }
        if self.timeout_ms > 0 {
            request = request.timeout(std::time::Duration::from_millis(self.timeout_ms));
        }

        let response = http::send(request).await?;
        // With `status` set, any status is an answer (a 404 can be the
        // match). With no `status`, a status from 400 to 599 fails the poll.
        if self.status == 0 {
            response.error_for_status()?;
        }
        let bytes = response.body.as_bytes().unwrap_or(&[]);
        let mut matched = self.status == 0 || response.status == self.status;
        let mut value = None;
        if matched && !self.json_pointer.is_empty() {
            value = spec::value_at(bytes, &self.json_pointer);
            matched = value == Some(spec::expected_value(&self.json_value));
        }

        let decision = spec::decide(matched, self.once, self.cursor().as_ref());
        if let Some(cursor) = decision.cursor {
            self.set_cursor(cursor);
        }
        if decision.fire {
            self.set("status", response.status);
            self.set("body", String::from_utf8_lossy(bytes).into_owned());
            if let Some(value) = value {
                self.set("value", value);
            }
        }
        Ok(decision.fire)
    }

    #[cfg(not(all(target_arch = "wasm32", target_env = "p3")))]
    async fn poll(&self) -> Result<bool, ConstructorError> {
        Err(ConstructorError::msg(
            "`url_matches` runs in the wasm32-wasip3 build",
        ))
    }
}

constructor_provider!(
    contract = cloacina_constructor_contract,
    task = [Request],
    trigger = [UrlMatches],
);
