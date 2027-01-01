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

//! COLLIERY-I-0138 / CLOACINA-T-0902 — end-to-end: a **native** (`runtime = "native"`)
//! constructor provider loads through the cloacina loader and runs as a
//! [`Task`](cloacina::task::Task).
//!
//! This is CLOACINA-T-0902's acceptance proof (the spine was only compile-verified
//! before). The fixture `native-task-provider-fixture` is the SAME
//! `#[constructor(kind = task)]` + `constructor_provider!` author surface as
//! the wasm task fixture, but built to a HOST cdylib — so
//! `constructor_provider!` emits its native shell (`crate = fidius_core`,
//! `#[cfg(not(wasm32))]`, plugin `__ProviderTask`) and the loader `dlopen`s it
//! via `load_library` + `configure_from_loaded` (fidius 0.5.6) instead of
//! `load_wasm_configured`.
//!
//! Flow:
//!   1. `cargo build` the fixture cdylib + emit its base `provider.json`;
//!   2. stage a provider dir: `provider.json` (patched `runtime = "native"` +
//!      `component = <the built dylib>`) alongside a copy of the dylib;
//!   3. `load_task_constructor(search_path, provider, "prefix", cfg, grants)`
//!      takes the native fast-path → `Arc<dyn Task>`;
//!   4. execute with `{ name: "world" }` and a bound `prefix = "native-"` →
//!      output `result == "native-world"`, proving the native member's
//!      `configure`-bound config + context param round-trip in-process.
//!
//! Grants are ADVISORY for native (COLLIERY-I-0138 (e)); the constructor loads with an
//! empty grant set (no sandbox to gate).
//!
//! Feature-gated (`constructors-wasm`, which compiles the constructor loader +
//! fidius-host). Excluded from the default build.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::mpsc;

use cloacina::Context;
use cloacina::accumulator::{
    Accumulator, AccumulatorContext, AccumulatorError, AccumulatorRuntimeConfig, BoundarySender,
    accumulator_runtime, accumulator_runtime_with_source, shutdown_signal,
};
use cloacina::computation_graph::types::{SourceName, deserialize};
use cloacina::registry::loader::constructor_loader::{TriggerBinding, load_trigger_constructor};
use cloacina::registry::loader::constructor_loader::{
    load_accumulator_constructor, load_stream_accumulator_source,
};
use cloacina::registry::loader::grants::ResolvedGrants;
use cloacina::registry::loader::load_task_constructor;
use cloacina::trigger::TriggerResult;

/// The stream accumulator member's `#[config]` (base + count), bound once at load.
#[derive(Serialize)]
struct CounterConfig {
    base: u64,
    count: u64,
}

/// A trivial passthrough [`Accumulator`]: each raw event byte-vector IS the
/// boundary (the provider stream already yields boundary JSON). This is what a
/// provider-supplied stream source pairs with — the runtime just forwards.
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

/// The provider's `[package].name` — the suite the native cdylib carries.
const PROVIDER: &str = "native-task-provider-fixture";

/// The single `#[config] prefix` the `prefix` member binds once at load.
#[derive(Serialize)]
struct PrefixConfig {
    prefix: String,
}

/// The accumulator member's `#[config] threshold`, bound once at load.
#[derive(Serialize)]
struct ThresholdConfig {
    threshold: f64,
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/constructor-contract/native-task-provider-fixture")
}

/// The host dynamic-library extension for this target.
fn dylib_ext() -> &'static str {
    if cfg!(target_os = "macos") {
        "dylib"
    } else if cfg!(target_os = "windows") {
        "dll"
    } else {
        "so"
    }
}

/// `cargo build` the native fixture and return (built cdylib path, base
/// provider.json string from its `emit_manifest`).
fn build_fixture() -> (PathBuf, String) {
    let dir = fixture_dir();

    // The fixture's own target dir, also when the caller sets CARGO_TARGET_DIR.
    let status = std::process::Command::new(env!("CARGO"))
        .arg("build")
        .current_dir(&dir)
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .status()
        .expect("spawn cargo build (native fixture)");
    assert!(status.success(), "native fixture build failed");

    // rlib is linked by the emit_manifest bin; run it for the base manifest JSON.
    let out = std::process::Command::new(env!("CARGO"))
        .args(["run", "--quiet", "--bin", "emit_manifest"])
        .current_dir(&dir)
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .output()
        .expect("run emit_manifest");
    assert!(out.status.success(), "emit_manifest failed");
    let manifest_json = String::from_utf8(out.stdout).expect("manifest utf8");

    let cdylib =
        dir.join("target/debug")
            .join(format!("lib{}.{}", PROVIDER.replace('-', "_"), dylib_ext()));
    assert!(
        cdylib.exists(),
        "built cdylib missing at {}",
        cdylib.display()
    );
    (cdylib, manifest_json)
}

