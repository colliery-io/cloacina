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

//! Tests of the reactor runner (CLOACINA-T-1318). The worker is the test
//! binary, as in the tests of `worker`. The graph is a function of the test
//! ([`test_declaration`]): no package library is needed.

use std::sync::Arc;
use std::time::Duration;

use cloacina::cloacina_workflow_plugin::GraphPackageMetadata;
use cloacina::cloacina_workflow_plugin::types::AccumulatorDeclarationEntry;
use cloacina::computation_graph::scheduler::ComputationGraphDeclaration;
use cloacina::fleet::{AGENT_PROTOCOL_VERSION, ArtifactRef, ReactorPackagePart};

use super::*;
use crate::memory::{AgentMemory, Watchdog};

/// The test graph's worker exits when this file is there (and removes it).
const CRASH_FILE_ENV: &str = "CLOACINA_AGENT_TEST_REACTOR_CRASH";

/// The declaration of `graph` with a graph function of the test: it ends the
/// worker when the crash file is there, else it completes with no output.
pub(crate) fn test_declaration(graph: &GraphPackageMetadata) -> ComputationGraphDeclaration {
    let mut declaration =
        packaging_bridge::build_declaration_without_code(graph, None, String::new());
    declaration.reactor.graph_fn = Arc::new(|_cache| {
        Box::pin(async move {
            if let Ok(file) = std::env::var(CRASH_FILE_ENV)
                && std::fs::remove_file(&file).is_ok()
            {
                std::process::exit(9);
            }
            cloacina::computation_graph::GraphResult::completed(Vec::new())
        })
    });
    declaration
}

fn passthrough(name: &str) -> AccumulatorDeclarationEntry {
    AccumulatorDeclarationEntry {
        name: name.to_string(),
        accumulator_type: "passthrough".to_string(),
        config: Default::default(),
    }
}

/// A start of a reactor with one graph and the accumulators `alpha`, `beta`.
fn start_packet(graph: &str, epoch: i64) -> ReactorStartPacket {
    ReactorStartPacket {
        protocol_version: AGENT_PROTOCOL_VERSION,
        tenant_id: Some("public".to_string()),
        reactor_name: format!("__Reactor_{graph}"),
        epoch,
        packages: vec![ReactorPackagePart {
            package_name: "test-package".to_string(),
            artifact: ArtifactRef {
                digest: format!("digest-{graph}"),
                fetch_url: format!("/v1/agent/artifact/digest-{graph}"),
                build_target_triple: cloacina::fleet::protocol::host_target_triple(),
            },
            language: None,
            reactor: None,
            graph: Some(GraphPackageMetadata {
                graph_name: graph.to_string(),
                package_name: "test-package".to_string(),
                reaction_mode: "when_any".to_string(),
                input_strategy: "latest".to_string(),
                accumulators: vec![passthrough("alpha"), passthrough("beta")],
                trigger_reactor: None,
                graph_data_json: None,
            }),
            accumulator_overrides: Vec::new(),
        }],
        memory_bytes: None,
    }
}

fn given_package(graph: &str) -> PreparedPackage {
    PreparedPackage {
        digest: format!("digest-{graph}"),
        library: None,
        source_archive: None,
        vendored_set: None,
        providers: Providers::None,
    }
}

fn event(accumulator: &str, json: &str) -> String {
    serde_json::to_string(&ReactorControl::Event {
        accumulator: accumulator.to_string(),
        data: BASE64.encode(json),
    })
    .unwrap()
}

async fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..600 {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

fn checkpoint_of(state: &RunnerState) -> Option<StateSnapshot> {
    let text = state.checkpoint.lock().unwrap().clone()?;
    Some(StateSnapshot::from_bytes(&BASE64.decode(text).unwrap()).unwrap())
}

/// The sources in the reactor's stored cache.
fn cached_sources(snapshot: &StateSnapshot, reactor: &str) -> String {
    snapshot
        .reactors
        .get(reactor)
        .map(|(cache, _, _)| String::from_utf8_lossy(cache).into_owned())
        .unwrap_or_default()
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reactor_runs_in_a_worker_checkpoints_restarts_from_it_and_stops() {
    let graph = "runner_graph";
    let reactor = format!("__Reactor_{graph}");
    let crash_file = std::env::temp_dir().join(format!("reactor-crash-{}", std::process::id()));
    let _ = std::fs::remove_file(&crash_file);
    let mut settings = worker::tests::test_settings(
        "reactor-runner",
        Watchdog::with_interval(AgentMemory::Unknown, Duration::from_millis(50)),
    );
    settings.env.push((
        CRASH_FILE_ENV.to_string(),
        crash_file.to_string_lossy().into_owned(),
    ));
    let packet = start_packet(graph, 1);
    let state = Arc::new(RunnerState::default());
    let (control_tx, control_rx) = mpsc::unbounded_channel::<String>();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let runner = {
        let state = state.clone();
        tokio::spawn(async move {
            let source = PackageSource::Given(vec![given_package(graph)]);
            run_reactor(
                &packet, &source, None, &settings, &state, control_rx, stop_rx,
            )
            .await;
        })
    };

    wait_for("the worker to say it runs", || {
        state.starts.load(Ordering::SeqCst) == 1
    })
    .await;

    // An event fires the graph; a checkpoint with the reactor and the
    // accumulator comes out.
    control_tx.send(event("alpha", r#"{"v":1}"#)).unwrap();
    wait_for("a checkpoint with alpha", || {
        checkpoint_of(&state).is_some_and(|s| cached_sources(&s, &reactor).contains("alpha"))
    })
    .await;
    let first = checkpoint_of(&state).unwrap();
    assert!(
        first
            .accumulators
            .get(&reactor)
            .is_some_and(|a| a.contains_key("alpha")),
        "the accumulator is in the same checkpoint as its reactor: {first:?}"
    );
    assert!(!cached_sources(&first, &reactor).contains("beta"));

    // The worker ends in the middle of a firing. The agent starts it again
    // from the last checkpoint: alpha is still in the cache, and was not
    // sent again.
    std::fs::write(&crash_file, "crash").unwrap();
    control_tx.send(event("beta", r#"{"v":2}"#)).unwrap();
    wait_for("the second worker to say it runs", || {
        state.starts.load(Ordering::SeqCst) == 2
    })
    .await;
    assert!(!crash_file.exists(), "the first worker took the crash file");
    control_tx.send(event("beta", r#"{"v":3}"#)).unwrap();
    wait_for("a checkpoint with alpha and beta", || {
        checkpoint_of(&state).is_some_and(|s| {
            let cache = cached_sources(&s, &reactor);
            cache.contains("alpha") && cache.contains("beta")
        })
    })
    .await;

    // A stop ends the worker and the runner.
    stop_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(20), runner)
        .await
        .expect("the runner ends after a stop")
        .unwrap();
    assert_eq!(state.starts.load(Ordering::SeqCst), 2);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reactor_holds_one_slot_an_older_start_is_ignored_and_a_stop_frees_the_slot() {
    use tokio_tungstenite::tungstenite::Message;

    // No server answers: the runner cannot fetch the package and waits to
    // try again. The slot, the epochs and the acks do not depend on it.
    let in_flight = Arc::new(AtomicU32::new(0));
    let (ack_tx, mut ack_rx) = mpsc::unbounded_channel::<Message>();
    let settings = Arc::new(worker::tests::test_settings(
        "reactor-slot",
        Watchdog::with_interval(AgentMemory::Unknown, Duration::from_millis(50)),
    ));
    let cache_dir = Arc::new(std::env::temp_dir());
    let start = |epoch: i64, push_id: i64| {
        spawn_reactor_runner(
            reqwest::Client::new(),
            "http://127.0.0.1:1".to_string(),
            "key".to_string(),
            "agent-under-test".to_string(),
            start_packet("slot_graph", epoch),
            in_flight.clone(),
            ack_tx.clone(),
            push_id,
            cache_dir.clone(),
            settings.clone(),
        );
    };
    let acked = |message: Message| -> i64 {
        let Message::Text(text) = message else {
            panic!("an ack is a text frame")
        };
        serde_json::from_str::<serde_json::Value>(&text).unwrap()["id"]
            .as_i64()
            .unwrap()
    };

    start(2, 9_000_002);
    assert_eq!(in_flight.load(Ordering::SeqCst), 1);

    // An older epoch: acked, not started.
    start(1, 9_000_001);
    assert_eq!(in_flight.load(Ordering::SeqCst), 1);
    let ack = tokio::time::timeout(Duration::from_secs(5), ack_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(acked(ack), 9_000_001);

    // A stop of the running epoch: the start is acked and the slot is free.
    let stop_id = start_packet("slot_graph", 2).stop_id();
    assert!(worker::dispatch_registry().cancel(&stop_id));
    let ack = tokio::time::timeout(Duration::from_secs(20), ack_rx.recv())
        .await
        .expect("the start is acked after its stop")
        .unwrap();
    assert_eq!(acked(ack), 9_000_002);
    wait_for("the slot to be free", || {
        in_flight.load(Ordering::SeqCst) == 0
    })
    .await;

    // A stop that comes before its start: the reactor is not started.
    let early = start_packet("slot_graph", 3).stop_id();
    worker::dispatch_registry().cancel(&early);
    start(3, 9_000_003);
    assert_eq!(in_flight.load(Ordering::SeqCst), 0);
    let ack = tokio::time::timeout(Duration::from_secs(5), ack_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(acked(ack), 9_000_003);
}

/// A server that answers each request with `status` and `body`, and gives
/// the requests it got. Enough HTTP for the checkpoint calls.
async fn checkpoint_server(
    status: &'static str,
    body: &'static str,
) -> (String, mpsc::UnboundedReceiver<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (seen_tx, seen_rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let seen = seen_tx.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    let Ok(n) = socket.read(&mut buffer).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..n]);
                    let text = String::from_utf8_lossy(&request);
                    let Some(head_end) = text.find("\r\n\r\n") else {
                        continue;
                    };
                    let length = text
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if request.len() >= head_end + 4 + length {
                        break;
                    }
                }
                let _ = seen.send(String::from_utf8_lossy(&request).into_owned());
                let answer = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(answer.as_bytes()).await;
            });
        }
    });
    (address, seen_rx)
}

fn checkpoints_at(server: String) -> CheckpointServer {
    CheckpointServer {
        http: reqwest::Client::new(),
        server,
        api_key: "key".to_string(),
        agent_id: "agent-under-test".to_string(),
    }
}

/// The first worker starts from the checkpoint the server has stored, and
/// each checkpoint of the worker goes to the server with its epoch.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reactor_starts_from_the_stored_checkpoint_and_sends_its_own() {
    let graph = "stored_graph";
    let reactor = format!("__Reactor_{graph}");
    // What an owner before this one stored: alpha is in the reactor's cache.
    let before = MemoryStateStore::new();
    {
        use cloacina::computation_graph::state_store::StateStore as _;
        before
            .save_reactor_state(
                &reactor,
                br#"{"alpha":[49]}"#.to_vec(),
                b"{}".to_vec(),
                None,
            )
            .await
            .unwrap();
    }
    let stored = BASE64.encode(before.snapshot().1.to_bytes().unwrap());
    let body: &'static str = Box::leak(
        format!(r#"{{"protocol_version":1,"state":"{stored}","stored_version":1}}"#)
            .into_boxed_str(),
    );
    let (server, mut seen) = checkpoint_server("200 OK", body).await;

    let settings = worker::tests::test_settings(
        "reactor-stored",
        Watchdog::with_interval(AgentMemory::Unknown, Duration::from_millis(50)),
    );
    let packet = start_packet(graph, 4);
    let state = Arc::new(RunnerState::default());
    let (control_tx, control_rx) = mpsc::unbounded_channel::<String>();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let runner = {
        let state = state.clone();
        let checkpoints = checkpoints_at(server);
        tokio::spawn(async move {
            let source = PackageSource::Given(vec![given_package(graph)]);
            run_reactor(
                &packet,
                &source,
                Some(checkpoints),
                &settings,
                &state,
                control_rx,
                stop_rx,
            )
            .await;
        })
    };
    let read = tokio::time::timeout(Duration::from_secs(20), seen.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        read.starts_with("GET /v1/agent/reactor/checkpoint?"),
        "{read}"
    );
    assert!(
        read.contains("epoch=4") && read.contains("agent_id=agent-under-test"),
        "{read}"
    );
    wait_for("the worker to say it runs", || {
        state.starts.load(Ordering::SeqCst) == 1
    })
    .await;

    // An event on beta: the checkpoint that goes to the server has alpha
    // from the stored one, and beta.
    control_tx.send(event("beta", r#"{"v":2}"#)).unwrap();
    wait_for("a checkpoint stored on the server", || {
        state.stored.load(Ordering::SeqCst) >= 1
            && checkpoint_of(&state).is_some_and(|s| cached_sources(&s, &reactor).contains("beta"))
    })
    .await;
    let cache = cached_sources(&checkpoint_of(&state).unwrap(), &reactor);
    assert!(cache.contains("alpha") && cache.contains("beta"), "{cache}");
    let mut posted = None;
    while let Ok(request) = seen.try_recv() {
        if request.starts_with("POST /v1/agent/reactor/checkpoint") {
            posted = Some(request);
        }
    }
    let posted = posted.expect("a checkpoint was posted");
    let json: serde_json::Value =
        serde_json::from_str(posted.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(json["epoch"], 4);
    assert_eq!(json["reactor_name"], reactor);
    assert_eq!(json["agent_id"], "agent-under-test");
    assert!(
        !json["firings"].as_array().unwrap().is_empty(),
        "the firing goes with it"
    );

    stop_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(20), runner)
        .await
        .expect("the runner ends after a stop")
        .unwrap();
}

/// An agent that the server says is not the owner does not start the
/// reactor.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_is_not_the_owner_does_not_start_the_reactor() {
    let (server, _seen) = checkpoint_server(
        "409 Conflict",
        r#"{"error":"not the owner","code":"reactor_epoch_stale"}"#,
    )
    .await;
    let settings = worker::tests::test_settings(
        "reactor-not-owner",
        Watchdog::with_interval(AgentMemory::Unknown, Duration::from_millis(50)),
    );
    let packet = start_packet("fenced_graph", 2);
    let state = Arc::new(RunnerState::default());
    let (_control_tx, control_rx) = mpsc::unbounded_channel::<String>();
    let (_stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let source = PackageSource::Given(vec![given_package("fenced_graph")]);
    tokio::time::timeout(
        Duration::from_secs(20),
        run_reactor(
            &packet,
            &source,
            Some(checkpoints_at(server)),
            &settings,
            &state,
            control_rx,
            stop_rx,
        ),
    )
    .await
    .expect("the runner ends without a stop");
    assert_eq!(state.starts.load(Ordering::SeqCst), 0);
}

/// A checkpoint the server refuses as stale stops the reactor: the sender
/// cancels the reactor's stop id.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_checkpoint_stops_the_reactor() {
    let (server, _seen) = checkpoint_server(
        "409 Conflict",
        r#"{"error":"not the owner","code":"reactor_epoch_stale"}"#,
    )
    .await;
    let packet = start_packet("late_graph", 7);
    let stop_id = packet.stop_id();
    let mut stopped = worker::dispatch_registry().begin(&stop_id).unwrap();
    let (tx, rx) = mpsc::unbounded_channel::<OutgoingCheckpoint>();
    let state = Arc::new(RunnerState::default());
    let sender = tokio::spawn(checkpoints_at(server).send_all(packet, state.clone(), rx));
    tx.send(OutgoingCheckpoint {
        version: 1,
        state: String::new(),
        firings: Vec::new(),
    })
    .unwrap();
    tokio::time::timeout(Duration::from_secs(10), &mut stopped)
        .await
        .expect("the reactor is told to stop")
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), sender)
        .await
        .expect("the sender ends")
        .unwrap();
    assert_eq!(state.stored.load(Ordering::SeqCst), 0);
    worker::dispatch_registry().end(&stop_id);
}
