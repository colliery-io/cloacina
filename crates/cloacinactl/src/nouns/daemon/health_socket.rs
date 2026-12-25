/*
 *  Copyright 2025-2026 Colliery Software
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

//! The health of the daemon: the shared state, the Unix socket listener and
//! the periodic log line.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

/// The health response on the Unix socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DaemonHealth {
    pub(crate) status: String,
    pub(crate) pid: u32,
    pub(crate) uptime_seconds: u64,
    pub(crate) database: DatabaseHealth,
    pub(crate) reconciler: ReconcilerHealth,
    pub(crate) active_workflows: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DatabaseHealth {
    pub(crate) connected: bool,
    pub(crate) backend: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ReconcilerHealth {
    pub(crate) packages_loaded: usize,
    pub(crate) last_run_at: Option<String>,
}

/// The state that the main loop of the daemon updates.
pub(crate) struct SharedDaemonState {
    pub(crate) start_time: Instant,
    pub(crate) packages_loaded: AtomicUsize,
    pub(crate) last_reconciliation: Mutex<Option<chrono::DateTime<chrono::Utc>>>,
}

impl SharedDaemonState {
    pub(crate) fn new() -> Self {
        Self {
            start_time: Instant::now(),
            packages_loaded: AtomicUsize::new(0),
            last_reconciliation: Mutex::new(None),
        }
    }

    pub(crate) fn set_packages_loaded(&self, count: usize) {
        self.packages_loaded.store(count, Ordering::Relaxed);
    }

    pub(crate) async fn set_last_reconciliation(&self, time: chrono::DateTime<chrono::Utc>) {
        *self.last_reconciliation.lock().await = Some(time);
    }
}

/// Make a health snapshot from a database query and the shared state.
pub(crate) async fn build_health(
    dal: &cloacina::dal::DAL,
    state: &SharedDaemonState,
    db_backend: &str,
) -> DaemonHealth {
    // Test DB connectivity
    let db_connected = dal
        .workflow_execution()
        .get_active_executions()
        .await
        .is_ok();

    // Count active workflows
    let active_workflows = dal
        .workflow_execution()
        .get_active_executions()
        .await
        .map(|v| v.len() as u64)
        .unwrap_or(0);

    let packages_loaded = state.packages_loaded.load(Ordering::Relaxed);
    let last_reconciliation = state.last_reconciliation.lock().await;
    let uptime = state.start_time.elapsed().as_secs();

    let status = if !db_connected {
        "unhealthy"
    } else {
        "healthy"
    };

    DaemonHealth {
        status: status.to_string(),
        pid: std::process::id(),
        uptime_seconds: uptime,
        database: DatabaseHealth {
            connected: db_connected,
            backend: db_backend.to_string(),
        },
        reconciler: ReconcilerHealth {
            packages_loaded,
            last_run_at: last_reconciliation.map(|t| t.to_rfc3339()),
        },
        active_workflows,
    }
}

/// Accept connections on a Unix domain socket and serve the health JSON.
///
/// Each connection gets the full JSON response, and then the function closes
/// it. A client sends no request: the connection is the request.
// Cognitive complexity 61 (limit 25), 12 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn run_health_socket(
    socket_path: PathBuf,
    dal: cloacina::dal::DAL,
    state: Arc<SharedDaemonState>,
    db_backend: String,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) {
    // Remove stale socket from a previous run
    if socket_path.exists() {
        warn!("Removing stale health socket at {}", socket_path.display());
        let _ = std::fs::remove_file(&socket_path);
    }

    let listener = match tokio::net::UnixListener::bind(&socket_path) {
        Ok(l) => {
            info!("Health socket listening at {}", socket_path.display());
            l
        }
        Err(e) => {
            warn!(
                "Failed to bind health socket at {}: {}",
                socket_path.display(),
                e
            );
            return;
        }
    };

    loop {
        tokio::select! {
            result = listener.accept() => {
                match result {
                    Ok((mut stream, _)) => {
                        let health = build_health(&dal, &state, &db_backend).await;
                        match serde_json::to_vec_pretty(&health) {
                            Ok(json) => {
                                let _ = stream.write_all(&json).await;
                                let _ = stream.shutdown().await;
                            }
                            Err(e) => {
                                debug!("Failed to serialize health: {}", e);
                            }
                        }
                    }
                    Err(e) => {
                        debug!("Failed to accept health connection: {}", e);
                    }
                }
            }
            _ = shutdown_rx.changed() => {
                debug!("Health socket shutting down");
                break;
            }
        }
    }

    // Cleanup socket file
    let _ = std::fs::remove_file(&socket_path);
    info!("Health socket removed");
}

/// Write a structured health log line at an interval.
pub(crate) async fn run_health_pulse(
    dal: cloacina::dal::DAL,
    state: Arc<SharedDaemonState>,
    db_backend: String,
    interval: Duration,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) {
    let mut ticker = tokio::time::interval(interval);
    // Skip the immediate first tick
    ticker.tick().await;

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let health = build_health(&dal, &state, &db_backend).await;
                info!(
                    target: "cloacina::health",
                    status = %health.status,
                    uptime_s = health.uptime_seconds,
                    db_connected = health.database.connected,
                    active_workflows = health.active_workflows,
                    packages_loaded = health.reconciler.packages_loaded,
                    "health pulse"
                );
            }
            _ = shutdown_rx.changed() => break,
        }
    }
}
