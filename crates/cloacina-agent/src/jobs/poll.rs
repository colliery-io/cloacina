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

//! Poll packets (CLOACINA-T-1077).
//!
//! On a server, the code of a poll trigger runs on an agent of its tenant.
//! The server sends one [`PollWorkPacket`] for each poll. The agent loads the
//! package and calls the trigger. It answers fire (with the trigger's
//! context) or skip, on `/v1/agent/result` under the packet's poll id.
//!
//! CLOACINA-T-1143: a poll is a job of a worker process, as a task is
//! (`worker::PollJob`):
//! - The agent process ([`process_poll_packet`]) does the checks of this
//!   module ([`still_wanted`], [`wrong_arch`]) and fetches the package.
//! - The worker (`run_poll_job`) loads the trigger and calls [`run_poll`].
//!   The agent holds the worker to the poll's time limit and to the agent's
//!   default memory share. It kills the process group of the worker at
//!   either limit.
//!
//! CLOACINA-T-1309: the packet carries the trigger's last cursor. The agent
//! gives it to the trigger and answers with the next cursor.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use cloacina::cloacina_workflow::Trigger;
use cloacina::fleet::{PollWorkPacket, poll_outcome_with_cursor};
use cloacina_fleet_protocol::{AGENT_PROTOCOL_VERSION, AgentResultRequest};
use cloacina_fleet_protocol::{AgentOutcome, FailureClassification, RefusalReason, WorkPacket};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info};

use crate::packages::cache::{loaded_runtimes, prepare_package};
use crate::packages::python::load_python_package;
use crate::report::{report_outcome, server_wait_end, summarize_outcome};
use crate::session::Session;
use crate::session::push::finish_and_ack;
use crate::worker;

/// Reads the packet of an `agent_poll` push.
pub(crate) fn decode_poll_packet(env: &serde_json::Value) -> Result<PollWorkPacket> {
    let b64 = env
        .get("payload_b64")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("push frame missing `payload_b64`"))?;
    let bytes = BASE64
        .decode(b64)
        .with_context(|| "decode base64 payload")?;
    serde_json::from_slice::<PollWorkPacket>(&bytes)
        .with_context(|| "deserialize PollWorkPacket JSON")
}

fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Whether the server still waits for the answer of `packet` now. The agent
/// does not run a packet that the server no longer waits for, and does not
/// report it. A poll can consume what it reads, and the server would drop
/// its answer.
pub(crate) fn still_wanted(packet: &PollWorkPacket) -> bool {
    packet.still_wanted(now_unix_ms())
}

/// The work packet that the package loaders of the task path take, for the
/// package of a poll. The task name gives the loaders the tenant and the
/// package. The loaders do not look up a task of that name.
pub(crate) fn load_packet_for(packet: &PollWorkPacket) -> WorkPacket {
    let tenant = packet
        .tenant_id
        .clone()
        .unwrap_or_else(|| "public".to_string());
    WorkPacket {
        protocol_version: packet.protocol_version,
        task_execution_id: packet.poll_id.clone(),
        workflow_execution_id: String::new(),
        task_name: format!(
            "{tenant}::{}::{}::{}",
            packet.package_name,
            if packet.workflow_name.is_empty() {
                "poll"
            } else {
                packet.workflow_name.as_str()
            },
            packet.trigger_name
        ),
        attempt: 1,
        context: serde_json::json!({}),
        artifact: packet.artifact.clone(),
        timeout_seconds: packet.timeout_seconds,
        tenant_id: packet.tenant_id.clone(),
        language: packet.language.clone(),
        wrapped_secrets: Vec::new(),
        secret_key_id: None,
        workflow_secret_refs: Vec::new(),
        dispatch_id: None,
        pool: None,
        cpu_millis: None,
        memory_bytes: None,
        inline: false,
        output_max_bytes: None,
    }
}

/// The refusal of a trigger the package does not declare.
pub(crate) fn no_such_trigger(packet: &PollWorkPacket) -> AgentOutcome {
    AgentOutcome::Failure {
        message: format!(
            "the package '{}' (build {}) has no poll trigger '{}'",
            packet.package_name, packet.artifact.digest, packet.trigger_name
        ),
        classification: FailureClassification::Validation,
        retry_hint: None,
    }
}

/// The refusal of a Rust build for another arch.
pub(crate) fn wrong_arch(packet: &PollWorkPacket, agent_triple: &str) -> Option<AgentOutcome> {
    let python = packet.language.as_deref() == Some("python");
    (!python && packet.artifact.build_target_triple != agent_triple).then(|| {
        AgentOutcome::Refused {
            reason: RefusalReason::TargetTripleMismatch,
            message: format!(
                "agent target triple `{}` does not match artifact build target `{}`",
                agent_triple, packet.artifact.build_target_triple
            ),
        }
    })
}