/// Stage a native provider dir under `root`: `<root>/<PROVIDER>/{provider.json,
/// <component-dylib>}`, with the manifest patched to `runtime = "native"` and
/// `component = <dylib filename>`. Returns the search path (`root`) the loader
/// scans.
fn stage_native_provider(root: &Path, cdylib: &Path, base_manifest: &str) -> PathBuf {
    let pkg_dir = root.join(PROVIDER);
    std::fs::create_dir_all(&pkg_dir).unwrap();

    let component = format!("lib{}.{}", PROVIDER.replace('-', "_"), dylib_ext());
    std::fs::copy(cdylib, pkg_dir.join(&component)).expect("copy cdylib into provider dir");

    // Patch runtime + component into the emitted manifest (the macro defaults
    // them to wasm; the native BUILD/packaging path — CLOACINA-T-0903 remainder — will
    // do this stamping, here we do it directly to exercise the LOADER).
    let mut manifest: serde_json::Value =
        serde_json::from_str(base_manifest).expect("parse base manifest");
    manifest["runtime"] = serde_json::json!("native");
    manifest["component"] = serde_json::json!(component);
    std::fs::write(
        pkg_dir.join("provider.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    root.to_path_buf()
}

#[tokio::test]
async fn native_provider_task_loads_and_runs_in_process() {
    let (cdylib, base_manifest) = build_fixture();

    let work = tempfile::TempDir::new().unwrap();
    let search_path = stage_native_provider(work.path(), &cdylib, &base_manifest);

    // Native grants are advisory — load with an empty grant set (no sandbox).
    let task = load_task_constructor(
        &search_path,
        PROVIDER,
        "prefix",
        &PrefixConfig {
            prefix: "native-".to_string(),
        },
        &ResolvedGrants::default(),
    )
    .expect("load native task constructor");
    assert_eq!(task.id(), "prefix");

    // Execute with the declared `name` param → the configure-bound prefix +
    // context param round-trip through the in-process cdylib.
    let mut ctx = Context::new();
    ctx.insert("name", serde_json::json!("world")).unwrap();
    let out = task.execute(ctx).await.expect("native task execute");
    assert_eq!(
        out.get("result"),
        Some(&serde_json::json!("native-world")),
        "native constructor bound `prefix` + read context `name` in-process"
    );
}

/// CLOACINA-T-1304: a task member whose body is `async fn` loads from the
/// native provider and runs; the provider's manifest gives interface version 2.
#[tokio::test]
async fn native_provider_async_task_member_loads_and_runs() {
    let (cdylib, base_manifest) = build_fixture();
    let manifest: cloacina_constructor_contract::ProviderManifest =
        serde_json::from_str(&base_manifest).unwrap();
    for name in ["prefix", "async_prefix", "tally"] {
        assert_eq!(
            manifest.constructor(name).unwrap().interface_version,
            2,
            "{name}"
        );
    }

    let work = tempfile::TempDir::new().unwrap();
    let search_path = stage_native_provider(work.path(), &cdylib, &base_manifest);
    let task = load_task_constructor(
        &search_path,
        PROVIDER,
        "async_prefix",
        &PrefixConfig {
            prefix: "async-".to_string(),
        },
        &ResolvedGrants::default(),
    )
    .expect("load the async task member");

    let mut ctx = Context::new();
    ctx.insert("name", serde_json::json!("world")).unwrap();
    let out = task.execute(ctx).await.expect("async task execute");
    assert_eq!(out.get("result"), Some(&serde_json::json!("async-world")));
}

#[derive(Serialize)]
struct TallyConfig {
    label: String,
}

/// CLOACINA-T-1304: a trigger member whose body is `async fn` loads from the
/// native provider and fires. `poll` gives no cursor, so the count starts
/// from 0.
#[tokio::test]
async fn native_provider_async_trigger_member_loads_and_fires() {
    let (cdylib, base_manifest) = build_fixture();
    let work = tempfile::TempDir::new().unwrap();
    let search_path = stage_native_provider(work.path(), &cdylib, &base_manifest);

    let trigger = load_trigger_constructor(
        &search_path,
        PROVIDER,
        "tally",
        &TallyConfig {
            label: "native".to_string(),
        },
        TriggerBinding::default(),
        &ResolvedGrants::default(),
    )
    .expect("load the async trigger member");

    match trigger.poll().await.expect("poll") {
        TriggerResult::Fire(Some(ctx)) => {
            assert_eq!(ctx.get("label"), Some(&serde_json::json!("native")));
            assert_eq!(ctx.get("n"), Some(&serde_json::json!(1)));
        }
        other => panic!("expected a fire with a context, got {other:?}"),
    }
}

/// CLOACINA-T-1308: the host puts the last cursor in `TriggerInvocation` and
/// takes the member's `PollOutcome.cursor` back. `tally` counts its polls in
/// the cursor: given back each time, it sees 1, 2, 3.
#[tokio::test]
async fn a_trigger_member_gets_its_cursor_and_returns_a_new_one() {
    let (cdylib, base_manifest) = build_fixture();
    let work = tempfile::TempDir::new().unwrap();
    let search_path = stage_native_provider(work.path(), &cdylib, &base_manifest);

    let trigger = load_trigger_constructor(
        &search_path,
        PROVIDER,
        "tally",
        &TallyConfig {
            label: "native".to_string(),
        },
        TriggerBinding::default(),
        &ResolvedGrants::default(),
    )
    .expect("load the trigger member");

    let mut cursor = None;
    let mut seen = Vec::new();
    for _ in 0..3 {
        let (result, next) = trigger.poll_with_cursor(cursor).await.expect("poll");
        match result {
            TriggerResult::Fire(Some(ctx)) => seen.push(ctx.get("n").cloned().expect("n")),
            other => panic!("expected a fire with a context, got {other:?}"),
        }
        cursor = next;
    }
    assert_eq!(seen, [1, 2, 3].map(|n| serde_json::json!(n)));
    assert_eq!(cursor, Some(serde_json::json!(3)));

    // A cursor from the store (here 41) goes to the member as it is.
    let (_, next) = trigger
        .poll_with_cursor(Some(serde_json::json!(41)))
        .await
        .expect("poll");
    assert_eq!(next, Some(serde_json::json!(42)));
}

/// Text log lines, written by the host's subscriber.
#[derive(Clone, Default)]
struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl Capture {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// CLOACINA-T-1150: a native provider's `tracing` line reaches the host's
/// log, in the span of the caller.
///
/// The member runs on the provider's own async runtime (CLOACINA-T-1306), on
/// a thread where neither the caller's span nor the test's subscriber is
/// set. The line carries the call's log context, and the host writes it in
/// the caller's span with the span's subscriber (CLOACINA-T-1310, D14).
#[test]
fn a_native_providers_tracing_line_reaches_the_host_log_with_the_callers_span() {
    let (cdylib, base_manifest) = build_fixture();
    // Its own copy, so its own image of the library and its own bind cells.
    let work = tempfile::TempDir::new().unwrap();
    let search_path = stage_native_provider(work.path(), &cdylib, &base_manifest);

    let capture = Capture::default();
    let dispatch = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(capture.clone())
            .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
            .finish(),
    );
    let thread_dispatch = dispatch.clone();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            // The default of each runtime thread, the blocking ones too.
            std::mem::forget(tracing::dispatcher::set_default(&thread_dispatch));
        })
        .build()
        .unwrap();

    tracing::dispatcher::with_default(&dispatch, || {
        rt.block_on(async {
            let task = load_task_constructor(
                &search_path,
                PROVIDER,
                "prefix",
                &PrefixConfig {
                    prefix: "native-".to_string(),
                },
                &ResolvedGrants::default(),
            )
            .expect("load native task constructor");
            let mut ctx = Context::new();
            ctx.insert("name", serde_json::json!("world")).unwrap();
            let span = tracing::info_span!("task", task_id = %"t-1150");
            let out = tracing::Instrument::instrument(task.execute(ctx), span)
                .await
                .expect("native task execute");
            assert_eq!(out.get("result"), Some(&serde_json::json!("native-world")));
            // Keep the library loaded for the process.
            std::mem::forget(task);
        })
    });
    rt.shutdown_background();
    std::mem::forget(work);

    let log = capture.text();
    let line = log
        .lines()
        .find(|l| l.contains("native provider line"))
        .unwrap_or_else(|| panic!("the provider's tracing line is in the host's log:\n{log}"));
    println!("{line}");
    assert!(line.contains(" INFO "), "level kept: {line}");
    assert!(line.contains("name=world"), "field kept: {line}");
    assert!(
        line.contains("task{task_id=t-1150}"),
        "the caller's span: {line}"
    );
}

