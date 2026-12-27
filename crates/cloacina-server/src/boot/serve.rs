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

//! The HTTP listeners of the server and its graceful shutdown.

use super::LOG_TARGET;
use std::sync::Arc;

use anyhow::{Context, Result};
use tracing::{info, warn};

use crate::{AppState, ServerRunConfig};

/// Serves the HTTP API on `bind`, and `/metrics` on `metrics_bind` when it
/// has a value, until SIGINT or SIGTERM. Then it stops the graph scheduler,
/// the runner of `public` and each tenant runner, in that order.
///
/// # Errors
///
/// It gives an error when a listener cannot bind, or when the server fails.
pub(crate) async fn serve(
    config: &ServerRunConfig,
    state: AppState,
    cors_layer: Option<tower_http::cors::CorsLayer>,
) -> Result<()> {
    // Keep references for shutdown
    let scheduler_for_shutdown = state.graph_scheduler.clone();
    let runner_for_shutdown = state.runner.clone();
    let tenant_runners_for_shutdown = state.tenant_runners.clone();

    // Build router; CORS (when enabled) wraps everything, including
    // preflight OPTIONS for the /v1 nest.
    let metrics_handle_for_listener = state.metrics_handle.clone();
    let app = crate::build_router_with(state, config.metrics_bind.is_none());
    let app = match cors_layer {
        Some(layer) => {
            info!(target: LOG_TARGET,
                "CORS enabled for origins: {:?}",
                config.cors.allowed_origins
            );
            app.layer(layer)
        }
        None => app,
    };

    let (listener, metrics_listener) = bind_listeners(config).await?;
    // The address of the listener, not of the config: with port 0 the
    // system chooses the port.
    let bound = listener.local_addr().unwrap_or(config.bind);
    log_routes(config, bound);

    // Shared shutdown signal — used by supervision loop and graceful shutdown.
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    // Supervision loop — auto-restart crashed accumulator/reactor tasks. The
    // runner started it in `set_graph_scheduler` (CLOACINA-T-1227); this call
    // does nothing while it runs. `shutdown_all` stops it.
    scheduler_for_shutdown
        .ensure_supervision(cloacina::computation_graph::scheduler::SUPERVISION_INTERVAL);

    if let Some(listener) = metrics_listener {
        spawn_metrics_listener(listener, metrics_handle_for_listener, shutdown_rx.clone());
    }

    let scheduler_handle = {
        let scheduler = scheduler_for_shutdown.clone();
        let mut rx = shutdown_rx; // move, not clone — only consumer
        tokio::spawn(async move {
            let _ = rx.changed().await;
            info!(target: LOG_TARGET, "Shutting down graph scheduler...");
            scheduler.shutdown_all().await;
            info!(target: LOG_TARGET, "Computation graph scheduler shutdown complete");
        })
    };

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(graceful_shutdown(
        shutdown_tx,
        scheduler_handle,
        runner_for_shutdown,
        tenant_runners_for_shutdown,
    ))
    .await
    .context("Server error")?;

    info!(target: LOG_TARGET, "API server shutdown complete");
    Ok(())
}

/// Binds the listener of the API and, when `metrics_bind` has a value, the
/// listener of `/metrics`.
async fn bind_listeners(
    config: &ServerRunConfig,
) -> Result<(tokio::net::TcpListener, Option<tokio::net::TcpListener>)> {
    // Start server with graceful shutdown
    // Start server with graceful shutdown
    let listener = tokio::net::TcpListener::bind(config.bind)
        .await
        .with_context(|| format!("Failed to bind to {}", config.bind))?;
    // CLOACINA-T-1025: the metrics listener binds before the server reports
    // itself running, so a bad `--metrics-bind` fails start-up.
    let metrics_listener = match config.metrics_bind {
        Some(addr) => Some(
            tokio::net::TcpListener::bind(addr)
                .await
                .with_context(|| format!("Failed to bind the metrics listener to {}", addr))?,
        ),
        None => None,
    };
    Ok((listener, metrics_listener))
}