/// Calls the trigger with the packet's cursor and gives the outcome, with the
/// trigger's next cursor (CLOACINA-T-1309). With `time_limit` (a poll in the
/// agent process), the function drops the poll at the limit. In a worker,
/// the agent holds the clock and kills the worker, with the same text.
pub(crate) async fn run_poll(
    trigger: Arc<dyn Trigger>,
    cursor: Option<serde_json::Value>,
    time_limit: Option<Duration>,
    timeout_seconds: u32,
) -> AgentOutcome {
    let Some(limit) = time_limit else {
        return poll_outcome_with_cursor(trigger.poll_with_cursor(cursor).await);
    };
    match tokio::time::timeout(limit, trigger.poll_with_cursor(cursor)).await {
        Ok(result) => poll_outcome_with_cursor(result),
        Err(_) => AgentOutcome::Failure {
            message: format!("poll exceeded timeout of {timeout_seconds}s"),
            classification: FailureClassification::Timeout,
            retry_hint: None,
        },
    }
}

/// CLOACINA-T-1077: report a poll's outcome under its poll id and ack the
/// push. `None`: a refusal of a full agent; the poll did not run.
pub(crate) fn spawn_poll_report(
    session: &Session,
    packet: PollWorkPacket,
    outcome: Option<(cloacina_fleet_protocol::AgentOutcome, u64)>,
    ack_tx: &mpsc::UnboundedSender<Message>,
    push_id: i64,
) {
    let Session {
        http,
        server,
        api_key,
        agent_id,
        ..
    } = session.clone();
    let ack_tx = ack_tx.clone();
    tokio::spawn(async move {
        let (outcome, duration_ms) = outcome.unwrap_or_else(|| {
            (
                cloacina_fleet_protocol::AgentOutcome::Refused {
                    reason: RefusalReason::Shutdown,
                    message: "agent at max_concurrency".to_string(),
                },
                0,
            )
        });
        let req = AgentResultRequest {
            protocol_version: AGENT_PROTOCOL_VERSION,
            agent_id,
            task_execution_id: packet.poll_id.clone(),
            attempt: 1,
            dispatch_id: None,
            duration_ms,
            outcome,
            output: None,
        };
        let server_gives_up_at = server_wait_end(Instant::now(), packet.timeout_seconds);
        report_outcome(&http, &server, &api_key, &req, server_gives_up_at).await;
        finish_and_ack(&ack_tx, push_id);
    });
}

/// CLOACINA-T-1077: runs one poll of a poll trigger and reports fire or skip.
/// A poll counts as one packet in flight while it runs. CLOACINA-T-1143: the
/// poll runs in a worker process. The slot is free again after the worker
/// exits or goes back to the warm pool.
pub(crate) fn spawn_poll_worker(
    session: &Session,
    packet: PollWorkPacket,
    ack_tx: &mpsc::UnboundedSender<Message>,
    push_id: i64,
    settings: Arc<worker::WorkerSettings>,
) {
    let session = session.clone();
    let ack_tx = ack_tx.clone();
    let in_flight = session.in_flight.clone();
    in_flight.fetch_add(1, Ordering::SeqCst);
    tokio::spawn(async move {
        let start = Instant::now();
        let end = process_poll_packet(&session, &packet, &settings).await;
        let outcome = match end {
            Some(worker::PacketEnd::Report(outcome)) => Some(outcome),
            // The server sends no cancel for a poll; an id it named anyway
            // ends the poll with no report, as for a task.
            Some(worker::PacketEnd::Cancelled) => {
                debug!(poll_id = %packet.poll_id, "poll cancelled; no report");
                finish_and_ack(&ack_tx, push_id);
                in_flight.fetch_sub(1, Ordering::SeqCst);
                return;
            }
            None => None,
        };
        match outcome {
            Some(outcome) => {
                let duration_ms = start.elapsed().as_millis() as u64;
                debug!(
                    trigger = %packet.trigger_name,
                    poll_id = %packet.poll_id,
                    outcome = %summarize_outcome(&outcome),
                    duration_ms,
                    "poll ran"
                );
                spawn_poll_report(
                    &session,
                    packet,
                    Some((outcome, duration_ms)),
                    &ack_tx,
                    push_id,
                );
            }
            None => {
                info!(
                    trigger = %packet.trigger_name,
                    poll_id = %packet.poll_id,
                    "poll packet arrived after the server stopped waiting; not run"
                );
                finish_and_ack(&ack_tx, push_id);
            }
        }
        in_flight.fetch_sub(1, Ordering::SeqCst);
    });
}

