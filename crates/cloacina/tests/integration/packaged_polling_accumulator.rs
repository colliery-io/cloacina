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

//! CLOACINA-T-1378: a host runs the poll function of a packaged Rust polling
//! accumulator through the package's plugin interface.
//!
//! The library is the fixture `tenant-code-polling-rust`, which
//! `angreal test integration` builds from a copy under
//! `target/test-packages/staged`. `tc_rate` gives a value at each poll,
//! `tc_flaky` panics at each odd poll, and the first poll of `tc_slow` waits
//! 30 s. Each test loads its own copy of the library, so each starts at
//! poll 1.
//!
//! CLOACINA-T-1397: an accumulator that the library does not declare with
//! `#[polling_accumulator]` has no poll function there, and a load that makes
//! it `polling` fails.

use std::sync::Arc;
use std::time::{Duration, Instant};

use cloacina::computation_graph::packaging_bridge::{
    LoadedGraphPlugin, PollClosure, call_get_reactor_metadata, declaration_from_plugin,
    dispatch_package_reactors_from_library,
};
use cloacina::computation_graph::scheduler::ComputationGraphScheduler;
use cloacina::reactor::endpoints::EndpointRegistry;
use cloacina_workflow_plugin::types::AccumulatorConfig;

const FIXTURE: &str = "tenant-code-polling-rust";
const REACTOR: &str = "tenant_code_polling_rs_rx";

fn fixture_dylib() -> Option<Vec<u8>> {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set");
    let root = std::path::PathBuf::from(&manifest_dir)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let ext = if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    let lib = format!("lib{}.{}", FIXTURE.replace('-', "_"), ext);
    ["debug", "release"].iter().find_map(|profile| {
        let path = root
            .join("target/test-packages/staged")
            .join(FIXTURE)
            .join("target")
            .join(profile)
            .join(&lib);
        std::fs::read(path).ok()
    })
}

/// The package's own metadata, read as a load reads it.
fn declared_by(
    bytes: &[u8],
) -> (
    Vec<cloacina_workflow_plugin::ReactorPackageMetadata>,
    cloacina_workflow_plugin::GraphPackageMetadata,
) {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("describe.lib");
    std::fs::write(&path, bytes).unwrap();
    let loaded = fidius_host::loader::load_library(&path).expect("load fixture");
    let plugin = loaded.plugins.into_iter().next().expect("one plugin");
    let handle = fidius_host::PluginHandle::from_loaded(plugin).expect("make the handle");
    let reactors = call_get_reactor_metadata(&handle).expect("get_reactor_metadata");
    let graph: cloacina_workflow_plugin::GraphPackageMetadata = handle
        .call_method(cloacina_workflow_plugin::METHOD_GET_GRAPH_METADATA, &())
        .expect("get_graph_metadata");
    // Never close a package library (see `PackageLoader`).
    std::mem::forget(handle);
    (reactors, graph)
}

/// One poll, on a blocking thread as the polling runtime calls it: the value
/// as JSON, and how long the call took.
async fn poll(closure: &PollClosure) -> (Option<serde_json::Value>, Duration) {
    let closure = closure.clone();
    let started = Instant::now();
    let polled = tokio::task::spawn_blocking(move || closure())
        .await
        .expect("the poll call ended");
    let value = polled.map(|bytes| serde_json::from_slice(&bytes).expect("the value is JSON"));
    (value, started.elapsed())
}

