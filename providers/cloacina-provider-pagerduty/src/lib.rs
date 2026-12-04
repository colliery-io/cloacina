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

//! `cloacina-provider-pagerduty` (CLOACINA-T-1337, COLLIERY-I-0698): open
//! and resolve PagerDuty incidents from a workflow, through the Events API v2.
//!
//! * `trigger_incident` (task): sends a trigger event with a summary, a
//!   source, a severity and an optional dedup key.
//! * `resolve_incident` (task): sends a resolve event for a dedup key.
//!
//! Both put the `dedup_key` that PagerDuty returns in the context. The
//! members are built for `wasm32-wasip3` on the shared HTTP base: each call
//! goes through the member's `http` grant. The routing key is the credential
//! `PAGERDUTY_<CONNECTION>_ROUTING_KEY`, read through the member's `env`
//! grant. Nothing is retried in the member: the retry policy of the task
//! decides. A 429 is not retried, unless `retry_on_429` is `true`: then the
//! task is retried after the `Retry-After` wait (CLOACINA-T-1354).
//!
//! On the host (the `emit_manifest` build) only the structs and the manifest
//! are used; the member bodies are for the wasm build.

#![allow(dead_code)]
#![allow(unexpected_cfgs)]

pub mod spec;

use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};

/// Send `event` to `events_url` and give the dedup key of the answer.
#[cfg(all(target_arch = "wasm32", target_env = "p3"))]
async fn send_event(
    events_url: &str,
    event: &serde_json::Value,
    timeout_ms: u64,
    retry_on_429: bool,
) -> Result<String, ConstructorError> {
    use cloacina_constructor_contract::http;

    let mut request = http::Request::new("POST", events_url)
        .header("Content-Type", "application/json")
        .body(event.to_string().into_bytes());
    if timeout_ms > 0 {
        request = request.timeout(std::time::Duration::from_millis(timeout_ms));
    }
    let response = http::send(request).await?;
    spec::read_answer(
        &response.label,
        response.status,
        response.header("retry-after"),
        response.body.as_bytes().unwrap_or(&[]),
        retry_on_429,
    )
}

/// Opens a PagerDuty incident.
#[constructor(
    kind = task,
    name = "trigger_incident",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Sends a PagerDuty trigger event and puts `dedup_key` in the context.",
    author = "CLOACINA-T-1337"
)]
pub struct TriggerIncident {
    /// The connection name of the routing key:
    /// `PAGERDUTY_<CONNECTION>_ROUTING_KEY`.
    #[config]
    connection: String,
    /// The events URL. Empty: `https://events.pagerduty.com/v2/enqueue`.
    #[config]
    events_url: String,
    /// The summary of the incident. The param `incident_summary` replaces it.
    #[config]
    summary: String,
    /// The host or service of the problem.
    #[config]
    source: String,
    /// `critical`, `error`, `warning` or `info`.
    #[config]
    severity: String,
    /// The dedup key. Empty: PagerDuty makes one.
    #[config]
    dedup_key: String,
    /// The time limit in milliseconds. 0: the host's default.
    #[config]
    timeout_ms: u64,
    /// `true`: a 429 answer fails the task with a retry after the
    /// `Retry-After` wait (the retry policy still decides). `false`: a 429
    /// fails the task with no retry.
    #[config(default = false)]
    retry_on_429: bool,
    /// Replaces `summary` for one run.
    #[param(optional)]
    incident_summary: Option<String>,
    /// Replaces `dedup_key` for one run.
    #[param(optional)]
    incident_dedup_key: Option<String>,
    /// A JSON object for `payload.custom_details`.
    #[param(optional)]
    incident_details: Option<serde_json::Value>,
}

impl TriggerIncident {
    #[cfg(all(target_arch = "wasm32", target_env = "p3"))]
    async fn execute(&self) -> Result<(), ConstructorError> {
        use cloacina_constructor_contract::credentials;

        let url = spec::events_url(&self.events_url)?;
        let key = spec::dedup_key(&self.dedup_key, self.incident_dedup_key.as_deref())?;
        let summary = self.incident_summary.as_deref().unwrap_or(&self.summary);
        // Check the event before the routing key is read.
        spec::trigger_event(
            "",
            summary,
            &self.source,
            &self.severity,
            key.as_deref(),
            self.incident_details.as_ref(),
        )?;
        let routing_key = credentials::read(spec::PROVIDER, &self.connection, spec::ROUTING_KEY)?;
        let event = spec::trigger_event(
            &routing_key,
            summary,
            &self.source,
            &self.severity,
            key.as_deref(),
            self.incident_details.as_ref(),
        )?;
        let dedup_key = send_event(&url, &event, self.timeout_ms, self.retry_on_429).await?;
        self.set("dedup_key", dedup_key);
        Ok(())
    }

    #[cfg(not(all(target_arch = "wasm32", target_env = "p3")))]
    async fn execute(&self) -> Result<(), ConstructorError> {
        Err(ConstructorError::msg(
            "`trigger_incident` runs in the wasm32-wasip3 build",
        ))
    }
}

/// Resolves a PagerDuty incident.
#[constructor(
    kind = task,
    name = "resolve_incident",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Sends a PagerDuty resolve event for a dedup key and puts `dedup_key` in the context.",
    author = "CLOACINA-T-1337"
)]
pub struct ResolveIncident {
    /// The connection name of the routing key:
    /// `PAGERDUTY_<CONNECTION>_ROUTING_KEY`.
    #[config]
    connection: String,
    /// The events URL. Empty: `https://events.pagerduty.com/v2/enqueue`.
    #[config]
    events_url: String,
    /// The dedup key of the incident. The param `incident_dedup_key`
    /// replaces it. One of the two must be set.
    #[config]
    dedup_key: String,
    /// The time limit in milliseconds. 0: the host's default.
    #[config]
    timeout_ms: u64,
    /// `true`: a 429 answer fails the task with a retry after the
    /// `Retry-After` wait (the retry policy still decides). `false`: a 429
    /// fails the task with no retry.
    #[config(default = false)]
    retry_on_429: bool,
    /// Replaces `dedup_key` for one run.
    #[param(optional)]
    incident_dedup_key: Option<String>,
}

impl ResolveIncident {
    #[cfg(all(target_arch = "wasm32", target_env = "p3"))]
    async fn execute(&self) -> Result<(), ConstructorError> {
        use cloacina_constructor_contract::credentials;

        let url = spec::events_url(&self.events_url)?;
        let key = spec::dedup_key(&self.dedup_key, self.incident_dedup_key.as_deref())?;
        spec::resolve_event("", key.as_deref())?;
        let routing_key = credentials::read(spec::PROVIDER, &self.connection, spec::ROUTING_KEY)?;
        let event = spec::resolve_event(&routing_key, key.as_deref())?;
        let dedup_key = send_event(&url, &event, self.timeout_ms, self.retry_on_429).await?;
        self.set("dedup_key", dedup_key);
        Ok(())
    }

    #[cfg(not(all(target_arch = "wasm32", target_env = "p3")))]
    async fn execute(&self) -> Result<(), ConstructorError> {
        Err(ConstructorError::msg(
            "`resolve_incident` runs in the wasm32-wasip3 build",
        ))
    }
}

constructor_provider!(
    contract = cloacina_constructor_contract,
    task = [TriggerIncident, ResolveIncident],
);
