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

//! The work packets of tasks.
//!
//! The agent process checks a packet, fetches its package, unwraps its
//! secrets and gives the job to a worker process ([`process_work_packet`]).
//! The worker loads the package and runs the one task ([`run_job`]). A task
//! with the mark `inline` runs in the agent process.
//!
//! - A report names the dispatch of its packet (CLOACINA-A-0017 rule 1). The
//!   agent acks the push after the report (CLOACINA-A-0016 rule 1).
//! - The agent kills a worker at the time limit of its task, and stops the
//!   worker of a dispatch that the server cancelled. Then it reports nothing
//!   (CLOACINA-A-0021 rules 5 and 6). An inline task is never stopped
//!   (CLOACINA-A-0021 rule 8).

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use cloacina::security::InMemorySecretResolver;
use cloacina_fleet_protocol::{
    AGENT_PROTOCOL_VERSION, AgentResultRequest, RefusalReason, WorkPacket,
};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

use crate::packages::cache::{loaded_runtimes, prepare_package};
use crate::packages::python::load_python_package;
use crate::packages::rust::load_rust_cdylib;
use crate::report::{report_outcome, server_wait_end};
use crate::session::Session;
use crate::session::push::finish_and_ack;
use crate::{drain, output, worker};

/// Starts a tokio task that runs the packet ([`process_work_packet`]), POSTs
/// the result, and acks the push. The packet counts as in flight until then.
pub(crate) fn spawn_packet_worker(
    session: &Session,
    packet: WorkPacket,
    ack_tx: &mpsc::UnboundedSender<Message>,
    push_id: i64,
) {
    let session = session.clone();
    let ack_tx = ack_tx.clone();
    session.in_flight.fetch_add(1, Ordering::SeqCst);
    tokio::spawn(async move {
        let start = Instant::now();
        // CLOACINA-T-1028: this returns when the task's worker process has
        // exited (or, for an inline task, when its future ended). The slot
        // is counted free after that, below.
        let end = process_work_packet(&session, &packet, &worker::settings()).await;
        let duration_ms = start.elapsed().as_millis() as u64;
        // CLOACINA-T-1091: the end of the attempt's output, when it ran in a
        // worker. Taken here whether a report goes or not.
        let output = output::take_output(&output::output_key(
            &packet.task_execution_id,
            packet.attempt,
            packet.dispatch_id.as_deref(),
        ));
        // CLOACINA-T-1029: a worker the agent stopped at the end of its drain
        // is reported as handed back.
        match drain::report_of(end, packet.dispatch_id.as_deref()) {
            Some(outcome) => {
                let req = AgentResultRequest {
                    protocol_version: AGENT_PROTOCOL_VERSION,
                    agent_id: session.agent_id.clone(),
                    task_execution_id: packet.task_execution_id.clone(),
                    attempt: packet.attempt,
                    dispatch_id: packet.dispatch_id.clone(),
                    duration_ms,
                    outcome,
                    output,
                };
                // CLOACINA-T-1015: the ack waits for the report (see
                // `report_outcome`).
                let server_gives_up_at = server_wait_end(start, packet.timeout_seconds);
                report_outcome(
                    &session.http,
                    &session.server,
                    &session.api_key,
                    &req,
                    server_gives_up_at,
                )
                .await;
            }
            // The server gave up on this dispatch and waits for no report.
            None => debug!(
                task_id = %packet.task_execution_id,
                dispatch_id = ?packet.dispatch_id,
                "dispatch cancelled by the server; no report"
            ),
        }
        finish_and_ack(&ack_tx, push_id);
        session.in_flight.fetch_sub(1, Ordering::SeqCst);
    });
}

/// Starts a tokio task that POSTs a refusal and acks the push. It has the
/// same shape as `spawn_packet_worker`, but it does not count the packet in
/// flight: the agent refuses before it runs anything.
pub(crate) fn spawn_refusal(
    session: &Session,
    packet: WorkPacket,
    reason: RefusalReason,
    message: String,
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
        let req = AgentResultRequest {
            protocol_version: AGENT_PROTOCOL_VERSION,
            agent_id,
            task_execution_id: packet.task_execution_id.clone(),
            attempt: packet.attempt,
            dispatch_id: packet.dispatch_id.clone(),
            duration_ms: 0,
            outcome: cloacina_fleet_protocol::AgentOutcome::Refused { reason, message },
            output: None,
        };
        let server_gives_up_at = server_wait_end(Instant::now(), packet.timeout_seconds);
        report_outcome(&http, &server, &api_key, &req, server_gives_up_at).await;
        finish_and_ack(&ack_tx, push_id);
    });
}

