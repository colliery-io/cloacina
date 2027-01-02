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
//! ([`test_declaration`]): the tests need no package library.

use std::sync::Arc;
use std::time::Duration;

use cloacina::cloacina_workflow_plugin::GraphPackageMetadata;
use cloacina::cloacina_workflow_plugin::types::AccumulatorDeclarationEntry;
use cloacina::computation_graph::scheduler::ComputationGraphDeclaration;
use cloacina::fleet::ReactorPackagePart;
use cloacina_fleet_protocol::{AGENT_PROTOCOL_VERSION, ArtifactRef};

use super::*;
use crate::memory::{AgentMemory, Watchdog};

/// The test graph's worker exits when this file is there (and removes it).
const CRASH_FILE_ENV: &str = "CLOACINA_AGENT_TEST_REACTOR_CRASH";

/// The declaration of `graph` with a graph function of the test. The function
/// ends the worker when the crash file is there. Else its output is the name of
/// the graph. A graph with a name that starts with `slow` takes 0.5 seconds to
/// load.
pub(crate) fn test_declaration(
    graph: &GraphPackageMetadata,
) -> Result<ComputationGraphDeclaration, String> {
    let name = graph.graph_name.clone();
    if name.starts_with("slow") {
        std::thread::sleep(Duration::from_millis(500));
    }
    packaging_bridge::declaration_with_graph_fn(
        graph,
        Arc::new(move |_cache| {
            let name = name.clone();
            Box::pin(async move {
                if let Ok(file) = std::env::var(CRASH_FILE_ENV)
                    && std::fs::remove_file(&file).is_ok()
                {
                    std::process::exit(9);
                }
                cloacina::computation_graph::GraphResult::completed_with_json(
                    Vec::new(),
                    vec![serde_json::json!(name)],
                )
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
                build_target_triple: cloacina_fleet_protocol::host_target_triple(),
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

/// CLOACINA-T-1397: a reactor's worker does not load a polling accumulator
/// that has no poll function. The load fails with the package, the reactor
/// and the accumulator. Before, the worker ran and the accumulator gave no
/// value.
#[tokio::test]
async fn a_worker_does_not_load_a_polling_accumulator_with_no_poll_function() {
    let graph = "no_poll_graph";
    let mut packet = start_packet(graph, 1);
    packet.reactor_name = "no_poll_rx".to_string();
    let part = &mut packet.packages[0];
    part.graph = None;
    part.reactor = Some(cloacina::cloacina_workflow_plugin::ReactorPackageMetadata {
        name: "no_poll_rx".to_string(),
        package_name: "test-package".to_string(),
        reaction_mode: "when_any".to_string(),
        accumulators: vec![AccumulatorDeclarationEntry {
            name: "rates_without_a_function".to_string(),
            accumulator_type: "polling".to_string(),
            config: Default::default(),
        }],
        criteria_accumulators: Vec::new(),
        member: None,
    });
    let job = ReactorJob {
        packet,
        packages: vec![given_package(graph)],
        work_dir: PathBuf::new(),
        log_format: "text".to_string(),
        max_unpacked_bytes: 0,
        checkpoint: None,
        test_graph: true,
    };
    let scheduler = ComputationGraphScheduler::new(EndpointRegistry::new());

    let error = load_part(&job, &job.packet.packages[0], &job.packages[0], &scheduler)
        .await
        .expect_err("the accumulator has no poll function");

    for part in [
        "'test-package'",
        "'no_poll_rx'",
        "'rates_without_a_function'",
        "has no poll function",
    ] {
        assert!(error.contains(part), "{part} is not in: {error}");
    }
    assert!(
        scheduler.list_reactors().await.is_empty(),
        "the reactor is not loaded"
    );
}

/// CLOACINA-T-1796: a reactor that starts from a checkpoint fires after the
/// bind of the graph of each package. Here the package of the graph loads after
/// the package of the reactor, and takes longer than the start of the reactor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restored_reactor_fires_with_the_graph_of_a_later_package() {
    use cloacina::reactor::endpoints::EndpointScope;
    use cloacina::reactor::state_store::StateStore as _;
    let graph = "slow_graph";
    let reactor = "shared_rx";
    let store = MemoryStateStore::new();
    store
        .save_reactor_state(
            reactor,
            bincode::serialize(&HashMap::from([("alpha".to_string(), vec![49u8])])).unwrap(),
            b"{}".to_vec(),
            None,
        )
        .await
        .unwrap();
    let store = MemoryStateStore::restored(store.snapshot().1);

    let mut packet = start_packet(graph, 1);
    packet.reactor_name = reactor.to_string();
    let mut publisher = packet.packages[0].clone();
    publisher.graph = None;
    publisher.reactor = Some(cloacina::cloacina_workflow_plugin::ReactorPackageMetadata {
        name: reactor.to_string(),
        package_name: "publisher".to_string(),
        reaction_mode: "when_any".to_string(),
        accumulators: vec![passthrough("alpha"), passthrough("beta")],
        criteria_accumulators: Vec::new(),
        member: None,
    });
    packet.packages[0].graph.as_mut().unwrap().trigger_reactor = Some(reactor.to_string());
    packet.packages.insert(0, publisher);
    let job = ReactorJob {
        packet,
        packages: vec![given_package(graph), given_package(graph)],
        work_dir: PathBuf::new(),
        log_format: "text".to_string(),
        max_unpacked_bytes: 0,
        checkpoint: None,
        test_graph: true,
    };
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone())
        .with_state_store(store.into(), Some("public"));

    load_parts(&job, &scheduler).await.expect("the job loads");

    let handle = registry
        .get_reactor_handle(reactor, EndpointScope::tenant("public"))
        .await
        .expect("the reactor runs");
    wait_for("the restored fire", || handle.stats().0 > 0).await;
    let fires = handle.stats.recent_fires(10);
    assert_eq!(fires.len(), 1);
    assert_eq!(fires[0].outputs, [serde_json::json!(graph)]);
    scheduler.shutdown_all().await;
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

/// CLOACINA-T-1327: the worker applies the limits of its start. The worker
/// does not write a checkpoint over the maximum. The reactor shows as
/// degraded, with the size and the largest accumulator. The reactor
/// continues, and the worker writes a smaller checkpoint again. The
/// accumulator drops an event over the value limit.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_applies_the_limits_of_its_start() {
    use cloacina::reactor::limits::ReactorLimits;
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

/// CLOACINA-T-1367: the agent sends each increase one time. The agent does
/// not keep what it hands to the socket. It sends the rest with the next
/// frame.
#[test]
fn metrics_are_sent_one_time_and_kept_while_there_is_no_socket() {
    use cloacina::reactor::metrics_relay::Series;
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
            ApiKey::new("key"),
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

/// A link that keeps what the sender gives it.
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
        use cloacina::reactor::state_store::StateStore as _;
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
            })
            .collect(),
        covered: Vec::new(),
    }
}

/// The sender holds the newest state and each firing until the server says
/// "stored". The sender does not send again a firing that the server stored
/// with an earlier checkpoint.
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

/// A link that keeps each checkpoint that the sender gives it, whole.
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

/// The agent keeps an injected event until the server stores a checkpoint
/// that covers it. When a worker ends before that, the next worker gets the
/// event again.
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

/// Counts what the worker tells a stream source.
#[derive(Default)]
struct ToldSource(std::sync::Mutex<Vec<u64>>);

impl cloacina::accumulator::SourceAck for ToldSource {
    fn durable(&self, count: u64) {
        self.0.lock().unwrap().push(count);
    }
}

/// CLOACINA-T-1323: the worker tells a stream source what a checkpoint
/// covers when the server stores that checkpoint or a later one. It never
/// does this for a mark that this worker did not write.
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

/// What the worker's last report says of the reactor: whether it is in
/// pause, and its fires.
fn reported_pause_and_fires(state: &RunnerState) -> Option<(bool, u64)> {
    let report = state.status.lock().unwrap().clone()?;
    let report = serde_json::from_str::<serde_json::Value>(&report).ok()?;
    let reactor = report["reactors"].get(0)?;
    Some((reactor["paused"].as_bool()?, reactor["fires"].as_u64()?))
}

/// CLOACINA-T-1321: a pause and a resume reach the reactor in its worker, as
/// the control lines the agent writes for a command of the server. A paused
/// reactor does not fire, and its report says so. A reactor that resumes
/// fires again.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pause_and_a_resume_reach_the_reactor_in_its_worker() {
    use cloacina::reactor::runtime::ReactorCommand;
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

/// CLOACINA-T-1324: the worker does not cut a burst of injected events to
/// what the accumulator's channel holds. It waits for room, so each event of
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

// ── CLOACINA-T-1736: a Python package with a reactor and no graph ─────

/// A Python package whose module is `code`, as the agent fetched it. Its
/// manifest names no graph.
#[cfg(unix)]
fn python_reactor_package(dir: &std::path::Path, code: &str) -> PreparedPackage {
    let source = dir.join("t1736-py");
    std::fs::create_dir_all(source.join("workflow/t1736_py")).unwrap();
    std::fs::write(
        source.join("package.toml"),
        "[package]\nname = \"t1736-py\"\nversion = \"0.1.0\"\n\
         interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
         extension = \"cloacina\"\n\n[metadata]\nworkflow_name = \"t1736_py\"\n\
         language = \"python\"\ndescription = \"reactor test\"\n\
         entry_module = \"t1736_py.reactors\"\n",
    )
    .unwrap();
    std::fs::write(source.join("workflow/t1736_py/__init__.py"), "").unwrap();
    std::fs::write(source.join("workflow/t1736_py/reactors.py"), code).unwrap();
    let archive = dir.join("t1736-py.cloacina");
    fidius_core::package::pack_package(&source, Some(&archive)).unwrap();
    PreparedPackage {
        digest: format!("t1736-py-{}", std::process::id()),
        library: None,
        source_archive: Some(archive),
        vendored_set: None,
        providers: Providers::None,
    }
}

/// Runs the reactor `t1736_rx` of [`python_reactor_package`]. Its
/// accumulators are `t1736_in` (passthrough) and `t1736_poll` (polling).
#[cfg(unix)]
fn run_python_reactor(
    label: &str,
    code: &str,
) -> (
    Arc<RunnerState>,
    mpsc::UnboundedSender<String>,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let mut settings = worker::tests::test_settings(
        label,
        Watchdog::with_interval(AgentMemory::Unknown, Duration::from_millis(50)),
    );
    settings.max_unpacked_bytes =
        cloacina::cloacina_workflow_plugin::unpack_limit::DEFAULT_MAX_UNPACKED_BYTES;
    std::fs::create_dir_all(&settings.work_root).unwrap();
    let package = python_reactor_package(&settings.work_root, code);
    let mut packet = start_packet("t1736", 1);
    packet.reactor_name = "t1736_rx".to_string();
    let part = &mut packet.packages[0];
    part.package_name = "t1736-py".to_string();
    part.language = Some("python".to_string());
    part.entry_module = Some("t1736_py.reactors".to_string());
    part.graph = None;
    part.reactor = Some(cloacina::cloacina_workflow_plugin::ReactorPackageMetadata {
        name: "t1736_rx".to_string(),
        package_name: "t1736-py".to_string(),
        reaction_mode: "when_any".to_string(),
        accumulators: vec![
            passthrough("t1736_in"),
            AccumulatorDeclarationEntry {
                name: "t1736_poll".to_string(),
                accumulator_type: "polling".to_string(),
                config: [("interval".to_string(), "1s".to_string())].into(),
            },
        ],
        criteria_accumulators: Vec::new(),
        member: None,
    });
    let state = Arc::new(RunnerState::default());
    let (control_tx, control_rx) = mpsc::unbounded_channel::<String>();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let runner = {
        let state = state.clone();
        tokio::spawn(async move {
            let source = PackageSource::Given(vec![package]);
            run_reactor(
                &packet, &source, None, &settings, &state, control_rx, stop_rx,
            )
            .await;
        })
    };
    (state, control_tx, stop_tx, runner)
}

/// The last report of the reactor, from a worker or from the agent.
fn last_report(state: &RunnerState) -> RunnerReport {
    let text = state.status.lock().unwrap().clone().unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

/// A reactor with no graph fires on an injected event and on the value of its
/// polling accumulator, whose function comes from the import.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_python_reactor_with_no_graph_runs_in_a_worker() {
    let (state, control, stop, runner) = run_python_reactor(
        "python-reactor-alone",
        r#"import cloaca

@cloaca.passthrough_accumulator
def t1736_in(event):
    return event

@cloaca.polling_accumulator(interval="1s")
def t1736_poll():
    return {"polled": True}

@cloaca.reactor(name="t1736_rx", accumulators=["t1736_in", "t1736_poll"], mode="when_any")
class Rx:
    pass
"#,
    );
    wait_for("the worker to run the reactor", || {
        let failure = last_report(&state).failure;
        assert_eq!(failure, None, "the worker runs the reactor");
        state.starts.load(Ordering::SeqCst) == 1
    })
    .await;
    control.send(event("t1736_in", r#"{"v":1}"#)).unwrap();
    wait_for("both values in the cache", || {
        checkpoint_of(&state)
            .is_some_and(|s| cached_sources(&s, "t1736_rx") == "t1736_in,t1736_poll")
    })
    .await;
    wait_for("a firing in the report", || {
        last_report(&state)
            .reactors
            .first()
            .is_some_and(|r| r.fires >= 1)
    })
    .await;
    assert_eq!(state.starts.load(Ordering::SeqCst), 1);
    stop.send(()).unwrap();
    runner.await.unwrap();
}

/// The agent reports a reactor that cannot load as failed, with the reason and
/// the time of the next try. Before, only the log of the agent had the reason.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reactor_that_cannot_load_is_reported_with_the_reason() {
    let (state, _control, stop, runner) = run_python_reactor(
        "python-reactor-fails",
        "raise RuntimeError('no rates today')\n",
    );
    wait_for("the second failure", || {
        last_report(&state).failure.is_some_and(|f| f.failures == 2)
    })
    .await;
    let failure = last_report(&state).failure.unwrap();
    for part in ["'t1736_rx'", "'t1736-py'", "no rates today"] {
        assert!(failure.error.contains(part), "{part} is not in {failure:?}");
    }
    assert!(chrono::DateTime::parse_from_rfc3339(&failure.next_try_at).is_ok());
    assert_eq!(state.starts.load(Ordering::SeqCst), 0);
    // A stop ends the wait.
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(20), runner)
        .await
        .expect("the runner ends after a stop")
        .unwrap();
}

// ── CLOACINA-T-1752: the exit of a worker and its last message ────────

/// Runs a reactor whose worker is the shell script `script`. The script finds
/// the result pipe in `$out`. The agent reads nothing for 200 ms after each
/// event, so what the worker does next is there when the agent looks again.
#[cfg(unix)]
async fn run_scripted_worker(label: &str, script: &str) -> (Vec<RunnerEvent>, RunnerEnd) {
    let mut settings = worker::tests::test_settings(
        label,
        Watchdog::with_interval(AgentMemory::Unknown, Duration::from_millis(50)),
    );
    settings.program = "/bin/sh".into();
    settings.args = vec![
        "-c".to_string(),
        format!(
            "read -r job; out=/dev/fd/${}\n{script}",
            worker::RESULT_FD_ENV
        ),
    ];
    let job = ReactorJob {
        packet: start_packet(label, 1),
        packages: vec![given_package(label)],
        work_dir: PathBuf::new(),
        log_format: "text".to_string(),
        max_unpacked_bytes: 0,
        checkpoint: None,
        test_graph: true,
    };
    let (_stop, mut cancel) = tokio::sync::oneshot::channel::<()>();
    let (_control, mut lines) = mpsc::unbounded_channel::<String>();
    let mut events = Vec::new();
    let mut on_event = |event| {
        events.push(event);
        std::thread::sleep(Duration::from_millis(200));
    };
    let end = worker::run_reactor_worker(
        job,
        &settings,
        &mut cancel,
        &mut lines,
        Vec::new(),
        &mut on_event,
    )
    .await;
    (events, end)
}

/// The agent finds the exit and the last messages of the worker at the same
/// time. The choice between the two is random, so the test does it 10 times.
#[cfg(unix)]
#[tokio::test]
async fn the_reason_of_a_worker_counts_before_its_exit() {
    let done = serde_json::to_string(&worker::WorkerEvent::Done {
        outcome: cloacina_fleet_protocol::AgentOutcome::Failure {
            message: "no rates today".to_string(),
            classification: cloacina_fleet_protocol::FailureClassification::TaskError,
            retry_hint: None,
        },
        reusable: false,
    })
    .unwrap();
    let script = format!(
        r#"{{
echo '{{"event":"started"}}'
echo '{{"event":"status","report":"last"}}'
echo '{done}'
}} > "$out"
exit 1"#
    );
    for _ in 0..10 {
        let (events, end) = run_scripted_worker("reason-and-exit", &script).await;
        assert_eq!(end, RunnerEnd::Exited("no rates today".to_string()));
        assert_eq!(
            events,
            [
                RunnerEvent::Started,
                RunnerEvent::Status("last".to_string())
            ]
        );
    }
}

