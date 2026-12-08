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

//! The size limits of a reactor that runs in the server process (single
//! trust), through the router (CLOACINA-T-1380). The inject route refuses an
//! event over the value limit. It uses the same 413 as for a reactor on an
//! agent. The reactor list shows a state over the checkpoint maximum with the
//! same `checkpoint_over_max` detail.
//!
//! The test builds the scheduler as `run` builds it: with a database and with
//! limits. The tests need Postgres, like the other router tests of this crate.
//! Each test names its reactor for the run and deletes its rows.

use super::*;

use cloacina::computation_graph::InputCache;
use cloacina::computation_graph::limits::ReactorLimits;
use cloacina::computation_graph::packaging_bridge::PassthroughAccumulatorFactory;
use cloacina::computation_graph::reactor::{CompiledGraphFn, InputStrategy, ReactionCriteria};
use cloacina::computation_graph::scheduler::{
    AccumulatorDeclaration, ComputationGraphDeclaration, ComputationGraphScheduler,
    ReactorDeclaration,
};
use cloacina::computation_graph::types::GraphResult;
use cloacina::dal::unified::DAL;

const TENANT: &str = "public";

/// The names of one run. Thus the test reads no row of an earlier run.
struct Names {
    reactor: String,
    accumulator: String,
}

impl Names {
    fn of_this_run() -> Self {
        let run = uuid::Uuid::new_v4().simple().to_string();
        Self {
            reactor: format!("t1380_rx_{}", &run[..12]),
            accumulator: format!("t1380_acc_{}", &run[..12]),
        }
    }
}

/// A server state with no graph runner. Its scheduler keeps the state of its
/// reactors in the database and has `limits`. The state loads one graph of
/// [`TENANT`] with one passthrough accumulator.
async fn single_trust_state(limits: ReactorLimits, names: &Names) -> AppState {
    let mut state = test_state().await;
    let registry = EndpointRegistry::requiring_tenants();
    state.endpoint_registry = registry.clone();
    state.graph_scheduler = Arc::new(
        ComputationGraphScheduler::with_dal(registry, DAL::new(state.database.clone()))
            .with_limits(limits),
    );
    let graph_fn: CompiledGraphFn =
        Arc::new(|_cache: InputCache| Box::pin(async { GraphResult::completed(vec![]) }));
    state
        .graph_scheduler
        .load_graph(ComputationGraphDeclaration {
            name: format!("{}_graph", names.reactor),
            accumulators: vec![AccumulatorDeclaration {
                name: names.accumulator.clone(),
                factory: Arc::new(PassthroughAccumulatorFactory),
            }],
            reactor: ReactorDeclaration {
                criteria: ReactionCriteria::WhenAny,
                strategy: InputStrategy::Latest,
                graph_fn,
                constructor: None,
            },
            tenant_id: Some(TENANT.to_string()),
            reactor_name: Some(names.reactor.clone()),
            topology: None,
        })
        .await
        .expect("the graph loads");
    state
}

/// Stops the reactors and deletes the rows of the reactor of the run.
async fn clean_up(state: &AppState, names: &Names) {
    state.graph_scheduler.shutdown_all().await;
    let _ = DAL::new(state.database.clone())
        .checkpoint()
        .delete_graph_state(&names.reactor)
        .await;
}

fn get(uri: &str, key: &str) -> axum::http::Request<Body> {
    axum::http::Request::builder()
        .uri(uri)
        .header("Authorization", format!("Bearer {key}"))
        .body(Body::empty())
        .unwrap()
}