/// Logs the address of the server and its main routes.
// Cognitive complexity 72 (limit 25), 2 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
fn log_routes(config: &ServerRunConfig, bound: std::net::SocketAddr) {
    info!(target: LOG_TARGET, "");
    info!(target: LOG_TARGET, "API server is running on http://{}", bound);
    info!(target: LOG_TARGET, "  GET  /health     — liveness check");
    info!(target: LOG_TARGET, "  GET  /ready      — readiness check");
    match config.metrics_bind {
        Some(addr) => info!(target: LOG_TARGET,
            "  GET  /metrics    — Prometheus metrics, only on http://{}",
            addr
        ),
        None => info!(target: LOG_TARGET, "  GET  /metrics    — Prometheus metrics"),
    }
    info!(target: LOG_TARGET, "  POST /v1/auth/keys      — create API key (auth required)");
    info!(target: LOG_TARGET, "  GET  /v1/auth/keys      — list API keys (auth required)");
    info!(target: LOG_TARGET, "  DEL  /v1/auth/keys/:id  — revoke key (auth required)");
    info!(target: LOG_TARGET, "");
}

/// Serves `/metrics` on its own listener until the shutdown channel changes.
fn spawn_metrics_listener(
    listener: tokio::net::TcpListener,
    metrics_handle: metrics_exporter_prometheus::PrometheusHandle,
    mut rx: tokio::sync::watch::Receiver<bool>,
) {
    let router = crate::metrics_router(metrics_handle);
    tokio::spawn(async move {
        let served = axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = rx.changed().await;
            })
            .await;
        if let Err(e) = served {
            warn!(target: LOG_TARGET, "metrics listener exited with error: {}", e);
        }
    });
}

/// Waits for SIGINT or SIGTERM. Then it stops the graph scheduler, the runner
/// of `public` (for at most 30 s) and each tenant runner, in that order.
// Cognitive complexity 65 (limit 25), 9 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn graceful_shutdown(
    shutdown_tx: tokio::sync::watch::Sender<bool>,
    scheduler_handle: tokio::task::JoinHandle<()>,
    runner_for_shutdown: Arc<cloacina::runner::DefaultRunner>,
    tenant_runners_for_shutdown: Arc<crate::tenant_runner_cache::TenantRunnerCache>,
) {
    crate::shutdown_signal().await;
    // Signal the graph scheduler to shut down first
    let _ = shutdown_tx.send(true);
    // Wait for graph scheduler to finish flushing/persisting
    let _ = scheduler_handle.await;
    // Shut down the workflow runner (scheduler loop, executor, stale claim sweeper)
    info!(target: LOG_TARGET, "Shutting down workflow runner...");
    match tokio::time::timeout(
        std::time::Duration::from_secs(30),
        runner_for_shutdown.shutdown(),
    )
    .await
    {
        Ok(Ok(())) => info!(target: LOG_TARGET, "Workflow runner shutdown complete"),
        Ok(Err(e)) => warn!(target: LOG_TARGET, "Workflow runner shutdown error: {}", e),
        Err(_) => warn!(target: LOG_TARGET, "Workflow runner shutdown timed out after 30s"),
    }
    // CLOACINA-T-0580: shut down every cached per-tenant runner.
    info!(target: LOG_TARGET, "Shutting down tenant runner cache...");
    let results = tenant_runners_for_shutdown.shutdown_all().await;
    let total = results.len();
    let failed = results.values().filter(|r| r.is_err()).count();
    if failed == 0 {
        info!(target: LOG_TARGET,
            tenant_runners = total,
            "Tenant runner cache shutdown complete"
        );
    } else {
        warn!(target: LOG_TARGET,
            tenant_runners = total,
            failed, "Tenant runner cache shutdown completed with errors"
        );
        for (tenant, result) in results {
            if let Err(e) = result {
                warn!(target: LOG_TARGET, tenant_id = %tenant, error = %e, "tenant runner shutdown failed");
            }
        }
    }
}
