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

//! Pluggable fleet actuator (CLOACINA-T-0810, COLLIERY-I-0126).
//!
//! The server (CLOACINA-T-0809) owns the `desired_count` of each tenant. The
//! **actuator** makes the *actual* count agree with the *desired* count. It
//! starts and stops `cloacina-agent` runtimes.
//!
//! There are two substrates. The
//! Docker actuator is for development (see [`docker`]). The Kubernetes
//! actuator is for production (see [`kubernetes`], CLOACINA-T-0814). It scales
//! an agent `Deployment` for each tenant in the tenant's own namespace.
//!
//! The operator selects the substrate explicitly. The [`guard`] module checks
//! the selection at start and fails closed (REQ-008). An actuator with a bad
//! configuration REFUSES to start. It never scales the wrong thing silently.

pub mod build_waits;
pub mod builds;
pub mod compiler;
pub mod deployment;
pub mod docker;
pub mod docker_host;
#[cfg(test)]
mod fake_daemon;
pub mod guard;
pub mod kubernetes;
pub mod namespaces;
pub mod settings;

use async_trait::async_trait;
use cloacina::task_logs::LogFormat;

/// The server setting for the log format of the agents that the actuator
/// starts (CLOACINA-T-1101). An agent reads a variable of the same name. The
/// actuator sets that variable on each agent that it starts.
pub const AGENT_LOG_FORMAT_ENV: &str = "CLOACINA_AGENT_LOG_FORMAT";

/// The log format of the agents that the actuator starts, from the server's
/// environment ([`AGENT_LOG_FORMAT_ENV`]): `text` or `json`. When the variable
/// has no value or is empty, the format is `text`. Another value is an error,
/// and the server must not start with it.
///
/// # Errors
///
/// Returns a message when the variable has a value that is not `text` or `json`.
pub fn agent_log_format_from_env() -> Result<LogFormat, String> {
    agent_log_format_from(std::env::var(AGENT_LOG_FORMAT_ENV).ok().as_deref())
}

/// [`agent_log_format_from_env`] for a given value. Thus tests need no process
/// environment.
///
/// # Errors
///
/// Returns a message, named after the variable, when `raw` is not a log format.
pub fn agent_log_format_from(raw: Option<&str>) -> Result<LogFormat, String> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(LogFormat::default()),
        Some(value) => value
            .parse::<LogFormat>()
            .map_err(|e| format!("{AGENT_LOG_FORMAT_ENV}: {e}")),
    }
}

/// The value of [`AGENT_LOG_FORMAT_ENV`] for an agent that the actuator
/// starts. `None` for `text`, the agent's own default. Then the environment of
/// the agent does not change from before the setting, and an upgrade rolls no
/// pod.
pub fn agent_log_format_env_value(format: LogFormat) -> Option<&'static str> {
    match format {
        LogFormat::Text => None,
        LogFormat::Json => Some("json"),
    }
}

/// The expiry and rotation rule of the agent keys that the Kubernetes actuator
/// mints (CLOACINA-T-1083). A key expires `lifetime` after the actuator mints
/// it. When less than `rotate_before` remains, the key is no longer live for
/// the actuator. The next reconcile then mints a new key for the Secret, and
/// the running agents renew their own (CLOACINA-T-1488). Docker actuator keys have no expiry, because the Docker actuator
/// is for one user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentKeyExpiry {
    /// How long a key lives after the actuator mints it.
    pub lifetime: chrono::Duration,
    /// The time left at which the actuator replaces a key.
    pub rotate_before: chrono::Duration,
}

impl AgentKeyExpiry {
    /// The default lifetime of an agent key, in days.
    pub const DEFAULT_LIFETIME_DAYS: u32 = 30;
    /// The default number of days left at which the actuator rotates an agent key.
    pub const DEFAULT_ROTATE_DAYS: u32 = 10;

