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

//! The fleet actuator of the server, with the agent limits, the settings of
//! the per-tenant compilers, and the key cache that the actuator clears.

use super::LOG_TARGET;
use std::sync::Arc;

use anyhow::Result;
use cloacina::database::Database;
use tracing::{info, warn};

use crate::ServerRunConfig;

/// The agent limits of new tenants, from the environment.
#[derive(Clone, Copy)]
pub(crate) struct AgentLimits {
    /// The platform-wide default limit of agents of a tenant.
    pub(crate) default_max_agents: u32,
    /// The agents to provision for a new tenant.
    pub(crate) initial_agents: u32,
}

/// Reads the agent limits from `CLOACINA_DEFAULT_MAX_AGENTS` and
/// `CLOACINA_INITIAL_AGENTS`. A value that does not parse gives the default.
pub(crate) fn agent_limits_from_env() -> AgentLimits {
    // CLOACINA-T-0808: platform-wide default agent-capacity limit. Per-tenant
    // exceptions live in `agent_capacity_limits`; this is the fallback. Default 4.
    let default_max_agents = std::env::var("CLOACINA_DEFAULT_MAX_AGENTS")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(4);

    // CLOACINA-T-0812: initial agent(s) auto-provisioned on tenant create. The
    // create-tenant handler clamps this to `default_max_agents` and writes the
    // result as the new tenant's `desired_count` (best-effort). Default 1; `0`
    // disables auto-provision.
    let initial_agents = std::env::var("CLOACINA_INITIAL_AGENTS")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1);
    AgentLimits {
        default_max_agents,
        initial_agents,
    }
}

/// The fleet actuator and what the start made with it.
pub(crate) struct ActuatorSetup {
    /// The fleet actuator. Its kind is `none` when actuation is off.
    pub(crate) fleet_actuator: Arc<dyn crate::actuator::FleetActuator>,
    /// The cache of API keys that a revocation notice clears.
    pub(crate) key_cache: Arc<crate::routes::auth::KeyCache>,
    /// The caps that the server checks each upload against, when per-tenant
    /// compilers are on.
    pub(crate) build_policy: Option<cloacina::cloacina_workflow_plugin::BuildPolicy>,
}

