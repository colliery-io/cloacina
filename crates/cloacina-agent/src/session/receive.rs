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

//! The frames that the server sends on the delivery socket.
//!
//! [`receive_loop`] reads the socket and sends the acks of the jobs.
//! [`Frames::handle`] handles one text frame, with one handler for each kind:
//!
//! - `welcome`: nothing to do.
//! - `reactor_checkpoint_stored` and `reactor_checkpoint_refused`: the answer
//!   of the server to a checkpoint of a reactor of this agent
//!   (CLOACINA-A-0024 rule 4).
//! - `push`: a packet of the outbox. One push id starts one worker
//!   (CLOACINA-A-0016 rule 3). The kind of the packet chooses the handler. A
//!   packet is a work packet, a poll, a cancel of a dispatch (CLOACINA-A-0021
//!   rule 6) or the start of a reactor. It can also be a command or an event
//!   of a reactor (CLOACINA-A-0024).

use std::sync::atomic::Ordering;

use anyhow::{Context as _, Result, anyhow};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use cloacina::fleet::POLL_PACKET_KIND;
use cloacina_fleet_protocol::{
    CANCEL_PACKET_KIND, CancelPacket, RefusalReason, WORK_PACKET_KIND, WorkPacket,
};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

use super::Session;
use super::push::{PushGuard, PushState, finish_and_ack, make_ack, push_registry};
use crate::jobs::poll::{spawn_poll_report, spawn_poll_worker};
use crate::jobs::work::{spawn_packet_worker, spawn_refusal};
use crate::report::spawn_undecodable;
use crate::{drain, jobs, reactor, worker};

/// Reads the delivery socket of `session` until it closes, and sends the
/// acks and the reactor checkpoints that the jobs queue. An error of one
/// frame goes to the log; the loop continues.
// Cognitive complexity 39 (limit 25), 11 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn receive_loop<S>(
    mut stream: tokio_tungstenite::WebSocketStream<S>,
    session: Session,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    // mpsc so per-packet tasks send acks back to the single WS sender without
    // contending for a mutex on the stream sink.
    let (ack_tx, mut ack_rx) = mpsc::unbounded_channel::<Message>();
    // CLOACINA-T-1319: the reactors this agent runs send their checkpoints
    // on this socket while it is open.
    let _socket = reactor::SocketGuard::open(ack_tx.clone());
    let frames = Frames {
        session: &session,
        ack_tx: &ack_tx,
    };

    loop {
        tokio::select! {
            // Outgoing acks from per-packet tasks.
            ack = ack_rx.recv() => match ack {
                Some(msg) => {
                    if let Err(e) = stream.send(msg).await {
                        warn!(error = %e, "WS send failed");
                        break;
                    }
                }
                None => break, // all senders dropped (shouldn't happen while we hold one)
            },

            // Incoming frames from the server.
            msg = stream.next() => match msg {
                Some(Ok(Message::Text(text))) => {
                    if let Err(e) = frames.handle(&text).await {
                        warn!(error = ?e, "frame handling error");
                    }
                }
                Some(Ok(Message::Close(_))) | None => {
                    info!("substrate WS closed by server");
                    break;
                }
                Some(Ok(_)) => {}, // ping/pong/binary — substrate uses text frames
                Some(Err(e)) => {
                    warn!(error = %e, "WS recv error");
                    break;
                }
            }
        }
    }

    Ok(())
}

/// What the handlers of the frames of one socket need: the session, and the
/// sender of the acks of the socket.
pub(crate) struct Frames<'a> {
    /// The session of the socket.
    pub(crate) session: &'a Session,
    /// The sender of the frames that go out on the socket: acks and reactor
    /// checkpoints.
    pub(crate) ack_tx: &'a mpsc::UnboundedSender<Message>,
}