/// Fail-closed: asking for a member the native provider does not expose is a
/// clear error, not a silent wrong-load.
#[tokio::test]
async fn native_provider_unknown_member_rejected() {
    let (cdylib, base_manifest) = build_fixture();
    let work = tempfile::TempDir::new().unwrap();
    let search_path = stage_native_provider(work.path(), &cdylib, &base_manifest);

    // `Arc<dyn Task>` isn't `Debug`, so don't use `expect_err` — match instead.
    let msg = match load_task_constructor(
        &search_path,
        PROVIDER,
        "does-not-exist",
        &PrefixConfig {
            prefix: "x".to_string(),
        },
        &ResolvedGrants::default(),
    ) {
        Ok(_) => panic!("unknown member must be rejected, but it loaded"),
        Err(e) => format!("{e}"),
    };
    assert!(
        msg.contains("does-not-exist") || msg.to_lowercase().contains("no constructor"),
        "error should name the missing member: {msg}"
    );
}

/// A SECOND kind through the same generic native path: the `threshold`
/// accumulator member of the same cdylib loads via the `__ProviderAccumulator`
/// holder and, driven by `accumulator_runtime`, emits a boundary only when an
/// event crosses the load-bound threshold. This proves `load_native_member` is
/// genuinely kind-generic (not task-special-cased) and is the exact shape
/// CLOACINA-T-0904's stream accumulator builds on.
#[tokio::test]
async fn native_provider_accumulator_loads_and_ingests_in_process() {
    let (cdylib, base_manifest) = build_fixture();
    let work = tempfile::TempDir::new().unwrap();
    let search_path = stage_native_provider(work.path(), &cdylib, &base_manifest);

    let acc = load_accumulator_constructor(
        &search_path,
        PROVIDER,
        "threshold",
        &ThresholdConfig { threshold: 5.0 },
        &ResolvedGrants::default(),
    )
    .expect("load native accumulator constructor");
    assert_eq!(acc.name(), "threshold");

    let (boundary_tx, mut boundary_rx) = mpsc::channel::<(SourceName, Vec<u8>)>(10);
    let (socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(10);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();

    let ctx = AccumulatorContext {
        output: BoundarySender::new(boundary_tx, SourceName::new("threshold")),
        name: "threshold".to_string(),
        shutdown: shutdown_rx,
        checkpoint: None,
        health: None,
    };
    let handle = tokio::spawn(accumulator_runtime(
        acc,
        ctx,
        socket_rx,
        AccumulatorRuntimeConfig::default(),
    ));

    // 7.0 >= threshold 5.0 → the config-bound native `ingest` emits a boundary.
    socket_tx
        .send(serde_json::to_vec(&serde_json::json!({ "value": 7.0 })).unwrap())
        .await
        .unwrap();

    let (name, bytes) = tokio::time::timeout(Duration::from_secs(5), boundary_rx.recv())
        .await
        .expect("boundary within 5s")
        .expect("boundary channel open");
    assert_eq!(name, SourceName::new("threshold"));
    let json_bytes: Vec<u8> = deserialize(&bytes).expect("decode boundary frame");
    let boundary: serde_json::Value = serde_json::from_slice(&json_bytes).expect("boundary json");
    assert_eq!(
        boundary.get("crossed"),
        Some(&serde_json::json!(7.0)),
        "native accumulator emits {{crossed: value}} above the load-bound threshold"
    );

    shutdown_tx.send(true).unwrap();
    let _ = handle.await;
}

/// The same native accumulator BUFFERS below threshold — no boundary emitted.
#[tokio::test]
async fn native_provider_accumulator_buffers_below_threshold() {
    let (cdylib, base_manifest) = build_fixture();
    let work = tempfile::TempDir::new().unwrap();
    let search_path = stage_native_provider(work.path(), &cdylib, &base_manifest);

    let acc = load_accumulator_constructor(
        &search_path,
        PROVIDER,
        "threshold",
        &ThresholdConfig { threshold: 5.0 },
        &ResolvedGrants::default(),
    )
    .expect("load native accumulator constructor");

    let (boundary_tx, mut boundary_rx) = mpsc::channel::<(SourceName, Vec<u8>)>(10);
    let (socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(10);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();

    let ctx = AccumulatorContext {
        output: BoundarySender::new(boundary_tx, SourceName::new("threshold")),
        name: "threshold".to_string(),
        shutdown: shutdown_rx,
        checkpoint: None,
        health: None,
    };
    let handle = tokio::spawn(accumulator_runtime(
        acc,
        ctx,
        socket_rx,
        AccumulatorRuntimeConfig::default(),
    ));

    // 1.0 < threshold 5.0 → native `ingest` buffers (Ok(None)); no boundary.
    socket_tx
        .send(serde_json::to_vec(&serde_json::json!({ "value": 1.0 })).unwrap())
        .await
        .unwrap();

    let got = tokio::time::timeout(Duration::from_millis(500), boundary_rx.recv()).await;
    assert!(
        got.is_err(),
        "below-threshold event must not emit a boundary, got {got:?}"
    );

    shutdown_tx.send(true).unwrap();
    let _ = handle.await;
}

/// CLOACINA-T-0904 — the flagship proof: a native provider's `mode = stream`
/// accumulator (`counter`) drives boundaries in-process via fidius server-
/// streaming. `load_stream_accumulator_source` loads it native, `call_streaming`
/// starts its `source`, and the resulting `ProviderStreamSource` (an
/// `EventSource`) pushes each boundary-JSON item onto the accumulator merge
/// channel — items flow all the way to the reactor boundary channel. The finite
/// source then exhausts, tearing the producer down and ending the runtime task
/// cleanly (no leak).
#[tokio::test]
async fn native_stream_accumulator_drives_boundaries_in_process() {
    let (cdylib, base_manifest) = build_fixture();
    let work = tempfile::TempDir::new().unwrap();
    let search_path = stage_native_provider(work.path(), &cdylib, &base_manifest);

    // counter: base=100, count=3 → boundaries {"tick":100},{"tick":101},{"tick":102}.
    let source = load_stream_accumulator_source(
        &search_path,
        PROVIDER,
        "counter",
        &CounterConfig {
            base: 100,
            count: 3,
        },
    )
    .await
    .expect("load native stream accumulator source");

    let (boundary_tx, mut boundary_rx) = mpsc::channel::<(SourceName, Vec<u8>)>(10);
    let (_socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(10);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();

    let ctx = AccumulatorContext {
        output: BoundarySender::new(boundary_tx, SourceName::new("counter")),
        name: "counter".to_string(),
        shutdown: shutdown_rx,
        checkpoint: None,
        health: None,
    };
    // A passthrough accumulator forwards each streamed boundary verbatim — the
    // provider-supplied source drops straight into `accumulator_runtime_with_source`
    // exactly where the hardcoded Kafka source used to sit.
    let handle = tokio::spawn(accumulator_runtime_with_source(
        Passthrough,
        ctx,
        socket_rx,
        AccumulatorRuntimeConfig::default(),
        source,
    ));

    let mut ticks = Vec::new();
    for _ in 0..3 {
        let (name, bytes) = tokio::time::timeout(Duration::from_secs(5), boundary_rx.recv())
            .await
            .expect("boundary within 5s")
            .expect("boundary channel open");
        assert_eq!(name, SourceName::new("counter"));
        // Boundary frame is `bincode(json_bytes)` (the canonical reactor shape).
        let json_bytes: Vec<u8> = deserialize(&bytes).expect("decode boundary frame");
        let b: serde_json::Value = serde_json::from_slice(&json_bytes).expect("boundary json");
        ticks.push(b.get("tick").and_then(|t| t.as_u64()).expect("tick field"));
    }
    ticks.sort();
    assert_eq!(
        ticks,
        vec![100, 101, 102],
        "native stream source drove all three boundaries in-process (config-bound base + count)"
    );

    // Teardown: the finite source has exhausted (drop → producer torn down); an
    // explicit shutdown is idempotent. The runtime task must join cleanly (no leak).
    let _ = shutdown_tx.send(true);
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("runtime task joins after the stream ends (no leaked task)")
        .expect("runtime task did not panic");
}

// ---------------------------------------------------------------------------
// CLOACINA-T-1323: a stream source is told what the host stored
// ---------------------------------------------------------------------------

/// The `acked_counter` member's `#[config]`.
#[derive(Serialize)]
struct AckedCounterConfig {
    count: u64,
    ack_file: String,
}

/// The counts the fixture's source was told, oldest first.
fn told(ack_file: &Path) -> Vec<u64> {
    std::fs::read_to_string(ack_file)
        .unwrap_or_default()
        .lines()
        .map(|l| l.parse().expect("a count"))
        .collect()
}

async fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Start `acked_counter` (`count` items) behind a passthrough accumulator
/// with `checkpoint`. Gives the boundary channel, the shutdown and the runtime.
async fn start_acked_counter(
    work: &Path,
    ack_file: &Path,
    count: u64,
    checkpoint: Option<cloacina::accumulator::CheckpointHandle>,
) -> (
    mpsc::Receiver<(SourceName, Vec<u8>)>,
    tokio::sync::watch::Sender<bool>,
    tokio::task::JoinHandle<()>,
) {
    let (cdylib, base_manifest) = build_fixture();
    let search_path = stage_native_provider(work, &cdylib, &base_manifest);
    let source = load_stream_accumulator_source(
        &search_path,
        PROVIDER,
        "acked_counter",
        &AckedCounterConfig {
            count,
            ack_file: ack_file.display().to_string(),
        },
    )
    .await
    .expect("load the acked stream source");
    let (boundary_tx, boundary_rx) = mpsc::channel::<(SourceName, Vec<u8>)>(10);
    let (_socket_tx, socket_rx) = mpsc::channel::<Vec<u8>>(10);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();
    let ctx = AccumulatorContext {
        output: BoundarySender::new(boundary_tx, SourceName::new("acked")),
        name: "acked".to_string(),
        shutdown: shutdown_rx,
        checkpoint,
        health: None,
    };
    let runtime = tokio::spawn(async move {
        // The socket sender lives as long as the runtime.
        let _socket_tx = _socket_tx;
        accumulator_runtime_with_source(
            Passthrough,
            ctx,
            socket_rx,
            AccumulatorRuntimeConfig::default(),
            source,
        )
        .await
    });
    (boundary_rx, shutdown_tx, runtime)
}

/// With no store, an event is not kept anywhere: the source is told as soon
/// as the accumulator has taken it.
#[tokio::test]
async fn a_stream_source_with_no_store_is_told_at_once() {
    let work = tempfile::TempDir::new().unwrap();
    let ack_file = work.path().join("acks.txt");
    let (mut boundaries, shutdown, runtime) =
        start_acked_counter(work.path(), &ack_file, 3, None).await;
    for _ in 0..3 {
        tokio::time::timeout(Duration::from_secs(5), boundaries.recv())
            .await
            .expect("a boundary")
            .expect("open");
    }
    wait_for("the source to be told 3", || {
        told(&ack_file).last() == Some(&3)
    })
    .await;
    let _ = shutdown.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(5), runtime).await;
}

/// With the store of a graph runner the count waits: the source is told
/// nothing until the runner says the checkpoint is stored.
#[tokio::test]
async fn a_stream_source_in_a_graph_runner_is_told_after_the_checkpoint_is_stored() {
    use cloacina::accumulator::CheckpointHandle;
    use cloacina::reactor::state_store::MemoryStateStore;

    let work = tempfile::TempDir::new().unwrap();
    let ack_file = work.path().join("acks.txt");
    let store = MemoryStateStore::new();
    let checkpoint = CheckpointHandle::new(store.clone(), "rx".to_string(), "acked".to_string());
    let (mut boundaries, shutdown, runtime) =
        start_acked_counter(work.path(), &ack_file, 3, Some(checkpoint)).await;
    for _ in 0..3 {
        tokio::time::timeout(Duration::from_secs(5), boundaries.recv())
            .await
            .expect("a boundary")
            .expect("open");
    }
    wait_for("the store to count 3", || {
        store.sources().first().is_some_and(|s| s.taken == 3)
    })
    .await;
    // A second more: nothing tells the source.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(told(&ack_file).is_empty(), "{:?}", told(&ack_file));

    // The runner: the checkpoint that covers the three events is stored.
    for source in store.sources() {
        source.durable();
    }
    wait_for("the source to be told 3", || told(&ack_file) == vec![3]).await;
    let _ = shutdown.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(5), runtime).await;
}

/// Back pressure: when nothing takes the accumulator's boundaries, its
/// channels fill and the host stops pulling the stream, so the source stops
/// producing. It goes on when the boundaries are taken again.
#[tokio::test]
async fn a_full_accumulator_channel_stops_the_stream_source() {
    let work = tempfile::TempDir::new().unwrap();
    let ack_file = work.path().join("acks.txt");
    let given_file = work.path().join("acks.txt.given");
    // The fixture replaces the file with a rename: it is not there yet, or it
    // holds a whole count (CLOACINA-T-1399).
    let given = || -> u64 {
        match std::fs::read_to_string(&given_file) {
            Ok(text) => text
                .parse()
                .unwrap_or_else(|e| panic!("the count file holds {text:?}: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => panic!("read the count file: {e}"),
        }
    };
    const COUNT: u64 = 1_000_000;
    let (mut boundaries, shutdown, runtime) =
        start_acked_counter(work.path(), &ack_file, COUNT, None).await;

    // Nothing takes a boundary: the source comes to a stop far from its end.
    // It has stopped when its count stays the same for a second.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut stopped_at = 0;
    let mut same_since = std::time::Instant::now();
    while stopped_at == 0 || same_since.elapsed() < Duration::from_secs(1) {
        let now = given();
        assert!(
            now < COUNT / 10,
            "the source gave {now} items with nothing taken"
        );
        if now != stopped_at {
            stopped_at = now;
            same_since = std::time::Instant::now();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the source did not stop: {now} items given"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The boundaries are taken: the source goes on.
    let drain = tokio::spawn(async move { while boundaries.recv().await.is_some() {} });
    wait_for("the source to go on", || given() > stopped_at).await;
    let _ = shutdown.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(5), runtime).await;
    drain.abort();
}

/// CLOACINA-T-1402: the runtime of a stream source ends at the shutdown signal
/// while its channels are full. The source is told only of the events that the
/// channel of the reactor took. `keep` keeps the receiver of the boundaries.
async fn a_full_stream_source_ends_at_shutdown(keep: bool) {
    let work = tempfile::TempDir::new().unwrap();
    let ack_file = work.path().join("acks.txt");
    let (mut boundaries, shutdown, runtime) =
        start_acked_counter(work.path(), &ack_file, 1_000_000, None).await;
    // The channel of the boundaries takes 10.
    wait_for("the boundary channel to fill", || {
        boundaries.len() == boundaries.max_capacity()
    })
    .await;
    wait_for("the source to be told of the full channel", || {
        told(&ack_file).last() == Some(&10)
    })
    .await;

    shutdown.send(true).unwrap();
    let mut taken = 0;
    if keep {
        tokio::time::timeout(Duration::from_secs(5), runtime)
            .await
            .expect("the runtime ends while its channels are full")
            .unwrap();
        while boundaries.try_recv().is_ok() {
            taken += 1;
        }
        assert_eq!(taken, 10);
    } else {
        drop(boundaries);
        tokio::time::timeout(Duration::from_secs(5), runtime)
            .await
            .expect("the runtime ends with no receiver of the boundaries")
            .unwrap();
    }
    // The ack task looks at its count at least each second.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(told(&ack_file).last(), Some(&10));
}

#[tokio::test]
async fn a_full_stream_source_ends_at_shutdown_with_its_receiver_kept() {
    a_full_stream_source_ends_at_shutdown(true).await;
}

#[tokio::test]
async fn a_full_stream_source_ends_at_shutdown_with_its_receiver_dropped() {
    a_full_stream_source_ends_at_shutdown(false).await;
}

// ---------------------------------------------------------------------------
// CLOACINA-T-1306: async calls, time limits and cancel
// ---------------------------------------------------------------------------

/// A context for the `nap` member: wait `ms`, then write `marker`.
fn nap_context(ms: u64, marker: &Path) -> Context<serde_json::Value> {
    let mut ctx = Context::new();
    ctx.insert("ms", serde_json::json!(ms)).unwrap();
    ctx.insert("marker", serde_json::json!(marker.display().to_string()))
        .unwrap();
    ctx
}

#[derive(Serialize)]
struct NoConfig {}

/// CLOACINA-T-1306: a task member stops at the task's time limit. The
/// executor wraps `execute` in `tokio::time::timeout` with the task's limit
/// and turns the elapsed limit into `ExecutorError::TaskTimeout` (its unit
/// tests). Here the same limit drops the member call at once, and the
/// member's future is cancelled: the marker it writes after its wait is
/// never written.
#[tokio::test]
async fn a_slow_task_member_is_dropped_at_the_time_limit_and_cancelled() {
    let (cdylib, base_manifest) = build_fixture();
    let work = tempfile::TempDir::new().unwrap();
    let search_path = stage_native_provider(work.path(), &cdylib, &base_manifest);
    let task = load_task_constructor(
        &search_path,
        PROVIDER,
        "nap",
        &NoConfig {},
        &ResolvedGrants::default(),
    )
    .expect("load the nap member");

    let marker = work.path().join("nap-finished");
    let start = std::time::Instant::now();
    let limited = tokio::time::timeout(
        Duration::from_millis(200),
        task.execute(nap_context(1_500, &marker)),
    )
    .await;
    let took = start.elapsed();
    assert!(limited.is_err(), "the time limit ends the run: {limited:?}");
    assert!(
        took < Duration::from_millis(1_000),
        "ended at the limit: {took:?}"
    );

    // Past the member's own wait: a cancelled call never writes the marker.
    tokio::time::sleep(Duration::from_millis(2_000)).await;
    assert!(!marker.exists(), "the dropped call was cancelled");

    // The member still runs after a cancel.
    let out = task
        .execute(nap_context(10, &marker))
        .await
        .expect("a run after the cancel");
    assert_eq!(out.get("slept_ms"), Some(&serde_json::json!(10)));
    assert!(marker.exists());
}

/// CLOACINA-T-1306: a slow async member holds no host thread. On a runtime
/// with ONE thread, eight runs that each wait 400 ms finish in about the time
/// of one, and a ticker on the same thread keeps running while they wait.
#[test]
fn a_slow_async_member_holds_no_host_thread() {
    let (cdylib, base_manifest) = build_fixture();
    let work = tempfile::TempDir::new().unwrap();
    let search_path = stage_native_provider(work.path(), &cdylib, &base_manifest);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let task = load_task_constructor(
            &search_path,
            PROVIDER,
            "nap",
            &NoConfig {},
            &ResolvedGrants::default(),
        )
        .expect("load the nap member");

        let ticks = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let ticker = {
            let ticks = ticks.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    ticks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            })
        };

        let start = std::time::Instant::now();
        let mut runs = tokio::task::JoinSet::new();
        for i in 0..8 {
            let task = task.clone();
            let marker = work.path().join(format!("nap-{i}"));
            runs.spawn(async move { task.execute(nap_context(400, &marker)).await });
        }
        while let Some(run) = runs.join_next().await {
            run.expect("join").expect("nap run");
        }
        let took = start.elapsed();
        ticker.abort();
        let ticks = ticks.load(std::sync::atomic::Ordering::Relaxed);
        println!(
            "8 runs of 400 ms on one host thread took {took:?}; the ticker ticked {ticks} times"
        );
        assert!(
            took < Duration::from_millis(1_600),
            "the runs waited together, not one after another (8 x 400 ms = 3.2 s): {took:?}"
        );
        assert!(
            ticks >= 10,
            "other work ran on the thread meanwhile: {ticks} ticks"
        );
    });
}