/// An inject of a JSON string: the event is `bytes` bytes of JSON text.
fn inject(names: &Names, key: &str, bytes: usize) -> axum::http::Request<Body> {
    let body = serde_json::json!({ "event": "x".repeat(bytes - 2) });
    axum::http::Request::builder()
        .method("POST")
        .uri(format!(
            "/v1/health/accumulators/{}/inject",
            names.accumulator
        ))
        .header("Authorization", format!("Bearer {key}"))
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// The health of the reactor of the run in `GET /v1/health/reactors`.
async fn listed_health(app: &Router, names: &Names, key: &str) -> serde_json::Value {
    let (status, body) = send_request(app.clone(), get("/v1/health/reactors", key)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|r| r["name"] == names.reactor.as_str())
        .unwrap_or_else(|| panic!("the reactor is not in the list: {body}"))["health"]
        .clone()
}

/// The health of the reactor, when `ready` accepts it within 10 seconds.
async fn health_when(
    what: &str,
    app: &Router,
    names: &Names,
    key: &str,
    ready: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    let mut health = serde_json::Value::Null;
    for _ in 0..200 {
        health = listed_health(app, names, key).await;
        if ready(&health) {
            return health;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("timed out: {what}; the health is {health}");
}

/// The value limit. The inject route of a server with single trust answers
/// 413 `accumulator_event_too_large` for an event over the limit. It takes an
/// event at the limit.
#[tokio::test]
#[serial]
async fn a_single_trust_inject_over_the_value_limit_is_refused_with_413() {
    let names = Names::of_this_run();
    let limits = ReactorLimits {
        value_max_bytes: 64,
        ..ReactorLimits::OFF
    };
    let state = single_trust_state(limits, &names).await;
    let key = create_tenant_api_key(&state, TENANT, "admin").await;
    let app = build_router(state.clone());

    let (status, body) = send_request(app.clone(), inject(&names, &key, 65)).await;
    let (at_limit, at_limit_body) = send_request(app.clone(), inject(&names, &key, 64)).await;
    clean_up(&state, &names).await;

    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(body["code"], "accumulator_event_too_large", "{body}");
    let message = body["error"].as_str().unwrap_or_default();
    assert!(
        message.contains("is 65 bytes; the limit is 64 bytes")
            && message.contains("--reactor-value-max-bytes"),
        "the message gives the size, the limit and the setting: {body}"
    );
    assert_eq!(at_limit, StatusCode::OK, "{at_limit_body}");
}

/// The checkpoint maximum. While the state of a reactor in the server process
/// is over it, the reactor list shows the reactor as `degraded`. The detail
/// is `checkpoint_over_max`, as for a reactor on an agent. The sizes are those
/// of the stored rows. When the state fits again, the detail goes away.
#[tokio::test]
#[serial]
async fn the_reactor_list_shows_an_in_process_state_over_the_checkpoint_maximum() {
    let names = Names::of_this_run();
    let limits = ReactorLimits {
        checkpoint_warn_bytes: 300,
        checkpoint_max_bytes: 600,
        ..ReactorLimits::OFF
    };
    let state = single_trust_state(limits, &names).await;
    let key = create_tenant_api_key(&state, TENANT, "admin").await;
    let app = build_router(state.clone());
    let over_max = |health: &serde_json::Value| health.get("checkpoint_over_max").is_some();

    // Within the maximum: no detail.
    let (status, body) = send_request(app.clone(), inject(&names, &key, 40)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let within = listed_health(&app, &names, &key).await;

    // Over the maximum.
    let (status, body) = send_request(app.clone(), inject(&names, &key, 2_000)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let over = health_when(
        "the state is over the maximum",
        &app,
        &names,
        &key,
        over_max,
    )
    .await;

    // It fits again.
    let (status, body) = send_request(app.clone(), inject(&names, &key, 50)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let after = health_when("the state fits again", &app, &names, &key, |h| !over_max(h)).await;
    clean_up(&state, &names).await;

    assert!(!over_max(&within), "{within}");
    assert_eq!(over["state"], "degraded", "{over}");
    assert_eq!(over["disconnected"], serde_json::json!([]), "{over}");
    let detail = &over["checkpoint_over_max"];
    assert_eq!(detail["max_bytes"], 600, "{over}");
    assert!(
        detail["bytes"].as_u64().unwrap_or_default() > 2_000,
        "{over}"
    );
    assert_eq!(
        detail["largest_accumulators"][0]["name"],
        names.accumulator.as_str(),
        "{over}"
    );
    assert_ne!(after["state"], "degraded", "{after}");
}