impl Frames<'_> {
    /// Handles one text frame of the server.
    ///
    /// Invariants: one push id starts at most one worker or one ack path
    /// (CLOACINA-A-0016 rule 3). The agent acks a push only when its work
    /// ends. It acks a push with no work at once (a cancel, a kind that the
    /// agent does not know). A push that the agent cannot handle leaves the registry, so
    /// a later push of the same id starts again.
    ///
    /// Errors: a frame that is not JSON, a push with no numeric `id`, or an
    /// ack that the agent cannot encode. A packet that does not decode is not an
    /// error: the agent tells the server ([`spawn_undecodable`]).
    ///
    /// Locking: the function locks the push registry for each change of it,
    /// and holds no lock across an await. The jobs that it starts run on
    /// tasks of their own.
    pub(crate) async fn handle(&self, text: &str) -> Result<()> {
        let env: serde_json::Value = serde_json::from_str(text)
            .with_context(|| format!("envelope JSON parse: {}", truncate(text, 256)))?;
        let envelope_type = env.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match envelope_type {
            "welcome" => {
                debug!("substrate welcome frame");
            }
            // CLOACINA-T-1319: the server's answer to a checkpoint of a reactor
            // this agent runs.
            "reactor_checkpoint_stored" | "reactor_checkpoint_refused" => {
                checkpoint_answer(&env, envelope_type);
            }
            "push" => self.push(&env)?,
            other => {
                debug!(other, "ignoring unknown frame type");
            }
        }
        Ok(())
    }

    /// Handles a push: records its id, then gives it to the handler of its
    /// kind.
    // Cognitive complexity 27 (limit 25), 6 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    fn push(&self, env: &serde_json::Value) -> Result<()> {
        let push_id = env
            .get("id")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| anyhow!("push frame missing numeric `id`"))?;
        // CLOACINA-T-1011: one push id starts one worker. The server pushes
        // an unacked row again after a reconnect or a sweep.
        let state = push_registry().begin(push_id);
        match state {
            PushState::InWork => {
                debug!(push_id, "push already in work; ignoring the re-push");
                return Ok(());
            }
            PushState::Done => {
                debug!(push_id, "push already done; acking again");
                let _ = self.ack_tx.send(Message::Text(make_ack(push_id)?.into()));
                return Ok(());
            }
            PushState::New => {}
        }
        // The guard takes the push id out of the registry again when no
        // handler takes the push over.
        let mut guard = PushGuard::new(push_id);
        let kind = env.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        if kind == CANCEL_PACKET_KIND {
            self.cancel(env, push_id, &mut guard);
        } else if kind == POLL_PACKET_KIND {
            self.poll(env, push_id, &mut guard);
        } else if kind == cloacina::fleet::REACTOR_PACKET_KIND {
            self.reactor_start(env, push_id, &mut guard);
        } else if let Some(reactor_name) =
            kind.strip_prefix(cloacina::fleet::REACTOR_COMMAND_KIND_PREFIX)
        {
            self.reactor_command(env, reactor_name, push_id, &mut guard);
        } else if let Some(reactor_name) =
            kind.strip_prefix(cloacina::fleet::REACTOR_EVENT_KIND_PREFIX)
        {
            self.reactor_event(env, reactor_name, push_id, &mut guard);
        } else if kind != WORK_PACKET_KIND {
            warn!(kind = %kind, push_id, "non-work push received; acking + ignoring");
            guard.hand_over();
            finish_and_ack(self.ack_tx, push_id);
        } else {
            self.work(env, push_id, &mut guard);
        }
        Ok(())
    }

    /// Whether the agent has no free slot, or stops (CLOACINA-T-1029). Also
    /// gives the count in flight, for the log.
    fn full(&self) -> (u32, bool) {
        let cur = self.session.in_flight.load(Ordering::SeqCst);
        (
            cur,
            cur >= self.session.max_concurrency || drain::draining(),
        )
    }

    /// Hands a push whose packet does not decode to [`spawn_undecodable`],
    /// which tells the server and acks the push.
    fn undecodable(&self, push_id: i64, guard: &mut PushGuard, error: &anyhow::Error) {
        guard.hand_over();
        spawn_undecodable(self.session, format!("{error:#}"), self.ack_tx, push_id);
    }

    /// CLOACINA-T-1028: the server gave up on a dispatch. Stop its worker,
    /// and ack the cancel. The agent reports nothing: the server waits for no
    /// result of that dispatch (CLOACINA-A-0021 rule 6).
    fn cancel(&self, env: &serde_json::Value, push_id: i64, guard: &mut PushGuard) {
        guard.hand_over();
        match decode_payload::<CancelPacket>(env) {
            Ok(cancel) => {
                let stopped = worker::dispatch_registry().cancel(&cancel.dispatch_id);
                info!(
                    push_id,
                    task_id = %cancel.task_execution_id,
                    dispatch_id = %cancel.dispatch_id,
                    reason = %cancel.reason,
                    stopped,
                    "the server cancelled a dispatch"
                );
            }
            Err(e) => warn!(push_id, error = %format!("{e:#}"), "cannot decode a cancel"),
        }
        finish_and_ack(self.ack_tx, push_id);
    }

    /// CLOACINA-T-1077: a poll of a poll trigger. A full agent refuses it.
    fn poll(&self, env: &serde_json::Value, push_id: i64, guard: &mut PushGuard) {
        let packet = match jobs::poll::decode_poll_packet(env).context("decode poll packet") {
            Ok(packet) => packet,
            Err(e) => return self.undecodable(push_id, guard, &e),
        };
        guard.hand_over();
        let (cur, full) = self.full();
        if full {
            warn!(
                in_flight = cur,
                max_concurrency = self.session.max_concurrency,
                "saturated or stopping; refusing poll"
            );
            spawn_poll_report(self.session, packet, None, self.ack_tx, push_id);
            return;
        }
        spawn_poll_worker(
            self.session,
            packet,
            self.ack_tx,
            push_id,
            worker::settings(),
        );
    }

    /// CLOACINA-T-1318: a reactor to run on this agent until the server stops
    /// it. It holds one slot and its push stays in work. A full agent does
    /// not ack the start: the server pushes it again.
    fn reactor_start(&self, env: &serde_json::Value, push_id: i64, guard: &mut PushGuard) {
        let packet = match decode_payload::<cloacina::fleet::ReactorStartPacket>(env)
            .context("decode reactor start packet")
        {
            Ok(packet) => packet,
            Err(e) => return self.undecodable(push_id, guard, &e),
        };
        let (cur, full) = self.full();
        if full {
            // Not acked: the start stays open and is pushed again.
            warn!(
                in_flight = cur,
                max_concurrency = self.session.max_concurrency,
                reactor = %packet.reactor_name,
                "saturated or stopping; the reactor is not started now"
            );
            return;
        }
        guard.hand_over();
        let session = self.session;
        reactor::spawn_reactor_runner(
            session.http.clone(),
            session.server.clone(),
            session.api_key.clone(),
            packet,
            session.in_flight.clone(),
            self.ack_tx.clone(),
            push_id,
            session.cache_dir.clone(),
            worker::settings(),
        );
    }

    /// CLOACINA-T-1321: a command (fire, pause, resume) for a reactor this
    /// agent runs. The agent acks it when the worker has it. The agent does
    /// not take a command for a reactor that it does not run.
    fn reactor_command(
        &self,
        env: &serde_json::Value,
        reactor_name: &str,
        push_id: i64,
        guard: &mut PushGuard,
    ) {
        let tenant = env.get("tenant_id").and_then(|v| v.as_str());
        match decode_payload::<cloacina::reactor::runtime::ReactorCommand>(env) {
            Ok(command) => {
                if reactor::deliver_command(tenant, reactor_name, command) {
                    guard.hand_over();
                    finish_and_ack(self.ack_tx, push_id);
                } else {
                    debug!(
                        reactor = %reactor_name,
                        push_id,
                        "a command for a reactor this agent does not run; not taken"
                    );
                }
            }
            Err(e) => {
                warn!(reactor = %reactor_name, push_id, "a command that does not decode is dropped: {e:#}");
                guard.hand_over();
                finish_and_ack(self.ack_tx, push_id);
            }
        }
    }

    /// CLOACINA-T-1320: an event for an accumulator of a reactor this agent
    /// runs. Its push stays in work until the server has stored a checkpoint
    /// that covers the event (CLOACINA-A-0024 rule 4).
    fn reactor_event(
        &self,
        env: &serde_json::Value,
        reactor_name: &str,
        push_id: i64,
        guard: &mut PushGuard,
    ) {
        let tenant = env.get("tenant_id").and_then(|v| v.as_str());
        match decode_payload::<cloacina::fleet::ReactorEventPacket>(env) {
            Ok(event) => {
                if reactor::deliver_event(
                    tenant,
                    reactor_name,
                    &event.accumulator,
                    &event.data,
                    push_id,
                ) {
                    guard.hand_over();
                } else {
                    // Not acked: the server sends it to the owner.
                    debug!(
                        reactor = %reactor_name,
                        push_id,
                        "an event for a reactor this agent does not run; not taken"
                    );
                }
            }
            Err(e) => {
                warn!(reactor = %reactor_name, push_id, "an event that does not decode is dropped: {e:#}");
                guard.hand_over();
                finish_and_ack(self.ack_tx, push_id);
            }
        }
    }

    /// A work packet: run its task, or refuse it when the agent is full or
    /// stops.
    fn work(&self, env: &serde_json::Value, push_id: i64, guard: &mut PushGuard) {
        let packet = match decode_packet(env).context("decode work packet") {
            Ok(packet) => packet,
            Err(e) => return self.undecodable(push_id, guard, &e),
        };

        // Capacity check: if we're saturated, refuse with Shutdown-ish.
        // (v1: a real fleet would refuse via the substrate so the relay
        // re-pushes to a less-loaded peer; here we accept + refuse so
        // the contract is observable.)
        let cur = self.session.in_flight.load(Ordering::SeqCst);
        // CLOACINA-T-1029: a stopping agent refuses new work too.
        let stopping = drain::draining();
        if cur >= self.session.max_concurrency || stopping {
            warn!(
                in_flight = cur,
                max_concurrency = self.session.max_concurrency,
                stopping,
                "saturated or stopping; refusing packet"
            );
            guard.hand_over();
            spawn_refusal(
                self.session,
                packet,
                RefusalReason::Shutdown,
                if stopping {
                    drain::STOPPING.to_string()
                } else {
                    "agent at max_concurrency".to_string()
                },
                self.ack_tx,
                push_id,
            );
            return;
        }

        guard.hand_over();
        spawn_packet_worker(self.session, packet, self.ack_tx, push_id);
    }
}

