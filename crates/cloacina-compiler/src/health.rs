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

//! The local HTTP endpoints `/health`, `/v1/status` and `/metrics`.
//! `cloacinactl compiler status` and `health` read them.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{Json, Router, extract::State, routing::get};
use cloacina::dal::unified::workflow_registry_storage::UnifiedRegistryStorage;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use metrics_exporter_prometheus::PrometheusHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

type PackageRegistry = Arc<WorkflowRegistryImpl<UnifiedRegistryStorage>>;

/// The shared HTTP state. The registry serves `/v1/status`, and the
/// Prometheus handle renders `/metrics`. Both endpoints use one listener, so
/// the local service binds only one port. `--metrics-bind` moves `/metrics`
/// to its own listener (CLOACINA-T-1025).
#[derive(Clone)]
struct HttpState {
    registry: PackageRegistry,
    /// The tenant whose packages this compiler builds: the schema of
    /// `--tenant-schema`, or `public`.
    tenant: String,
    metrics_handle: PrometheusHandle,
}

// Cognitive complexity 27 (limit 25), 6 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn serve(
    bind: SocketAddr,
    registry: PackageRegistry,
    tenant: String,
    metrics_handle: PrometheusHandle,
    serve_metrics: bool,
    shutdown: CancellationToken,
) {
    let state = HttpState {
        registry,
        tenant,
        metrics_handle,
    };
    let mut app = Router::new()
        .route("/health", get(health))
        .route("/v1/status", get(status));
    if serve_metrics {
        app = app.route("/metrics", get(metrics));
    }
    let app = app.with_state(state);

    let listener = match tokio::net::TcpListener::bind(bind).await {
        Ok(l) => l,
        Err(e) => {
            warn!(%e, %bind, "failed to bind compiler health endpoint");
            return;
        }
    };
    info!(%bind, "compiler health endpoint listening");

    let shutdown_fut = async move {
        shutdown.cancelled().await;
    };

    if let Err(e) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_fut)
        .await
    {
        warn!(%e, "compiler health endpoint exited with error");
    }
}

/// The metrics listener (`--metrics-bind`): `/metrics` and nothing else.
pub(crate) async fn serve_metrics(
    bind: SocketAddr,
    metrics_handle: PrometheusHandle,
    shutdown: CancellationToken,
) {
    let listener = match tokio::net::TcpListener::bind(bind).await {
        Ok(l) => l,
        Err(e) => {
            warn!(%e, %bind, "failed to bind compiler metrics endpoint");
            return;
        }
    };
    info!(%bind, "compiler metrics endpoint listening");
    serve_metrics_on(listener, metrics_handle, shutdown).await;
}

async fn serve_metrics_on(
    listener: tokio::net::TcpListener,
    metrics_handle: PrometheusHandle,
    shutdown: CancellationToken,
) {
    let app = Router::new().route(
        "/metrics",
        get(move || {
            let handle = metrics_handle.clone();
            async move { render_metrics(&handle) }
        }),
    );
    let shutdown_fut = async move {
        shutdown.cancelled().await;
    };
    if let Err(e) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_fut)
        .await
    {
        warn!(%e, "compiler metrics endpoint exited with error");
    }
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

async fn status(State(state): State<HttpState>) -> Json<serde_json::Value> {
    match state.registry.build_queue_stats().await {
        Ok(stats) => Json(status_body(&state.tenant, &stats)),
        Err(e) => Json(serde_json::json!({
            "status": "degraded",
            "tenant": state.tenant,
            "error": format!("{}", e),
        })),
    }
}

/// The body of `/v1/status`. The counts are of the packages of `tenant`
/// only: a compiler builds the packages of one tenant (CLOACINA-T-1612).
fn status_body(
    tenant: &str,
    stats: &cloacina::registry::workflow_registry::BuildQueueStats,
) -> serde_json::Value {
    serde_json::json!({
        "status": "ok",
        "tenant": tenant,
        "pending": stats.pending,
        "building": stats.building,
        // CLOACINA-T-1074: packages in service with no metadata document.
        "undescribed": stats.undescribed,
        "last_success_at": stats.last_success_at.map(|t| t.to_rfc3339()),
        "last_failure_at": stats.last_failure_at.map(|t| t.to_rfc3339()),
        "heartbeat_at": stats.heartbeat_at.map(|t| t.to_rfc3339()),
    })
}

/// GET /metrics: the Prometheus text exposition. It is the same as the
/// `cloacina-server` endpoint. It is public (no auth), so a Prometheus
/// scraper can poll it with no credentials.
async fn metrics(State(state): State<HttpState>) -> axum::response::Response {
    render_metrics(&state.metrics_handle)
}

fn render_metrics(handle: &PrometheusHandle) -> axum::response::Response {
    use axum::response::IntoResponse;
    let body = handle.render();
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4",
        )],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Send one HTTP/1.1 GET over a plain socket, and return the status line.
    async fn get_status_line(addr: SocketAddr, path: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
        let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.expect("read");
        String::from_utf8_lossy(&response)
            .lines()
            .next()
            .unwrap_or("")
            .to_string()
    }

    /// CLOACINA-T-1612: the status names the tenant of the counts.
    #[test]
    fn the_status_names_the_tenant_of_its_counts() {
        let stats = cloacina::registry::workflow_registry::BuildQueueStats {
            pending: 2,
            building: 1,
            undescribed: 0,
            interface_due: 0,
            last_success_at: None,
            last_failure_at: None,
            heartbeat_at: None,
        };
        let body = status_body("acme", &stats);
        assert_eq!(body["tenant"], "acme");
        assert_eq!(body["pending"], 2);
        assert_eq!(body["building"], 1);
    }

    /// CLOACINA-T-1025: the metrics listener serves `/metrics`. It answers 404
    /// for the routes of the health listener. The test uses no database.
    #[tokio::test]
    async fn metrics_listener_serves_only_metrics() {
        let handle = metrics_exporter_prometheus::PrometheusBuilder::new()
            .build_recorder()
            .handle();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let shutdown = CancellationToken::new();
        let server = tokio::spawn(serve_metrics_on(listener, handle, shutdown.clone()));

        assert!(get_status_line(addr, "/metrics").await.contains(" 200 "));
        assert!(get_status_line(addr, "/health").await.contains(" 404 "));
        assert!(get_status_line(addr, "/v1/status").await.contains(" 404 "));

        shutdown.cancel();
        server.await.expect("metrics listener task");
    }
}
