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

//! A poll of a trigger, sent to an agent (CLOACINA-T-1077).
//!
//! On a server, the code of a poll trigger runs on an agent of the tenant, not
//! in the server (CLOACINA-A-0019). The scheduler of the server finds that a
//! poll is due and sends a [`PollWorkPacket`] on the delivery outbox. The agent
//! loads the package and calls the trigger. It answers on `/v1/agent/result`
//! with the key [`PollWorkPacket::poll_id`] and one of these outcomes:
//!
//! - `Success { context: {"decision": "fire", "context": {…}} }`: fire, with
//!   the context the trigger gave (an object, or absent for none);
//! - `Success { context: {"decision": "skip"} }`: skip;
//! - `Failure`: the trigger returned an error;
//! - `Refused`: the agent did not run the trigger.
//!
//! The trigger cursor (CLOACINA-T-1309, COLLIERY-I-0700 D7): the packet holds
//! the last cursor of the trigger in [`PollWorkPacket::cursor`], and the agent
//! gives it to the trigger. A fire or a skip of an agent of this release also
//! has the key `"cursor"`: the next cursor, or `null` for none. Both are
//! optional, so each side reads the older release of the other side. An older
//! agent ignores the cursor of the packet and answers with no key. The server
//! then keeps the stored cursor. An older server reads only `decision` and
//! `context`, and ignores the key.
//!
//! An agent that can run polls registers the capability [`POLL_JOB_CAPABILITY`].
//! The server sends polls only to such an agent. Thus an agent of an older
//! release never gets a poll.

use serde::{Deserialize, Serialize};

use crate::Context;
use cloacina_fleet_protocol::{AgentOutcome, ArtifactRef, FailureClassification, RefusalReason};
use cloacina_workflow::{TriggerError, TriggerResult};

/// The substrate push `kind` of a [`PollWorkPacket`].
pub const POLL_PACKET_KIND: &str = "agent_poll";

/// The capability an agent registers when it can run poll packets.
pub const POLL_JOB_CAPABILITY: &str = "job:poll";

/// One poll of one trigger, sent to an agent of its tenant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PollWorkPacket {
    /// The version of the agent protocol of the packet.
    pub protocol_version: u32,
    /// The rendezvous key: a new UUID for each poll. The agent reports it as the
    /// `task_execution_id` of its `AgentResultRequest`.
    pub poll_id: String,
    /// The name of the trigger in the package.
    pub trigger_name: String,
    /// The workflow the trigger fires. For the agent's log only.
    #[serde(default)]
    pub workflow_name: String,
    /// The package that declares the trigger.
    pub package_name: String,
    /// The build of the package.
    pub artifact: ArtifactRef,
    /// The time that the agent lets one poll run.
    pub timeout_seconds: u32,
    /// The tenant scope (as in `WorkPacket::tenant_id`).
    pub tenant_id: Option<String>,
    /// `"rust"` (or absent) or `"python"`, as in `WorkPacket::language`.
    #[serde(default)]
    pub language: Option<String>,
    /// The server waits for the answer until this time (Unix milliseconds).
    /// An agent that gets the packet later does not run the poll. Nothing waits
    /// for its answer, and a poll can consume what it reads. This occurs when
    /// the server moves a packet to a different agent after an eviction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_after_unix_ms: Option<i64>,
    /// The last cursor of the trigger (CLOACINA-T-1309). The agent gives it to
    /// the poll of the trigger. Absent: the trigger has no cursor, or the server
    /// is of a release before trigger cursors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<serde_json::Value>,
}

impl PollWorkPacket {
    /// Whether the server still waits for the answer at `now_unix_ms`.
    pub fn still_wanted(&self, now_unix_ms: i64) -> bool {
        self.not_after_unix_ms.is_none_or(|end| now_unix_ms <= end)
    }
}

/// The outcome an agent reports for one poll.
pub fn poll_outcome(result: Result<TriggerResult, TriggerError>) -> AgentOutcome {
    match result {
        Ok(TriggerResult::Skip) => AgentOutcome::Success {
            context: serde_json::json!({ "decision": "skip" }),
            removed_keys: Vec::new(),
        },
        Ok(TriggerResult::Fire(context)) => {
            let context = context.map(|c| {
                serde_json::Value::Object(
                    c.data()
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                )
            });
            let mut answer = serde_json::json!({ "decision": "fire" });
            if let Some(context) = context {
                answer["context"] = context;
            }
            AgentOutcome::Success {
                context: answer,
                removed_keys: Vec::new(),
            }
        }
        Err(e) => AgentOutcome::Failure {
            message: e.to_string(),
            classification: FailureClassification::TaskError,
            retry_hint: None,
        },
    }
}