#[tokio::test]
async fn a_packaged_rust_poll_function_runs_through_the_plugin_interface() {
    let Some(bytes) = fixture_dylib() else {
        eprintln!("Skipping: {FIXTURE} not built");
        return;
    };
    let library = Arc::new(LoadedGraphPlugin::load(&bytes).expect("load the fixture"));
    let rate = library
        .poll_closure("tc_rate", Duration::from_secs(60))
        .expect("tc_rate has a poll function");
    assert_eq!(
        poll(&rate).await.0,
        Some(serde_json::json!({ "source": "tc_rate", "poll": 1 }))
    );
    assert_eq!(
        poll(&rate).await.0,
        Some(serde_json::json!({ "source": "tc_rate", "poll": 2 }))
    );

    // CLOACINA-T-1397: a name the package does not have gives no closure,
    // and the reason names it. No poll runs for the check.
    let unknown = library
        .poll_closure("not_declared", Duration::from_secs(60))
        .err()
        .expect("the package has no accumulator 'not_declared'");
    assert!(
        unknown.contains("'not_declared'") && unknown.contains("`#[polling_accumulator]`"),
        "{unknown}"
    );
    assert_eq!(
        poll(&rate).await.0,
        Some(serde_json::json!({ "source": "tc_rate", "poll": 3 }))
    );
}

#[tokio::test]
async fn a_poll_that_panics_gives_no_value_and_the_next_poll_gives_one() {
    let Some(bytes) = fixture_dylib() else {
        eprintln!("Skipping: {FIXTURE} not built");
        return;
    };
    let library = Arc::new(LoadedGraphPlugin::load(&bytes).expect("load the fixture"));
    let flaky = library
        .poll_closure("tc_flaky", Duration::from_secs(60))
        .expect("tc_flaky has a poll function");
    assert_eq!(poll(&flaky).await.0, None, "poll 1 panics");
    assert_eq!(
        poll(&flaky).await.0,
        Some(serde_json::json!({ "source": "tc_flaky", "poll": 2 }))
    );
    assert_eq!(poll(&flaky).await.0, None, "poll 3 panics");
}

#[tokio::test]
async fn a_poll_past_its_time_limit_gives_no_value_and_the_next_poll_gives_one() {
    let Some(bytes) = fixture_dylib() else {
        eprintln!("Skipping: {FIXTURE} not built");
        return;
    };
    let library = Arc::new(LoadedGraphPlugin::load(&bytes).expect("load the fixture"));
    let slow = library
        .poll_closure("tc_slow", Duration::from_millis(300))
        .expect("tc_slow has a poll function");
    let (value, took) = poll(&slow).await;
    assert_eq!(value, None, "poll 1 waits 30 s; the limit is 300 ms");
    assert!(
        took < Duration::from_secs(10),
        "the package ends the poll at its limit; the call took {took:?}"
    );
    assert_eq!(
        poll(&slow).await.0,
        Some(serde_json::json!({ "source": "tc_slow", "poll": 2 }))
    );
}