/// Gives the answer of the server to a checkpoint to the reactor that sent
/// it (CLOACINA-T-1319). The function drops a frame with no reactor name or
/// no epoch.
fn checkpoint_answer(env: &serde_json::Value, envelope_type: &str) {
    let reactor_name = env.get("reactor_name").and_then(|v| v.as_str());
    let epoch = env.get("epoch").and_then(|v| v.as_i64());
    if let (Some(reactor_name), Some(epoch)) = (reactor_name, epoch) {
        let answer = if envelope_type == "reactor_checkpoint_stored" {
            reactor::CheckpointAnswer::Stored(
                env.get("version").and_then(|v| v.as_u64()).unwrap_or(0),
            )
        } else {
            reactor::CheckpointAnswer::Refused
        };
        reactor::checkpoint_answer(reactor_name, epoch, answer);
    }
}

/// The work packet of a push frame.
fn decode_packet(env: &serde_json::Value) -> Result<WorkPacket> {
    let b64 = env
        .get("payload_b64")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("push frame missing `payload_b64`"))?;
    let bytes = BASE64
        .decode(b64)
        .with_context(|| "decode base64 payload")?;
    serde_json::from_slice::<WorkPacket>(&bytes).with_context(|| "deserialize WorkPacket JSON")
}

/// The JSON payload of a push frame, as `T`.
fn decode_payload<T: serde::de::DeserializeOwned>(env: &serde_json::Value) -> Result<T> {
    let b64 = env
        .get("payload_b64")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("push frame missing `payload_b64`"))?;
    let bytes = BASE64
        .decode(b64)
        .with_context(|| "decode base64 payload")?;
    serde_json::from_slice::<T>(&bytes).with_context(|| "deserialize the payload JSON")
}