/// The outcome an agent reports for one poll of a trigger with its cursor
/// (CLOACINA-T-1309). It is the same as [`poll_outcome`]. A fire or a skip also
/// has the key `"cursor"` with the next cursor (`null`: no cursor).
pub fn poll_outcome_with_cursor(
    result: Result<(TriggerResult, Option<serde_json::Value>), TriggerError>,
) -> AgentOutcome {
    match result {
        Ok((result, cursor)) => match poll_outcome(Ok(result)) {
            AgentOutcome::Success { mut context, .. } => {
                context["cursor"] = cursor.unwrap_or(serde_json::Value::Null);
                AgentOutcome::Success {
                    context,
                    removed_keys: Vec::new(),
                }
            }
            other => other,
        },
        Err(e) => poll_outcome(Err(e)),
    }
}

/// Why a poll gave no answer that the scheduler can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollFailure {
    /// The trigger ran on the agent and returned an error.
    TriggerFailed(String),
    /// The agent did not run the trigger.
    Refused {
        /// Why the agent did not run the trigger.
        reason: RefusalReason,
        /// The message of the agent.
        message: String,
    },
    /// The answer of the agent is not a poll answer.
    BadAnswer(String),
}

impl std::fmt::Display for PollFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PollFailure::TriggerFailed(m) => write!(f, "the trigger failed on the agent: {m}"),
            PollFailure::Refused { reason, message } => {
                write!(f, "the agent did not run the poll ({reason:?}): {message}")
            }
            PollFailure::BadAnswer(m) => write!(f, "the agent's answer is not a poll answer: {m}"),
        }
    }
}

/// Reads the outcome of an agent for a poll as fire (with its context) or skip.
///
/// # Errors
/// Returns `TriggerFailed` when the trigger failed on the agent, and `Refused` when the agent
/// did not run it.
/// Returns `BadAnswer` when the answer has no fire or skip decision, or the context is not an
/// object.
pub fn poll_result_from_outcome(outcome: AgentOutcome) -> Result<TriggerResult, PollFailure> {
    match outcome {
        AgentOutcome::Success { context, .. } => {
            match context.get("decision").and_then(|d| d.as_str()) {
                Some("skip") => Ok(TriggerResult::Skip),
                Some("fire") => match context.get("context") {
                    None | Some(serde_json::Value::Null) => Ok(TriggerResult::Fire(None)),
                    Some(serde_json::Value::Object(map)) => {
                        let mut ctx = Context::new();
                        for (k, v) in map {
                            ctx.insert(k.clone(), v.clone())
                                .map_err(|e| PollFailure::BadAnswer(e.to_string()))?;
                        }
                        Ok(TriggerResult::Fire(Some(ctx)))
                    }
                    Some(other) => Err(PollFailure::BadAnswer(format!(
                        "the context of a fire is not an object: {other}"
                    ))),
                },
                _ => Err(PollFailure::BadAnswer(format!(
                    "no decision \"fire\" or \"skip\" in {context}"
                ))),
            }
        }
        AgentOutcome::Failure { message, .. } => Err(PollFailure::TriggerFailed(message)),
        AgentOutcome::Refused { reason, message } => Err(PollFailure::Refused { reason, message }),
    }
}