/// The reactor of the package, as a package load gives it to a scheduler,
/// with the library: its polling accumulators poll on their interval and the
/// reactor fires. The polls that panic and the poll that passes its limit do
/// not stop it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_rust_polling_accumulators_fire_their_reactor() {
    let Some(bytes) = fixture_dylib() else {
        eprintln!("Skipping: {FIXTURE} not built");
        return;
    };
    let (reactors, graph) = declared_by(&bytes);
    assert_eq!(reactors.len(), 1);
    let declared: Vec<(&str, &str, Option<&str>, Option<&str>)> = reactors[0]
        .accumulators
        .iter()
        .map(|a| {
            (
                a.name.as_str(),
                a.accumulator_type.as_str(),
                a.config.get("interval").map(String::as_str),
                a.config.get("timeout").map(String::as_str),
            )
        })
        .collect();
    assert_eq!(
        declared,
        vec![
            ("tc_rate", "polling", Some("5s"), None),
            ("tc_flaky", "polling", Some("5s"), None),
            ("tc_slow", "polling", Some("5s"), Some("1s")),
        ],
        "the package lists its polling accumulators with their interval"
    );

    // The manifest's accumulator settings make the intervals short.
    let overrides: Vec<AccumulatorConfig> = ["tc_rate", "tc_flaky", "tc_slow"]
        .iter()
        .map(|name| AccumulatorConfig {
            name: name.to_string(),
            accumulator_type: "polling".to_string(),
            config: [("interval", "100ms"), ("timeout", "300ms")]
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        })
        .collect();

    let library = Arc::new(LoadedGraphPlugin::load(&bytes).expect("load the fixture"));
    let scheduler = ComputationGraphScheduler::new(EndpointRegistry::new());
    dispatch_package_reactors_from_library(
        &reactors,
        &scheduler,
        &overrides,
        None,
        None,
        None,
        Some(&library),
    )
    .await
    .expect("the reactor loads");
    scheduler
        .load_graph(
            declaration_from_plugin(&graph, library.clone(), None).expect("the declaration"),
        )
        .await
        .expect("the graph loads");

    let reactor = || async {
        scheduler
            .list_reactors()
            .await
            .into_iter()
            .find(|r| r.name == REACTOR)
            .expect("the reactor is loaded")
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    // Enough fires that `tc_flaky` has panicked more than one time and the
    // first poll of `tc_slow` has passed its limit.
    while reactor().await.fires < 20 {
        assert!(
            Instant::now() < deadline,
            "the reactor fired {} time(s) in 30 s",
            reactor().await.fires
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let status = reactor().await;
    assert!(status.running, "{status:?}");
    assert_eq!(status.bound_graphs, vec!["tenant_code_polling_rs"]);
    scheduler.shutdown_all().await;
}

/// CLOACINA-T-1397: the manifest makes `tc_plain` a polling accumulator, and
/// the library has no poll function for it. The reactor is not loaded and
/// the graph has no declaration; each error names the package, the
/// accumulator and what is missing. Before, the reactor loaded and `tc_plain`
/// gave no value.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_polling_accumulator_with_no_poll_function_in_the_library_fails_the_load() {
    let Some(bytes) = fixture_dylib() else {
        eprintln!("Skipping: {FIXTURE} not built");
        return;
    };
    let (mut reactors, mut graph) = declared_by(&bytes);
    let plain = cloacina_workflow_plugin::AccumulatorDeclarationEntry {
        name: "tc_plain".to_string(),
        accumulator_type: "passthrough".to_string(),
        config: Default::default(),
    };
    reactors[0].accumulators.push(plain.clone());
    let overrides = [AccumulatorConfig {
        name: "tc_plain".to_string(),
        accumulator_type: "polling".to_string(),
        config: [("interval".to_string(), "100ms".to_string())]
            .into_iter()
            .collect(),
    }];
    let says_what_is_missing = |error: &str| {
        for part in [
            "'tenant-code-polling-rust'",
            "'tc_plain'",
            "has no poll function",
            "`#[polling_accumulator]`",
        ] {
            assert!(error.contains(part), "{part} is not in: {error}");
        }
    };

    let library = Arc::new(LoadedGraphPlugin::load(&bytes).expect("load the fixture"));
    let scheduler = ComputationGraphScheduler::new(EndpointRegistry::new());
    let error = dispatch_package_reactors_from_library(
        &reactors,
        &scheduler,
        &overrides,
        None,
        None,
        None,
        Some(&library),
    )
    .await
    .expect_err("tc_plain has no poll function");
    assert!(error.contains(&format!("'{REACTOR}'")), "{error}");
    says_what_is_missing(&error);
    assert!(
        scheduler.list_reactors().await.is_empty(),
        "the reactor is not loaded"
    );

    // The graph's own list, as a load gives it with the manifest applied.
    graph
        .accumulators
        .push(cloacina_workflow_plugin::AccumulatorDeclarationEntry {
            accumulator_type: "polling".to_string(),
            ..plain
        });
    let error = declaration_from_plugin(&graph, library, None)
        .err()
        .expect("tc_plain has no poll function");
    assert!(error.contains("'tenant_code_polling_rs'"), "{error}");
    says_what_is_missing(&error);
}