/// Process-wide cache of the Rust poll triggers that this process opened, by
/// build digest and trigger name (CLOACINA-T-1077). A process opens the
/// library one time for each build. CLOACINA-T-1143: the process is the
/// poll's worker, so a trigger keeps its state between the polls of one warm
/// worker.
type PollTriggerCache = tokio::sync::Mutex<
    std::collections::HashMap<(String, String), Arc<dyn cloacina::cloacina_workflow::Trigger>>,
>;

/// The process-wide [`PollTriggerCache`].
fn loaded_poll_triggers() -> &'static PollTriggerCache {
    static CACHE: std::sync::OnceLock<PollTriggerCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()))
}

/// CLOACINA-T-1077, CLOACINA-T-1143: one poll on the agent. The agent checks
/// the packet and fetches the package files, one time for each digest. A
/// worker process loads the package and runs the poll ([`run_poll_job`]).
/// `None`: the packet came after the server stopped waiting, so the agent
/// does not run it.
async fn process_poll_packet(
    session: &Session,
    packet: &PollWorkPacket,
    settings: &worker::WorkerSettings,
) -> Option<worker::PacketEnd> {
    use worker::PacketEnd::Report;
    if !still_wanted(packet) {
        return None;
    }
    if let Some(refusal) = wrong_arch(packet, &session.target_triple) {
        return Some(Report(refusal));
    }
    let cache_dir = session.cache_dir.as_path();
    let package = match prepare_package(
        &packet.artifact,
        packet.language.as_deref(),
        &session.http,
        &session.server,
        &session.api_key,
        cache_dir,
    )
    .await
    {
        Ok(package) => package,
        Err(outcome) => return Some(Report(outcome)),
    };
    let job = worker::PollJob {
        packet: packet.clone(),
        // A worker gets a directory of its own (set at its start).
        work_dir: cache_dir.join(format!("pysrc-{}", package.digest)),
        package,
        log_format: settings.log_format.to_string(),
        max_unpacked_bytes: settings.max_unpacked_bytes,
        #[cfg(test)]
        test_action: None,
    };
    Some(worker::run_poll_in_worker(job, settings).await)
}

/// Loads the package of a poll and runs the poll (CLOACINA-T-1143), in the
/// poll's worker process.
///
/// The function calls `started` when it has loaded the trigger. The caller
/// gives `time_limit` when the poll runs in the agent process, and the
/// function drops its future at the limit. A worker gets no limit: the agent
/// holds the clock and kills it.
pub(crate) async fn run_poll_job(
    job: worker::PollJob,
    time_limit: Option<Duration>,
    started: impl FnOnce(),
) -> cloacina_fleet_protocol::AgentOutcome {
    let worker::PollJob {
        packet,
        package,
        work_dir,
        #[cfg(test)]
        test_action,
        ..
    } = job;

    #[cfg(test)]
    if let Some(action) = test_action {
        started();
        return worker::tests::run_test_action(action, None).await;
    }

    // CLOACINA-T-1144: the trigger's log lines carry the poll's ids, in the
    // worker process or in the agent process, wherever the poll runs.
    let span = tracing::info_span!(
        "poll",
        tenant = %packet.tenant_id.as_deref().unwrap_or("public"),
        package = %packet.package_name,
        trigger = %packet.trigger_name,
        poll_id = %packet.poll_id,
    );
    tracing::Instrument::instrument(
        async move {
            let trigger = match load_poll_trigger(&packet, &package, &work_dir).await {
                Ok(trigger) => trigger,
                Err(outcome) => return outcome,
            };
            started();
            run_poll(
                trigger,
                packet.cursor.clone(),
                time_limit,
                packet.timeout_seconds,
            )
            .await
        },
        span,
    )
    .await
}

/// The runtime of the Python package of a poll, one for each build. The
/// import runs one time for each build in this process. A poll and a task of
/// one build share it.
async fn load_poll_runtime(
    packet: &PollWorkPacket,
    package: &worker::PreparedPackage,
    work_dir: &std::path::Path,
) -> std::result::Result<Arc<cloacina::Runtime>, cloacina_fleet_protocol::AgentOutcome> {
    let digest = package.digest.clone();
    let load = load_packet_for(packet);
    let mut cache = loaded_runtimes().lock().await;
    if let Some(rt) = cache.get(&digest) {
        return Ok(rt.clone());
    }
    let rt = Arc::new(cloacina::Runtime::new());
    load_python_package(&load, package, work_dir, &rt).await?;
    cache.insert(digest, rt.clone());
    Ok(rt)
}

