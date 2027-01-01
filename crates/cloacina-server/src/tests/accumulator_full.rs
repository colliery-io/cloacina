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

//! What a sender sees when the accumulator of a reactor in the server process
//! (single trust) is full (CLOACINA-T-1383). The WebSocket waits for room. The
//! inject route waits 5 seconds and then answers 503. No path drops an event
//! with no error.

use super::*;

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use cloacina::computation_graph::packaging_bridge::PassthroughAccumulatorFactory;
use cloacina::computation_graph::scheduler::{
    AccumulatorDeclaration, ComputationGraphDeclaration, ComputationGraphScheduler,
    ReactorDeclaration,
};
use cloacina::computation_graph::types::GraphResult;
use cloacina::reactor::limits::ReactorLimits;
use cloacina::reactor::runtime::{InputStrategy, ReactionMode, ReactorHandle};
use futures_util::{SinkExt as _, StreamExt as _};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest as _};

const TENANT: &str = "public";
const REACTOR: &str = "t1383_rx";
const ACCUMULATOR: &str = "t1383_acc";

/// A server state whose reactor takes each event in turn, and the count of its
/// fires. The scheduler has no store, so the reactor writes no rows.
async fn state_with_reactor() -> (AppState, ReactorHandle, Arc<AtomicU32>) {
    let mut state = test_state().await;
    let registry = EndpointRegistry::requiring_tenants();
    state.endpoint_registry = registry.clone();
    // A queue at its limit takes no more boundaries: a paused reactor fills.
    state.graph_scheduler = Arc::new(ComputationGraphScheduler::new(registry).with_limits(
        ReactorLimits {
            queue_max_bytes: 1,
            ..ReactorLimits::OFF
        },
    ));
    let fires = Arc::new(AtomicU32::new(0));
    let counted = fires.clone();
    state
        .graph_scheduler
        .load_graph(ComputationGraphDeclaration {
            name: "t1383_graph".to_string(),
            accumulators: vec![AccumulatorDeclaration {
                name: ACCUMULATOR.to_string(),
                factory: Arc::new(PassthroughAccumulatorFactory),
            }],
            reactor: ReactorDeclaration {
                criteria: ReactionMode::WhenAny,
                strategy: InputStrategy::Sequential,
                graph_fn: Arc::new(move |_| {
                    let fires = counted.clone();
                    Box::pin(async move {
                        fires.fetch_add(1, Ordering::SeqCst);
                        GraphResult::completed(vec![])
                    })
                }),
                constructor: None,
            },
            tenant_id: Some(TENANT.to_string()),
            reactor_name: Some(REACTOR.to_string()),
            topology: None,
        })
        .await
        .expect("the graph loads");
    let handle = state
        .endpoint_registry
        .get_reactor_handle(REACTOR, scope())
        .await
        .expect("the reactor has a handle");
    (state, handle, fires)
}

fn scope() -> cloacina::reactor::endpoints::EndpointScope<'static> {
    cloacina::reactor::endpoints::EndpointScope::tenant(TENANT)
}

/// Sends events until the accumulator of the paused reactor has no room. Gives
/// how many it took.
async fn fill(state: &AppState) -> u32 {
    let mut taken = 0;
    while let Ok(sent) = tokio::time::timeout(
        Duration::from_millis(300),
        state
            .endpoint_registry
            .send_to_accumulator_waiting(ACCUMULATOR, scope(), b"0".to_vec()),
    )
    .await
    {
        sent.expect("the accumulator runs");
        taken += 1;
    }
    taken
}

async fn wait_for_fires(fires: &AtomicU32, count: u32) {
    for _ in 0..1500 {
        if fires.load(Ordering::SeqCst) >= count {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(fires.load(Ordering::SeqCst), count);
}

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Serves the routes on a free port and opens the socket of the accumulator.
async fn connect(state: &AppState, key: &str) -> Client {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app =
        build_router(state.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let mut request = format!("ws://127.0.0.1:{port}/v1/ws/accumulator/{ACCUMULATOR}")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {key}").parse().expect("a header"),
    );
    tokio_tungstenite::connect_async(request)
        .await
        .expect("the socket opens")
        .0
}

/// A burst of 5000 frames fires 5000 times: the server slows the client down.
/// Before, the first frame for a full channel closed the connection.
#[tokio::test]
#[serial]
async fn a_burst_over_the_websocket_fires_each_event() {
    let (state, _reactor, fires) = state_with_reactor().await;
    let key = create_tenant_api_key(&state, TENANT, "admin").await;
    let mut client = connect(&state, &key).await;
    for n in 0..5000 {
        client
            .send(Message::binary(n.to_string().into_bytes()))
            .await
            .expect("the connection stays open");
    }
    wait_for_fires(&fires, 5000).await;
    client.close(None).await.unwrap();
    state.graph_scheduler.shutdown_all().await;
}

/// A frame that waits for room does not hold an unload. The client gets the
/// close frame 4404.
#[tokio::test]
#[serial]
async fn an_unload_ends_a_websocket_frame_that_waits_for_room() {
    let (state, reactor, _fires) = state_with_reactor().await;
    let key = create_tenant_api_key(&state, TENANT, "admin").await;
    let mut client = connect(&state, &key).await;
    reactor.pause();
    fill(&state).await;
    client.send(Message::binary(b"1".to_vec())).await.unwrap();
    // The server holds the frame: it closes nothing and sends nothing.
    tokio::time::timeout(Duration::from_secs(1), client.next())
        .await
        .expect_err("the frame waits");

    state.graph_scheduler.shutdown_all().await;
    let closed = tokio::time::timeout(Duration::from_secs(10), client.next())
        .await
        .expect("the server answers");
    let Some(Ok(Message::Close(Some(frame)))) = closed else {
        panic!("not a close frame: {closed:?}");
    };
    assert_eq!(u16::from(frame.code), 4404);
}

/// An inject for a full accumulator gets 503 `accumulator_full`, and its event
/// does not fire. Before, the answer was 404 `accumulator_not_found`. With room
/// again, the accumulator takes the inject.
#[tokio::test]
#[serial]
async fn an_inject_for_a_full_accumulator_is_refused_with_503() {
    let (state, reactor, fires) = state_with_reactor().await;
    let key = create_tenant_api_key(&state, TENANT, "admin").await;
    let app = build_router(state.clone());
    let inject = || {
        axum::http::Request::builder()
            .method("POST")
            .uri(format!("/v1/health/accumulators/{ACCUMULATOR}/inject"))
            .header("Authorization", format!("Bearer {key}"))
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{"event":1}"#))
            .unwrap()
    };
    reactor.pause();
    let taken = fill(&state).await;

    let (status, body) = send_request(app.clone(), inject()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "accumulator_full", "{body}");

    reactor.resume();
    let (status, body) = send_request(app, inject()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    wait_for_fires(&fires, taken + 1).await;
    state.graph_scheduler.shutdown_all().await;
}