/// Builds the fleet actuator and runs its start checks. The actuator fails
/// closed: a setting that is not usable stops the start.
///
/// # Errors
///
/// It gives an error when the per-tenant compiler settings or the agent log
/// format are not valid. It gives an error when the actuator refuses to
/// start or fails its start check.
pub(crate) async fn start_actuator(
    config: &ServerRunConfig,
    admin_database: &Database,
) -> Result<ActuatorSetup> {
    // CLOACINA-T-0810: build the fleet actuator, FAIL CLOSED (REQ-008). A
    // misconfigured/unsafe actuator must refuse to start the server — never
    // silently scale the wrong substrate. `CLOACINA_FLEET_ACTUATOR` selects it
    // (default `none` = actuation off); the substrate guard validates the choice
    // against the detected host (refuses Docker-on-Kubernetes, refuses with no
    // Docker socket).
    let actuator_kind = crate::actuator::guard::actuator_kind_from_env();
    // CLOACINA-T-1769: a namespace prefix that cannot be used stops the start.
    crate::actuator::namespaces::namespace_prefix_from_env()
        .map_err(|e| anyhow::anyhow!("FATAL: {e}"))?;
    // CLOACINA-T-1034: the settings of the per-tenant compilers. Off unless
    // CLOACINA_TENANT_COMPILERS is true. A value that cannot be used stops the
    // start, as a bad actuator does.
    let tenant_compilers =
        crate::actuator::compiler::CompilerSettings::from_env(&config.database_url)
            .map_err(|e| anyhow::anyhow!("FATAL: per-tenant compiler settings: {e}"))?
            // CLOACINA-T-1781: the builds check the authors as the server does.
            .map(|settings| crate::actuator::compiler::CompilerSettings {
                security: config.security(),
                ..settings
            });
    // CLOACINA-T-1411: the build cache `sccache` only with single trust.
    if let Some(settings) = &tenant_compilers {
        settings
            .check_trust(config.execution_mode.single_trust)
            .map_err(|e| anyhow::anyhow!("FATAL: per-tenant compiler settings: {e}"))?;
    }
    // CLOACINA-T-1485: the caps an upload is checked against. The settings
    // were checked already; an error here stops the start all the same.
    let build_policy = tenant_compilers
        .as_ref()
        .map(|s| s.build_policy())
        .transpose()
        .map_err(|e| anyhow::anyhow!("FATAL: per-tenant compiler settings: {e}"))?;
    // CLOACINA-T-1101: the log format of the agents the actuator starts. A
    // value that is not `text` or `json` stops the start, whatever the
    // actuator.
    let agent_log_format =
        crate::actuator::agent_log_format_from_env().map_err(|e| anyhow::anyhow!("FATAL: {e}"))?;
    // CLOACINA-T-1095: a key revoked on any server (a tenant delete) clears
    // the key cache of this one when the notice arrives. Made before the
    // actuator, which sends the notice when it revokes agent keys
    // (CLOACINA-T-1083).
    let key_cache = Arc::new(crate::routes::auth::KeyCache::default_cache());
    let key_notice: Arc<dyn crate::actuator::KeyRevocationNotice> = Arc::new(
        crate::routes::auth::DbKeyRevocationNotice::new(admin_database.clone(), key_cache.clone()),
    );
    let fleet_actuator = crate::actuator::guard::build_actuator(
        &actuator_kind,
        &crate::actuator::guard::HostSubstrate,
        admin_database.clone(),
        tenant_compilers,
        agent_log_format,
        Some(key_notice),
    )
    .await
    .map_err(|e| {
        anyhow::anyhow!(
            "FATAL: fleet actuator (CLOACINA_FLEET_ACTUATOR={actuator_kind}) refused to start \
             — {e}. Set CLOACINA_FLEET_ACTUATOR to a valid, safe value (none | docker | kubernetes) or fix \
             the substrate. The server will not start with a misconfigured actuator."
        )
    })?;
    // CLOACINA-T-1069: the actuator's start checks. With the Kubernetes
    // actuator and its agent NetworkPolicy on, a server that cannot write the
    // policy does not start.
    fleet_actuator.preflight().await.map_err(|e| {
        anyhow::anyhow!(
            "FATAL: fleet actuator (CLOACINA_FLEET_ACTUATOR={actuator_kind}) start check \
             failed — {e}"
        )
    })?;
    info!(target: LOG_TARGET,
        actuator = %fleet_actuator.kind(),
        "fleet actuator initialized"
    );
    // CLOACINA-T-1075: with no single trust every task waits for an agent.
    // With no actuator only agents that register themselves can take it.
    if !config.execution_mode.single_trust && fleet_actuator.kind() == "none" {
        warn!(target: LOG_TARGET,
            "no fleet actuator (CLOACINA_FLEET_ACTUATOR=none): packaged work waits for agents \
             that register themselves, for example from the cloacina-agent chart"
        );
    }
    warn_docker_single_user(fleet_actuator.as_ref(), admin_database).await;
    Ok(ActuatorSetup {
        fleet_actuator,
        key_cache,
        build_policy,
    })
}

/// Logs a warning when the Docker actuator serves more than one tenant.
/// The server still starts.
async fn warn_docker_single_user(
    fleet_actuator: &dyn crate::actuator::FleetActuator,
    admin_database: &Database,
) {
    // CLOACINA-T-1133: the Docker actuator is for one user only. With more
    // than one tenant (`public` and the tenant schemas) the start logs a
    // warning; the server still starts.
    if fleet_actuator.kind() == "docker" {
        match cloacina::database::DatabaseAdmin::new(admin_database.clone())
            .list_migrated_tenant_schemas()
            .await
        {
            Ok(schemas) => {
                if let Some(warning) = crate::actuator::guard::docker_single_user_warning(
                    fleet_actuator.kind(),
                    schemas.len() + 1,
                ) {
                    warn!(target: LOG_TARGET, "{warning}");
                }
            }
            Err(e) => warn!(target: LOG_TARGET,
                error = %e,
                "the Docker fleet actuator is for one user only; the tenant count could not be read"
            ),
        }
    }
}
