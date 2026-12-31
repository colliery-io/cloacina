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

//! The shared state of the HTTP routes, and the keys that a start makes.

use std::sync::Arc;

use anyhow::Result;
use cloacina::security::SecurityConfig;

use super::Core;
use super::actuator::{ActuatorSetup, AgentLimits};
use super::auth::OidcSetup;
use super::database::PublicRunner;
use crate::{AppState, ServerRunConfig};

/// Builds the state that the HTTP routes share, from what the start made.
pub(crate) fn build_state(
    config: &ServerRunConfig,
    core: &Core,
    public: PublicRunner,
    tenant_runners: crate::tenant_runner_cache::TenantRunnerCache,
    oidc: OidcSetup,
    limits: AgentLimits,
    actuator: ActuatorSetup,
) -> AppState {
    AppState {
        database: core.admin_database.clone(),
        default_max_agents: limits.default_max_agents,
        initial_agents: limits.initial_agents,
        runner: Arc::new(public.runner),
        key_cache: actuator.key_cache,
        endpoint_registry: core.graphs.endpoint_registry.clone(),
        graph_scheduler: core.graphs.graph_scheduler.clone(),
        delivery_sink: core.substrate.delivery_sink.clone(),
        delivery_wake: core.substrate.delivery_wake.clone(),
        agent_registry: core.roster.agent_registry.clone(),
        fleet_coordinator: core.roster.fleet_coordinator.clone(),
        security_config: SecurityConfig {
            require_signatures: config.require_signatures,
            verification_org_id: config
                .verification_org_id
                .map(cloacina::UniversalUuid::from),
            ..SecurityConfig::default()
        },
        // CLOACINA-T-0916: DB-backed tickets — minted on any replica, redeemable
        // on any replica (single-use via atomic CAS). No session affinity.
        ws_tickets: Arc::new(crate::routes::auth::WsTicketStore::with_db(
            core.admin_database.clone(),
            std::time::Duration::from_secs(60),
        )),
        metrics_handle: core.metrics_handle.clone(),
        tenant_databases: core.graphs.tenant_database_cache.clone(),
        // CLOACINA-T-0580: the per-tenant runners. The size is a warning limit
        // (CLOACINA-T-1031), 256 by default; zero is read as 1.
        tenant_runners: Arc::new(tenant_runners),
        tenant_deletion_drain_timeout: config.tenant_deletion_drain_timeout,
        // Clamp to >=1 so the advertised interval matches the sweeper's
        // clamped cadence (the agent also clamps, but keep server-side parity).
        agent_heartbeat_interval_seconds: config.agent_heartbeat_interval_s.max(1),
        authz_table: Arc::new(crate::routes::authz::build_authz_table()),
        oidc: oidc.provider,
        oidc_policy: public.oidc_policy,
        oidc_login: oidc.login,
        ui_login_methods: crate::routes::login_methods::installed(),
        // CLOACINA-T-0923: local-login brute-force throttle (COLLIERY-I-0117 OQ-13).
        // Read once here; the counters themselves are DB rows, so a lockout is
        // enforced by every replica.
        login_throttle: crate::routes::local_auth::LoginThrottleConfig::from_env(),
        fleet_actuator: actuator.fleet_actuator,
        package_load_mode: core.plan.package_load_mode,
        tasks_run_in_process: config.execution_mode.tasks_run_in_process(),
        build_policy: actuator.build_policy,
        build_waits: Arc::default(),
    }
}

/// Makes the bootstrap admin key when no live platform admin key exists.
/// Then it seeds the demo tenant keys when the demo asks for them, and logs
/// the keys that have an unknown role.
///
/// # Errors
///
/// It gives an error when the read or the write of a key fails, or the write
/// of the bootstrap key file fails.
pub(crate) async fn bootstrap_keys(config: &ServerRunConfig, state: &AppState) -> Result<()> {
    // Bootstrap: create initial admin key if none exist
    crate::bootstrap_admin_key(state, &config.home, config.bootstrap_key.as_deref()).await?;

    // CLOACINA-T-0779: demo-only — seed deterministic tenant-SCOPED keys so the
    // demo can show tenant isolation (each key 403s the other tenant). Gated by
    // CLOACINA_DEMO_TENANT_KEYS; a no-op in normal deployments.
    crate::bootstrap_demo_tenant_keys(state).await?;

    // CLOACINA-T-1055: a key whose stored role is not one of the four holds
    // no permission. Name such keys at start, so an operator sees why a key
    // that worked before the upgrade is refused.
    crate::warn_keys_with_unknown_role(state).await;
    Ok(())
}