/// The agent's full path for one packet (CLOACINA-T-0632).
///
/// 1. **OQ-6 fail-closed** check of the target triple, for a Rust package.
///    The agent refuses a library built for a different target, before any
///    `dlopen`.
/// 2. **Fetch and cache** the package files by digest, on disk under
///    `cache_dir`, one time for each digest ([`prepare_package`]). A failure
///    gives `Refused { ArtifactFetchFailed }`.
/// 3. **Register the package's tasks** into the `cloacina::Runtime` of the
///    package. A failure gives `Refused { RuntimeLoadFailed }`.
/// 4. **Find the task** in the registered namespaces. A missing task gives
///    `Failure { Validation }`.
/// 5. **Make a `Context<serde_json::Value>`** from the inlined
///    `WorkPacket.context`.
/// 6. **Run the task** under the packet's timeout. Map the outcome to
///    `AgentOutcome::Success { context, .. }`, `Failure {..}` or a timeout.
///
/// CLOACINA-T-1028: steps 1, 2 and the secret unwrap run here, in the agent.
/// Steps 3 to 6 are [`run_job`]. It runs in a worker process of the task, or
/// in the agent process for a task with the mark `inline`.
pub(crate) async fn process_work_packet(
    session: &Session,
    packet: &WorkPacket,
    settings: &worker::WorkerSettings,
) -> worker::PacketEnd {
    let agent_triple = session.target_triple.as_str();
    let cache_dir = session.cache_dir.as_path();
    use worker::PacketEnd::Report;
    let digest = packet.artifact.digest.clone();
    let is_python = packet.language.as_deref() == Some("python");

    // A packet that arrives after the server cancelled its dispatch is not
    // started.
    if let Some(id) = packet.dispatch_id.as_deref()
        && worker::dispatch_registry().is_cancelled(id)
    {
        return worker::PacketEnd::Cancelled;
    }

    // OQ-6 fail-closed for Rust cdylibs (built for a specific target). Python is
    // interpreted, so the artifact triple is irrelevant — skip the gate.
    if !is_python && packet.artifact.build_target_triple != agent_triple {
        return Report(cloacina_fleet_protocol::AgentOutcome::Refused {
            reason: RefusalReason::TargetTripleMismatch,
            message: format!(
                "agent target triple `{}` does not match artifact build target `{}`",
                agent_triple, packet.artifact.build_target_triple
            ),
        });
    }

    // 2. Fetch the package files, one time per digest.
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
        Err(outcome) => return Report(outcome),
    };

    // 5b. CLOACINA-T-0861 / D-5 — unwrap the HPKE-wrapped secrets with the ONE-TIME
    //     pooled private key the server named in `secret_key_id`. We `take` that
    //     key out of the pool (one-time use → discarded after this) and unwrap
    //     here, in the agent: the key pool never leaves this process. The plain
    //     values go to the task's worker over its stdin pipe (CLOACINA-T-1028),
    //     where an in-memory resolver serves `ctx.secret(name)`. They are never
    //     persisted or logged (NFR-001/NFR-003). The AAD is keyed by
    //     `task_execution_id`, matching the wrap.
    let mut secrets = std::collections::HashMap::new();
    if !packet.wrapped_secrets.is_empty() {
        let Some(key_id) = packet.secret_key_id.as_deref() else {
            // Secrets present but no key id — a malformed dispatch. Fail closed
            // rather than run with missing secrets.
            return Report(cloacina_fleet_protocol::AgentOutcome::Failure {
                message: "work packet carries wrapped_secrets but no secret_key_id".to_string(),
                classification: cloacina_fleet_protocol::FailureClassification::Validation,
                retry_hint: None,
            });
        };
        // One-time discard: remove the key from the pool. An unknown key_id (e.g.
        // the agent restarted after the server consumed the key) is a clean
        // failure — never an execution with missing secrets.
        let private_key = { session.key_pool.lock().await.take(key_id) };
        let Some(private_key) = private_key else {
            return Report(cloacina_fleet_protocol::AgentOutcome::Failure {
                message: format!(
                    "unknown or already-used one-time secret key '{}' — cannot unwrap secrets \
                     (agent may have restarted since the key was advertised)",
                    key_id
                ),
                classification: cloacina_fleet_protocol::FailureClassification::Validation,
                retry_hint: None,
            });
        };
        match InMemorySecretResolver::from_wrapped(
            &private_key,
            &packet.wrapped_secrets,
            &packet.task_execution_id,
        ) {
            Ok(resolver) => secrets = resolver.into_secrets(),
            Err(e) => {
                // Names only — `FleetSecretError` never renders a secret value.
                return Report(cloacina_fleet_protocol::AgentOutcome::Failure {
                    message: format!("unwrap secrets: {}", e),
                    classification: cloacina_fleet_protocol::FailureClassification::Validation,
                    retry_hint: None,
                });
            }
        }
    }

    // 5c. CLOACINA-T-1518 — the workflow secrets of the task, by name: read
    //     from the mounted Secret files, with no key and no KEK. The values
    //     go to the worker with the unwrapped ones, over its stdin. A secret
    //     that is not mounted fails the task with its name and path.
    if let Err(message) = add_workflow_secrets(
        &packet.workflow_secret_refs,
        &cloacina::security::workflow_secrets_root(),
        &packet.task_name,
        &mut secrets,
    ) {
        return Report(cloacina_fleet_protocol::AgentOutcome::Failure {
            message,
            classification: cloacina_fleet_protocol::FailureClassification::Validation,
            retry_hint: None,
        });
    }

    // The job: the packet without its wrapped secrets, and the plain values.
    let mut job_packet = packet.clone();
    job_packet.wrapped_secrets = Vec::new();
    job_packet.secret_key_id = None;
    job_packet.workflow_secret_refs = Vec::new();
    let job = worker::WorkerJob {
        packet: job_packet,
        secrets,
        package,
        // An inline task keeps its package unpacked for the life of the
        // agent. A worker gets a directory of its own (set at its start).
        work_dir: cache_dir.join(format!("pysrc-{digest}")),
        log_format: settings.log_format.to_string(),
        max_unpacked_bytes: settings.max_unpacked_bytes,
        // Set by the agent when the job goes to a worker (CLOACINA-T-1091).
        output_end: None,
        warm_up: false,
        #[cfg(test)]
        test_action: None,
    };
    worker::run_here_or_in_worker(job, settings).await
}

