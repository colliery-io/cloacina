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

//! The background loops of the server that are not part of the fleet: alert
//! delivery, operational metrics, retention, the tenant runners, and the
//! tenants file.

use anyhow::Result;

use super::Core;
use crate::{AppState, ServerRunConfig};

/// Starts the alert webhook sender when `main` installed its settings.
///
/// # Errors
///
/// It gives an error when the sender cannot start.
pub(crate) fn spawn_alerts(core: &Core) -> Result<()> {
    // CLOACINA-T-1024: alert webhook for finished runs. Off unless `main`
    // gave settings with `alerts::install`. The sender reads the notice rows
    // that the engine writes when a run ends, in each tenant schema.
    if let Some(alert_config) = crate::alerts::installed() {
        crate::alerts::spawn(
            alert_config.clone(),
            core.admin_database.clone(),
            core.reactive.tenant_database_cache.clone(),
            core.substrate.shutdown_rx.clone(),
        )
        .map_err(|e| anyhow::anyhow!(e))?;
    }
    Ok(())
}

/// Starts the operational-metrics publisher, the retention loop and the
/// loop that starts a runner for each tenant.
pub(crate) fn spawn_background_loops(config: &ServerRunConfig, core: &Core, state: &AppState) {
    let substrate_shutdown_rx = &core.substrate.shutdown_rx;
    // Operational-metrics publisher (CLOACINA-T-0718): pushes server/compiler/
    // fleet/reconciler snapshots to a subscribed Operations UI over the WS
    // substrate (direct sink push, not the durable outbox). No-op when nothing
    // is subscribed.
    crate::ops_metrics::spawn(state.clone(), substrate_shutdown_rx.clone());

    // Retention (CLOACINA-T-1023): removes finished runs and acked outbox rows
    // past their periods, per schema, on one replica per tick.
    crate::retention::spawn(
        state.clone(),
        config.retention,
        substrate_shutdown_rx.clone(),
    );

    // Tenant runners (CLOACINA-T-1031): a runner for every tenant schema, at
    // start and then on a pass, so a tenant's schedules fire with no call for
    // that tenant. Each replica holds its own runners.
    crate::tenant_runner_cache::spawn(state.clone(), substrate_shutdown_rx.clone());
}

/// Reads and applies the tenants file when the operator sets one, and starts
/// its poll.
///
/// # Errors
///
/// It gives an error when the read of the file fails. A file that is not
/// valid does not stop the start.
pub(crate) async fn start_tenants_file(core: &Core, state: &AppState) -> Result<()> {
    let substrate_shutdown_rx = &core.substrate.shutdown_rx;
    // CLOACINA-T-1515: the tenants file. After the migrations and before
    // the server listens: the server reads the file once, applies it if it
    // is valid, and then reads it on each poll. A file that cannot be read
    // stops the start; a file that is not valid does not.
    if let Some(config) = crate::tenants_file::watch::configured() {
        crate::tenants_file::watch::start(
            state.clone(),
            config.clone(),
            substrate_shutdown_rx.clone(),
        )
        .await?;
    }
    Ok(())
}