    /// The rule from the server settings. The rotation window must be at least a
    /// day and shorter than the lifetime. Otherwise each key is due at once.
    ///
    /// # Errors
    ///
    /// Returns a message when `rotate_days` is zero, or is not less than
    /// `lifetime_days`.
    pub fn from_days(lifetime_days: u32, rotate_days: u32) -> Result<Self, String> {
        if rotate_days == 0 {
            return Err("--agent-key-rotate-days must be at least 1".to_string());
        }
        if rotate_days >= lifetime_days {
            return Err(format!(
                "--agent-key-rotate-days ({rotate_days}) must be less than \
                 --agent-key-lifetime-days ({lifetime_days})"
            ));
        }
        Ok(Self {
            lifetime: chrono::Duration::days(i64::from(lifetime_days)),
            rotate_before: chrono::Duration::days(i64::from(rotate_days)),
        })
    }

    /// The expiry of a key that the actuator mints at `now`.
    pub fn expires_at(&self, now: chrono::DateTime<chrono::Utc>) -> chrono::DateTime<chrono::Utc> {
        now + self.lifetime
    }

    /// True when the actuator must replace a key that expires at `expires_at` now:
    /// less than `rotate_before` remains. A key with no expiry is not due.
    pub fn is_due(
        &self,
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        expires_at.is_some_and(|at| at - now < self.rotate_before)
    }
}

impl Default for AgentKeyExpiry {
    fn default() -> Self {
        Self::from_days(Self::DEFAULT_LIFETIME_DAYS, Self::DEFAULT_ROTATE_DAYS)
            .expect("the default agent key expiry is valid")
    }
}

static AGENT_KEY_EXPIRY: std::sync::OnceLock<AgentKeyExpiry> = std::sync::OnceLock::new();

/// Sets the agent key expiry rule from the server settings. The server calls
/// it once at start, before it builds the actuator. A second call keeps the
/// first value.
pub fn set_agent_key_expiry(expiry: AgentKeyExpiry) {
    let _ = AGENT_KEY_EXPIRY.set(expiry);
}

/// The agent key expiry rule: the server setting, or the default.
pub fn agent_key_expiry() -> AgentKeyExpiry {
    AGENT_KEY_EXPIRY.get().copied().unwrap_or_default()
}

/// Tells each server that an actuator revoked keys, so that each server clears
/// its key cache (CLOACINA-T-1128). The actuator sends it after it revokes
/// agent keys.
#[async_trait]
pub trait KeyRevocationNotice: Send + Sync {
    /// Tells each server that the actuator revoked agent keys.
    async fn announce(&self);
}

/// What one [`FleetActuator::reconcile`] pass did for one tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReconcileOutcome {
    /// The agent runtimes that this pass started.
    pub spawned: u32,
    /// The agent runtimes that this pass stopped.
    pub stopped: u32,
    /// The agent runtimes that run for the tenant *after* this pass.
    pub running: u32,
}

/// The errors that an actuator gives during a reconcile.
#[derive(Debug)]
pub enum ActuatorError {
    /// The container substrate (Docker daemon or engine API) failed.
    Substrate(String),
    /// The actuator could not mint the agent key of the tenant.
    KeyMint(String),
    /// The actuator could not read the agent pools of the tenant. The reconcile
    /// stops. It must not use the defaults instead, because they resize the
    /// agents.
    Settings(String),
    /// The build of a package cannot start because of the package: its
    /// `[metadata.build]` is over a cap of the server now (CLOACINA-T-1485).
    /// The row fails with this reason; nothing tries it again.
    BuildRefused(String),
    /// The namespace of the tenant belongs to a different deployment
    /// (CLOACINA-T-1769). The text names the namespace and what the operator can
    /// do. The actuator changed nothing.
    NamespaceTaken(String),
}