/// Read each workflow secret of `refs` from `<root>/<name>/` into `secrets`
/// (CLOACINA-T-1518). The server sent a name only after it checked the
/// task's package against the tenants file. A log line names the secret, the
/// task and the outcome; never a value. When the agent cannot read a secret,
/// the failure message names the secret and the path.
pub(crate) fn add_workflow_secrets(
    refs: &[String],
    root: &std::path::Path,
    task: &str,
    secrets: &mut std::collections::HashMap<String, std::collections::BTreeMap<String, String>>,
) -> Result<(), String> {
    for name in refs {
        match cloacina::security::read_workflow_secret(root, name) {
            Ok(fields) => {
                info!(secret.name = %name, task = %task, outcome = "read", "workflow secret read for the task");
                secrets.insert(name.clone(), fields);
            }
            Err(e) => {
                warn!(secret.name = %name, task = %task, outcome = "failed", error = %e, "workflow secret not read; the task fails");
                return Err(e.to_string());
            }
        }
    }
    Ok(())
}

/// The outcome of a load-only job (CLOACINA-T-1159): the worker loaded the
/// package and ran nothing. The agent does not report it.
fn warmed_up() -> cloacina_fleet_protocol::AgentOutcome {
    cloacina_fleet_protocol::AgentOutcome::Success {
        context: serde_json::Value::Null,
        removed_keys: Vec::new(),
    }
}