#[derive(Serialize)]
struct SlowPollConfig {
    ms: u64,
}

/// CLOACINA-T-1306: a poll stops at its own limit, which the binding sets
/// (default 60 s). The poll fails, so the stored cursor is kept
/// (CLOACINA-T-1307). The scheduler waits as long as the limit.
#[tokio::test]
async fn a_slow_poll_stops_at_its_own_limit() {
    assert_eq!(
        TriggerBinding::default().poll_timeout,
        Duration::from_secs(60)
    );

    let (cdylib, base_manifest) = build_fixture();
    let work = tempfile::TempDir::new().unwrap();
    let search_path = stage_native_provider(work.path(), &cdylib, &base_manifest);
    let load = |ms: u64, limit: Duration| {
        load_trigger_constructor(
            &search_path,
            PROVIDER,
            "slow_poll",
            &SlowPollConfig { ms },
            TriggerBinding {
                poll_timeout: limit,
                ..TriggerBinding::default()
            },
            &ResolvedGrants::default(),
        )
        .expect("load the slow_poll member")
    };

    let slow = load(5_000, Duration::from_millis(200));
    assert_eq!(slow.poll_wait(), Some(Duration::from_millis(200)));
    let start = std::time::Instant::now();
    let err = slow.poll().await.expect_err("the limit fails the poll");
    let took = start.elapsed();
    assert!(err.to_string().contains("time limit"), "{err}");
    assert!(
        took < Duration::from_millis(1_000),
        "ended at the limit: {took:?}"
    );

    let quick = load(10, Duration::from_secs(60));
    assert!(matches!(quick.poll().await, Ok(TriggerResult::Fire(_))));
}