impl std::fmt::Display for ActuatorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ActuatorError::Substrate(m) => write!(f, "container substrate error: {m}"),
            ActuatorError::KeyMint(m) => write!(f, "agent-key mint error: {m}"),
            ActuatorError::Settings(m) => write!(f, "agent pool settings error: {m}"),
            ActuatorError::BuildRefused(m) => write!(f, "build refused: {m}"),
            ActuatorError::NamespaceTaken(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ActuatorError {}

/// Makes the *actual* agent count of a tenant agree with its *desired* count.
///
/// Each substrate has its own implementation: Docker for development,
/// Kubernetes for production. `reconcile` is idempotent. The background loop
/// of the server calls it again and again with the current desired count, and
/// it changes only the difference.
///
/// The agents of a tenant are in pools (CLOACINA-T-1021). `desired` is the
/// count of the pool `default`. The actuator reads the other pools of the
/// tenant and their counts itself, and reconciles each pool.
#[async_trait]
pub trait FleetActuator: Send + Sync {
    /// Moves the running agents of the tenant toward the wanted counts: `desired`
    /// agents in the pool `default`, and each other pool at its own count. The
    /// outcome is the sum of the pools. It must never touch the runtimes of
    /// another tenant (NFR-004).
    async fn reconcile(
        &self,
        tenant_id: &str,
        desired: u32,
    ) -> Result<ReconcileOutcome, ActuatorError>;

    /// Removes what the actuator made for one pool of a tenant: its agents and the
    /// objects that only the pool uses. The caller checked that the pool has no
    /// agents. Idempotent. The server never calls it for `default`.
    async fn remove_pool(&self, _tenant_id: &str, _pool: &str) -> Result<(), ActuatorError> {
        Ok(())
    }

    /// Removes each agent that the actuator made for a tenant, in each pool, and
    /// the objects that hold its agent key (CLOACINA-T-1095). The server calls it
    /// when it removes the tenant, before it deletes the pool rows. Idempotent: a
    /// second call, or a call for a tenant with no agents, succeeds and makes
    /// nothing. The default does nothing, for an actuator that runs no agents.
    async fn remove_agents(&self, _tenant_id: &str) -> Result<(), ActuatorError> {
        Ok(())
    }

    /// What stops the agents of one pool from starting now, one sentence
    /// each (CLOACINA-T-1511): the `problems` of the pool routes. The
    /// Kubernetes actuator names each Secret of the pool that is not in the
    /// tenant namespace, or the different deployment that owns the namespace. The
    /// default finds none.
    async fn pool_problems(
        &self,
        _tenant_id: &str,
        _pool: &str,
    ) -> Result<Vec<String>, ActuatorError> {
        Ok(Vec::new())
    }

    /// The most live builds in the cluster (`CLOACINA_TENANT_COMPILER_MAX_BUILDS`,
    /// CLOACINA-T-1409). `None`: this actuator runs no builds, and the fleet
    /// loop reads no build queue.
    fn max_builds(&self) -> Option<u32> {
        None
    }

    /// Why no build of the tenant can start now. `None`: a build can start. The
    /// build pass then takes no `pending` row of the tenant. The default finds no
    /// reason.
    async fn build_refusal(&self, _tenant_id: &str) -> Result<Option<String>, ActuatorError> {
        Ok(None)
    }

    /// All builds of all tenants in one call: the live builds, and the builds
    /// that ended but still exist. The server never calls it when
    /// [`Self::max_builds`] is `None`.
    async fn list_builds(&self) -> Result<Vec<builds::LiveBuild>, ActuatorError> {
        Ok(Vec::new())
    }

    /// Starts one build. For a package build, the caller has already claimed the
    /// row.
    async fn start_build(&self, _start: &builds::BuildStart) -> Result<(), ActuatorError> {
        Err(ActuatorError::Substrate(
            "this actuator runs no builds".to_string(),
        ))
    }

    /// Deletes a build that ended. A build that does not exist is not an error.
    async fn delete_build(&self, _build: &builds::LiveBuild) -> Result<(), ActuatorError> {
        Ok(())
    }

    /// Deletes the long-running compiler that an older server ran for the tenant:
    /// a Deployment, or a container with no build id. A compiler that does not
    /// exist is not an error. The build pass calls it once for each server start.
    async fn remove_old_compilers(&self, _tenant_id: &str) -> Result<(), ActuatorError> {
        Ok(())
    }

    /// Removes what the actuator made for the builds of a tenant: its builds, and
    /// the objects that hold its build credential and cache. The server calls it
    /// when it removes the tenant. Idempotent.
    async fn remove_compiler(&self, _tenant_id: &str) -> Result<(), ActuatorError> {
        Ok(())
    }

    /// Checks that the server does once at start, after it builds the actuator
    /// (CLOACINA-T-1069). An error stops the start. The default checks nothing.
    async fn preflight(&self) -> Result<(), ActuatorError> {
        Ok(())
    }

    /// A short, stable identifier for the actuator kind (`"docker"`, `"none"`,
    /// …). `"none"` tells the server not to run the background reconcile loop.
    fn kind(&self) -> &'static str;
}

/// The number of runtimes to start or stop to move `running` toward
/// `desired`.
///
/// Not more than one of the two is non-zero. Both are zero when the counts
/// agree. The function is pure, so a unit test needs no substrate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileDelta {
    /// How many runtimes to start.
    pub to_spawn: u32,
    /// How many runtimes to stop.
    pub to_stop: u32,
}

