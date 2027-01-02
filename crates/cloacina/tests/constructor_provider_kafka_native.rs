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

//! COLLIERY-I-0138 / CLOACINA-T-0906 — the flagship proof: `cloacina-provider-kafka`
//! packaged as a SIGNED native provider streams REAL Kafka messages into the
//! computation-graph boundary channel.
//!
//! Full path under test (every layer of the initiative in one flow):
//!   1. `package_constructor_provider(new_native)` + Ed25519 sign — the exact
//!      code path `cloacinactl constructor package --native --sign-key ..`
//!      drives (builds the provider cdylib with rdkafka INSIDE it);
//!   2. `unpack_provider_archive` with the verifying key (fail-closed
//!      signature check) → an unpacked native provider dir;
//!   3. `load_stream_accumulator_source` → `call_streaming` on the
//!      `kafka_source` member (config-bound broker/topic/group);
//!   4. produce JSON messages to a fresh topic → each payload arrives as one
//!      boundary on the accumulator channel via
//!      `accumulator_runtime_with_source` (fidius pump thread owns the
//!      blocking `BaseConsumer::poll` loop);
//!   5. shutdown joins within the keepalive-bounded window (idle teardown).
//!
//! GATED on a reachable broker: self-skips (pass, with a note) when
//! `$CLOACINA_KAFKA_BROKER` (default `localhost:9092` — the dev stack's
//! `cloacina-kafka` container) is not accepting TCP. Core has NO rdkafka
//! (CLOACINA-T-0898 — it ships only in the provider), so the test PRODUCES via
//! the dev-stack container's own console producer (`docker exec`), like the
//! demo lane does.
#![cfg(feature = "constructors-wasm")]

use std::path::PathBuf;
use std::time::Duration;

use ed25519_dalek::SigningKey;
use serde::Serialize;
use tokio::sync::mpsc;

use cloacina::accumulator::{
    Accumulator, AccumulatorContext, AccumulatorError, AccumulatorRuntimeConfig, BoundarySender,
    accumulator_runtime_with_source, shutdown_signal,
};
use cloacina::computation_graph::types::{SourceName, deserialize};
use cloacina::packaging::build_child::ChildPolicy;
use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, package_constructor_provider_with,
};

/// The provider has crates.io version deps: the test builds it against the
/// crates of this checkout, as a compiler with `--dev-workspace` does.
fn this_checkout() -> ChildPolicy {
    ChildPolicy::inherit().dev_workspace(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
}
use cloacina::registry::loader::constructor_loader::{
    load_stream_accumulator_source, unpack_provider_archive,
};

const PROVIDER: &str = "cloacina-provider-kafka";

/// The `kafka_source` member's `#[config]`, bound once at load.
#[derive(Serialize)]
struct KafkaSourceConfig {
    broker: String,
    topic: String,
    group: String,
    /// CLOACINA-T-1381: `after_stored` (the member's default) or `auto`.
    commit: String,
}

/// Passthrough accumulator: each streamed payload IS the boundary.
struct Passthrough;

#[async_trait::async_trait]
impl Accumulator for Passthrough {
    type Output = Vec<u8>;
    fn process(&mut self, event: Vec<u8>) -> Option<Vec<u8>> {
        Some(event)
    }
    async fn init(&mut self, _ctx: &AccumulatorContext) -> Result<(), AccumulatorError> {
        Ok(())
    }
}

fn provider_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../providers/cloacina-provider-kafka")
}

fn broker() -> String {
    std::env::var("CLOACINA_KAFKA_BROKER").unwrap_or_else(|_| "localhost:9092".to_string())
}

/// TCP-probe the broker; `false` → the test self-skips (dev stack not up).
fn broker_reachable(broker: &str) -> bool {
    broker
        .to_socket_addrs_first()
        .map(|addr| std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok())
        .unwrap_or(false)
}

/// Tiny helper: first resolved SocketAddr of a `host:port` string.
trait ToFirstAddr {
    fn to_socket_addrs_first(&self) -> Option<std::net::SocketAddr>;
}
impl ToFirstAddr for str {
    fn to_socket_addrs_first(&self) -> Option<std::net::SocketAddr> {
        use std::net::ToSocketAddrs;
        self.to_socket_addrs().ok()?.next()
    }
}