/// The dev workspace builds a copy of the provider in a temp folder. The
/// fixture names `cloacina-macros` and `cloacina-constructor-contract` by a
/// relative path, as ten of the providers do: the copy still finds them
/// (CLOACINA-T-1394).
#[test]
fn the_dev_workspace_builds_a_provider_that_names_core_by_relative_path() {
    use cloacina::packaging::build_child::ChildPolicy;
    use cloacina::packaging::constructor_provider::{
        ProviderPackageOptions, package_constructor_provider_with,
    };

    let manifest = std::fs::read_to_string(fixture_dir().join("Cargo.toml")).unwrap();
    assert!(
        manifest.contains(r#"path = "../../../crates/cloacina-macros""#),
        "the fixture names core by relative path"
    );
    let out = tempfile::TempDir::new().unwrap();
    let opts = ProviderPackageOptions {
        output: Some(out.path().join("native-provider.cloacina")),
        release: false,
        ..ProviderPackageOptions::new_native(fixture_dir())
    };
    let checkout = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let policy = ChildPolicy::inherit().dev_workspace(checkout);
    let result = package_constructor_provider_with(&opts, &policy)
        .expect("package the provider from the copy of the dev workspace");
    assert_eq!(result.provider_name, PROVIDER);
    assert!(result.archive.exists());
}

/// A release package builds in the release profile only: the manifest binary
/// runs in the profile of the component. Before CLOACINA-T-1394 it ran in the
/// dev profile, so the provider and each dependency were built two times.
#[test]
fn a_release_package_builds_nothing_in_the_dev_profile() {
    use cloacina::packaging::build_child::ChildPolicy;
    use cloacina::packaging::constructor_provider::{
        ProviderPackageOptions, package_constructor_provider_with,
    };

    let out = tempfile::TempDir::new().unwrap();
    let target = tempfile::TempDir::new().unwrap();
    let opts = ProviderPackageOptions {
        output: Some(out.path().join("native-provider.cloacina")),
        ..ProviderPackageOptions::new_native(fixture_dir())
    };
    assert!(opts.release, "the default is a release package");
    let policy = ChildPolicy::inherit().env("CARGO_TARGET_DIR", target.path());
    let result = package_constructor_provider_with(&opts, &policy)
        .expect("package the provider in the release profile");
    assert!(result.archive.exists());
    assert!(target.path().join("release").is_dir());
    assert!(
        !target.path().join("debug").exists(),
        "the manifest binary was built in the dev profile"
    );
}
