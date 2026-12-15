/*
 *  Copyright 2025-2026 Colliery Software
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

//! Reactor WebSocket command protocol (`GET /v1/ws/reactor/{name}`) and the
//! REST manual-fire surface (`POST /v1/health/reactors/{name}/fire`).
//!
//! The WS types came here from `cloacina::computation_graph::reactor` in
//! CLOACINA-T-0642. They are the operator commands of the client, not engine
//! internals. The REST request/response types wrap the same
//! `FireWith` / `ForceFire` mechanics in typed JSON. Thus an operator never
//! writes raw boundary bytes by hand.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Commands that WebSocket operators send to a reactor.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum ReactorCommand {
    /// Fire the graph with the current input cache of the reactor.
    ForceFire,
    /// Replace the input cache of the reactor with `cache`, then fire the
    /// graph.
    FireWith {
        /// The new input cache: a source name to its serialized boundary bytes.
        cache: HashMap<String, Vec<u8>>,
    },
    /// Ask for the input cache of the reactor. A read: it needs no operate
    /// permission.
    GetState,
    /// Stop the reactor from firing until a `Resume`.
    Pause,
    /// Let a paused reactor fire again.
    Resume,
}

/// Responses that the reactor sends back to WebSocket operators.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReactorResponse {
    /// The reactor accepted a `ForceFire` or a `FireWith` command.
    Fired,
    /// The input cache of the reactor: the answer to `GetState`.
    State {
        /// A source name to its cached entry as JSON text.
        cache: HashMap<String, String>,
    },
    /// The reactor stopped firing: the answer to `Pause`.
    Paused,
    /// The reactor fires again: the answer to `Resume`.
    Resumed,
    /// The command failed, for example because the key has no permission or the
    /// command is not valid.
    Error {
        /// What went wrong.
        message: String,
    },
}

/// How a manual REST fire fills the input cache of the reactor.
///
/// It matches the two WS write commands (`ForceFire` / `FireWith`), but with
/// typed input for an operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum FireMode {
    /// Fire the graph with the *current* cache of the reactor, with no
    /// change. The same as the WS `ForceFire` command; the server ignores
    /// `inputs`.
    #[default]
    ForceFire,
    /// Replace the cache of the reactor with the typed `inputs` of the
    /// request, then fire. The same as the WS `FireWith` command. It replaces
    /// all of the cache: the reactor discards the old cache (`replace_all`).
    /// v1 has no partial or merge mode.
    FireWith,
}

/// The mode of a manual fire, as an answer carries it
/// ([`FireReactorResponse::mode`]). The values of [`FireMode`], and
/// `Unknown` for a value this client does not know: a client reads an answer
/// of a newer server. A request carries the strict
/// [`FireMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FireModeInfo {
    /// See [`FireMode::ForceFire`].
    ForceFire,
    /// See [`FireMode::FireWith`].
    FireWith,
    /// A mode this client does not know.
    #[serde(other)]
    Unknown,
}

impl From<FireMode> for FireModeInfo {
    fn from(mode: FireMode) -> Self {
        match mode {
            FireMode::ForceFire => Self::ForceFire,
            FireMode::FireWith => Self::FireWith,
        }
    }
}

/// Request body for `POST /v1/health/reactors/{name}/fire`.
///
/// An operator gives typed JSON for each source. The server serializes each
/// value to the boundary wire encoding, so a caller never uses raw `Vec<u8>`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FireReactorRequest {
    /// Whether to fire with the current cache (`force_fire`) or to inject
    /// `inputs` first (`fire_with`). Defaults to `force_fire`.
    #[serde(default)]
    pub mode: FireMode,
    /// Typed payloads for each source, keyed by accumulator source name. The
    /// server serializes each JSON value to the boundary encoding. Required
    /// (and not empty) when `mode` is `fire_with`. The server ignores it for
    /// `force_fire`. Each value can be any JSON.
    #[serde(default)]
    pub inputs: HashMap<String, serde_json::Value>,
}

/// Response body for a successful manual reactor fire.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FireReactorResponse {
    /// The name of the reactor that the server fired.
    pub reactor: String,
    /// The mode that the server applied: `force_fire` or `fire_with` in this
    /// release. A newer server can send another value; a client reads it
    /// and does not fail.
    #[cfg_attr(feature = "openapi", schema(value_type = String, example = "force_fire"))]
    pub mode: FireModeInfo,
    /// Names of the sources whose values the server injected (empty for
    /// `force_fire`).
    pub sources_injected: Vec<String>,
}

/// Request body for `POST /v1/health/accumulators/{name}/inject`. It pushes
/// one typed event into a running accumulator. It is the REST route for
/// operators that matches the WS accumulator-push path. The server serializes
/// the JSON `event` to the boundary wire encoding. Thus an operator never
/// makes raw `Vec<u8>`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct InjectAccumulatorRequest {
    /// The event payload (any JSON) to push to the accumulator.
    pub event: serde_json::Value,
}

/// Response body for a successful accumulator inject.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct InjectAccumulatorResponse {
    /// The name of the accumulator that got the event.
    pub accumulator: String,
    /// Number of receivers that got the event.
    pub delivered: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLOACINA-T-1162: an answer of a newer server, with a mode this client
    /// does not know, decodes; the mode reads as `Unknown`.
    #[test]
    fn fire_answer_with_an_unknown_mode_decodes() {
        let answer: FireReactorResponse = serde_json::from_str(
            r#"{"reactor":"rx","mode":"fire_merge","sources_injected":["a"]}"#,
        )
        .unwrap();
        assert_eq!(answer.reactor, "rx");
        assert_eq!(answer.mode, FireModeInfo::Unknown);
        assert_eq!(answer.sources_injected, vec!["a".to_string()]);
    }

    /// CLOACINA-T-1162: the known modes keep their JSON in both types.
    #[test]
    fn fire_answer_writes_the_request_modes() {
        for mode in [FireMode::ForceFire, FireMode::FireWith] {
            let request = serde_json::to_value(mode).unwrap();
            let answer = serde_json::to_value(FireModeInfo::from(mode)).unwrap();
            assert_eq!(request, answer);
            assert_eq!(
                serde_json::from_value::<FireModeInfo>(answer).unwrap(),
                FireModeInfo::from(mode)
            );
        }
    }

    /// CLOACINA-T-1162: the server refuses a request with a mode that it does
    /// not know. It does not read it as a fallback.
    #[test]
    fn fire_request_with_an_unknown_mode_is_refused() {
        assert!(serde_json::from_str::<FireReactorRequest>(r#"{"mode":"fire_merge"}"#).is_err());
        assert!(serde_json::from_str::<FireReactorRequest>(r#"{"mode":"unknown"}"#).is_err());
    }
}
