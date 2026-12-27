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

/// What `/v1/status` reads. The listener starts before the compiler has its
/// registry, so that the status answers while the compiler waits for its
/// schema (CLOACINA-T-1626).
#[derive(Clone, Default)]
pub(crate) struct StatusSource(Arc<std::sync::RwLock<Phase>>);

/// Where the start of the compiler is.
#[derive(Clone, Default)]
enum Phase {
    /// The compiler has not opened its registry yet.
    #[default]
    Starting,
    /// The tenant schema does not exist. The compiler waits for it.
    SchemaMissing,
    /// The compiler builds: the status has the counts of the registry.
    Ready(PackageRegistry),
}

impl StatusSource {
    /// The tenant schema does not exist, and the compiler waits for it.
    pub(crate) fn schema_missing(&self) {
        self.set(Phase::SchemaMissing);
    }

    /// The compiler has its registry.
    pub(crate) fn ready(&self, registry: PackageRegistry) {
        self.set(Phase::Ready(registry));
    }

    fn set(&self, phase: Phase) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = phase;
    }

    fn phase(&self) -> Phase {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// The shared HTTP state. The status source serves `/v1/status`, and the
/// Prometheus handle renders `/metrics`. Both endpoints use one listener, so
/// the local service binds only one port. `--metrics-bind` moves `/metrics`
/// to its own listener (CLOACINA-T-1025).
#[derive(Clone)]
struct HttpState {
    source: StatusSource,
    /// The tenant whose packages this compiler builds: the schema of
    /// `--tenant-schema`, or `public`.
    tenant: String,
    metrics_handle: PrometheusHandle,
}

pub(crate) async fn serve(
    bind: SocketAddr,
    source: StatusSource,
    tenant: String,
    metrics_handle: PrometheusHandle,
    serve_metrics: bool,
    shutdown: CancellationToken,
) {
    let listener = match tokio::net::TcpListener::bind(bind).await {
        Ok(l) => l,
        Err(e) => {
            warn!(%e, %bind, "failed to bind compiler health endpoint");
            return;
        }
    };
    info!(%bind, "compiler health endpoint listening");
    serve_on(
        listener,
        source,
        tenant,
        metrics_handle,
        serve_metrics,
        shutdown,
    )
    .await;
}

/// The health listener on a socket that the caller bound.
async fn serve_on(
    listener: tokio::net::TcpListener,
    source: StatusSource,
    tenant: String,
    metrics_handle: PrometheusHandle,
    serve_metrics: bool,
    shutdown: CancellationToken,
) {
    let state = HttpState {
        source,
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
    let registry = match state.source.phase() {
        Phase::Starting => return Json(starting_body(&state.tenant)),
        Phase::SchemaMissing => return Json(schema_missing_body(&state.tenant)),
        Phase::Ready(registry) => registry,
    };
    match registry.build_queue_stats().await {
        Ok(stats) => Json(status_body(&state.tenant, &stats)),
        Err(e) => Json(serde_json::json!({
            "status": "degraded",
            "tenant": state.tenant,
            "error": format!("{}", e),
        })),
    }
}

/// The body of `/v1/status` before the compiler has its registry.
fn starting_body(tenant: &str) -> serde_json::Value {
    serde_json::json!({ "status": "starting", "tenant": tenant })
}

/// The body of `/v1/status` while the compiler waits for a tenant schema
/// that does not exist (CLOACINA-T-1626). It has no counts: the compiler
/// reads no table.
fn schema_missing_body(tenant: &str) -> serde_json::Value {
    serde_json::json!({
        "status": "waiting_for_schema",
        "tenant": tenant,
        "error": crate::schema_wait::missing_schema_message(tenant),
    })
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

    /// The body of `GET <path>` on `addr`, as JSON.
    async fn get_json(addr: SocketAddr, path: &str) -> serde_json::Value {
        let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
        let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.expect("read");
        let text = String::from_utf8_lossy(&response);
        let body = text.split("\r\n\r\n").nth(1).expect("a body");
        serde_json::from_str(body).expect("a JSON body")
    }

    /// CLOACINA-T-1626: the status route answers before the compiler has its
    /// registry, and shows a tenant schema that does not exist. `/health`
    /// stays `ok`. The test uses no database.
    #[tokio::test]
    async fn the_status_shows_a_missing_tenant_schema() {
        let handle = metrics_exporter_prometheus::PrometheusBuilder::new()
            .build_recorder()
            .handle();
        // The test binds the listener and gives it to the server
        // (CLOACINA-T-1688). A port that is found, released and bound again
        // can stay open in a child process that a different test starts in
        // between: the second bind then fails, and the request goes to a
        // socket that nobody accepts.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let source = StatusSource::default();
        let shutdown = CancellationToken::new();
        let server = tokio::spawn(serve_on(
            listener,
            source.clone(),
            "acme".to_string(),
            handle,
            false,
            shutdown.clone(),
        ));

        let body = get_json(addr, "/v1/status").await;
        assert_eq!(body["status"], "starting");
        assert_eq!(body["tenant"], "acme");

        source.schema_missing();
        let body = get_json(addr, "/v1/status").await;
        assert_eq!(body["status"], "waiting_for_schema");
        assert_eq!(body["tenant"], "acme");
        let error = body["error"].as_str().expect("an error text");
        assert!(
            error.contains("the schema 'acme' of --tenant-schema does not exist"),
            "{error}"
        );
        assert!(body.get("pending").is_none(), "no counts: {body}");
        assert_eq!(get_json(addr, "/health").await["status"], "ok");

        shutdown.cancel();
        server.await.expect("health listener task");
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