/// A process that the worker left holds the result pipe open. The agent does
/// not wait for it.
#[cfg(unix)]
#[tokio::test]
async fn a_worker_that_exits_with_no_reason_gives_its_exit_status() {
    let begin = std::time::Instant::now();
    let (events, end) = run_scripted_worker("exit-alone", "sleep 60 &\nexit 3").await;
    assert_eq!(
        end,
        RunnerEnd::Exited("the worker exited with exit status: 3".to_string())
    );
    assert_eq!(events, []);
    assert!(begin.elapsed() < Duration::from_secs(20));
}

#[test]
fn the_wait_after_a_failed_load_grows_to_five_minutes() {
    let seconds = |wait: &mut RestartWait, ran: Option<u64>, had_packages, times| {
        (0..times)
            .map(|_| {
                wait.after(ran.map(Duration::from_secs), had_packages)
                    .as_secs()
            })
            .collect::<Vec<_>>()
    };
    let mut wait = RestartWait::new();
    assert_eq!(
        seconds(&mut wait, None, true, 11),
        [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300],
        "a worker that did not load the reactor"
    );
    assert_eq!(wait.failures, 11);
    assert_eq!(
        seconds(&mut RestartWait::new(), None, false, 7),
        [1, 2, 4, 8, 16, 30, 30],
        "the agent could not fetch the packages"
    );
    let mut ran = RestartWait::new();
    assert_eq!(
        seconds(&mut ran, Some(59), true, 7),
        [1, 2, 4, 8, 16, 30, 30],
        "a worker that ran for a short time"
    );
    assert_eq!(seconds(&mut ran, Some(60), true, 1), [1], "a stable run");
    assert_eq!(ran.failures, 1);
}