/// The first `max` bytes of `s`, for an error message.
fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max { s } else { &s[..max] }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::work::process_work_packet;
    use crate::test_support::{pkt, session};
    use cloacina_fleet_protocol::{AGENT_PROTOCOL_VERSION, host_target_triple};
    use std::sync::Arc;
    use std::sync::atomic::AtomicU32;
    use std::time::Duration;

    // ── CLOACINA-T-1058: a packet the agent cannot decode ────────────────

    /// A payload that is a work packet of another shape. It has the task's
    /// ids, and lacks fields that this agent needs (`artifact`,
    /// `timeout_seconds`). A packet from a newer or older server can do this.
    fn other_shape_payload() -> String {
        let payload = serde_json::json!({
            "protocol_version": AGENT_PROTOCOL_VERSION,
            "task_execution_id": "00000000-0000-0000-0000-000000001058",
            "firing_id": "00000000-0000-0000-0000-000000001058",
            "attempt": 1,
            "dispatch_id": "d1",
        });
        BASE64.encode(serde_json::to_vec(&payload).unwrap())
    }

    /// A local HTTP server that takes one request, answers 200, and hands
    /// the request (head and body) to the test.
    async fn capture_server() -> (String, tokio::sync::oneshot::Receiver<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let Ok(read) = sock.read(&mut chunk).await else {
                    return;
                };
                if read == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&buf).to_ascii_lowercase();
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let want = text
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if buf.len() >= head_end + 4 + want {
                        break;
                    }
                }
            }
            let body = r#"{"protocol_version":1}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
            let _ = tx.send(String::from_utf8_lossy(&buf).to_string());
        });
        (format!("http://{addr}"), rx)
    }

    /// Give the agent one push frame it cannot decode. Returns the request
    /// the server got (if one came) and whether the agent acked the push.
    async fn deliver_undecodable(
        push_id: i64,
        kind: &str,
        payload_b64: Option<&str>,
        in_flight: u32,
        max_concurrency: u32,
    ) -> (Option<String>, bool) {
        let (server, request) = capture_server().await;
        let (ack_tx, mut ack_rx) = mpsc::unbounded_channel();
        let mut frame = serde_json::json!({"type": "push", "id": push_id, "kind": kind});
        if let Some(payload) = payload_b64 {
            frame["payload_b64"] = serde_json::json!(payload);
        }
        let session = Session {
            in_flight: Arc::new(AtomicU32::new(in_flight)),
            max_concurrency,
            ..session(&server)
        };
        let frames = Frames {
            session: &session,
            ack_tx: &ack_tx,
        };
        let _ = frames.handle(&frame.to_string()).await;
        // The message and the ack come from a spawned task.
        let request = tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .ok()
            .and_then(|r| r.ok());
        let acked = match tokio::time::timeout(Duration::from_secs(2), ack_rx.recv()).await {
            Ok(Some(Message::Text(t))) => t.contains(&push_id.to_string()),
            _ => false,
        };
        (request, acked)
    }

    /// The agent tells the server of the push by its id, on the undecodable
    /// route, and acks the push after that.
    fn assert_told_and_acked(push_id: i64, got: (Option<String>, bool)) {
        let (request, acked) = got;
        let request = request.unwrap_or_else(|| {
            panic!("the server must learn of the packet: acked={acked}, reports=0")
        });
        assert!(
            request.starts_with("POST /v1/agent/undecodable "),
            "the route: {request}"
        );
        assert!(
            request.contains(&format!("\"push_id\":{push_id}")),
            "the message names the push id: {request}"
        );
        assert!(request.contains("\"agent_id\":\"agent-a\""), "{request}");
        assert!(acked, "the push is acked after the message");
        assert!(
            !push_registry().in_work_ids().contains(&push_id),
            "the push is not in work any more"
        );
    }

    #[tokio::test]
    async fn a_full_agent_reports_a_packet_it_cannot_decode() {
        let id = 1_058_001;
        let payload = other_shape_payload();
        let got = deliver_undecodable(id, WORK_PACKET_KIND, Some(&payload), 1, 1).await;
        assert_told_and_acked(id, got);
    }

    #[tokio::test]
    async fn an_agent_with_a_free_slot_reports_a_packet_it_cannot_decode() {
        let id = 1_058_002;
        let payload = other_shape_payload();
        let got = deliver_undecodable(id, WORK_PACKET_KIND, Some(&payload), 0, 1).await;
        assert_told_and_acked(id, got);
    }

    /// The payload carries no task id at all: not base64, not JSON, missing.
    #[tokio::test]
    async fn an_agent_reports_a_packet_with_no_readable_payload() {
        let not_json = BASE64.encode(b"\x00\xffnot json");
        let payloads = [Some("%%% not base64 %%%"), Some(not_json.as_str()), None];
        for (n, payload) in payloads.into_iter().enumerate() {
            let id = 1_058_010 + n as i64;
            let got = deliver_undecodable(id, WORK_PACKET_KIND, payload, 0, 1).await;
            assert_told_and_acked(id, got);
        }
    }

    /// A cancel push stops nothing that does not run. The agent remembers it
    /// and acks it. No report goes to the server for it.
    #[tokio::test]
    async fn a_cancel_push_is_acked_and_remembered() {
        let payload = serde_json::to_vec(&CancelPacket {
            protocol_version: AGENT_PROTOCOL_VERSION,
            task_execution_id: "00000000-0000-0000-0000-000000001028".into(),
            dispatch_id: "dispatch-of-the-cancel-push-test".into(),
            reason: "the result wait ended".into(),
        })
        .unwrap();
        let frame = serde_json::json!({
            "type": "push",
            "id": 1_028_001,
            "kind": CANCEL_PACKET_KIND,
            "payload_b64": BASE64.encode(payload),
        });
        let (ack_tx, mut ack_rx) = mpsc::unbounded_channel();
        let frames = Frames {
            session: &session("http://127.0.0.1:1"),
            ack_tx: &ack_tx,
        };
        frames.handle(&frame.to_string()).await.unwrap();
        match ack_rx.try_recv() {
            Ok(Message::Text(t)) => assert!(t.contains("1028001"), "{t}"),
            other => panic!("the cancel is acked at once: {other:?}"),
        }
        assert!(worker::dispatch_registry().is_cancelled("dispatch-of-the-cancel-push-test"));

        // The packet of that dispatch arrives after: it is not started.
        let mut late = pkt(&host_target_triple());
        late.dispatch_id = Some("dispatch-of-the-cancel-push-test".into());
        let end = process_work_packet(
            &Session {
                target_triple: host_target_triple(),
                ..session("http://127.0.0.1:1")
            },
            &late,
            &worker::settings(),
        )
        .await;
        assert!(matches!(end, worker::PacketEnd::Cancelled), "{end:?}");
    }
}