/// Loads the job's package and runs its one task (CLOACINA-T-1028). It runs
/// in a worker process, or in the agent process for a task with the mark
/// `inline`.
///
/// The function calls `started` when it has loaded the package and the task
/// is about to run. The caller gives `time_limit` for an inline task, and
/// the function drops its future at the limit (a blocking body continues). A
/// worker gets no limit: the agent holds the clock and kills the process.
pub(crate) async fn run_job(
    job: worker::WorkerJob,
    time_limit: Option<Duration>,
    started: impl FnOnce(),
) -> cloacina_fleet_protocol::AgentOutcome {
    let worker::WorkerJob {
        packet,
        secrets,
        package,
        work_dir,
        warm_up,
        #[cfg(test)]
        test_action,
        ..
    } = job;
    #[cfg(test)]
    if warm_up && test_action.is_some() {
        return warmed_up();
    }
    let packet = &packet;
    // CLOACINA-T-1081: the packet carries only the secrets the task's package
    // declares; any other name the task asks for is refused.
    let secrets = InMemorySecretResolver::new(secrets)
        .refusing_unsent()
        .into_arc();

    #[cfg(test)]
    if let Some(action) = test_action {
        // `Load` stands in for a package load: it runs before `Started`.
        if !matches!(action, worker::tests::TestAction::Load { .. }) {
            started();
        }
        return worker::tests::run_test_action(action, Some(secrets)).await;
    }

    // 3. Resolve (or build) the per-package runtime, cached by digest.
    //
    // In the agent process (inline tasks) the load is done once per package
    // and the populated Runtime is reused: re-importing a Python module in a
    // live interpreter is a no-op (so the `@task` decorators wouldn't re-run
    // and the new Runtime would be empty), and for Rust it avoids a redundant
    // dlopen per task. A worker process loads its one package one time.
    let digest = package.digest.clone();
    let is_python = packet.language.as_deref() == Some("python");
    let runtime = {
        // The lock is held across a (one-time, per-digest) load so concurrent
        // packets for the same package don't double-load; cache hits are a quick
        // map lookup + Arc clone.
        let mut cache = loaded_runtimes().lock().await;
        if let Some(rt) = cache.get(&digest) {
            rt.clone()
        } else {
            let rt = Arc::new(cloacina::Runtime::new());
            let loaded = if is_python {
                load_python_package(packet, &package, &work_dir, &rt).await
            } else {
                load_rust_cdylib(packet, &package, &rt).await
            };
            if let Err(out) = loaded {
                return out;
            }
            cache.insert(digest.clone(), rt.clone());
            rt
        }
    };
    if warm_up {
        return warmed_up();
    }

    // 4. Resolve the task by namespace string.
    let namespace = match cloacina::parse_namespace(&packet.task_name) {
        Ok(ns) => ns,
        Err(e) => {
            return cloacina_fleet_protocol::AgentOutcome::Failure {
                message: format!("parse_namespace({}): {}", packet.task_name, e),
                classification: cloacina_fleet_protocol::FailureClassification::Validation,
                retry_hint: None,
            };
        }
    };
    let Some(task) = runtime.get_task(&namespace) else {
        return cloacina_fleet_protocol::AgentOutcome::Failure {
            message: format!(
                "task `{}` not registered after loading package (registered: {:?})",
                packet.task_name,
                runtime
                    .task_namespaces()
                    .iter()
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
            ),
            classification: cloacina_fleet_protocol::FailureClassification::Validation,
            retry_hint: None,
        };
    };

    // 5. Build context from the work packet.
    let mut context = match build_context(&packet.context) {
        Ok(c) => c,
        Err(e) => {
            return cloacina_fleet_protocol::AgentOutcome::Failure {
                message: format!("build context: {}", e),
                classification: cloacina_fleet_protocol::FailureClassification::Validation,
                retry_hint: None,
            };
        }
    };

    // 5b. The task's secrets, which the agent unwrapped: an in-memory resolver
    //     attached to the Context, so the task body reads them via
    //     `ctx.secret(name)`. The plain values live only in this resolver,
    //     only for the run. CLOACINA-T-1081: a name the packet does not carry
    //     is refused.
    context.set_secret_resolver(secrets);

    // 6. Execute inside the task's span (CLOACINA-T-1024): a log line written
    //    while the task runs carries the tenant, workflow, run, task, attempt
    //    and dispatch. An inline task runs under the packet's time limit; a
    //    worker is held to it by the agent.
    use tracing::Instrument as _;
    let task_span = cloacina::task_logs::task_span(
        packet.tenant_id.as_deref().unwrap_or("public"),
        &packet.task_name,
        &packet.workflow_execution_id,
        packet.attempt,
        packet.dispatch_id.as_deref(),
    );
    started();
    let run = async {
        match time_limit {
            Some(limit) => tokio::time::timeout(limit, task.execute(context)).await,
            None => Ok(task.execute(context).await),
        }
    };
    match run.instrument(task_span).await {
        Ok(Ok(output)) => {
            let output_value = context_to_value(&output);
            cloacina_fleet_protocol::AgentOutcome::Success {
                context: output_value,
                removed_keys: output.removed_keys().map(String::from).collect(),
            }
        }
        // CLOACINA-T-1261: a context error from `?` names the task.
        // CLOACINA-T-1354: the task's retry hint goes to the server.
        Ok(Err(e)) => cloacina_fleet_protocol::AgentOutcome::Failure {
            retry_hint: e.retry_hint(),
            message: e.with_task_id(task.id()).to_string(),
            classification: cloacina_fleet_protocol::FailureClassification::TaskError,
        },
        Err(_) => cloacina_fleet_protocol::AgentOutcome::Failure {
            message: format!("task exceeded timeout of {}s", packet.timeout_seconds),
            classification: cloacina_fleet_protocol::FailureClassification::Timeout,
            retry_hint: None,
        },
    }
}

