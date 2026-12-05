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
    packaging_bridge::declaration_with_graph_fn(
        graph,
        Arc::new(|_cache| {
            Box::pin(async move {
                if let Ok(file) = std::env::var(CRASH_FILE_ENV)
                    && std::fs::remove_file(&file).is_ok()
                {
                    std::process::exit(9);
                }
                cloacina::computation_graph::GraphResult::completed(Vec::new())
            })
        }),
        None,
    )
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
            entry_module: None,
        }],
        memory_bytes: None,
        checkpoint: None,
        limits: Default::default(),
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
        id: None,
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

/// The reactor's stored cache: each source and the bytes of its value
/// (CLOACINA-T-1327).
fn cached(snapshot: &StateSnapshot, reactor: &str) -> HashMap<String, Vec<u8>> {
    snapshot
        .reactors
        .get(reactor)
        .map(|(cache, _, _)| bincode::deserialize(cache).expect("the cache is bincode"))
        .unwrap_or_default()
}

/// The sources in the reactor's stored cache, in name order.
fn cached_sources(snapshot: &StateSnapshot, reactor: &str) -> String {
    let mut sources: Vec<String> = cached(snapshot, reactor).into_keys().collect();
    sources.sort();
    sources.join(",")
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
    let written = state.written.load(Ordering::SeqCst);
    std::fs::write(&crash_file, "crash").unwrap();
    control_tx.send(event("beta", r#"{"v":2}"#)).unwrap();
    wait_for("the second worker to say it runs", || {
        state.starts.load(Ordering::SeqCst) == 2
    })
    .await;
    assert!(!crash_file.exists(), "the first worker took the crash file");
    // The firing that was cut off runs again: the restored reactor fires
    // once with its restored values, and a checkpoint follows it.
    wait_for("the checkpoint after the restored firing", || {
        state.written.load(Ordering::SeqCst) > written
    })
    .await;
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

/// The health of the reactor in the worker's last report.
fn reported_health(state: &RunnerState) -> serde_json::Value {
    let report = state.status.lock().unwrap().clone().unwrap_or_default();
    serde_json::from_str::<serde_json::Value>(&report)
        .map(|r| r["reactors"][0]["health"].clone())
        .unwrap_or_default()
}

/// CLOACINA-T-1327: the worker applies the limits of its start. A checkpoint
/// over the maximum is not written and the reactor shows as degraded, with
/// the size and the largest accumulator; the reactor runs on, and a smaller
/// checkpoint is written again. An event over the value limit is dropped.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_applies_the_limits_of_its_start() {
    use cloacina::computation_graph::limits::ReactorLimits;
    let graph = "limits_graph";
    let reactor = format!("__Reactor_{graph}");
    let settings = worker::tests::test_settings(
        "reactor-limits",
        Watchdog::with_interval(AgentMemory::Unknown, Duration::from_millis(50)),
    );
    let mut packet = start_packet(graph, 1);
    packet.limits = ReactorLimits {
        value_max_bytes: 2000,
        checkpoint_warn_bytes: 0,
        checkpoint_max_bytes: 1200,
        queue_max_bytes: 0,
    };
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

    // A small value: its checkpoint is written.
    control_tx.send(event("alpha", r#"{"v":1}"#)).unwrap();
    wait_for("a checkpoint with alpha", || {
        checkpoint_of(&state).is_some_and(|s| cached_sources(&s, &reactor) == "alpha")
    })
    .await;
    let small = checkpoint_of(&state).unwrap();
    assert!(small.to_bytes().unwrap().len() < 1200);
    let small_value = cached(&small, &reactor)["alpha"].clone();

    // A value of about 1000 bytes is within the value limit. The checkpoint
    // holds it in the accumulator and in the reactor's cache, and is over
    // the maximum: it is not written.
    wait_for("the reactor to be live", || {
        reported_health(&state)["state"] == "live"
    })
    .await;
    let written = state.written.load(Ordering::SeqCst);
    let large = format!(r#"{{"v":"{}"}}"#, "x".repeat(1000));
    control_tx.send(event("alpha", &large)).unwrap();
    wait_for("the reactor to show as degraded", || {
        reported_health(&state)["state"] == "degraded"
    })
    .await;
    let over = reported_health(&state)["checkpoint_over_max"].clone();
    assert_eq!(over["max_bytes"], 1200);
    assert!(over["bytes"].as_u64().unwrap() > 1200, "{over}");
    assert_eq!(over["largest_accumulators"][0]["name"], "alpha");
    assert!(over["largest_accumulators"][0]["bytes"].as_u64().unwrap() > 1000);
    assert_eq!(state.written.load(Ordering::SeqCst), written);
    assert_eq!(
        cached(&checkpoint_of(&state).unwrap(), &reactor)["alpha"],
        small_value,
        "the last checkpoint is the one before the large value"
    );

    // A value over the value limit is dropped: beta never has a value. The
    // reactor runs on: a small value of alpha gives a checkpoint again.
    let too_large = format!(r#"{{"v":"{}"}}"#, "x".repeat(3000));
    control_tx.send(event("beta", &too_large)).unwrap();
    control_tx.send(event("alpha", r#"{"v":2}"#)).unwrap();
    wait_for("a checkpoint after the small value", || {
        state.written.load(Ordering::SeqCst) > written
    })
    .await;
    wait_for("the reactor to be live again", || {
        reported_health(&state)["state"] == "live"
    })
    .await;
    assert!(reported_health(&state).get("checkpoint_over_max").is_none());
    let last = checkpoint_of(&state).unwrap();
    assert_eq!(cached_sources(&last, &reactor), "alpha");
    assert!(cached(&last, &reactor)["alpha"].len() < 100);

    stop_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(20), runner)
        .await
        .expect("the runner ends after a stop")
        .unwrap();
}

/// The increase of a counter in the metrics the agent holds for the server,
/// over the series with these labels.
fn held_count(state: &RunnerState, name: &str, labels: &[(&str, &str)]) -> u64 {
    let held = state.metrics.lock().unwrap();
    held.counters
        .iter()
        .filter(|(series, _)| {
            series.name == name
                && labels
                    .iter()
                    .all(|(key, value)| series.labels.iter().any(|(k, v)| k == key && v == value))
        })
        .map(|(_, by)| *by)
        .sum()
}

/// CLOACINA-T-1367: what the reactor's code records in the worker comes to
/// the agent with the worker's reports. With no socket the agent adds it
/// up, also over a worker that ends and the one that follows it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_metrics_of_a_reactor_come_from_its_worker_to_the_agent() {
    let graph = "metrics_graph";
    let reactor = format!("__Reactor_{graph}");
    let crash_file =
        std::env::temp_dir().join(format!("reactor-metrics-crash-{}", std::process::id()));
    let _ = std::fs::remove_file(&crash_file);
    let mut settings = worker::tests::test_settings(
        "reactor-metrics",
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

    control_tx.send(event("alpha", r#"{"v":1}"#)).unwrap();
    let fires = |state: &RunnerState| {
        held_count(
            state,
            "cloacina_reactor_fires_total",
            &[("reactor", &reactor), ("strategy", "when_any")],
        )
    };
    wait_for("the fire in the metrics", || fires(&state) == 1).await;
    wait_for("the accumulator's event in the metrics", || {
        held_count(
            &state,
            "cloacina_accumulator_events_total",
            &[("accumulator", "alpha"), ("kind", "passthrough")],
        ) == 1
    })
    .await;
    {
        let held = state.metrics.lock().unwrap();
        assert!(
            held.histograms.iter().any(|(series, values)| {
                series.name == "cloacina_reactor_fire_duration_seconds" && values.len() == 1
            }),
            "the fire's duration: {held:?}"
        );
        assert!(
            held.gauges
                .iter()
                .any(|(series, _)| series.name == "cloacina_accumulator_buffer_depth"),
            "the depth of an accumulator's buffer: {held:?}"
        );
    }

    // The worker ends in the middle of a firing and the next one runs the
    // firing again: the fires of both workers are added up.
    std::fs::write(&crash_file, "crash").unwrap();
    control_tx.send(event("beta", r#"{"v":2}"#)).unwrap();
    wait_for("the second worker to say it runs", || {
        state.starts.load(Ordering::SeqCst) == 2
    })
    .await;
    wait_for("the fire of the second worker in the metrics", || {
        fires(&state) == 2
    })
    .await;

    stop_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(20), runner)
        .await
        .expect("the runner ends after a stop")
        .unwrap();
}

/// CLOACINA-T-1367: the agent sends each increase one time. What is handed
/// to the socket is not kept; what is not is sent with the next.
#[test]
fn metrics_are_sent_one_time_and_kept_while_there_is_no_socket() {
    use cloacina::computation_graph::metrics_relay::Series;
    use tokio_tungstenite::tungstenite::Message;
    let packet = start_packet("send_graph", 4);
    let state = RunnerState::default();
    let fires = Series::new("cloacina_reactor_fires_total", &[("reactor", "rx")]);
    let delta = |by: u64| MetricsDelta {
        counters: vec![(fires.clone(), by)],
        ..Default::default()
    };

    // No socket: kept, and the next is added to it.
    send_metrics(&packet, &state, delta(2), None);
    send_metrics(&packet, &state, delta(3), None);
    assert_eq!(state.metrics.lock().unwrap().counters, delta(5).counters);

    // A socket: all of it goes in one frame, and nothing is kept.
    let (out, mut sent) = mpsc::unbounded_channel::<Message>();
    send_metrics(&packet, &state, delta(1), Some(&out));
    assert!(state.metrics.lock().unwrap().is_empty());
    let Message::Text(text) = sent.try_recv().unwrap() else {
        panic!("a metrics frame is a text frame")
    };
    let ClientMessage::ReactorMetrics {
        reactor_name,
        epoch,
        metrics,
        ..
    } = serde_json::from_str(&text).unwrap()
    else {
        panic!("a metrics frame: {text}")
    };
    assert_eq!((reactor_name.as_str(), epoch), ("__Reactor_send_graph", 4));
    assert_eq!(
        serde_json::from_str::<MetricsDelta>(&metrics).unwrap(),
        delta(6)
    );
    send_metrics(&packet, &state, delta(1), Some(&out));
    assert!(sent.try_recv().is_ok());
    assert!(sent.try_recv().is_err(), "one frame for one delta");

    // A socket that is closed: kept.
    drop(sent);
    send_metrics(&packet, &state, delta(7), Some(&out));
    assert_eq!(state.metrics.lock().unwrap().counters, delta(7).counters);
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

/// A link that keeps what it was asked to send.
fn recording_link() -> (
    CheckpointLink,
    mpsc::UnboundedReceiver<(u64, String, usize)>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let link: CheckpointLink = Arc::new(move |_packet, checkpoint| {
        tx.send((
            checkpoint.number,
            checkpoint.state.clone(),
            checkpoint.firings.len(),
        ))
        .is_ok()
    });
    (link, rx)
}

/// The first worker starts from the checkpoint in the start, and each
/// checkpoint of the worker goes to the server with its firing.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reactor_starts_from_the_checkpoint_in_its_start_and_sends_its_own() {
    let graph = "stored_graph";
    let reactor = format!("__Reactor_{graph}");
    // What an owner before this one stored: alpha is in the reactor's cache.
    let before = MemoryStateStore::new();
    {
        use cloacina::computation_graph::state_store::StateStore as _;
        before
            .save_reactor_state(
                &reactor,
                bincode::serialize(&HashMap::from([("alpha".to_string(), vec![49u8])])).unwrap(),
                b"{}".to_vec(),
                None,
            )
            .await
            .unwrap();
    }
    let mut packet = start_packet(graph, 4);
    packet.checkpoint = Some(BASE64.encode(before.snapshot().1.to_bytes().unwrap()));

    let settings = worker::tests::test_settings(
        "reactor-stored",
        Watchdog::with_interval(AgentMemory::Unknown, Duration::from_millis(50)),
    );
    let state = Arc::new(RunnerState::default());
    let (control_tx, control_rx) = mpsc::unbounded_channel::<String>();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let (link, mut sent) = recording_link();
    let (answers_tx, answers_rx) = mpsc::unbounded_channel::<CheckpointAnswer>();
    let runner = {
        let state = state.clone();
        tokio::spawn(async move {
            let source = PackageSource::Given(vec![given_package(graph)]);
            run_reactor(
                &packet,
                &source,
                Some((link, answers_rx)),
                &settings,
                &state,
                control_rx,
                stop_rx,
            )
            .await;
        })
    };
    wait_for("the worker to say it runs", || {
        state.starts.load(Ordering::SeqCst) == 1
    })
    .await;

    // An event on beta: the checkpoint that goes out has alpha from the
    // start's checkpoint, and beta, and the firing.
    control_tx.send(event("beta", r#"{"v":2}"#)).unwrap();
    let mut with_beta = None;
    while with_beta.is_none() {
        let (number, text, firings) = tokio::time::timeout(Duration::from_secs(20), sent.recv())
            .await
            .expect("a checkpoint is sent")
            .unwrap();
        answers_tx.send(CheckpointAnswer::Stored(number)).unwrap();
        let snapshot = StateSnapshot::from_bytes(&BASE64.decode(text).unwrap()).unwrap();
        let cache = cached_sources(&snapshot, &reactor);
        if cache.contains("beta") {
            assert!(cache.contains("alpha"), "{cache}");
            with_beta = Some(firings);
        }
    }
    wait_for("the stored count", || {
        state.stored.load(Ordering::SeqCst) >= 1
    })
    .await;

    stop_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(20), runner)
        .await
        .expect("the runner ends after a stop")
        .unwrap();
}

fn outgoing(number: u64, firings: usize) -> OutgoingCheckpoint {
    OutgoingCheckpoint {
        mark: number,
        number,
        state: format!("state-{number}"),
        firings: (0..firings)
            .map(|_| FiringRecord {
                reactor: "rx".to_string(),
                tenant: "public".to_string(),
                payload: None,
                fired_at_unix_ms: number as i64,
                fired_at_unix_us: 0,
            })
            .collect(),
        covered: Vec::new(),
    }
}

/// The sender holds the newest state and every firing until the server says
/// "stored"; a firing stored with an earlier checkpoint is not sent twice.
#[tokio::test]
async fn the_sender_sends_the_newest_state_and_keeps_firings_until_they_are_stored() {
    let (link, mut sent) = recording_link();
    let (tx, rx) = mpsc::unbounded_channel::<OutgoingCheckpoint>();
    let (answers_tx, answers_rx) = mpsc::unbounded_channel::<CheckpointAnswer>();
    let state = Arc::new(RunnerState::default());
    let sender = tokio::spawn(send_checkpoints(
        link,
        start_packet("sender_graph", 1),
        state.clone(),
        rx,
        answers_rx,
    ));

    tx.send(outgoing(1, 1)).unwrap();
    assert_eq!(sent.recv().await.unwrap(), (1, "state-1".to_string(), 1));
    // A second one before the answer to the first: it goes out with both
    // firings, since the first is not stored yet.
    tx.send(outgoing(2, 1)).unwrap();
    assert_eq!(sent.recv().await.unwrap(), (2, "state-2".to_string(), 2));
    // No answer: the newest one is sent again after the wait.
    assert_eq!(sent.recv().await.unwrap(), (2, "state-2".to_string(), 2));
    // The late answer to the first is not the one that was last sent:
    // nothing changes.
    answers_tx.send(CheckpointAnswer::Stored(1)).unwrap();
    answers_tx.send(CheckpointAnswer::Stored(2)).unwrap();
    tokio::task::yield_now().await;
    // The next one has only its own firing.
    tx.send(outgoing(3, 1)).unwrap();
    assert_eq!(sent.recv().await.unwrap(), (3, "state-3".to_string(), 1));
    assert_eq!(state.stored.load(Ordering::SeqCst), 1);
    assert_eq!(state.stored_number.load(Ordering::SeqCst), 2);

    drop(tx);
    sender.await.unwrap();
}

/// A checkpoint the server refuses stops the reactor: the sender cancels the
/// reactor's stop id.
#[tokio::test]
async fn a_refused_checkpoint_stops_the_reactor() {
    let packet = start_packet("late_graph", 7);
    let stop_id = packet.stop_id();
    let mut stopped = worker::dispatch_registry().begin(&stop_id).unwrap();
    let (link, mut sent) = recording_link();
    let (tx, rx) = mpsc::unbounded_channel::<OutgoingCheckpoint>();
    let (answers_tx, answers_rx) = mpsc::unbounded_channel::<CheckpointAnswer>();
    let state = Arc::new(RunnerState::default());
    let sender = tokio::spawn(send_checkpoints(
        link,
        packet,
        state.clone(),
        rx,
        answers_rx,
    ));
    tx.send(outgoing(1, 0)).unwrap();
    sent.recv().await.unwrap();
    answers_tx.send(CheckpointAnswer::Refused).unwrap();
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

/// A link that keeps each checkpoint it was asked to send, whole.
type Sent = Arc<Mutex<Vec<(u64, String, Vec<i64>)>>>;

fn keeping_link() -> (CheckpointLink, Sent) {
    let sent: Sent = Default::default();
    let link: CheckpointLink = {
        let sent = sent.clone();
        Arc::new(move |_packet, checkpoint| {
            sent.lock().unwrap().push((
                checkpoint.number,
                checkpoint.state.clone(),
                checkpoint.covered.clone(),
            ));
            true
        })
    };
    (link, sent)
}

/// The number of the last sent checkpoint that covers `push_id`.
fn covering(sent: &Sent, push_id: i64) -> Option<u64> {
    sent.lock()
        .unwrap()
        .iter()
        .rev()
        .find(|(_, _, covered)| covered.contains(&push_id))
        .map(|(number, _, _)| *number)
}

/// An injected event is kept until the server has stored a checkpoint that
/// covers it. A worker that ends before that is followed by one that gets
/// the event again.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_injected_event_is_kept_until_a_stored_checkpoint_covers_it() {
    let graph = "event_graph";
    let reactor = format!("__Reactor_{graph}");
    let crash_file =
        std::env::temp_dir().join(format!("reactor-event-crash-{}", std::process::id()));
    let _ = std::fs::remove_file(&crash_file);
    let mut settings = worker::tests::test_settings(
        "reactor-events",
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
    let (link, sent) = keeping_link();
    let (answers_tx, answers_rx) = mpsc::unbounded_channel::<CheckpointAnswer>();
    // The reactor as the agent knows it, so an event push finds it.
    runners().insert(
        runner_key(&packet),
        Running {
            epoch: packet.epoch,
            stop_id: packet.stop_id(),
            control: control_tx,
            answers: answers_tx.clone(),
            unacked: state.unacked.clone(),
        },
    );
    let runner = {
        let state = state.clone();
        let packet = packet.clone();
        tokio::spawn(async move {
            let source = PackageSource::Given(vec![given_package(graph)]);
            run_reactor(
                &packet,
                &source,
                Some((link, answers_rx)),
                &settings,
                &state,
                control_rx,
                stop_rx,
            )
            .await;
        })
    };
    wait_for("the worker to say it runs", || {
        state.starts.load(Ordering::SeqCst) == 1
    })
    .await;
    let unacked = |state: &RunnerState| -> Vec<i64> {
        state
            .unacked
            .lock()
            .unwrap()
            .iter()
            .map(|(id, _)| *id)
            .collect()
    };

    // An event: a checkpoint covers it, and the agent keeps it until the
    // server says that checkpoint is stored.
    let data = BASE64.encode(r#"{"v":1}"#);
    assert!(deliver_event(Some("public"), &reactor, "alpha", &data, 501));
    wait_for("a checkpoint that covers the event", || {
        covering(&sent, 501).is_some()
    })
    .await;
    assert_eq!(unacked(&state), vec![501], "not stored yet: still kept");
    answers_tx
        .send(CheckpointAnswer::Stored(covering(&sent, 501).unwrap()))
        .unwrap();
    wait_for("the event to be let go", || unacked(&state).is_empty()).await;

    // The worker ends in the middle of the firing of the next event. No
    // checkpoint covers it; the next worker gets it again and fires.
    std::fs::write(&crash_file, "crash").unwrap();
    let data = BASE64.encode(r#"{"v":2}"#);
    assert!(deliver_event(Some("public"), &reactor, "beta", &data, 502));
    wait_for("the second worker to say it runs", || {
        state.starts.load(Ordering::SeqCst) == 2
    })
    .await;
    assert_eq!(unacked(&state), vec![502]);
    wait_for(
        "a checkpoint of the second worker that covers the event",
        || covering(&sent, 502).is_some(),
    )
    .await;
    let number = covering(&sent, 502).unwrap();
    let text = sent
        .lock()
        .unwrap()
        .iter()
        .find(|(n, _, _)| *n == number)
        .unwrap()
        .1
        .clone();
    let snapshot = StateSnapshot::from_bytes(&BASE64.decode(text).unwrap()).unwrap();
    let cache = cached_sources(&snapshot, &reactor);
    assert!(cache.contains("alpha") && cache.contains("beta"), "{cache}");
    answers_tx.send(CheckpointAnswer::Stored(number)).unwrap();
    wait_for("the second event to be let go", || {
        unacked(&state).is_empty()
    })
    .await;

    stop_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(20), runner)
        .await
        .expect("the runner ends after a stop")
        .unwrap();
    runners().remove(&runner_key(&packet));
}

#[test]
fn covered_events_are_those_their_accumulator_has_taken() {
    let mut handed = Handed {
        waiting: vec![
            ("alpha".to_string(), 1, 11),
            ("alpha".to_string(), 2, 12),
            ("beta".to_string(), 1, 21),
        ],
        undeliverable: vec![99],
        ..Default::default()
    };
    assert!(handed.has_waiting());
    let consumed: HashMap<String, u64> = [("alpha".to_string(), 1)].into();
    assert_eq!(handed.take_covered(&consumed), vec![99, 11]);
    let consumed: HashMap<String, u64> = [("alpha".to_string(), 2), ("beta".to_string(), 1)].into();
    assert_eq!(handed.take_covered(&consumed), vec![12, 21]);
    assert!(!handed.has_waiting());
}

/// Counts what a stream source is told.
#[derive(Default)]
struct ToldSource(std::sync::Mutex<Vec<u64>>);

impl cloacina::computation_graph::accumulator::SourceAck for ToldSource {
    fn durable(&self, count: u64) {
        self.0.lock().unwrap().push(count);
    }
}

/// CLOACINA-T-1323: a stream source is told what a checkpoint covers when
/// the server has stored that checkpoint or a later one, and never for a
/// mark this worker did not write.
#[test]
fn a_stream_source_is_told_what_a_stored_checkpoint_covers() {
    let source = Arc::new(ToldSource::default());
    let taken = |taken: u64| {
        vec![SourceTaken {
            ack: source.clone(),
            taken,
        }]
    };
    let mut handed = Handed::default();
    handed.sources.push_back((11, taken(2)));
    handed.sources.push_back((12, taken(5)));
    handed.sources.push_back((13, taken(9)));

    // The answer to a checkpoint of another worker.
    handed.stored(99);
    assert!(source.0.lock().unwrap().is_empty());

    // The second is stored: it covers the first too.
    handed.stored(12);
    assert_eq!(*source.0.lock().unwrap(), vec![5]);
    assert_eq!(handed.sources.len(), 1);

    // An answer that comes twice tells nothing again.
    handed.stored(12);
    handed.stored(13);
    assert_eq!(*source.0.lock().unwrap(), vec![5, 9]);
    assert!(handed.sources.is_empty());
}

// ── CLOACINA-T-1324: the figures of the built graph runner ──────────────
//
// On the branch `measure-t-1324` only, which never merges (decision 10 of
// CLOACINA-T-1157: the measurement is not kept in the repository). It
// follows `firing_paths_cost` of CLOACINA-T-1160 (branch `measure-t-1160`),
// which measured a pipeline put together in the test before the runner was
// built. Here the reactor runs as an agent runs it: `run_reactor` starts a
// worker process, the worker loads the package's library and the bundled
// Kafka provider, checkpoints go out through a link that answers "stored",
// and events come in as control lines (an injected event) or from Kafka.

mod measure {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex as StdMutex;

    type Producer = rdkafka::producer::ThreadedProducer<rdkafka::producer::DefaultProducerContext>;

    fn producer(broker: &str) -> Producer {
        rdkafka::config::ClientConfig::new()
            .set("bootstrap.servers", broker)
            .set("linger.ms", "0")
            .set("queue.buffering.max.messages", "100000")
            .create()
            .expect("create the Kafka producer")
    }

    fn produce(producer: &Producer, topic: &str, payload: &[u8]) {
        use rdkafka::error::RDKafkaErrorCode;
        let mut record = rdkafka::producer::BaseRecord::<(), [u8]>::to(topic).payload(payload);
        loop {
            match producer.send(record) {
                Ok(()) => return,
                Err((e, back)) if e.rdkafka_error_code() == Some(RDKafkaErrorCode::QueueFull) => {
                    std::thread::sleep(Duration::from_millis(1));
                    record = back;
                }
                Err((e, _)) => panic!("produce to {topic}: {e}"),
            }
        }
    }

    fn now_us() -> i64 {
        chrono::Utc::now().timestamp_micros()
    }

    fn stats(label: &str, mut times: Vec<Duration>) {
        if times.is_empty() {
            println!("T1324 {label}: nothing measured");
            return;
        }
        times.sort();
        let n = times.len();
        let total: Duration = times.iter().sum();
        println!(
            "T1324 {label} (n={n}): min {:?}, p50 {:?}, p90 {:?}, p99 {:?}, max {:?}, mean {:?}",
            times[0],
            times[n / 2],
            times[n * 9 / 10],
            times[(n * 99 / 100).min(n - 1)],
            times[n - 1],
            total / n as u32
        );
    }

    /// The number an event of this measurement carries (`{"value":N.0}`),
    /// read from a firing's payload: the reactor's cache, with the event's
    /// bytes in it.
    fn number_in(payload: &[u8]) -> Option<u64> {
        let key = br#""value":"#;
        let at = payload.windows(key.len()).rposition(|w| w == key)? + key.len();
        let digits: Vec<u8> = payload[at..]
            .iter()
            .copied()
            .take_while(u8::is_ascii_digit)
            .collect();
        std::str::from_utf8(&digits).ok()?.parse().ok()
    }

    /// One reactor that runs in a worker of its own, as on an agent.
    struct Run {
        control: mpsc::UnboundedSender<String>,
        stop: tokio::sync::oneshot::Sender<()>,
        runner: tokio::task::JoinHandle<()>,
        state: Arc<RunnerState>,
        /// Each firing the worker sent with a checkpoint, by its time in
        /// microseconds: a checkpoint that is sent again has the same firings.
        firings: Arc<StdMutex<BTreeMap<(i64, Vec<u8>), ()>>>,
        /// The size of the last checkpoint, base64.
        checkpoint_bytes: Arc<std::sync::atomic::AtomicU64>,
    }

    impl Run {
        fn fired(&self) -> usize {
            self.firings.lock().unwrap().len()
        }

        /// The firings so far, in time order: the time and the event number.
        fn firings(&self) -> Vec<(i64, Option<u64>)> {
            self.firings
                .lock()
                .unwrap()
                .keys()
                .map(|(at, payload)| (*at, number_in(payload)))
                .collect()
        }

        fn clear(&self) {
            self.firings.lock().unwrap().clear();
            *self.state.metrics.lock().unwrap() = MetricsDelta::default();
        }

        /// Wait until no firing has come for `quiet`.
        async fn drain(&self, quiet: Duration) {
            let mut seen = self.fired();
            let mut since = Instant::now();
            loop {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let now = self.fired();
                if now != seen {
                    seen = now;
                    since = Instant::now();
                } else if since.elapsed() >= quiet {
                    return;
                }
            }
        }

        async fn wait_fired(&self, count: usize, within: Duration) -> bool {
            let at = Instant::now();
            while self.fired() < count {
                if at.elapsed() > within {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            true
        }

        /// What the worker recorded as the time of one graph run since the
        /// last `clear` (the metric `cloacina_reactor_fire_duration_seconds`).
        fn graph_times(&self) -> Vec<Duration> {
            self.state
                .metrics
                .lock()
                .unwrap()
                .histograms
                .iter()
                .filter(|(series, _)| series.name == "cloacina_reactor_fire_duration_seconds")
                .flat_map(|(_, values)| values.iter().map(|s| Duration::from_secs_f64(*s)))
                .collect()
        }

        async fn stop(self) {
            let _ = self.stop.send(());
            let _ = tokio::time::timeout(Duration::from_secs(30), self.runner).await;
        }
    }

    struct Fixture {
        library: PathBuf,
        providers: PathBuf,
        reactor: String,
        broker: String,
    }

    /// The start of the fixture's reactor. With `kafka` its accumulator is
    /// the stream source of the bundled Kafka provider on that topic; else
    /// it is a passthrough, fed by injected events.
    fn packet(fixture: &Fixture, strategy: &str, kafka: Option<&str>) -> ReactorStartPacket {
        use cloacina::cloacina_workflow_plugin::ReactorPackageMetadata;
        use cloacina::cloacina_workflow_plugin::types::AccumulatorConfig;
        let package = "demo-kafka-stream-rust";
        let accumulator = match kafka {
            Some(topic) => AccumulatorDeclarationEntry {
                name: "kafka_alpha".to_string(),
                accumulator_type: "stream".to_string(),
                config: [
                    ("provider", "cloacina-provider-kafka"),
                    ("constructor", "kafka_source"),
                    ("broker", fixture.broker.as_str()),
                    ("topic", topic),
                    ("group", &format!("{topic}-group")),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            },
            None => passthrough("kafka_alpha"),
        };
        let overrides = vec![AccumulatorConfig {
            name: accumulator.name.clone(),
            accumulator_type: accumulator.accumulator_type.clone(),
            config: accumulator.config.clone(),
        }];
        ReactorStartPacket {
            protocol_version: AGENT_PROTOCOL_VERSION,
            tenant_id: Some("public".to_string()),
            reactor_name: fixture.reactor.clone(),
            epoch: 1,
            packages: vec![ReactorPackagePart {
                package_name: package.to_string(),
                artifact: ArtifactRef {
                    digest: "measure-t1324".to_string(),
                    fetch_url: "/v1/agent/artifact/measure-t1324".to_string(),
                    build_target_triple: cloacina::fleet::protocol::host_target_triple(),
                },
                language: Some("rust".to_string()),
                reactor: Some(ReactorPackageMetadata {
                    name: fixture.reactor.clone(),
                    package_name: package.to_string(),
                    reaction_mode: "when_any".to_string(),
                    accumulators: vec![accumulator.clone()],
                    criteria_accumulators: Vec::new(),
                    member: None,
                }),
                graph: Some(GraphPackageMetadata {
                    graph_name: "demo_kafka_graph".to_string(),
                    package_name: package.to_string(),
                    reaction_mode: "when_any".to_string(),
                    input_strategy: strategy.to_string(),
                    accumulators: vec![accumulator],
                    trigger_reactor: Some(fixture.reactor.clone()),
                    graph_data_json: None,
                }),
                accumulator_overrides: overrides,
                entry_module: None,
            }],
            memory_bytes: None,
            checkpoint: None,
            limits: Default::default(),
        }
    }

    /// Start the reactor of `packet` in a worker and wait until it runs.
    async fn start(label: &str, fixture: &Fixture, packet: ReactorStartPacket) -> Run {
        let settings = worker::tests::test_settings(
            "measure-t1324",
            Watchdog::with_interval(AgentMemory::Unknown, Duration::from_millis(250)),
        );
        let state = Arc::new(RunnerState::default());
        let (control_tx, control_rx) = mpsc::unbounded_channel::<String>();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let (answers_tx, answers_rx) = mpsc::unbounded_channel::<CheckpointAnswer>();
        let firings: Arc<StdMutex<BTreeMap<(i64, Vec<u8>), ()>>> = Default::default();
        let checkpoint_bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
        // The server of this measurement: it keeps the firings and says
        // "stored" at once.
        let link: CheckpointLink = {
            let firings = firings.clone();
            let checkpoint_bytes = checkpoint_bytes.clone();
            Arc::new(move |_packet, checkpoint| {
                let mut all = firings.lock().unwrap();
                for firing in &checkpoint.firings {
                    all.insert(
                        (
                            firing.fired_at_unix_us,
                            firing.payload.clone().unwrap_or_default(),
                        ),
                        (),
                    );
                }
                checkpoint_bytes.store(checkpoint.state.len() as u64, Ordering::SeqCst);
                answers_tx
                    .send(CheckpointAnswer::Stored(checkpoint.number))
                    .is_ok()
            })
        };
        let package = PreparedPackage {
            digest: "measure-t1324".to_string(),
            library: Some(fixture.library.clone()),
            source_archive: None,
            vendored_set: None,
            providers: Providers::Staged(fixture.providers.clone()),
        };
        let at = Instant::now();
        let runner = {
            let state = state.clone();
            tokio::spawn(async move {
                let source = PackageSource::Real(vec![package]);
                run_reactor(
                    &packet,
                    &source,
                    Some((link, answers_rx)),
                    &settings,
                    &state,
                    control_rx,
                    stop_rx,
                )
                .await;
            })
        };
        wait_for("the worker to say it runs", || {
            state.starts.load(Ordering::SeqCst) >= 1
        })
        .await;
        println!(
            "T1324 {label}: the worker loaded the package and runs after {:?}",
            at.elapsed()
        );
        Run {
            control: control_tx,
            stop: stop_tx,
            runner,
            state,
            firings,
            checkpoint_bytes,
        }
    }

    /// A new topic with one event in it, and the reactor with the Kafka
    /// provider as its source on that topic. Returns once the first event
    /// fired and the firings stopped.
    async fn start_kafka(
        label: &str,
        fixture: &Fixture,
        strategy: &str,
        producer: &Producer,
    ) -> (Run, String) {
        use rdkafka::producer::Producer as _;
        let topic = format!(
            "measure-t1324-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        // The first event makes the topic.
        produce(producer, &topic, br#"{"value":0.0}"#);
        producer
            .flush(Duration::from_secs(30))
            .expect("flush the first event");
        let at = Instant::now();
        let run = start(label, fixture, packet(fixture, strategy, Some(&topic))).await;
        assert!(
            run.wait_fired(1, Duration::from_secs(120)).await,
            "{label}: the first Kafka event fired within 120 s"
        );
        println!(
            "T1324 {label}: first Kafka event in a checkpoint after {:?}",
            at.elapsed()
        );
        run.drain(Duration::from_secs(2)).await;
        (run, topic)
    }

    /// Events one at a time, `gap` apart: the time from the send of each to
    /// the start of its firing in the worker, and the time of the graph.
    async fn latency(label: &str, run: &Run, events: u64, mut send: impl FnMut(u64, &[u8])) {
        let gap = Duration::from_millis(3);
        run.clear();
        let mut sent: Vec<i64> = Vec::with_capacity(events as usize);
        for n in 1..=events {
            let event = format!(r#"{{"value":{n}.0}}"#);
            sent.push(now_us());
            send(n, event.as_bytes());
            tokio::time::sleep(gap).await;
        }
        run.drain(Duration::from_secs(3)).await;
        let firings = run.firings();
        let numbered = firings.iter().filter(|(_, n)| n.is_some()).count();
        let mut times = Vec::new();
        if numbered == firings.len() && numbered > 0 {
            // The first firing that has each event.
            let mut first: BTreeMap<u64, i64> = BTreeMap::new();
            for (at, n) in &firings {
                first.entry(n.unwrap()).or_insert(*at);
            }
            for (n, at) in first {
                if n >= 1 && n <= events {
                    let us = at - sent[(n - 1) as usize];
                    times.push(Duration::from_micros(us.max(0) as u64));
                }
            }
        } else if firings.len() == events as usize {
            // No number in the payloads: the firings are in the order of the
            // events, one each.
            for ((at, _), sent) in firings.iter().zip(&sent) {
                times.push(Duration::from_micros((at - sent).max(0) as u64));
            }
        }
        println!(
            "T1324 {label}: {events} events, {} firings, {} with the event's number",
            firings.len(),
            numbered
        );
        stats(&format!("{label}, send to firing start"), times);
        stats(&format!("{label}, one graph run"), run.graph_times());
    }

    /// `burst` events as fast as they go in: the firings a second from the
    /// first send to the last firing.
    async fn burst_of(
        label: &str,
        run: &Run,
        burst: u64,
        sequential: bool,
        quiet: Duration,
        mut send: impl FnMut(&[u8]),
        flush: impl FnOnce(),
    ) {
        run.clear();
        let written = run.state.written.load(Ordering::SeqCst);
        let began = now_us();
        let at = Instant::now();
        for n in 1..=burst {
            send(format!(r#"{{"value":{n}.0}}"#).as_bytes());
        }
        flush();
        let sent = at.elapsed();
        if sequential {
            // An injected event that finds its accumulator's channel full
            // is dropped by the worker, so this wait can end with fewer.
            let all = run
                .wait_fired(burst as usize, Duration::from_secs(60))
                .await;
            if !all {
                println!(
                    "T1324 {label}: only {} of {burst} firings after 60 s",
                    run.fired()
                );
            }
        }
        run.drain(quiet).await;
        let firings = run.firings();
        let fired = firings.len();
        let (first, last) = match (firings.first(), firings.last()) {
            (Some(first), Some(last)) => (first.0, last.0),
            _ => (began, began),
        };
        let busy = Duration::from_micros((last - began).max(1) as u64);
        let span = Duration::from_micros((last - first).max(1) as u64);
        println!(
            "T1324 {label}: {burst} events sent in {sent:?}, {fired} firings, the last {busy:?} \
             after the first send: {:.0} firings/s, {:.0} events/s; first to last firing \
             {span:?}: {:.0} firings/s; {} checkpoints, the last {} bytes of base64",
            fired as f64 / busy.as_secs_f64(),
            burst as f64 / busy.as_secs_f64(),
            fired.saturating_sub(1) as f64 / span.as_secs_f64(),
            run.state.written.load(Ordering::SeqCst) - written,
            run.checkpoint_bytes.load(Ordering::SeqCst),
        );
    }

    fn inject(run: &Run, bytes: &[u8]) {
        let line = serde_json::to_string(&ReactorControl::Event {
            accumulator: "kafka_alpha".to_string(),
            data: BASE64.encode(bytes),
            id: None,
        })
        .unwrap();
        run.control.send(line).unwrap();
    }

    pub(crate) async fn built_runner_cost(
        library: &Path,
        providers: &Path,
        rx: &str,
        broker: &str,
    ) {
        use rdkafka::producer::Producer as _;
        let events = 1000u64;
        let burst = 5000u64;
        let fixture = Fixture {
            library: library.to_path_buf(),
            providers: providers.to_path_buf(),
            reactor: rx.to_string(),
            broker: broker.to_string(),
        };

        // 1. What one read of a process's memory costs here (Linux: /proc).
        //    The watchdog reads a reactor's worker every 250 ms.
        let pid = std::process::id();
        let read = crate::memory::worker_memory(&[pid]);
        println!(
            "T1324 memory read of this process ({pid}): {}",
            read.get(&pid)
                .map_or("nothing".to_string(), |b| crate::memory::format_bytes(*b))
        );
        let mut times = Vec::new();
        for _ in 0..200 {
            let at = Instant::now();
            let _ = crate::memory::worker_memory(&[pid]);
            times.push(at.elapsed());
        }
        stats("one read of a worker's memory", times);

        // 2. An injected event to its firing, one at a time.
        let run = start(
            "injected events, Latest",
            &fixture,
            packet(&fixture, "latest", None),
        )
        .await;
        inject(&run, br#"{"value":0.0}"#);
        assert!(
            run.wait_fired(1, Duration::from_secs(60)).await,
            "the first injected event fired"
        );
        run.drain(Duration::from_secs(2)).await;
        latency("injected event, Latest", &run, events, |_, bytes| {
            inject(&run, bytes)
        })
        .await;
        // 3. A burst of injected events, Latest.
        burst_of(
            "burst, Latest, injected",
            &run,
            burst,
            false,
            Duration::from_secs(3),
            |bytes| inject(&run, bytes),
            || {},
        )
        .await;
        run.stop().await;

        // 4. The same with Sequential: one firing for each event.
        let run = start(
            "injected events, Sequential",
            &fixture,
            packet(&fixture, "sequential", None),
        )
        .await;
        inject(&run, br#"{"value":0.0}"#);
        assert!(
            run.wait_fired(1, Duration::from_secs(60)).await,
            "the first injected event fired"
        );
        run.drain(Duration::from_secs(2)).await;
        latency("injected event, Sequential", &run, events, |_, bytes| {
            inject(&run, bytes)
        })
        .await;
        burst_of(
            "burst, Sequential, injected",
            &run,
            burst,
            true,
            Duration::from_secs(3),
            |bytes| inject(&run, bytes),
            || {},
        )
        .await;
        run.stop().await;

        // 5. The bundled Kafka provider as the source, in the worker: an
        //    event produced to the broker to its firing, and bursts.
        if broker.is_empty() {
            println!("T1324 no broker: the Kafka part is not run");
            return;
        }
        let producer = producer(broker);
        for (strategy, sequential) in [("latest", false), ("sequential", true)] {
            let name = if sequential { "Sequential" } else { "Latest" };
            let (run, topic) = start_kafka(
                &format!("Kafka source, {name}"),
                &fixture,
                strategy,
                &producer,
            )
            .await;
            latency(&format!("kafka event, {name}"), &run, events, |_, bytes| {
                produce(&producer, &topic, bytes)
            })
            .await;
            burst_of(
                &format!("burst, {name}, kafka"),
                &run,
                burst,
                sequential,
                Duration::from_secs(4),
                |bytes| produce(&producer, &topic, bytes),
                || {
                    producer
                        .flush(Duration::from_secs(60))
                        .expect("flush the burst")
                },
            )
            .await;
            println!(
                "T1324 Kafka source, {name}: {} checkpoints written, {} stored",
                run.state.written.load(Ordering::SeqCst),
                run.state.stored.load(Ordering::SeqCst)
            );
            run.stop().await;
        }
    }
}

pub(crate) use measure::built_runner_cost;

/// What the worker's last report says of the reactor: whether it is paused,
/// and its fires.
fn reported_pause_and_fires(state: &RunnerState) -> Option<(bool, u64)> {
    let report = state.status.lock().unwrap().clone()?;
    let report = serde_json::from_str::<serde_json::Value>(&report).ok()?;
    let reactor = report["reactors"].get(0)?;
    Some((reactor["paused"].as_bool()?, reactor["fires"].as_u64()?))
}

/// CLOACINA-T-1321: a pause and a resume reach the reactor in its worker, as
/// the control lines the agent writes for a command of the server. A paused
/// reactor does not fire and its report says so; a resumed one fires again.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pause_and_a_resume_reach_the_reactor_in_its_worker() {
    use cloacina::computation_graph::reactor::ReactorCommand;
    let graph = "pause_graph";
    let settings = worker::tests::test_settings(
        "reactor-pause",
        Watchdog::with_interval(AgentMemory::Unknown, Duration::from_millis(50)),
    );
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
    control_tx.send(event("alpha", r#"{"v":1}"#)).unwrap();
    wait_for("the first firing in the report", || {
        reported_pause_and_fires(&state) == Some((false, 1))
    })
    .await;

    // A pause: the report says so, and an event does not fire the graph.
    control_tx
        .send(command_line(ReactorCommand::Pause).unwrap())
        .unwrap();
    wait_for("the report to say the reactor is paused", || {
        reported_pause_and_fires(&state) == Some((true, 1))
    })
    .await;
    control_tx.send(event("alpha", r#"{"v":2}"#)).unwrap();
    // Longer than the worker takes to look at its report again.
    tokio::time::sleep(STATUS_INTERVAL + Duration::from_secs(1)).await;
    assert_eq!(
        reported_pause_and_fires(&state),
        Some((true, 1)),
        "a paused reactor does not fire"
    );

    // A resume: the report says so, and the next event fires the graph.
    control_tx
        .send(command_line(ReactorCommand::Resume).unwrap())
        .unwrap();
    wait_for("the report to say the reactor runs again", || {
        reported_pause_and_fires(&state).is_some_and(|(paused, _)| !paused)
    })
    .await;
    control_tx.send(event("alpha", r#"{"v":3}"#)).unwrap();
    wait_for("a firing after the resume", || {
        reported_pause_and_fires(&state).is_some_and(|(paused, fires)| !paused && fires >= 2)
    })
    .await;

    stop_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(20), runner)
        .await
        .expect("the runner ends after a stop")
        .unwrap();
}

/// CLOACINA-T-1324: a burst of injected events is not cut to what the
/// accumulator's channel holds. The worker waits for room, so each event of
/// a `sequential` reactor fires.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_event_of_a_burst_reaches_its_accumulator() {
    let graph = "burst_graph";
    let burst = 5000u64;
    let settings = worker::tests::test_settings(
        "reactor-burst",
        Watchdog::with_interval(AgentMemory::Unknown, Duration::from_millis(50)),
    );
    let mut packet = start_packet(graph, 1);
    packet.packages[0].graph.as_mut().unwrap().input_strategy = "sequential".to_string();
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
    for n in 0..burst {
        control_tx
            .send(event("alpha", &format!(r#"{{"v":{n}}}"#)))
            .unwrap();
    }
    wait_for("a firing for each event of the burst", || {
        reported_pause_and_fires(&state).is_some_and(|(_, fires)| fires == burst)
    })
    .await;

    stop_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(20), runner)
        .await
        .expect("the runner ends after a stop")
        .unwrap();
}