/// The trigger of a poll. The function imports a Python package into the
/// runtime of its build in this process. A poll and a task of one build share
/// that runtime when they run in one process. The function opens the library
/// of a Rust build one time for each build and trigger in this process.
async fn load_poll_trigger(
    packet: &PollWorkPacket,
    package: &worker::PreparedPackage,
    work_dir: &std::path::Path,
) -> std::result::Result<
    Arc<dyn cloacina::cloacina_workflow::Trigger>,
    cloacina_fleet_protocol::AgentOutcome,
> {
    let digest = package.digest.clone();
    if packet.language.as_deref() == Some("python") {
        let runtime = load_poll_runtime(packet, package, work_dir).await?;
        return runtime
            .get_trigger(&packet.trigger_name)
            .ok_or_else(|| no_such_trigger(packet));
    }

    let key = (digest, packet.trigger_name.clone());
    let mut cache = loaded_poll_triggers().lock().await;
    if let Some(trigger) = cache.get(&key) {
        return Ok(trigger.clone());
    }
    let path =
        package
            .library
            .clone()
            .ok_or_else(|| cloacina_fleet_protocol::AgentOutcome::Refused {
                reason: RefusalReason::ArtifactFetchFailed,
                message: "the poll's package has no fetched library".to_string(),
            })?;
    let name = packet.trigger_name.clone();
    // CLOACINA-T-1292: a trigger that a provider member runs loads from the
    // package's bundled providers.
    let provider_root = match &package.providers {
        worker::Providers::Staged(root) => Some(root.clone()),
        _ => None,
    };
    let opened = tokio::task::spawn_blocking(move || {
        cloacina::registry::loader::ffi_trigger::FfiTriggerImpl::open_poll_trigger(
            &path,
            &name,
            provider_root.as_deref(),
        )
    })
    .await;
    let trigger: Arc<dyn cloacina::cloacina_workflow::Trigger> = match opened {
        Ok(Ok(trigger)) => trigger,
        Ok(Err(e)) => {
            return Err(cloacina_fleet_protocol::AgentOutcome::Refused {
                reason: RefusalReason::RuntimeLoadFailed,
                message: e,
            });
        }
        Err(e) => {
            return Err(cloacina_fleet_protocol::AgentOutcome::Refused {
                reason: RefusalReason::RuntimeLoadFailed,
                message: format!("open the library: {e}"),
            });
        }
    };
    cache.insert(key, trigger.clone());
    Ok(trigger)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina::cloacina_workflow::{TriggerError, TriggerResult};
    use cloacina_fleet_protocol::{AGENT_PROTOCOL_VERSION, ArtifactRef};

    fn packet(not_after: Option<i64>) -> PollWorkPacket {
        PollWorkPacket {
            protocol_version: AGENT_PROTOCOL_VERSION,
            poll_id: "6f0e9a52-3c1d-4a8e-9b5e-0d6a7f1c2b3e".into(),
            trigger_name: "watch_inbox".into(),
            workflow_name: "wf".into(),
            package_name: "inbox".into(),
            artifact: ArtifactRef {
                digest: "abc".into(),
                fetch_url: "/v1/agent/artifact/abc".into(),
                build_target_triple: "x86_64-linux".into(),
            },
            timeout_seconds: 1,
            tenant_id: Some("acme".into()),
            language: Some("rust".into()),
            not_after_unix_ms: not_after,
            cursor: None,
        }
    }

    #[test]
    fn a_poll_packet_decodes_from_its_push() {
        let p = packet(None);
        let env = serde_json::json!({
            "type": "push",
            "id": 7,
            "kind": cloacina::fleet::POLL_PACKET_KIND,
            "payload_b64": BASE64.encode(serde_json::to_vec(&p).unwrap()),
        });
        let back = decode_poll_packet(&env).unwrap();
        assert_eq!(back.poll_id, p.poll_id);
        assert!(decode_poll_packet(&serde_json::json!({"type": "push"})).is_err());
    }

    #[test]
    fn a_packet_past_the_servers_wait_is_not_run() {
        assert!(!still_wanted(&packet(Some(now_unix_ms() - 1_000))));
        assert!(still_wanted(&packet(Some(now_unix_ms() + 60_000))));
        assert!(still_wanted(&packet(None)));
    }

    #[test]
    fn the_loaders_get_the_tenant_and_the_package_of_the_poll() {
        let load = load_packet_for(&packet(None));
        let ns = cloacina::parse_namespace(&load.task_name).unwrap();
        assert_eq!(ns.tenant_id, "acme");
        assert_eq!(ns.package_name, "inbox");
        assert_eq!(load.artifact.digest, "abc");
        let mut public = packet(None);
        public.tenant_id = None;
        let ns = cloacina::parse_namespace(&load_packet_for(&public).task_name).unwrap();
        assert_eq!(ns.tenant_id, "public");
    }

    #[test]
    fn a_rust_build_of_another_arch_is_refused_and_python_runs_anywhere() {
        let p = packet(None);
        assert!(matches!(
            wrong_arch(&p, "aarch64-macos"),
            Some(AgentOutcome::Refused {
                reason: RefusalReason::TargetTripleMismatch,
                ..
            })
        ));
        assert!(wrong_arch(&p, "x86_64-linux").is_none());
        let mut py = packet(None);
        py.language = Some("python".into());
        assert!(wrong_arch(&py, "aarch64-macos").is_none());
    }

    #[derive(Debug)]
    struct Slow;

    #[async_trait::async_trait]
    impl Trigger for Slow {
        fn name(&self) -> &str {
            "slow"
        }
        fn poll_interval(&self) -> Duration {
            Duration::from_secs(1)
        }
        fn allow_concurrent(&self) -> bool {
            false
        }
        async fn poll(&self) -> Result<TriggerResult, TriggerError> {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(TriggerResult::Skip)
        }
    }

    /// A trigger of the release before cursors: `poll` only.
    #[derive(Debug)]
    struct Plain;

    #[async_trait::async_trait]
    impl Trigger for Plain {
        fn name(&self) -> &str {
            "plain"
        }
        fn poll_interval(&self) -> Duration {
            Duration::from_secs(1)
        }
        fn allow_concurrent(&self) -> bool {
            false
        }
        async fn poll(&self) -> Result<TriggerResult, TriggerError> {
            Ok(TriggerResult::Skip)
        }
    }

    /// Counts its polls in the cursor and fires on the third.
    #[derive(Debug)]
    struct Counter;

    #[async_trait::async_trait]
    impl Trigger for Counter {
        fn name(&self) -> &str {
            "counter"
        }
        fn poll_interval(&self) -> Duration {
            Duration::from_secs(1)
        }
        fn allow_concurrent(&self) -> bool {
            false
        }
        async fn poll(&self) -> Result<TriggerResult, TriggerError> {
            unreachable!("the agent polls with the cursor")
        }
        async fn poll_with_cursor(
            &self,
            cursor: Option<serde_json::Value>,
        ) -> Result<(TriggerResult, Option<serde_json::Value>), TriggerError> {
            let n = cursor.and_then(|c| c.as_u64()).unwrap_or(0) + 1;
            let result = if n == 3 {
                TriggerResult::Fire(None)
            } else {
                TriggerResult::Skip
            };
            Ok((result, Some(serde_json::json!(n))))
        }
    }

    /// CLOACINA-T-1309: the agent gives the packet's cursor to the trigger
    /// and answers with the next one. This is the same in the agent process
    /// and with no time limit (a worker). The server reads the cursor back.
    #[tokio::test]
    async fn the_agent_gives_the_packets_cursor_to_the_trigger_and_answers_the_next() {
        let mut p = packet(None);
        let mut fired = Vec::new();
        for limit in [Some(Duration::from_secs(5)), None, None] {
            let sent = p.cursor.clone();
            let outcome = run_poll(Arc::new(Counter), p.cursor.clone(), limit, 5).await;
            let (result, next) =
                cloacina::fleet::poll_answer_from_outcome(outcome, sent).expect("an answer");
            fired.push(result.should_fire());
            p.cursor = next;
        }
        assert_eq!(p.cursor, Some(serde_json::json!(3)));
        assert_eq!(fired, vec![false, false, true]);

        // A trigger with no cursor of its own gives back the one it got.
        let outcome = run_poll(
            Arc::new(Plain),
            Some(serde_json::json!("kept")),
            Some(Duration::from_secs(10)),
            10,
        )
        .await;
        let (_, next) = cloacina::fleet::poll_answer_from_outcome(outcome, None).unwrap();
        assert_eq!(next, Some(serde_json::json!("kept")));
    }

    #[tokio::test]
    async fn a_poll_past_its_time_limit_is_a_timeout() {
        let outcome = run_poll(Arc::new(Slow), None, Some(Duration::from_secs(1)), 1).await;
        assert!(matches!(
            &outcome,
            AgentOutcome::Failure {
                classification: FailureClassification::Timeout,
                message,
                retry_hint: None,
            } if message == "poll exceeded timeout of 1s"
        ));
    }
}