/// Reads the outcome of an agent for a poll as fire or skip, with the next
/// cursor of the trigger (CLOACINA-T-1309). `sent` is the cursor of the packet.
/// An agent of a release before trigger cursors answers with no key `"cursor"`.
/// Such an answer gives `sent` back, so the server keeps the stored cursor.
/// `null` means no cursor.
///
/// # Errors
/// Returns the error of [`poll_result_from_outcome`] when the outcome is not a usable poll
/// answer.
pub fn poll_answer_from_outcome(
    outcome: AgentOutcome,
    sent: Option<serde_json::Value>,
) -> Result<(TriggerResult, Option<serde_json::Value>), PollFailure> {
    let cursor = match &outcome {
        AgentOutcome::Success { context, .. } => match context.get("cursor") {
            None => sent,
            Some(serde_json::Value::Null) => None,
            Some(value) => Some(value.clone()),
        },
        _ => None,
    };
    poll_result_from_outcome(outcome).map(|result| (result, cursor))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina_fleet_protocol::AGENT_PROTOCOL_VERSION;

    fn packet(not_after: Option<i64>) -> PollWorkPacket {
        PollWorkPacket {
            protocol_version: AGENT_PROTOCOL_VERSION,
            poll_id: "p1".into(),
            trigger_name: "watch_inbox".into(),
            workflow_name: "wf".into(),
            package_name: "pkg".into(),
            artifact: ArtifactRef {
                digest: "abc".into(),
                fetch_url: "/v1/agent/artifact/abc".into(),
                build_target_triple: "aarch64-macos".into(),
            },
            timeout_seconds: 30,
            tenant_id: Some("acme".into()),
            language: Some("python".into()),
            not_after_unix_ms: not_after,
            cursor: None,
        }
    }

    // CLOACINA-T-1309: the cursor on the wire, both ways, each side with the
    // other's older release.

    /// A packet of a server of the release before trigger cursors, as JSON.
    const OLD_SERVER_PACKET: &str = r#"{
        "protocol_version": 1,
        "poll_id": "p1",
        "trigger_name": "watch_rows",
        "workflow_name": "wf",
        "package_name": "pkg",
        "artifact": {
            "digest": "abc",
            "fetch_url": "/v1/agent/artifact/abc",
            "build_target_triple": "aarch64-macos"
        },
        "timeout_seconds": 30,
        "tenant_id": "acme",
        "language": "rust",
        "not_after_unix_ms": 1000
    }"#;

    /// The packet as an agent of the release before trigger cursors reads
    /// it: the fields of that release, and the serde default for the rest.
    #[derive(Deserialize)]
    #[allow(dead_code)] // The test only deserializes this packet; the fields are not read.
    struct OldAgentPacket {
        protocol_version: u32,
        poll_id: String,
        trigger_name: String,
        #[serde(default)]
        workflow_name: String,
        package_name: String,
        artifact: ArtifactRef,
        timeout_seconds: u32,
        tenant_id: Option<String>,
        #[serde(default)]
        language: Option<String>,
        #[serde(default)]
        not_after_unix_ms: Option<i64>,
    }

    #[test]
    fn a_packet_of_an_older_server_decodes_with_no_cursor() {
        let packet: PollWorkPacket = serde_json::from_str(OLD_SERVER_PACKET).unwrap();
        assert_eq!(packet.trigger_name, "watch_rows");
        assert_eq!(packet.cursor, None);
    }

    #[test]
    fn a_packet_with_a_cursor_decodes_on_an_older_agent() {
        let mut p = packet(Some(1_000));
        p.cursor = Some(serde_json::json!({"last_id": 7}));
        let json = serde_json::to_string(&p).unwrap();
        assert!(json.contains(r#""cursor":{"last_id":7}"#), "{json}");
        let old: OldAgentPacket = serde_json::from_str(&json).unwrap();
        assert_eq!(old.poll_id, "p1");
        assert_eq!(old.trigger_name, "watch_inbox");
        let back: PollWorkPacket = serde_json::from_str(&json).unwrap();
        assert_eq!(back.cursor, Some(serde_json::json!({"last_id": 7})));
        // No cursor: no field, so the packet is as before.
        assert!(
            !serde_json::to_string(&packet(None))
                .unwrap()
                .contains("cursor")
        );
    }

    /// Agent answers as JSON, as they reach the server.
    fn answer(json: &str) -> AgentOutcome {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn the_answer_of_an_older_agent_keeps_the_cursor_the_server_sent() {
        let sent = Some(serde_json::json!({"last_id": 7}));
        let old_skip = answer(r#"{"kind":"success","context":{"decision":"skip"}}"#);
        let (result, cursor) = poll_answer_from_outcome(old_skip, sent.clone()).unwrap();
        assert!(!result.should_fire());
        assert_eq!(cursor, sent);
        let old_fire =
            answer(r#"{"kind":"success","context":{"decision":"fire","context":{"id":8}}}"#);
        let (result, cursor) = poll_answer_from_outcome(old_fire, sent.clone()).unwrap();
        assert!(result.should_fire());
        assert_eq!(cursor, sent);
    }

    #[test]
    fn the_answer_of_a_new_agent_carries_the_next_cursor_and_an_older_server_reads_it() {
        let sent = Some(serde_json::json!({"last_id": 7}));
        let mut ctx = Context::new();
        ctx.insert("rows", serde_json::json!([8])).unwrap();
        let fire = poll_outcome_with_cursor(Ok((
            TriggerResult::Fire(Some(ctx)),
            Some(serde_json::json!({"last_id": 8})),
        )));
        let wire = serde_json::to_string(&fire).unwrap();
        assert!(wire.contains(r#""cursor":{"last_id":8}"#), "{wire}");

        // A new server: the result and the next cursor.
        let (result, cursor) = poll_answer_from_outcome(answer(&wire), sent.clone()).unwrap();
        assert_eq!(
            result.into_context().unwrap().get("rows"),
            Some(&serde_json::json!([8]))
        );
        assert_eq!(cursor, Some(serde_json::json!({"last_id": 8})));
        // An older server reads `decision` and `context` only.
        let result = poll_result_from_outcome(answer(&wire)).unwrap();
        assert_eq!(
            result.into_context().unwrap().get("rows"),
            Some(&serde_json::json!([8]))
        );

        // A trigger with no cursor: `null`, read as no cursor.
        let skip = poll_outcome_with_cursor(Ok((TriggerResult::Skip, None)));
        let wire = serde_json::to_string(&skip).unwrap();
        assert!(wire.contains(r#""cursor":null"#), "{wire}");
        let (result, cursor) = poll_answer_from_outcome(answer(&wire), sent.clone()).unwrap();
        assert!(!result.should_fire());
        assert_eq!(cursor, None);
        assert!(poll_result_from_outcome(answer(&wire)).is_ok());

        // An error carries no cursor, and is a failure.
        let failed = poll_outcome_with_cursor(Err(TriggerError::PollError {
            message: "down".into(),
        }));
        assert!(matches!(
            poll_answer_from_outcome(failed, sent),
            Err(PollFailure::TriggerFailed(_))
        ));
    }

    #[test]
    fn a_poll_packet_round_trips_as_json() {
        let json = serde_json::to_string(&packet(Some(1_000))).unwrap();
        let back: PollWorkPacket = serde_json::from_str(&json).unwrap();
        assert_eq!(back.poll_id, "p1");
        assert_eq!(back.trigger_name, "watch_inbox");
        assert_eq!(back.not_after_unix_ms, Some(1_000));
        assert_eq!(back.language.as_deref(), Some("python"));
    }

    #[test]
    fn a_packet_past_its_end_is_not_wanted() {
        assert!(packet(Some(1_000)).still_wanted(1_000));
        assert!(!packet(Some(1_000)).still_wanted(1_001));
        assert!(packet(None).still_wanted(i64::MAX));
    }

    #[test]
    fn fire_with_its_context_and_skip_cross_the_wire() {
        let mut ctx = Context::new();
        ctx.insert("file", serde_json::json!("a.csv")).unwrap();
        let fired = poll_result_from_outcome(poll_outcome(Ok(TriggerResult::Fire(Some(ctx)))))
            .unwrap()
            .into_context()
            .expect("a context");
        assert_eq!(fired.get("file"), Some(&serde_json::json!("a.csv")));

        let bare = poll_result_from_outcome(poll_outcome(Ok(TriggerResult::Fire(None)))).unwrap();
        assert!(bare.should_fire());
        assert!(bare.into_context().is_none());

        let skip = poll_result_from_outcome(poll_outcome(Ok(TriggerResult::Skip))).unwrap();
        assert!(!skip.should_fire());
    }

    #[test]
    fn an_error_a_refusal_and_a_bad_answer_are_failures() {
        let failed = poll_result_from_outcome(poll_outcome(Err(TriggerError::PollError {
            message: "inbox down".into(),
        })))
        .unwrap_err();
        assert!(
            matches!(&failed, PollFailure::TriggerFailed(m) if m.contains("inbox down")),
            "{failed:?}"
        );

        let refused = poll_result_from_outcome(AgentOutcome::Refused {
            reason: RefusalReason::Shutdown,
            message: "agent at max_concurrency".into(),
        })
        .unwrap_err();
        assert!(refused.to_string().contains("did not run the poll"));

        let bad = poll_result_from_outcome(AgentOutcome::Success {
            context: serde_json::json!({ "outputs": [] }),
            removed_keys: Vec::new(),
        })
        .unwrap_err();
        assert!(matches!(bad, PollFailure::BadAnswer(_)));
    }
}