/// Converts the work packet's `serde_json::Value` (an Object or Null) into a
/// `Context<serde_json::Value>`.
fn build_context(
    value: &serde_json::Value,
) -> Result<cloacina::Context<serde_json::Value>, anyhow::Error> {
    let mut ctx = cloacina::Context::<serde_json::Value>::new();
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                ctx.insert(k.as_str(), v.clone())
                    .map_err(|e| anyhow!("insert {}: {}", k, e))?;
            }
            Ok(ctx)
        }
        serde_json::Value::Null => Ok(ctx),
        other => bail!(
            "WorkPacket.context must be a JSON object or null, got {}",
            kind_of(other)
        ),
    }
}

/// The JSON type of `v`, for an error message.
fn kind_of(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// Converts a `Context<serde_json::Value>` back into a JSON object. Then the
/// reconciliation of the server's `FleetExecutor` can pass it to the
/// Success branch of the shared `TaskResultHandler::handle_outcome`.
fn context_to_value(ctx: &cloacina::Context<serde_json::Value>) -> serde_json::Value {
    let map: serde_json::Map<String, serde_json::Value> = ctx
        .data()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    serde_json::Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{pkt, result_server, session};
    use cloacina_fleet_protocol::{AgentOutcome, host_target_triple};

    #[tokio::test]
    async fn the_ack_of_a_packet_waits_for_its_report() {
        // The first POST fails; the real policy waits 1 s before the second.
        let (server, hits) = result_server(vec![503, 200]).await;
        let (ack_tx, mut ack_rx) = mpsc::unbounded_channel();
        spawn_refusal(
            &session(&server),
            pkt("any-triple"),
            RefusalReason::Shutdown,
            "agent at max_concurrency".into(),
            &ack_tx,
            991_015,
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(
            ack_rx.try_recv().is_err(),
            "no ack while the report is not delivered"
        );
        let ack = tokio::time::timeout(Duration::from_secs(10), ack_rx.recv())
            .await
            .expect("the ack comes after the report")
            .expect("ack channel open");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        match ack {
            Message::Text(t) => assert!(t.contains("991015"), "ack names the push id: {t}"),
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    // The target_triple mismatch path is tested at the helper level — the
    // OQ-6 short-circuit is the very first thing `process_work_packet` does,
    // so we exercise the same branch by calling it with a never-reachable
    // server URL (the mismatch must short-circuit before any fetch attempt).
    #[tokio::test]
    async fn target_triple_mismatch_refuses_pre_fetch() {
        let agent_triple = "aarch64-apple-darwin";
        let packet = pkt("x86_64-unknown-linux-gnu");
        // Server URL is deliberately bogus — if the triple check didn't
        // short-circuit, the fetch would error out and we'd see
        // `ArtifactFetchFailed`, not `TargetTripleMismatch`.
        let session = Session {
            api_key: crate::session::ApiKey::new("ignored-key"),
            target_triple: agent_triple.into(),
            ..session("http://nowhere.invalid:1")
        };
        let outcome = process_work_packet(&session, &packet, &worker::settings()).await;
        assert!(matches!(
            outcome,
            worker::PacketEnd::Report(AgentOutcome::Refused {
                reason: RefusalReason::TargetTripleMismatch,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn artifact_fetch_failure_refuses() {
        // Triple matches (so we get past OQ-6) but server URL is unreachable.
        let agent_triple = host_target_triple();
        let packet = pkt(&agent_triple);
        let session = Session {
            api_key: crate::session::ApiKey::new("ignored"),
            target_triple: agent_triple,
            ..session("http://127.0.0.1:1")
        };
        let outcome = process_work_packet(&session, &packet, &worker::settings()).await;
        assert!(matches!(
            outcome,
            worker::PacketEnd::Report(AgentOutcome::Refused {
                reason: RefusalReason::ArtifactFetchFailed,
                ..
            })
        ));
    }

    #[test]
    fn build_context_accepts_object_or_null() {
        let v = serde_json::json!({"k1": 1, "k2": "x"});
        let ctx = build_context(&v).unwrap();
        assert_eq!(ctx.get("k1"), Some(&serde_json::json!(1)));
        let null_ctx = build_context(&serde_json::Value::Null).unwrap();
        assert!(null_ctx.data().is_empty());
    }

    #[test]
    fn build_context_rejects_non_object_non_null() {
        let v = serde_json::json!([1, 2, 3]);
        assert!(build_context(&v).is_err());
    }

    #[test]
    fn context_to_value_round_trips_through_build_context() {
        let v = serde_json::json!({"a": 1, "b": "two"});
        let ctx = build_context(&v).unwrap();
        let back = context_to_value(&ctx);
        assert_eq!(back, v);
    }
}