/// Produce newline-delimited payloads onto `topic` via the dev-stack kafka
/// container's console producer — core carries no kafka client (CLOACINA-T-0898).
fn produce(topic: &str, payloads: &[String]) {
    produce_lines(topic, &[], payloads);
}

/// Produces one message for each line. `properties` are the properties of the
/// console producer.
fn produce_lines(topic: &str, properties: &[&str], lines: &[String]) {
    let mut child = std::process::Command::new("docker")
        .args([
            "exec",
            "-i",
            "cloacina-kafka",
            "/opt/kafka/bin/kafka-console-producer.sh",
            "--bootstrap-server",
            "localhost:9092",
            "--topic",
            topic,
        ])
        .args(properties.iter().flat_map(|p| ["--property", *p]))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn kafka-console-producer via docker exec");
    {
        use std::io::Write as _;
        let stdin = child.stdin.as_mut().expect("producer stdin");
        for line in lines {
            writeln!(stdin, "{line}").expect("write line");
        }
    }
    let out = child.wait_with_output().expect("producer exit");
    assert!(
        out.status.success(),
        "kafka-console-producer failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn kafka_provider_streams_real_messages_from_signed_native_package() {
    let broker = broker();
    if !broker_reachable(&broker) {
        eprintln!(
            "SKIP kafka_provider_streams_real_messages_from_signed_native_package: \
             no Kafka broker at {broker} (bring up the dev stack), test passes vacuously"
        );
        return;
    }

    let work = tempfile::TempDir::new().unwrap();

    // (1) Package SIGNED native — the exact `cloacinactl constructor package
    // --native --sign-key` path. Debug profile keeps the rdkafka build cached.
    let signing = SigningKey::from_bytes(&[9u8; 32]);
    let verifying = signing.verifying_key();
    let key_path = work.path().join("key.secret");
    std::fs::write(&key_path, signing.to_bytes()).unwrap();

    let archive_path = work.path().join("kafka-provider.cloacina");
    let opts = ProviderPackageOptions {
        output: Some(archive_path.clone()),
        sign_key: Some(key_path),
        release: false,
        ..ProviderPackageOptions::new_native(provider_dir())
    };
    let result = package_constructor_provider_with(&opts, &this_checkout())
        .expect("package kafka provider (native)");
    assert!(result.signed, "archive should be signed");
    assert_eq!(result.provider_name, PROVIDER);
    assert_eq!(result.constructors, vec!["kafka_source".to_string()]);

    // (2) Unpack with signature verification (fail-closed seam).
    let dest = tempfile::TempDir::new().unwrap();
    unpack_provider_archive(&result.archive, dest.path(), &[verifying])
        .expect("unpack + verify signed provider archive");

    // (3) Load the stream member natively; fresh topic + group per run so
    // `auto.offset.reset=earliest` reads exactly this run's messages.
    let run_id = uuid::Uuid::new_v4().simple().to_string();
    let topic = format!("t0906-{run_id}");
    let source = load_stream_accumulator_source(
        dest.path(),
        PROVIDER,
        "kafka_source",
        &KafkaSourceConfig {
            broker: broker.clone(),
            topic: topic.clone(),
            group: format!("t0906-group-{run_id}"),
            commit: "after_stored".to_string(),
        },
    )
    .await
    .expect("load kafka stream accumulator source");

    // (4) Drive it through the runtime and produce real messages.
    let (boundary_tx, mut boundary_rx) = mpsc::channel::<(SourceName, Vec<u8>)>(16);
    let (_socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(16);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();
    let ctx = AccumulatorContext {
        output: BoundarySender::new(boundary_tx, SourceName::new("kafka_source")),
        name: "kafka_source".to_string(),
        shutdown: shutdown_rx,
        checkpoint: None,
        health: None,
    };
    let handle = tokio::spawn(accumulator_runtime_with_source(
        Passthrough,
        ctx,
        socket_rx,
        AccumulatorRuntimeConfig::default(),
        source,
    ));

    let payloads: Vec<String> = (1..=3)
        .map(|n| serde_json::json!({ "n": n }).to_string())
        .collect();
    produce(&topic, &payloads);

    // Collect the three boundaries (keepalive ticks are filtered by the shim).
    let mut ns = Vec::new();
    for _ in 0..3 {
        let (name, bytes) = tokio::time::timeout(Duration::from_secs(30), boundary_rx.recv())
            .await
            .expect("boundary within 30s (broker reachable, topic auto-created)")
            .expect("boundary channel open");
        assert_eq!(name, SourceName::new("kafka_source"));
        let json_bytes: Vec<u8> = deserialize(&bytes).expect("decode boundary frame");
        let b: serde_json::Value = serde_json::from_slice(&json_bytes).expect("boundary json");
        ns.push(b.get("n").and_then(|v| v.as_u64()).expect("n field"));
    }
    ns.sort();
    assert_eq!(
        ns,
        vec![1, 2, 3],
        "all three real Kafka payloads crossed the native provider stream into the boundary channel"
    );

    // (5) Idle teardown: the topic has no more messages, so the pump thread is
    // parked in the poll loop — the keepalive tick must let shutdown resolve
    // within a couple of poll windows (no leaked runtime task).
    let _ = shutdown_tx.send(true);
    tokio::time::timeout(Duration::from_secs(15), handle)
        .await
        .expect("runtime task joins after shutdown (keepalive-bounded idle teardown)")
        .expect("runtime task did not panic");
}

/// CLOACINA-T-0907 slice 1 — the PACKAGED-WORKFLOW declaration path: a `stream`
/// accumulator whose config map carries `provider`/`constructor` keys (the
/// `[[metadata.accumulators]]` surface) spawns through
/// `ProviderStreamAccumulatorFactory`, which resolves the provider from the
/// process-wide provider search path (the bundled-providers tree), binds the
/// string-map config BY NAME against the member's declared `#[config]` schema,
/// resolves `{{ VAR }}` templates, and streams real Kafka messages into the
/// boundary channel. This is exactly what a packaged CG's reconciled reactor
/// drives — minus the demo stack (CLOACINA-T-0907 slice 2).
#[tokio::test]
async fn provider_stream_factory_drives_kafka_from_declaration_config() {
    use cloacina::accumulator::FreshnessHandle;
    use cloacina::computation_graph::packaging_bridge::ProviderStreamAccumulatorFactory;
    use cloacina::computation_graph::scheduler::{AccumulatorFactory, AccumulatorSpawnConfig};
    use cloacina::registry::loader::set_provider_search_path;

    let broker = broker();
    if !broker_reachable(&broker) {
        eprintln!(
            "SKIP provider_stream_factory_drives_kafka_from_declaration_config: \
             no Kafka broker at {broker} (bring up the dev stack), test passes vacuously"
        );
        return;
    }

    // Package (unsigned) + unpack into the process-wide provider search path —
    // standing in for the reconciler's bundled-providers unpack step.
    let work = tempfile::TempDir::new().unwrap();
    let archive_path = work.path().join("kafka-provider.cloacina");
    let opts = ProviderPackageOptions {
        output: Some(archive_path.clone()),
        release: false,
        ..ProviderPackageOptions::new_native(provider_dir())
    };
    let result = package_constructor_provider_with(&opts, &this_checkout())
        .expect("package kafka provider (native)");
    let providers_root = tempfile::TempDir::new().unwrap();
    unpack_provider_archive(&result.archive, providers_root.path(), &[])
        .expect("unpack provider archive");
    set_provider_search_path(providers_root.path());

    // The declaration config exactly as `[[metadata.accumulators]]` carries it:
    // routing keys + member #[config], broker via a `{{ VAR }}` template.
    // SAFETY: a name no other test reads or writes.
    unsafe { std::env::set_var("CLOACINA_VAR_T0907_BROKER", &broker) };
    let run_id = uuid::Uuid::new_v4().simple().to_string();
    let topic = format!("t0907-{run_id}");
    let group = format!("t0907-group-{run_id}");
    let decl_config: std::collections::HashMap<String, String> = [
        ("provider", "cloacina-provider-kafka"),
        ("constructor", "kafka_source"),
        ("broker", "{{ T0907_BROKER }}"),
        ("topic", topic.as_str()),
        ("group", group.as_str()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();

    let (boundary_tx, mut boundary_rx) = mpsc::channel::<(SourceName, Vec<u8>)>(16);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();
    let factory = ProviderStreamAccumulatorFactory::new(decl_config);
    let (_socket_tx, handle) = factory.spawn(
        "ticks".to_string(),
        boundary_tx,
        shutdown_rx,
        AccumulatorSpawnConfig {
            dal: None,
            health_tx: None,
            graph_name: "t0907-graph".to_string(),
            freshness: FreshnessHandle::default(),
            value_max_bytes: 0,
        },
    );

    // Real messages through the declared provider.
    let payloads: Vec<String> = (1..=2)
        .map(|n| serde_json::json!({ "tick": n }).to_string())
        .collect();
    produce(&topic, &payloads);

    let mut ticks = Vec::new();
    for _ in 0..2 {
        let (name, bytes) = tokio::time::timeout(Duration::from_secs(30), boundary_rx.recv())
            .await
            .expect("boundary within 30s")
            .expect("boundary channel open");
        assert_eq!(name, SourceName::new("ticks"));
        let json_bytes: Vec<u8> = deserialize(&bytes).expect("decode boundary frame");
        let b: serde_json::Value = serde_json::from_slice(&json_bytes).expect("boundary json");
        ticks.push(b.get("tick").and_then(|v| v.as_u64()).expect("tick field"));
    }
    ticks.sort();
    assert_eq!(
        ticks,
        vec![1, 2],
        "the [[metadata.accumulators]] declaration path streamed real Kafka into the boundary channel"
    );

    let _ = shutdown_tx.send(true);
    tokio::time::timeout(Duration::from_secs(15), handle)
        .await
        .expect("factory-spawned task joins after shutdown")
        .expect("factory-spawned task did not panic");
}

/// The committed offset of `group` on partition 0 of `topic`, from the
/// broker's own tool. `None`: the group has committed nothing.
fn committed(group: &str, topic: &str) -> Option<i64> {
    let out = std::process::Command::new("docker")
        .args([
            "exec",
            "cloacina-kafka",
            "/opt/kafka/bin/kafka-consumer-groups.sh",
            "--bootstrap-server",
            "localhost:9092",
            "--describe",
            "--group",
            group,
            "--offsets",
        ])
        .output()
        .expect("run kafka-consumer-groups via docker exec");
    // GROUP TOPIC PARTITION CURRENT-OFFSET LOG-END-OFFSET LAG ...
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            (cols.len() >= 4 && cols[0] == group && cols[1] == topic)
                .then(|| cols[3].parse::<i64>().ok())
                .flatten()
        })
}

async fn committed_within(group: &str, topic: &str, offset: i64, wait: Duration) -> Option<i64> {
    let until = std::time::Instant::now() + wait;
    loop {
        let now = committed(group, topic);
        if now == Some(offset) || std::time::Instant::now() >= until {
            return now;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// CLOACINA-T-1381: the two commit modes of `kafka_source`, with a broker.
///
/// - `auto`: the host tells the source nothing, and the group's offset still
///   moves to the end of what the source gave (the auto-commit of
///   librdkafka).
/// - `after_stored`, the member's default (the config names no mode): the
///   group commits nothing while the host tells nothing, also after the
///   auto-commit interval; it commits when the host tells the count.
///
/// With `CLOACINA_KAFKA_REQUIRED` set, no broker is a failure, not a skip:
/// the Kafka lane sets it.
#[tokio::test]
async fn each_commit_mode_commits_as_it_says() {
    use cloacina::accumulator::EventSource;
    use cloacina::registry::loader::constructor_loader::load_stream_accumulator_source_from_config_in;

    let broker = broker();
    if !broker_reachable(&broker) {
        assert!(
            std::env::var_os("CLOACINA_KAFKA_REQUIRED").is_none(),
            "no Kafka broker at {broker}, and CLOACINA_KAFKA_REQUIRED is set"
        );
        eprintln!(
            "SKIP each_commit_mode_commits_as_it_says: no Kafka broker at {broker} \
             (bring up the dev stack), test passes vacuously"
        );
        return;
    }

    let work = tempfile::TempDir::new().unwrap();
    let opts = ProviderPackageOptions {
        output: Some(work.path().join("kafka-provider.cloacina")),
        release: false,
        ..ProviderPackageOptions::new_native(provider_dir())
    };
    let result = package_constructor_provider_with(&opts, &this_checkout())
        .expect("package kafka provider (native)");
    let providers = tempfile::TempDir::new().unwrap();
    unpack_provider_archive(&result.archive, providers.path(), &[])
        .expect("unpack provider archive");

    for mode in [Some("auto"), None] {
        let run_id = uuid::Uuid::new_v4().simple().to_string();
        let topic = format!("t1381-{run_id}");
        let group = format!("t1381-group-{run_id}");
        // The config as a package declares it, by name. `None`: no `commit`
        // key, so the member's default applies.
        let mut config: std::collections::HashMap<String, String> = [
            ("broker", broker.as_str()),
            ("topic", topic.as_str()),
            ("group", group.as_str()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        if let Some(mode) = mode {
            config.insert("commit".to_string(), mode.to_string());
        }
        let source = load_stream_accumulator_source_from_config_in(
            providers.path(),
            PROVIDER,
            "kafka_source",
            &config,
        )
        .await
        .expect("load kafka stream accumulator source");
        let ack = source
            .ack()
            .expect("the source takes the count of the host");
        let (events_tx, mut events_rx) = mpsc::channel::<Vec<u8>>(16);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();
        let running = tokio::spawn(source.run(events_tx, shutdown_rx));

        let payloads: Vec<String> = (1..=3)
            .map(|n| serde_json::json!({ "n": n }).to_string())
            .collect();
        produce(&topic, &payloads);
        for n in 1..=3 {
            tokio::time::timeout(Duration::from_secs(60), events_rx.recv())
                .await
                .unwrap_or_else(|_| panic!("{mode:?}: message {n} within 60 s"))
                .expect("the source runs");
        }

        match mode {
            Some(_) => {
                // The host told the source nothing.
                assert_eq!(
                    committed_within(&group, &topic, 3, Duration::from_secs(60)).await,
                    Some(3),
                    "auto: the consumer commits by itself"
                );
                eprintln!("ok: auto: offset 3 is committed with no count from the host");
            }
            None => {
                // Longer than the auto-commit interval of librdkafka (5 s).
                tokio::time::sleep(Duration::from_secs(9)).await;
                assert_eq!(
                    committed(&group, &topic),
                    None,
                    "after_stored: nothing is committed before the host stored it"
                );
                ack.durable(3);
                assert_eq!(
                    committed_within(&group, &topic, 3, Duration::from_secs(60)).await,
                    Some(3),
                    "after_stored: the offset after the last stored message is committed"
                );
                eprintln!(
                    "ok: after_stored (the default): no offset for 9 s, offset 3 after the count"
                );
            }
        }

        let _ = shutdown_tx.send(true);
        tokio::time::timeout(Duration::from_secs(15), running)
            .await
            .expect("the source stops after shutdown")
            .expect("the source did not panic")
            .expect("the source ended without an error");
    }
}

/// CLOACINA-T-1402: a Kafka source behind a full accumulator leaves its
/// consumer group when the accumulator stops. The next consumer of the group
/// gets the partition, and reads on after the last event that a reactor took.
///
/// With `CLOACINA_KAFKA_REQUIRED` set, no broker is a failure, not a skip.
#[tokio::test]
async fn a_full_kafka_source_leaves_its_group_at_shutdown() {
    use cloacina::registry::loader::constructor_loader::ProviderStreamSource;

    let broker = broker();
    if !broker_reachable(&broker) {
        assert!(
            std::env::var_os("CLOACINA_KAFKA_REQUIRED").is_none(),
            "no Kafka broker at {broker}, and CLOACINA_KAFKA_REQUIRED is set"
        );
        eprintln!(
            "SKIP a_full_kafka_source_leaves_its_group_at_shutdown: no Kafka broker at {broker} \
             (bring up the dev stack), test passes vacuously"
        );
        return;
    }

    let work = tempfile::TempDir::new().unwrap();
    let opts = ProviderPackageOptions {
        output: Some(work.path().join("kafka-provider.cloacina")),
        release: false,
        ..ProviderPackageOptions::new_native(provider_dir())
    };
    let result = package_constructor_provider_with(&opts, &this_checkout())
        .expect("package kafka provider (native)");
    let providers = tempfile::TempDir::new().unwrap();
    unpack_provider_archive(&result.archive, providers.path(), &[])
        .expect("unpack provider archive");

    let run_id = uuid::Uuid::new_v4().simple().to_string();
    let topic = format!("t1402-{run_id}");
    let group = format!("t1402-group-{run_id}");
    let config = KafkaSourceConfig {
        broker,
        topic: topic.clone(),
        group: group.clone(),
        commit: "after_stored".to_string(),
    };
    /// The boundaries of an accumulator, its shutdown signal and its task.
    type Started = (
        mpsc::Receiver<(SourceName, Vec<u8>)>,
        tokio::sync::watch::Sender<bool>,
        tokio::task::JoinHandle<()>,
    );
    /// Runs `source` behind an accumulator with room for `room` boundaries. The
    /// merge channel takes 1 event, so the source itself waits for room too.
    fn run(source: ProviderStreamSource, room: usize) -> Started {
        let (boundary_tx, boundary_rx) = mpsc::channel(room);
        let (socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(1);
        let (shutdown_tx, shutdown_rx) = shutdown_signal();
        let ctx = AccumulatorContext {
            output: BoundarySender::new(boundary_tx, SourceName::new("kafka_source")),
            name: "kafka_source".to_string(),
            shutdown: shutdown_rx,
            checkpoint: None,
            health: None,
        };
        let runtime = tokio::spawn(async move {
            let _socket_tx = socket_tx;
            accumulator_runtime_with_source(
                Passthrough,
                ctx,
                socket_rx,
                AccumulatorRuntimeConfig {
                    merge_channel_capacity: 1,
                },
                source,
            )
            .await
        });
        (boundary_rx, shutdown_tx, runtime)
    }
    let load =
        || load_stream_accumulator_source(providers.path(), PROVIDER, "kafka_source", &config);

    let payloads: Vec<String> = (1..=10)
        .map(|n| serde_json::json!({ "n": n }).to_string())
        .collect();
    produce(&topic, &payloads);

    // The reactor takes nothing: 2 boundaries wait for it, and the third event
    // waits for room. The source is told of 2 events, and it waits in a send.
    let (_boundaries, shutdown, _runtime) = run(load().await.expect("load the first source"), 2);
    assert_eq!(
        committed_within(&group, &topic, 2, Duration::from_secs(60)).await,
        Some(2),
        "the events that the channel of the reactor took are committed"
    );
    // Time for the source to fill the merge channel.
    tokio::time::sleep(Duration::from_secs(2)).await;
    shutdown.send(true).unwrap();

    // The next consumer of the group, as after a load of the package again.
    let (mut boundaries, shutdown, runtime) =
        run(load().await.expect("load the second source"), 16);
    for expected in 3..=10 {
        let (_, bytes) = tokio::time::timeout(Duration::from_secs(60), boundaries.recv())
            .await
            .unwrap_or_else(|_| panic!("the next consumer gets message {expected}"))
            .expect("the source runs");
        let json: Vec<u8> = deserialize(&bytes).expect("decode the boundary frame");
        let event: serde_json::Value = serde_json::from_slice(&json).expect("boundary JSON");
        assert_eq!(event["n"], expected);
    }
    eprintln!("ok: the next consumer of the group read on from offset 2");
    shutdown.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(15), runtime)
        .await
        .expect("the runtime ends after shutdown")
        .expect("the runtime did not panic");
}

/// Takes events until none comes for 15 s. Gives the field `n` of each.
async fn take_until_quiet(events: &mut mpsc::Receiver<Vec<u8>>) -> Vec<u64> {
    let mut taken = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(Duration::from_secs(15), events.recv()).await {
        let event: serde_json::Value = serde_json::from_slice(&event).expect("event JSON");
        taken.push(event["n"].as_u64().expect("n field"));
    }
    taken
}

/// CLOACINA-T-1794: a rebalance of the consumer group comes while the host has
/// events that it did not store. Each of those events is read again after the
/// rebalance, by the new owner of its partition. No stored event is.
///
/// With `CLOACINA_KAFKA_REQUIRED` set, no broker is a failure, not a skip.
#[tokio::test]
async fn a_rebalance_gives_each_event_that_is_not_stored_to_the_new_owner() {
    use cloacina::accumulator::EventSource;
    use std::collections::BTreeSet;

    let broker = broker();
    if !broker_reachable(&broker) {
        assert!(
            std::env::var_os("CLOACINA_KAFKA_REQUIRED").is_none(),
            "no Kafka broker at {broker}, and CLOACINA_KAFKA_REQUIRED is set"
        );
        eprintln!(
            "SKIP a_rebalance_gives_each_event_that_is_not_stored_to_the_new_owner: no Kafka \
             broker at {broker} (bring up the dev stack), test passes vacuously"
        );
        return;
    }

    let work = tempfile::TempDir::new().unwrap();
    let opts = ProviderPackageOptions {
        output: Some(work.path().join("kafka-provider.cloacina")),
        release: false,
        ..ProviderPackageOptions::new_native(provider_dir())
    };
    let result = package_constructor_provider_with(&opts, &this_checkout())
        .expect("package kafka provider (native)");
    let providers = tempfile::TempDir::new().unwrap();
    unpack_provider_archive(&result.archive, providers.path(), &[])
        .expect("unpack provider archive");

    let run_id = uuid::Uuid::new_v4().simple().to_string();
    let topic = format!("t1794-{run_id}");
    let group = format!("t1794-group-{run_id}");
    let made = std::process::Command::new("docker")
        .args(["exec", "cloacina-kafka", "/opt/kafka/bin/kafka-topics.sh"])
        .args(["--bootstrap-server", "localhost:9092", "--create"])
        .args(["--topic", &topic, "--partitions", "2"])
        .output()
        .expect("run kafka-topics via docker exec");
    assert!(made.status.success(), "the topic has two partitions");
    let config = KafkaSourceConfig {
        broker,
        topic: topic.clone(),
        group,
        commit: "after_stored".to_string(),
    };
    let load =
        || load_stream_accumulator_source(providers.path(), PROVIDER, "kafka_source", &config);
    // A key has the same partition in each run. With these keys, each partition
    // has more messages than the host stores below.
    let keyed: Vec<String> = (1..=12u64)
        .map(|n| format!("{n}|{}", serde_json::json!({ "n": n })))
        .collect();
    produce_lines(&topic, &["parse.key=true", "key.separator=|"], &keyed);

    let (stop, stopped) = shutdown_signal();
    let first = load().await.expect("load the first source");
    let told = first.ack().expect("the source takes the count of the host");
    let (first_tx, mut first_rx) = mpsc::channel::<Vec<u8>>(64);
    let first = tokio::spawn(first.run(first_tx, stopped.clone()));
    let before = take_until_quiet(&mut first_rx).await;
    assert_eq!(before.len(), 12);
    // The host stored the first 2 events.
    told.durable(2);
    tokio::time::sleep(Duration::from_secs(3)).await;

    let second = load().await.expect("load the second source");
    let (second_tx, mut second_rx) = mpsc::channel::<Vec<u8>>(64);
    let second = tokio::spawn(second.run(second_tx, stopped));
    let (kept, moved) = tokio::join!(
        take_until_quiet(&mut first_rx),
        take_until_quiet(&mut second_rx)
    );
    eprintln!("before {before:?}, again in the first {kept:?}, in the second {moved:?}");
    assert!(!moved.is_empty(), "the second source got a partition");
    let again: BTreeSet<u64> = kept.iter().chain(&moved).copied().collect();
    let not_stored: BTreeSet<u64> = before[2..].iter().copied().collect();
    assert_eq!(again, not_stored);
    eprintln!("ok: a rebalance loses no event that is not stored");

    stop.send(true).unwrap();
    for source in [first, second] {
        tokio::time::timeout(Duration::from_secs(15), source)
            .await
            .expect("the source stops after shutdown")
            .expect("the source did not panic")
            .expect("the source ended without an error");
    }
}