/// Calculates how many runtimes to start or stop to move `running` toward
/// `desired`.
///
/// When `desired > running`, it starts the difference. When `running >
/// desired`, it stops the difference. When they are equal, it does nothing.
pub fn reconcile_delta(running: u32, desired: u32) -> ReconcileDelta {
    if desired >= running {
        ReconcileDelta {
            to_spawn: desired - running,
            to_stop: 0,
        }
    } else {
        ReconcileDelta {
            to_spawn: 0,
            to_stop: running - desired,
        }
    }
}

/// The default actuator when actuation is off (`CLOACINA_FLEET_ACTUATOR=none`).
///
/// `reconcile` does nothing and gives the desired count back as `running`.
/// `kind()` is `"none"`, so the server does not run the reconcile loop.
pub struct NoopActuator;

#[async_trait]
impl FleetActuator for NoopActuator {
    async fn reconcile(
        &self,
        _tenant_id: &str,
        desired: u32,
    ) -> Result<ReconcileOutcome, ActuatorError> {
        Ok(ReconcileOutcome {
            spawned: 0,
            stopped: 0,
            running: desired,
        })
    }

    fn kind(&self) -> &'static str {
        "none"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_log_format_is_text_unless_json_is_set() {
        assert_eq!(agent_log_format_from(None), Ok(LogFormat::Text));
        assert_eq!(agent_log_format_from(Some("")), Ok(LogFormat::Text));
        assert_eq!(agent_log_format_from(Some("  ")), Ok(LogFormat::Text));
        assert_eq!(agent_log_format_from(Some("text")), Ok(LogFormat::Text));
        assert_eq!(agent_log_format_from(Some("json")), Ok(LogFormat::Json));
        assert_eq!(agent_log_format_from(Some(" JSON ")), Ok(LogFormat::Json));
    }

    /// The server stops at start on this error, and the error names the setting.
    #[test]
    fn an_agent_log_format_that_is_not_text_or_json_is_an_error() {
        for bad in ["yaml", "true", "text,json"] {
            let err = agent_log_format_from(Some(bad)).unwrap_err();
            assert!(err.starts_with("CLOACINA_AGENT_LOG_FORMAT: "), "{err}");
            assert!(err.contains("`text` or `json`"), "{err}");
        }
    }

    #[test]
    fn the_agent_gets_the_variable_only_for_json() {
        assert_eq!(agent_log_format_env_value(LogFormat::Text), None);
        assert_eq!(agent_log_format_env_value(LogFormat::Json), Some("json"));
    }

    #[test]
    fn delta_spawns_when_under_desired() {
        assert_eq!(
            reconcile_delta(1, 4),
            ReconcileDelta {
                to_spawn: 3,
                to_stop: 0
            }
        );
    }

    #[test]
    fn delta_stops_when_over_desired() {
        assert_eq!(
            reconcile_delta(5, 2),
            ReconcileDelta {
                to_spawn: 0,
                to_stop: 3
            }
        );
    }

    #[test]
    fn delta_noop_when_converged() {
        assert_eq!(
            reconcile_delta(3, 3),
            ReconcileDelta {
                to_spawn: 0,
                to_stop: 0
            }
        );
    }

    #[test]
    fn delta_from_zero_running() {
        assert_eq!(
            reconcile_delta(0, 2),
            ReconcileDelta {
                to_spawn: 2,
                to_stop: 0
            }
        );
    }

    #[test]
    fn delta_drain_to_zero() {
        assert_eq!(
            reconcile_delta(3, 0),
            ReconcileDelta {
                to_spawn: 0,
                to_stop: 3
            }
        );
    }

    #[tokio::test]
    async fn noop_actuator_is_inert() {
        let a = NoopActuator;
        assert_eq!(a.kind(), "none");
        let out = a.reconcile("acme", 7).await.unwrap();
        assert_eq!(out.spawned, 0);
        assert_eq!(out.stopped, 0);
        assert_eq!(out.running, 7);
    }
}
