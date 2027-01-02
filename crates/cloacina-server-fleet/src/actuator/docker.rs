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

//! Docker container fleet actuator (CLOACINA-T-0810, COLLIERY-I-0126).
//!
//! It makes the running agent count of a tenant agree with the desired count.
//! It starts and stops `cloacina-agent` containers with the labels
//! `cloacina.tenant=<t>`, `cloacina.managed=true` and
//! `cloacina.deployment=<identity>`. A started agent
//! registers itself through the usual `cloacina-agent` path. It uses a key of
//! the tenant that the actuator gives it (`CLOACINA_API_KEY`).
//!
//! [`ContainerOps`] holds the Docker Engine API (through `bollard`), and
//! [`KeyMinter`] holds the agent key mint. Thus a unit test of
//! [`DockerActuator::reconcile`] needs no live daemon and no database. The
//! test checks the counts of start and stop calls.
//!
//! ## Pools (CLOACINA-T-1021)
//! The agents of a tenant are in pools. A container has its pool in the
//! `cloacina.pool` label (no label: the pool `default`). It has the pool
//! settings of its start in `cloacina.agent-settings`. Of the pool settings,
//! this actuator applies the image, the memory and CPU limits, the max
//! concurrency and the warm worker idle time. Requests, the service account
//! and the egress rules have no Docker counterpart, and the actuator ignores
//! them.
//!
//! The pool Secrets (`tenant_env`, `secret_env`, `secret_files`,
//! CLOACINA-T-1510) also have no Docker counterpart. The actuator ignores
//! them, and it logs one warning for each pool that sets them. The actuator
//! replaces a container whose settings label is not the same as the current
//! settings of the pool.
//!
//! ## Tenant isolation (NFR-004)
//! The `cloacina.tenant` label limits each list, start and stop. Thus the
//! actuator never sees or changes the containers of another tenant.
//!
//! ## Two servers on one daemon (CLOACINA-T-1761)
//! The `cloacina.deployment` label names the deployment that started a
//! container ([`super::deployment`]). The actuator does not list a container
//! of a different deployment. A container with no such label is from an earlier
//! version: the actuator owns it when the database has its key.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use bollard::Docker;
use bollard::models::{ContainerCreateBody, HostConfig};
use bollard::query_parameters::{
    CreateContainerOptionsBuilder, ListContainersOptionsBuilder, RemoveContainerOptionsBuilder,
    StopContainerOptions,
};
use tracing::{debug, info, warn};
use uuid::Uuid;

use cloacina::database::Database;
use cloacina_api_types::{AgentPoolSettings, DEFAULT_AGENT_POOL};

use super::deployment::LABEL_DEPLOYMENT;
use super::docker_host::DockerEndpoint;
use super::settings::{
    AgentPoolSource, DalPoolSource, DefaultPoolOnly, Quantity, fixed_agent_count,
};
use super::{ActuatorError, FleetActuator, ReconcileOutcome, reconcile_delta};
use cloacina_service_dal::ServiceDal;

/// The role of the agent keys that the actuator mints (CLOACINA-T-1055).
/// `agent` has the permission to act as an agent and to get a WebSocket
/// ticket, and nothing else (see `routes/authz.rs`). No other role can
/// register an agent.
pub const AGENT_KEY_ROLE: &str = "agent";

/// The name prefix of a key that the actuator mints for `tenant_id`:
/// `agent:<tenant>:<uuid>`. [`KeyMinter::revoke_others`] finds the keys of
/// the actuator by this prefix.
fn agent_key_name_prefix(tenant_id: &str) -> String {
    format!("agent:{tenant_id}:")
}

/// The label that marks a container as managed by the actuator.
const LABEL_MANAGED: &str = "cloacina.managed";
/// The label that ties a managed container to its tenant.
const LABEL_TENANT: &str = "cloacina.tenant";

/// The label that names the pool of a container. No label: the pool
/// `default`.
const LABEL_POOL: &str = "cloacina.pool";
/// The label that holds the pool settings of the container start
/// ([`DockerPoolSettings::label`]). No label: no settings.
const LABEL_SETTINGS: &str = "cloacina.agent-settings";
/// The label that names the id of the API key of the container start. The
/// actuator uses it to revoke the key when the container stops.
const LABEL_KEY_ID: &str = "cloacina.agent-key-id";

/// The part of the pool settings that applies to a Docker container.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DockerPoolSettings {
    /// The image override. `None`: the image of the server settings.
    pub image: Option<String>,
    /// The memory limit in bytes (`HostConfig.Memory`).
    pub memory_bytes: Option<i64>,
    /// The CPU limit in units of 1e-9 CPUs (`HostConfig.NanoCpus`).
    pub nano_cpus: Option<i64>,
    /// The max concurrency of the agent (`CLOACINA_AGENT_MAX_CONCURRENCY`).
    pub max_concurrency: Option<u32>,
    /// How many seconds an idle warm worker process stays alive
    /// (`CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS`, CLOACINA-T-1291).
    pub warm_worker_idle_seconds: Option<u32>,
}

impl DockerPoolSettings {
    /// Takes the part that applies from the settings of a pool. The API checked
    /// the quantities. A quantity that does not parse here is an error, not a
    /// default.
    ///
    /// # Errors
    ///
    /// Returns `ActuatorError::Settings` when a quantity does not parse, or a
    /// limit does not fit in an `i64`.
    pub fn from_pool(settings: &AgentPoolSettings) -> Result<Self, ActuatorError> {
        let quantity = |field: &str, raw: &Option<String>| {
            raw.as_deref()
                .map(|r| {
                    Quantity::parse(r).map_err(|e| ActuatorError::Settings(format!("{field}: {e}")))
                })
                .transpose()
        };
        let to_i64 = |field: &str, v: i128| {
            i64::try_from(v).map_err(|_| ActuatorError::Settings(format!("{field}: too large")))
        };
        let memory_bytes = quantity("memory_limit", &settings.memory_limit)?
            .map(|q| to_i64("memory_limit", q.units_ceil()))
            .transpose()?;
        let nano_cpus = quantity("cpu_limit", &settings.cpu_limit)?
            .map(|q| to_i64("cpu_limit", q.nanos()))
            .transpose()?;
        Ok(Self {
            image: settings.image.clone(),
            memory_bytes,
            nano_cpus,
            max_concurrency: settings.max_concurrency,
            warm_worker_idle_seconds: settings.warm_worker_idle_seconds,
        })
    }

    /// The value of the `cloacina.agent-settings` label. It is empty with no
    /// settings, so a container from before pools counts as current. Otherwise it
    /// has the set values in a fixed order.
    pub fn label(&self) -> String {
        let mut parts = Vec::new();
        if let Some(image) = &self.image {
            parts.push(format!("image={image}"));
        }
        if let Some(m) = self.memory_bytes {
            parts.push(format!("memory={m}"));
        }
        if let Some(c) = self.nano_cpus {
            parts.push(format!("nano_cpus={c}"));
        }
        if let Some(n) = self.max_concurrency {
            parts.push(format!("max_concurrency={n}"));
        }
        if let Some(n) = self.warm_worker_idle_seconds {
            parts.push(format!("warm_worker_idle_seconds={n}"));
        }
        parts.join(";")
    }
}

/// The Docker actuator configuration, read from the environment.
#[derive(Debug, Clone)]
pub struct DockerConfig {
    /// The agent image (`CLOACINA_AGENT_IMAGE`, default `cloacina-agent:latest`).
    pub image: String,
    /// An optional Docker network for the agent, so that the agent can reach the
    /// server (`CLOACINA_AGENT_NETWORK`, for example the compose network).
    pub network: Option<String>,
    /// The server URL that the agent gets as `CLOACINA_SERVER`
    /// (`CLOACINA_AGENT_SERVER_URL`, default `http://server:8080`).
    pub server_url: String,
    /// The log format of the agents (`CLOACINA_AGENT_LOG_FORMAT`, default
    /// `text`). The actuator sets the same variable on each agent container
    /// (CLOACINA-T-1101). The server checks the value at start and gives it here.
    /// [`DockerConfig::from_env`] keeps the default.
    pub agent_log_format: cloacina::task_logs::LogFormat,
}

impl DockerConfig {
    /// Reads the configuration from the process environment. An unset or empty
    /// variable keeps its default.
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over any lookup, so tests need no process
    /// environment.
    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let get = |key: &str| lookup(key).filter(|s| !s.trim().is_empty());
        let image =
            get("CLOACINA_AGENT_IMAGE").unwrap_or_else(|| "cloacina-agent:latest".to_string());
        let network = get("CLOACINA_AGENT_NETWORK");
        let server_url =
            get("CLOACINA_AGENT_SERVER_URL").unwrap_or_else(|| "http://server:8080".to_string());
        Self {
            image,
            network,
            server_url,
            agent_log_format: Default::default(),
        }
    }
}

/// A managed container that the actuator knows.
#[derive(Debug, Clone)]
pub struct ContainerRef {
    /// The Docker id of the container.
    pub id: String,
    /// The pool of the container (`cloacina.pool`; `default` when it has no
    /// label).
    pub pool: String,
    /// The settings of its start (`cloacina.agent-settings`; empty when it has no
    /// label).
    pub settings: String,
    /// The id of the API key of the container start (`cloacina.agent-key-id`).
    /// `None` for a container from before CLOACINA-T-1055.
    pub key_id: Option<String>,
    /// `true` when the container has the `cloacina.deployment` label of this
    /// deployment. `false` when it has no such label.
    pub labelled: bool,
}

/// All that the actuator needs to start one agent container of a tenant.
#[derive(Debug, Clone)]
pub struct SpawnSpec {
    /// The tenant of the agent.
    pub tenant_id: String,
    /// The image of the container.
    pub image: String,
    /// The Docker network of the container. `None`: the container gets no network setting.
    pub network: Option<String>,
    /// The server URL that the agent gets as `CLOACINA_SERVER`.
    pub server_url: String,
    /// The plaintext agent key of the tenant, given as `CLOACINA_API_KEY`.
    pub api_key: String,
    /// The id of `api_key`: the `cloacina.agent-key-id` label of the container.
    pub key_id: String,
    /// The pool of the agent. For a pool other than `default`, the agent gets it
    /// as `CLOACINA_AGENT_POOL`, and the container gets the `cloacina.pool` label.
    pub pool: String,
    /// The pool settings that apply to a container. [`SpawnSpec::image`] already
    /// has the `image`.
    pub settings: DockerPoolSettings,
    /// The log format of the agent (`CLOACINA_AGENT_LOG_FORMAT`). For `text`, the
    /// container does not get the variable, and the agent uses its own default.
    pub log_format: cloacina::task_logs::LogFormat,
}

/// The Docker Engine operations that the actuator needs. With this trait, a
/// unit test of `reconcile` uses a mock and needs no daemon. The test checks
/// the counts of starts and stops.
#[async_trait]
pub trait ContainerOps: Send + Sync {
    /// Lists the containers that the actuator manages for `tenant_id`
    /// (`cloacina.tenant=<t>` AND `cloacina.managed=true`), without those of a
    /// different deployment.
    async fn list_managed(&self, tenant_id: &str) -> Result<Vec<ContainerRef>, ActuatorError>;
    /// Creates and starts one agent container for `spec`.
    async fn spawn(&self, spec: SpawnSpec) -> Result<(), ActuatorError>;
    /// Stops and removes the container with `id`.
    async fn stop(&self, id: &str) -> Result<(), ActuatorError>;
}

/// A key that the actuator minted: its id, and the plaintext for the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MintedKey {
    /// The id of the key.
    pub id: String,
    /// The plaintext of the key, for the agent.
    pub plaintext: String,
}

/// The agent keys of the fleet: mint, check and revoke.
#[async_trait]
pub trait KeyMinter: Send + Sync {
    /// Mints a key of role `agent` for the tenant.
    async fn mint(&self, tenant_id: &str) -> Result<MintedKey, ActuatorError>;
    /// The state of the key `key_id` as the key of agents of the tenant.
    async fn agent_key_state(
        &self,
        tenant_id: &str,
        key_id: &str,
    ) -> Result<AgentKeyState, ActuatorError>;
    /// True when the state of `key_id` is [`AgentKeyState::Live`].
    async fn is_live_agent_key(
        &self,
        tenant_id: &str,
        key_id: &str,
    ) -> Result<bool, ActuatorError> {
        Ok(self.agent_key_state(tenant_id, key_id).await? == AgentKeyState::Live)
    }
    /// Whether the database has the key `key_id` of the tenant, also after a
    /// revoke of the key.
    async fn has_key(&self, tenant_id: &str, key_id: &str) -> Result<bool, ActuatorError>;
    /// Revokes one key. A key that no longer exists is not an error.
    async fn revoke(&self, key_id: &str) -> Result<(), ActuatorError>;
    /// Revokes each key that the actuator minted for the tenant, except `keep`.
    /// These are the keys of agents that no longer exist, and the `read` keys from
    /// before CLOACINA-T-1055. Gives the number of revoked keys.
    async fn revoke_others(&self, tenant_id: &str, keep: &[String]) -> Result<u32, ActuatorError>;
    /// Revokes each key that the actuator minted for the tenant before the oldest
    /// key of `keep` (CLOACINA-T-1488). An agent that runs can hold a key that is
    /// newer than the key its pod started with. Gives the number of revoked keys.
    async fn revoke_older(&self, tenant_id: &str, keep: &[String]) -> Result<u32, ActuatorError>;
}

/// The state of a stored key as the key of the agents of a tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKeyState {
    /// The agents can stay on the key.
    Live,
    /// The key is valid and due for rotation (CLOACINA-T-1083).
    Due,
    /// The expiry of the key has passed.
    Expired,
    /// The key cannot be the key of the agents. It does not exist, a person
    /// revoked it, or it has another role or tenant. Or it has no expiry under an
    /// expiry rule: a key from before the rule.
    Invalid,
}

/// The real [`KeyMinter`], on the api-keys DAL.
///
/// The Docker actuator mints one key for each container. It revokes the key
/// when it stops the container. The Kubernetes actuator keeps one key for each
/// tenant, with an expiry ([`DalKeyMinter::with_expiry`], CLOACINA-T-1083).
/// In a [`NotifyingMinter`], a revoke gets to the key cache of each replica at
/// once.
pub struct DalKeyMinter {
    database: Database,
    expiry: Option<super::AgentKeyExpiry>,
}

impl DalKeyMinter {
    /// A minter whose keys do not expire (the Docker actuator).
    pub fn new(database: Database) -> Self {
        Self {
            database,
            expiry: None,
        }
    }

    /// The keys expire, and `expiry` sets their rotation (the Kubernetes
    /// actuator).
    pub fn with_expiry(mut self, expiry: super::AgentKeyExpiry) -> Self {
        self.expiry = Some(expiry);
        self
    }
}

/// The state of a stored key as the key of the agents of the tenant.
pub fn agent_key_state(
    key: &cloacina_service_dal::api_keys::ApiKeyInfo,
    tenant_id: &str,
    expiry: Option<super::AgentKeyExpiry>,
    now: chrono::DateTime<chrono::Utc>,
) -> AgentKeyState {
    if key.revoked
        || key.permissions != AGENT_KEY_ROLE
        || key.tenant_id.as_deref() != Some(tenant_id)
        || (expiry.is_some() && key.expires_at.is_none())
    {
        AgentKeyState::Invalid
    } else if key.expires_at.is_some_and(|at| at <= now) {
        AgentKeyState::Expired
    } else if expiry.is_some_and(|e| e.is_due(key.expires_at, now)) {
        AgentKeyState::Due
    } else {
        AgentKeyState::Live
    }
}

/// Whether the server renews the key of a running agent now (CLOACINA-T-1488).
/// The actuator made the key, which its name shows, and it is due under `rule`.
/// The keys of the Docker actuator have no expiry, so they are never due.
pub fn agent_key_renews(
    name: &str,
    tenant_id: Option<&str>,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
    rule: super::AgentKeyExpiry,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    tenant_id.is_some_and(|t| name.starts_with(&agent_key_name_prefix(t)))
        && rule.is_due(expires_at, now)
}

/// A renewed agent key: its id, its plaintext and its expiry.
pub struct RenewedKey {
    /// The id of the key.
    pub id: Uuid,
    /// The plaintext of the key, for the agent.
    pub plaintext: String,
    /// When the key expires.
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

/// Makes the key that replaces `old` for one running agent (CLOACINA-T-1488).
/// It does not change `old`.
///
/// # Errors
///
/// Returns the error of the database when the write of the key fails.
pub async fn renew_agent_key(
    dal: &cloacina::dal::DAL,
    old: &cloacina_service_dal::api_keys::ApiKeyInfo,
    rule: super::AgentKeyExpiry,
) -> Result<RenewedKey, cloacina::error::ValidationError> {
    let (plaintext, hash) = cloacina::security::api_keys::generate_api_key();
    let tenant = old.tenant_id.as_deref().unwrap_or_default();
    let name = format!("{}{}", agent_key_name_prefix(tenant), Uuid::new_v4());
    let expires_at = rule.expires_at(chrono::Utc::now());
    let info = dal
        .api_keys()
        .renew_agent_key(&hash, &name, old, expires_at)
        .await?;
    Ok(RenewedKey {
        id: info.id,
        plaintext,
        expires_at,
    })
}

#[async_trait]
impl KeyMinter for DalKeyMinter {
    async fn mint(&self, tenant_id: &str) -> Result<MintedKey, ActuatorError> {
        let (plaintext, hash) = cloacina::security::api_keys::generate_api_key();
        let name = format!("{}{}", agent_key_name_prefix(tenant_id), Uuid::new_v4());
        let dal = cloacina::dal::DAL::new(self.database.clone());
        let expires_at = self.expiry.map(|e| e.expires_at(chrono::Utc::now()));
        let info = dal
            .api_keys()
            .create_key_expiring(
                &hash,
                &name,
                Some(tenant_id),
                false,
                AGENT_KEY_ROLE,
                expires_at,
            )
            .await
            .map_err(|e| ActuatorError::KeyMint(e.to_string()))?;
        Ok(MintedKey {
            id: info.id.to_string(),
            plaintext,
        })
    }

    async fn agent_key_state(
        &self,
        tenant_id: &str,
        key_id: &str,
    ) -> Result<AgentKeyState, ActuatorError> {
        let Ok(id) = Uuid::parse_str(key_id) else {
            return Ok(AgentKeyState::Invalid);
        };
        let dal = cloacina::dal::DAL::new(self.database.clone());
        let info = dal
            .api_keys()
            .get_key(id)
            .await
            .map_err(|e| ActuatorError::KeyMint(e.to_string()))?;
        let now = chrono::Utc::now();
        Ok(info.map_or(AgentKeyState::Invalid, |k| {
            agent_key_state(&k, tenant_id, self.expiry, now)
        }))
    }

    async fn has_key(&self, tenant_id: &str, key_id: &str) -> Result<bool, ActuatorError> {
        let Ok(id) = Uuid::parse_str(key_id) else {
            return Ok(false);
        };
        let info = cloacina::dal::DAL::new(self.database.clone())
            .api_keys()
            .get_key(id)
            .await
            .map_err(|e| ActuatorError::KeyMint(e.to_string()))?;
        Ok(info.is_some_and(|k| k.tenant_id.as_deref() == Some(tenant_id)))
    }

    async fn revoke(&self, key_id: &str) -> Result<(), ActuatorError> {
        let Ok(id) = Uuid::parse_str(key_id) else {
            return Ok(());
        };
        let dal = cloacina::dal::DAL::new(self.database.clone());
        dal.api_keys()
            .revoke_key(id)
            .await
            .map(|_| ())
            .map_err(|e| ActuatorError::KeyMint(e.to_string()))
    }

    async fn revoke_others(&self, tenant_id: &str, keep: &[String]) -> Result<u32, ActuatorError> {
        let dal = cloacina::dal::DAL::new(self.database.clone());
        let keys = dal
            .api_keys()
            .list_keys_for_tenant(tenant_id)
            .await
            .map_err(|e| ActuatorError::KeyMint(e.to_string()))?;
        let prefix = agent_key_name_prefix(tenant_id);
        let mut revoked = 0;
        for key in keys {
            let id = key.id.to_string();
            if key.revoked || !key.name.starts_with(&prefix) || keep.contains(&id) {
                continue;
            }
            dal.api_keys()
                .revoke_key(key.id)
                .await
                .map_err(|e| ActuatorError::KeyMint(e.to_string()))?;
            revoked += 1;
        }
        Ok(revoked)
    }

    async fn revoke_older(&self, tenant_id: &str, keep: &[String]) -> Result<u32, ActuatorError> {
        let dal = cloacina::dal::DAL::new(self.database.clone());
        let keys = dal
            .api_keys()
            .list_keys_for_tenant(tenant_id)
            .await
            .map_err(|e| ActuatorError::KeyMint(e.to_string()))?;
        let Some(oldest) = keys
            .iter()
            .filter(|key| keep.contains(&key.id.to_string()))
            .map(|key| key.created_at)
            .min()
        else {
            return Ok(0);
        };
        let prefix = agent_key_name_prefix(tenant_id);
        let mut revoked = 0;
        for key in keys {
            if key.revoked || !key.name.starts_with(&prefix) || key.created_at >= oldest {
                continue;
            }
            dal.api_keys()
                .revoke_key(key.id)
                .await
                .map_err(|e| ActuatorError::KeyMint(e.to_string()))?;
            revoked += 1;
        }
        Ok(revoked)
    }
}

/// A [`KeyMinter`] that sends the key revocation notice after each revoke
/// (CLOACINA-T-1083). Thus each server clears its key cache and refuses the
/// revoked key at once, not after the 30 s of the cache.
pub struct NotifyingMinter {
    inner: Arc<dyn KeyMinter>,
    notice: Arc<dyn super::KeyRevocationNotice>,
}

impl NotifyingMinter {
    /// Wraps `inner`, and sends `notice` after each revoke.
    pub fn new(inner: Arc<dyn KeyMinter>, notice: Arc<dyn super::KeyRevocationNotice>) -> Self {
        Self { inner, notice }
    }
}

#[async_trait]
impl KeyMinter for NotifyingMinter {
    async fn mint(&self, tenant_id: &str) -> Result<MintedKey, ActuatorError> {
        self.inner.mint(tenant_id).await
    }

    async fn agent_key_state(
        &self,
        tenant_id: &str,
        key_id: &str,
    ) -> Result<AgentKeyState, ActuatorError> {
        self.inner.agent_key_state(tenant_id, key_id).await
    }

    async fn has_key(&self, tenant_id: &str, key_id: &str) -> Result<bool, ActuatorError> {
        self.inner.has_key(tenant_id, key_id).await
    }

    async fn revoke(&self, key_id: &str) -> Result<(), ActuatorError> {
        self.inner.revoke(key_id).await?;
        self.notice.announce().await;
        Ok(())
    }

    async fn revoke_others(&self, tenant_id: &str, keep: &[String]) -> Result<u32, ActuatorError> {
        let revoked = self.inner.revoke_others(tenant_id, keep).await?;
        if revoked > 0 {
            self.notice.announce().await;
        }
        Ok(revoked)
    }

    async fn revoke_older(&self, tenant_id: &str, keep: &[String]) -> Result<u32, ActuatorError> {
        let revoked = self.inner.revoke_older(tenant_id, keep).await?;
        if revoked > 0 {
            self.notice.announce().await;
        }
        Ok(revoked)
    }
}

/// The minter of an actuator: `inner`, with the revocation notice when the
/// server gives one.
pub fn minter_with_notice(
    inner: Arc<dyn KeyMinter>,
    notice: Option<Arc<dyn super::KeyRevocationNotice>>,
) -> Arc<dyn KeyMinter> {
    match notice {
        Some(notice) => Arc::new(NotifyingMinter::new(inner, notice)),
        None => inner,
    }
}

/// The Docker container fleet actuator. It is generic over its substrate
/// ([`ContainerOps`]) and its key mint ([`KeyMinter`]), so that tests can
/// replace them. Production uses [`BollardOps`] and [`DalKeyMinter`] through
/// [`DockerActuator::from_env`].
pub struct DockerActuator {
    ops: Arc<dyn ContainerOps>,
    minter: Arc<dyn KeyMinter>,
    pools: Arc<dyn AgentPoolSource>,
    config: DockerConfig,
    /// The tenant builds (CLOACINA-T-1409). `None`: off.
    compilers: Option<super::compiler::DockerBuilds>,
    /// The `(tenant, pool)` pairs whose pool Secrets this actuator has
    /// warned about (CLOACINA-T-1510): one warning while a pool sets them,
    /// not one per tick.
    warned_pool_secrets: std::sync::Mutex<std::collections::HashSet<(String, String)>>,
    /// The tenants whose workflow secrets this actuator has warned about
    /// (CLOACINA-T-1518): one warning while a tenant has them.
    warned_workflow_secrets: std::sync::Mutex<std::collections::HashSet<String>>,
    /// The ids of the containers with no known owner that this actuator has
    /// warned about (CLOACINA-T-1761).
    warned_unowned: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl DockerActuator {
    /// Makes an actuator with the given parts. Tests use it. Each tenant has only
    /// the pool `default` with no settings, until [`Self::with_pools`] gives a
    /// source.
    pub fn new(
        ops: Arc<dyn ContainerOps>,
        minter: Arc<dyn KeyMinter>,
        config: DockerConfig,
    ) -> Self {
        Self {
            ops,
            minter,
            pools: Arc::new(DefaultPoolOnly),
            config,
            compilers: None,
            warned_pool_secrets: Default::default(),
            warned_workflow_secrets: Default::default(),
            warned_unowned: Default::default(),
        }
    }

    /// Reads the pools of each tenant from `pools`.
    pub fn with_pools(mut self, pools: Arc<dyn AgentPoolSource>) -> Self {
        self.pools = pools;
        self
    }

    /// Runs the tenant builds as containers (CLOACINA-T-1410) through `ops`, for
    /// the deployment `deployment`.
    pub fn with_compilers(
        mut self,
        ops: Arc<dyn super::compiler::CompilerContainerOps>,
        settings: super::compiler::CompilerSettings,
        credentials: Arc<dyn super::compiler::BuildCredentials>,
        deployment: &str,
    ) -> Self {
        self.compilers = Some(super::compiler::DockerBuilds::new(
            ops,
            settings,
            credentials,
            deployment.to_string(),
        ));
        self
    }

    /// The production constructor: a client of the daemon `endpoint` and a key
    /// mint on the DAL. The rest of the configuration is from the environment.
    /// The client connects only on first use, so this makes no call to the
    /// daemon. The substrate guard gives the `endpoint` that it checked.
    /// `deployment` is the identity for the labels
    /// ([`super::deployment::deployment_identity`]).
    ///
    /// # Errors
    ///
    /// Returns `ActuatorError::Substrate` when `bollard` gives no client for `endpoint`.
    pub fn from_env(
        endpoint: &DockerEndpoint,
        deployment: &str,
        database: Database,
        compilers: Option<super::compiler::CompilerSettings>,
        agent_log_format: cloacina::task_logs::LogFormat,
        notice: Option<Arc<dyn super::KeyRevocationNotice>>,
    ) -> Result<Self, ActuatorError> {
        let docker = endpoint.connect().map_err(|e| {
            ActuatorError::Substrate(format!("docker connect to {endpoint} failed: {e}"))
        })?;
        info!(%endpoint, %deployment, "docker actuator: the Docker daemon of the agents and the builds");
        let config = DockerConfig {
            agent_log_format,
            ..DockerConfig::from_env()
        };
        let ops = Arc::new(BollardOps::new(docker, deployment.to_string()));
        let admin = database.clone();
        let actuator = Self {
            ops: ops.clone(),
            // No expiry on Docker keys (CLOACINA-T-1083): one key per
            // container, revoked when it stops; the actuator is single user.
            minter: minter_with_notice(Arc::new(DalKeyMinter::new(database.clone())), notice),
            pools: Arc::new(DalPoolSource::new(database)),
            config,
            compilers: None,
            warned_pool_secrets: Default::default(),
            warned_workflow_secrets: Default::default(),
            warned_unowned: Default::default(),
        };
        Ok(match compilers {
            Some(settings) => {
                let credentials = Arc::new(super::compiler::AdminBuildCredentials::new(
                    admin,
                    settings.security.clone(),
                ));
                actuator.with_compilers(ops, settings, credentials, deployment)
            }
            None => actuator,
        })
    }
}

/// The order in which the actuator stops the containers of a pool
/// (CLOACINA-T-1145). Each container has its own key, so the agent that
/// registered with that key is the agent of the container. The containers of
/// idle agents go first, in the order of `agents`. Then come the containers
/// of no known agent, and the containers of busy agents go last. With no
/// `agents`, the order is the given order.
pub fn removal_order<'a>(
    current: &[&'a ContainerRef],
    agents: Option<&crate::autoscaler::removal::PoolAgents>,
) -> Vec<&'a ContainerRef> {
    let Some(agents) = agents else {
        return current.to_vec();
    };
    let key_of = |c: &ContainerRef| c.key_id.as_deref().and_then(|k| Uuid::parse_str(k).ok());
    let rank = |c: &ContainerRef| -> (u8, usize) {
        let key = key_of(c);
        let at = |list: &[crate::autoscaler::removal::AgentRef]| {
            key.and_then(|k| list.iter().position(|a| a.owner_key_id == Some(k)))
        };
        match (at(&agents.idle), at(&agents.busy)) {
            (Some(i), _) => (0, i),
            (None, Some(i)) => (2, i),
            (None, None) => (1, 0),
        }
    };
    let mut ordered = current.to_vec();
    // A stable sort: containers of one rank keep their order.
    ordered.sort_by_key(|c| rank(c));
    ordered
}

/// The pool Secret fields that a pool sets (CLOACINA-T-1510), by name.
/// They have no Docker counterpart.
fn pool_secret_fields(settings: &AgentPoolSettings) -> Vec<&'static str> {
    let mut set = Vec::new();
    if settings.tenant_env.is_some() {
        set.push("tenant_env");
    }
    if !settings.secret_env.is_empty() {
        set.push("secret_env");
    }
    if !settings.secret_files.is_empty() {
        set.push("secret_files");
    }
    set
}

impl DockerActuator {
    /// Warn once that this actuator does not apply the pool's Secret fields
    /// (CLOACINA-T-1510). `true` when this call wrote the warning. The
    /// actuator forgets a pool that drops the fields, so a pool that sets
    /// them again gets a new warning.
    fn warn_pool_secrets(&self, tenant_id: &str, pool: &str, settings: &AgentPoolSettings) -> bool {
        let fields = pool_secret_fields(settings);
        let key = (tenant_id.to_string(), pool.to_string());
        let mut warned = self
            .warned_pool_secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if fields.is_empty() {
            warned.remove(&key);
            return false;
        }
        if !warned.insert(key) {
            return false;
        }
        warn!(
            tenant = %tenant_id,
            pool = %pool,
            fields = ?fields,
            "pool Secrets have no Docker counterpart and are not applied"
        );
        true
    }

    /// Warn once that this actuator does not mount the tenant's workflow
    /// secrets (CLOACINA-T-1518). `true` when this call wrote the warning. The
    /// actuator forgets a tenant with none, so a new secret gives a new
    /// warning. The agents
    /// read `/var/run/cloacina/workflow-secrets/<name>/` (or
    /// `CLOACINA_WORKFLOW_SECRETS_DIR`); with no files there, a task that
    /// gets the secret fails with a message that names it.
    fn warn_workflow_secrets(&self, tenant_id: &str, names: &[String]) -> bool {
        let mut warned = self
            .warned_workflow_secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if names.is_empty() {
            warned.remove(tenant_id);
            return false;
        }
        if !warned.insert(tenant_id.to_string()) {
            return false;
        }
        warn!(
            tenant = %tenant_id,
            secrets = ?names,
            "workflow secrets have no Docker counterpart and are not mounted; a task that \
             gets one fails unless its agent has the files"
        );
        true
    }

    /// The agent containers of the tenant that this deployment owns
    /// (CLOACINA-T-1761). They have its label, or they are of an earlier version
    /// and their key is in the database. Each other container with no label stays as
    /// it is, with one warning.
    async fn owned(&self, tenant_id: &str) -> Result<Vec<ContainerRef>, ActuatorError> {
        let mut owned = Vec::new();
        for c in self.ops.list_managed(tenant_id).await? {
            let ours = c.labelled
                || match &c.key_id {
                    Some(id) => self.minter.has_key(tenant_id, id).await?,
                    None => false,
                };
            if ours {
                owned.push(c);
            } else if first_warning(&self.warned_unowned, &c.id) {
                warn!(
                    tenant = %tenant_id,
                    container = %c.id,
                    "an agent container has no cloacina.deployment label, and its key is not in \
                     this database; left as it is. Remove it by hand if no other server uses it"
                );
            }
        }
        Ok(owned)
    }

    /// Stops a container and revokes the key of its start.
    async fn stop_and_revoke(&self, c: &ContainerRef) -> Result<(), ActuatorError> {
        self.ops.stop(&c.id).await?;
        if let Some(key_id) = &c.key_id {
            self.minter.revoke(key_id).await?;
        }
        Ok(())
    }
}

#[async_trait]
impl FleetActuator for DockerActuator {
    async fn reconcile(
        &self,
        tenant_id: &str,
        desired: u32,
    ) -> Result<ReconcileOutcome, ActuatorError> {
        // The tenant's pools, `default` first. A failed read stops here: the
        // agents stay as they are.
        let pools = self.pools.pools(tenant_id).await?;
        // CLOACINA-T-1518: nothing to mount; a warning only. A failed read
        // does not stop the agents.
        match self.pools.workflow_secrets(tenant_id).await {
            Ok(secrets) => {
                let names: Vec<String> = secrets.into_iter().map(|(name, _)| name).collect();
                self.warn_workflow_secrets(tenant_id, &names);
            }
            Err(e) => warn!(tenant = %tenant_id, error = %e, "workflow secrets not read"),
        }
        let managed = self.owned(tenant_id).await?;

        let mut total = ReconcileOutcome::default();
        // The keys of the containers that stay or start: every other key the
        // actuator minted for the tenant is revoked at the end.
        let mut live_keys: Vec<String> = Vec::new();

        // A container of a pool that no longer exists is stopped.
        for c in managed
            .iter()
            .filter(|c| !pools.iter().any(|(name, _)| *name == c.pool))
        {
            self.stop_and_revoke(c).await?;
            total.stopped += 1;
        }

        // CLOACINA-T-1029: the counts the autoscaler stored for the pools
        // other than `default`.
        let stored_counts = self.pools.stored_counts(tenant_id).await?;
        for (pool, settings) in &pools {
            let desired = if pool == DEFAULT_AGENT_POOL {
                desired
            } else {
                match stored_counts.get(pool) {
                    Some(stored) => super::settings::pool_agent_count(settings, Some(*stored)),
                    None => fixed_agent_count(settings),
                }
            };
            let applied = DockerPoolSettings::from_pool(settings)?;
            if settings.cpu_request.is_some()
                || settings.memory_request.is_some()
                || settings.service_account_name.is_some()
                || !settings.service_account_annotations.is_empty()
                || !settings.pod_labels.is_empty()
                || !settings.pod_annotations.is_empty()
                || settings.automount_service_account_token.is_some()
                || !settings.extra_egress.is_empty()
            {
                debug!(
                    tenant = %tenant_id,
                    pool = %pool,
                    "docker actuator ignores the pool's resource requests, service account, pod \
                     labels and annotations and extra egress: they have no Docker counterpart"
                );
            }
            self.warn_pool_secrets(tenant_id, pool, settings);
            let label = applied.label();

            // A container started with other settings is replaced: stop it
            // here, and the spawn below makes up the count. So is a container
            // whose key cannot act as an agent (CLOACINA-T-1055): one started
            // before the `agent` role on a `read` key, or one whose key is
            // revoked.
            let mut current: Vec<&ContainerRef> = Vec::new();
            let mut stale: Vec<&ContainerRef> = Vec::new();
            for c in managed.iter().filter(|c| c.pool == *pool) {
                let key_ok = match &c.key_id {
                    Some(id) => self.minter.is_live_agent_key(tenant_id, id).await?,
                    None => false,
                };
                if c.settings == label && key_ok {
                    current.push(c);
                } else {
                    stale.push(c);
                }
            }
            let mut stopped = 0u32;
            for c in &stale {
                self.stop_and_revoke(c).await?;
                stopped += 1;
            }

            let running = current.len() as u32;
            let delta = reconcile_delta(running, desired);

            let mut spawned = 0u32;
            for _ in 0..delta.to_spawn {
                // One key of role `agent` for each container: it is revoked
                // when the container is stopped.
                let key = self.minter.mint(tenant_id).await?;
                live_keys.push(key.id.clone());
                let spec = SpawnSpec {
                    tenant_id: tenant_id.to_string(),
                    image: applied
                        .image
                        .clone()
                        .unwrap_or_else(|| self.config.image.clone()),
                    network: self.config.network.clone(),
                    server_url: self.config.server_url.clone(),
                    api_key: key.plaintext,
                    key_id: key.id,
                    pool: pool.clone(),
                    settings: applied.clone(),
                    log_format: self.config.agent_log_format,
                };
                self.ops.spawn(spec).await?;
                spawned += 1;
            }

            // Stop surplus (CLOACINA-T-1145): the containers of idle agents
            // first, the one registered last first; then those of agents
            // not registered; those with work last.
            let current = removal_order(&current, self.pools.pool_agents(tenant_id, pool).as_ref());
            for c in current.iter().take(delta.to_stop as usize) {
                self.stop_and_revoke(c).await?;
                stopped += 1;
            }
            live_keys.extend(
                current
                    .iter()
                    .skip(delta.to_stop as usize)
                    .filter_map(|c| c.key_id.clone()),
            );

            if spawned > 0 || stopped > 0 {
                info!(
                    tenant = %tenant_id,
                    pool = %pool,
                    desired,
                    running_before = running,
                    spawned,
                    stopped,
                    replaced = stale.len(),
                    "fleet actuator reconciled tenant agents (docker)"
                );
            }

            total.spawned += spawned;
            total.stopped += stopped;
            total.running += running + spawned - delta.to_stop;
        }

        // Finding 12 of CLOACINA-D-0019: no key outlives its agent. This also
        // revokes the `read` keys the actuator minted before the `agent` role.
        let revoked = self.minter.revoke_others(tenant_id, &live_keys).await?;
        if revoked > 0 {
            info!(tenant = %tenant_id, revoked, "fleet actuator revoked agent keys with no agent (docker)");
        }

        Ok(total)
    }

    async fn remove_pool(&self, tenant_id: &str, pool: &str) -> Result<(), ActuatorError> {
        if pool == DEFAULT_AGENT_POOL {
            return Err(ActuatorError::Settings(
                "the pool 'default' is not removed".to_string(),
            ));
        }
        for c in self
            .owned(tenant_id)
            .await?
            .iter()
            .filter(|c| c.pool == pool)
        {
            self.stop_and_revoke(c).await?;
        }
        Ok(())
    }

    /// Tenant removal (CLOACINA-T-1095): stops each managed container of the
    /// tenant, in each pool, and revokes its key. The list uses the labels, so a
    /// second call finds no container and succeeds.
    async fn remove_agents(&self, tenant_id: &str) -> Result<(), ActuatorError> {
        let managed = self.owned(tenant_id).await?;
        for c in &managed {
            self.stop_and_revoke(c).await?;
        }
        if !managed.is_empty() {
            info!(tenant = %tenant_id, stopped = managed.len(), "fleet actuator removed the tenant's agents (docker)");
        }
        Ok(())
    }

    fn max_builds(&self) -> Option<u32> {
        self.compilers.as_ref().map(|c| c.max_builds())
    }

    async fn list_builds(&self) -> Result<Vec<super::builds::LiveBuild>, ActuatorError> {
        match &self.compilers {
            Some(compilers) => compilers.list().await,
            None => Ok(Vec::new()),
        }
    }

    async fn start_build(&self, start: &super::builds::BuildStart) -> Result<(), ActuatorError> {
        match &self.compilers {
            Some(compilers) => compilers.start(start).await,
            None => Err(ActuatorError::Substrate(
                "tenant builds are off".to_string(),
            )),
        }
    }

    async fn delete_build(&self, build: &super::builds::LiveBuild) -> Result<(), ActuatorError> {
        match &self.compilers {
            Some(compilers) => compilers.delete(build).await,
            None => Ok(()),
        }
    }

    async fn remove_old_compilers(&self, tenant_id: &str) -> Result<(), ActuatorError> {
        match &self.compilers {
            Some(compilers) => compilers.remove_old(tenant_id).await,
            None => Ok(()),
        }
    }

    async fn remove_compiler(&self, tenant_id: &str) -> Result<(), ActuatorError> {
        match &self.compilers {
            Some(compilers) => compilers.remove(tenant_id).await,
            None => Ok(()),
        }
    }

    fn kind(&self) -> &'static str {
        "docker"
    }
}

/// Whether `id` is new in `warned`: one warning for each container.
pub(super) fn first_warning(
    warned: &std::sync::Mutex<std::collections::HashSet<String>>,
    id: &str,
) -> bool {
    warned
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.to_string())
}

/// The create body of a started agent container: the image, its labels, its
/// environment and its host config. It has no command and no entrypoint. The
/// entrypoint of the image runs with no argument. The key is only in the
/// environment, never in the command line of the agent (CLOACINA-T-1256).
fn spawn_body(spec: &SpawnSpec, deployment: &str) -> ContainerCreateBody {
    let mut labels: HashMap<String, String> = HashMap::new();
    labels.insert(LABEL_TENANT.to_string(), spec.tenant_id.clone());
    labels.insert(LABEL_MANAGED.to_string(), "true".to_string());
    labels.insert(LABEL_DEPLOYMENT.to_string(), deployment.to_string());
    labels.insert(LABEL_KEY_ID.to_string(), spec.key_id.clone());
    // Labels and env of a pool are added only when set, so a container of
    // the pool `default` with no settings is as it was before pools.
    if spec.pool != DEFAULT_AGENT_POOL {
        labels.insert(LABEL_POOL.to_string(), spec.pool.clone());
    }
    let settings_label = spec.settings.label();
    if !settings_label.is_empty() {
        labels.insert(LABEL_SETTINGS.to_string(), settings_label);
    }
    ContainerCreateBody {
        image: Some(spec.image.clone()),
        env: Some(spawn_env(spec)),
        labels: Some(labels),
        host_config: spawn_host_config(spec),
        ..Default::default()
    }
}

/// The environment of a started agent container.
fn spawn_env(spec: &SpawnSpec) -> Vec<String> {
    let mut env = vec![
        format!("CLOACINA_SERVER={}", spec.server_url),
        format!("CLOACINA_API_KEY={}", spec.api_key),
    ];
    if spec.pool != DEFAULT_AGENT_POOL {
        env.push(format!("CLOACINA_AGENT_POOL={}", spec.pool));
    }
    if let Some(n) = spec.settings.max_concurrency {
        env.push(format!("CLOACINA_AGENT_MAX_CONCURRENCY={n}"));
    }
    if let Some(n) = spec.settings.warm_worker_idle_seconds {
        env.push(format!("CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS={n}"));
    }
    // CLOACINA-T-1027: the totals the agent reports are the container's
    // limits. CPU in millicores, rounded up; memory in bytes.
    if let Some(nanos) = spec.settings.nano_cpus.filter(|n| *n > 0) {
        let millis = nanos / 1_000_000 + i64::from(nanos % 1_000_000 != 0);
        env.push(format!("CLOACINA_AGENT_CPU={millis}m"));
    }
    if let Some(bytes) = spec.settings.memory_bytes.filter(|b| *b > 0) {
        env.push(format!("CLOACINA_AGENT_MEMORY={bytes}"));
    }
    // The agent unpacks packages with the server's limit (CLOACINA-T-1048).
    // Not set for the default, so the environment is as before.
    if let Some(bytes) = cloacina::cloacina_workflow_plugin::unpack_limit::child_env_value() {
        env.push(format!("CLOACINA_MAX_UNPACKED_BYTES={bytes}"));
    }
    // The agent's log format (CLOACINA-T-1101). Not set for `text`, so the
    // environment is as before.
    if let Some(format) = super::agent_log_format_env_value(spec.log_format) {
        env.push(format!("{}={format}", super::AGENT_LOG_FORMAT_ENV));
    }
    env
}

/// The host config of a started agent container: the network, and the memory
/// and CPU limits of the pool. `None` when none of them has a value.
fn spawn_host_config(spec: &SpawnSpec) -> Option<HostConfig> {
    if spec.network.is_none()
        && spec.settings.memory_bytes.is_none()
        && spec.settings.nano_cpus.is_none()
    {
        return None;
    }
    Some(HostConfig {
        network_mode: spec.network.clone(),
        memory: spec.settings.memory_bytes,
        nano_cpus: spec.settings.nano_cpus,
        ..Default::default()
    })
}

/// The real [`ContainerOps`] on the Docker Engine API (`bollard`).
pub struct BollardOps {
    pub(super) docker: Docker,
    /// The identity of the deployment, for the label of each container.
    pub(super) deployment: String,
}

impl BollardOps {
    /// Makes the operations on the client `docker`, for the deployment
    /// `deployment`.
    pub fn new(docker: Docker, deployment: String) -> Self {
        Self { docker, deployment }
    }

    /// Whether a container with these labels has the label of this deployment.
    /// `None`: the container is of a different deployment.
    pub(super) fn labelled(&self, labels: &HashMap<String, String>) -> Option<bool> {
        match labels.get(LABEL_DEPLOYMENT) {
            Some(deployment) if *deployment == self.deployment => Some(true),
            Some(_) => None,
            None => Some(false),
        }
    }
}

#[async_trait]
impl ContainerOps for BollardOps {
    async fn list_managed(&self, tenant_id: &str) -> Result<Vec<ContainerRef>, ActuatorError> {
        // Filter by BOTH labels so we only ever see this tenant's managed
        // containers (NFR-004 tenant isolation).
        let mut filters: HashMap<String, Vec<String>> = HashMap::new();
        filters.insert(
            "label".to_string(),
            vec![
                format!("{LABEL_TENANT}={tenant_id}"),
                format!("{LABEL_MANAGED}=true"),
            ],
        );
        let options = ListContainersOptionsBuilder::default()
            // Running agents only — an exited/dead container is not live capacity.
            .all(false)
            .filters(&filters)
            .build();

        let summaries = self
            .docker
            .list_containers(Some(options))
            .await
            .map_err(|e| ActuatorError::Substrate(format!("list_containers failed: {e}")))?;

        Ok(summaries
            .into_iter()
            .filter_map(|s| {
                let labels = s.labels.unwrap_or_default();
                let label = |key: &str| labels.get(key).cloned();
                Some(ContainerRef {
                    labelled: self.labelled(&labels)?,
                    id: s.id?,
                    pool: label(LABEL_POOL).unwrap_or_else(|| DEFAULT_AGENT_POOL.to_string()),
                    settings: label(LABEL_SETTINGS).unwrap_or_default(),
                    key_id: label(LABEL_KEY_ID),
                })
            })
            .collect())
    }

    async fn spawn(&self, spec: SpawnSpec) -> Result<(), ActuatorError> {
        let body = spawn_body(&spec, &self.deployment);

        // Unique name per container; tenant lives in the label, not the name
        // (tenant ids may contain characters invalid in a container name).
        let name = format!("cloacina-agent-{}", Uuid::new_v4());
        let create_opts = CreateContainerOptionsBuilder::default().name(&name).build();

        let created = self
            .docker
            .create_container(Some(create_opts), body)
            .await
            .map_err(|e| ActuatorError::Substrate(format!("create_container failed: {e}")))?;

        self.docker
            .start_container(
                &created.id,
                None::<bollard::query_parameters::StartContainerOptions>,
            )
            .await
            .map_err(|e| ActuatorError::Substrate(format!("start_container failed: {e}")))?;

        info!(container = %created.id, name = %name, tenant = %spec.tenant_id, "spawned agent container");
        Ok(())
    }

    async fn stop(&self, id: &str) -> Result<(), ActuatorError> {
        // Best-effort stop, then force-remove. A stop failure (already stopped)
        // shouldn't block removal.
        if let Err(e) = self
            .docker
            .stop_container(id, None::<StopContainerOptions>)
            .await
        {
            warn!(container = %id, error = %e, "stop_container failed (continuing to remove)");
        }
        let remove_opts = RemoveContainerOptionsBuilder::default().force(true).build();
        self.docker
            .remove_container(id, Some(remove_opts))
            .await
            .map_err(|e| ActuatorError::Substrate(format!("remove_container failed: {e}")))?;
        info!(container = %id, "stopped + removed agent container");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A mock that records the start and stop calls and reports a fixed set of
    /// running containers.
    struct MockOps {
        running: Vec<ContainerRef>,
        spawns: AtomicU32,
        spawn_specs: Mutex<Vec<SpawnSpec>>,
        stops: Mutex<Vec<String>>,
    }

    impl MockOps {
        fn with_running(n: usize) -> Self {
            Self {
                running: (0..n)
                    .map(|i| container(&format!("c{i}"), DEFAULT_AGENT_POOL, ""))
                    .collect(),
                spawns: AtomicU32::new(0),
                spawn_specs: Mutex::new(Vec::new()),
                stops: Mutex::new(Vec::new()),
            }
        }

        fn with_containers(running: Vec<ContainerRef>) -> Self {
            Self {
                running,
                ..Self::with_running(0)
            }
        }
    }

    fn container(id: &str, pool: &str, settings: &str) -> ContainerRef {
        ContainerRef {
            id: id.to_string(),
            pool: pool.to_string(),
            settings: settings.to_string(),
            // A live `agent` key for the mock minter.
            key_id: Some(format!("k-{id}")),
            labelled: true,
        }
    }

    #[async_trait]
    impl ContainerOps for MockOps {
        async fn list_managed(&self, _tenant_id: &str) -> Result<Vec<ContainerRef>, ActuatorError> {
            Ok(self.running.clone())
        }
        async fn spawn(&self, spec: SpawnSpec) -> Result<(), ActuatorError> {
            self.spawns.fetch_add(1, Ordering::SeqCst);
            self.spawn_specs.lock().unwrap().push(spec);
            Ok(())
        }
        async fn stop(&self, id: &str) -> Result<(), ActuatorError> {
            self.stops.lock().unwrap().push(id.to_string());
            Ok(())
        }
    }

    /// A mock minter. It counts, gives back a deterministic key, and records the
    /// keys to revoke. A key id that starts with `k-` or `minted-` is a live
    /// `agent` key. Each other id is not.
    #[derive(Default)]
    struct MockMinter {
        minted: AtomicU32,
        revoked: Mutex<Vec<String>>,
        kept: Mutex<Vec<Vec<String>>>,
    }

    #[async_trait]
    impl KeyMinter for MockMinter {
        async fn mint(&self, _tenant_id: &str) -> Result<MintedKey, ActuatorError> {
            let n = self.minted.fetch_add(1, Ordering::SeqCst);
            Ok(MintedKey {
                id: format!("minted-{n}"),
                plaintext: format!("clk_test_{n}"),
            })
        }
        async fn agent_key_state(
            &self,
            _tenant_id: &str,
            key_id: &str,
        ) -> Result<AgentKeyState, ActuatorError> {
            // A UUID is a key as the DAL mints them (CLOACINA-T-1145).
            let live = key_id.starts_with("k-")
                || key_id.starts_with("minted-")
                || Uuid::parse_str(key_id).is_ok();
            Ok(if live {
                AgentKeyState::Live
            } else {
                AgentKeyState::Invalid
            })
        }
        async fn has_key(&self, _tenant_id: &str, key_id: &str) -> Result<bool, ActuatorError> {
            Ok(key_id != "unknown")
        }
        async fn revoke(&self, key_id: &str) -> Result<(), ActuatorError> {
            self.revoked.lock().unwrap().push(key_id.to_string());
            Ok(())
        }
        async fn revoke_others(
            &self,
            _tenant_id: &str,
            keep: &[String],
        ) -> Result<u32, ActuatorError> {
            self.kept.lock().unwrap().push(keep.to_vec());
            Ok(0)
        }
        async fn revoke_older(
            &self,
            _tenant_id: &str,
            _keep: &[String],
        ) -> Result<u32, ActuatorError> {
            unreachable!("only the Kubernetes actuator calls it")
        }
    }

    fn config() -> DockerConfig {
        DockerConfig {
            image: "cloacina-agent:latest".to_string(),
            network: Some("cloacina_net".to_string()),
            server_url: "http://server:8080".to_string(),
            agent_log_format: Default::default(),
        }
    }

    fn actuator(ops: Arc<MockOps>, minter: Arc<MockMinter>) -> DockerActuator {
        DockerActuator::new(ops, minter, config())
    }

    #[tokio::test]
    async fn reconcile_spawns_the_deficit_and_mints_one_key_each() {
        let ops = Arc::new(MockOps::with_running(1));
        let minter = Arc::new(MockMinter::default());
        let act = actuator(ops.clone(), minter.clone());

        let out = act.reconcile("acme", 4).await.unwrap();

        assert_eq!(out.spawned, 3);
        assert_eq!(out.stopped, 0);
        assert_eq!(out.running, 4);
        assert_eq!(ops.spawns.load(Ordering::SeqCst), 3);
        assert!(ops.stops.lock().unwrap().is_empty());
        // One key minted per spawned container (flagged decision).
        assert_eq!(minter.minted.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn reconcile_stops_the_surplus() {
        let ops = Arc::new(MockOps::with_running(5));
        let minter = Arc::new(MockMinter::default());
        let act = actuator(ops.clone(), minter.clone());

        let out = act.reconcile("acme", 2).await.unwrap();

        assert_eq!(out.spawned, 0);
        assert_eq!(out.stopped, 3);
        assert_eq!(out.running, 2);
        assert_eq!(ops.spawns.load(Ordering::SeqCst), 0);
        assert_eq!(ops.stops.lock().unwrap().len(), 3);
        // No keys minted when only stopping.
        assert_eq!(minter.minted.load(Ordering::SeqCst), 0);
    }

    // ── which container goes (CLOACINA-T-1145) ─────────────────────────────

    fn keyed(id: &str, key: Uuid) -> ContainerRef {
        ContainerRef {
            key_id: Some(key.to_string()),
            ..container(id, DEFAULT_AGENT_POOL, "")
        }
    }

    fn agent_ref(id: &str, key: Uuid) -> crate::autoscaler::removal::AgentRef {
        crate::autoscaler::removal::AgentRef {
            agent_id: id.to_string(),
            owner_key_id: Some(key),
        }
    }

    /// The containers of idle agents go first, in the given order. Then come the
    /// containers of no known agent, and the containers of busy agents go last.
    #[test]
    fn idle_containers_go_first_and_busy_ones_last() {
        let (k_busy, k_idle_a, k_idle_b, k_new) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let busy = keyed("busy", k_busy);
        let idle_a = keyed("idle-a", k_idle_a);
        let idle_b = keyed("idle-b", k_idle_b);
        let starting = keyed("starting", k_new);
        let current = vec![&busy, &idle_a, &starting, &idle_b];
        let agents = crate::autoscaler::removal::PoolAgents {
            idle: vec![agent_ref("b", k_idle_b), agent_ref("a", k_idle_a)],
            busy: vec![agent_ref("x", k_busy)],
        };
        let order: Vec<&str> = removal_order(&current, Some(&agents))
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(order, vec!["idle-b", "idle-a", "starting", "busy"]);
        let as_given: Vec<&str> = removal_order(&current, None)
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(as_given, vec!["busy", "idle-a", "starting", "idle-b"]);
    }

    /// When a pool goes down by one, the actuator stops the container of the idle
    /// agent by id. It does not stop the busy one, which is first in the list.
    #[tokio::test]
    async fn a_step_down_stops_the_idle_agents_container() {
        let (k_busy, k_idle) = (Uuid::new_v4(), Uuid::new_v4());
        let ops = Arc::new(MockOps::with_containers(vec![
            keyed("busy", k_busy),
            keyed("idle", k_idle),
        ]));
        let minter = Arc::new(MockMinter::default());
        let tenant = "t1145-docker";
        crate::autoscaler::removal::set_pool_agents(
            tenant,
            DEFAULT_AGENT_POOL,
            crate::autoscaler::removal::PoolAgents {
                idle: vec![agent_ref("idle-agent", k_idle)],
                busy: vec![agent_ref("busy-agent", k_busy)],
            },
            std::time::Duration::from_secs(60),
        );
        let act = actuator(ops.clone(), minter.clone());
        let out = act.reconcile(tenant, 1).await.unwrap();
        assert_eq!(out.stopped, 1);
        assert_eq!(*ops.stops.lock().unwrap(), vec!["idle".to_string()]);
        assert_eq!(*minter.revoked.lock().unwrap(), vec![k_idle.to_string()]);
    }

    #[tokio::test]
    async fn reconcile_is_noop_when_converged() {
        let ops = Arc::new(MockOps::with_running(3));
        let minter = Arc::new(MockMinter::default());
        let act = actuator(ops.clone(), minter.clone());

        let out = act.reconcile("acme", 3).await.unwrap();

        assert_eq!(out.spawned, 0);
        assert_eq!(out.stopped, 0);
        assert_eq!(out.running, 3);
        assert_eq!(ops.spawns.load(Ordering::SeqCst), 0);
        assert!(ops.stops.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn reconcile_scales_from_zero() {
        let ops = Arc::new(MockOps::with_running(0));
        let minter = Arc::new(MockMinter::default());
        let act = actuator(ops.clone(), minter.clone());

        let out = act.reconcile("acme", 2).await.unwrap();

        assert_eq!(out.spawned, 2);
        assert_eq!(out.running, 2);
        assert_eq!(ops.spawns.load(Ordering::SeqCst), 2);
    }

    // ── pools and their settings (CLOACINA-T-1021) ──────────────────────────

    use super::super::settings::test_support::FixedPools;

    fn minter() -> Arc<MockMinter> {
        Arc::new(MockMinter::default())
    }

    #[test]
    fn docker_settings_take_what_maps_and_label_it() {
        let none = DockerPoolSettings::from_pool(&AgentPoolSettings::default()).unwrap();
        assert_eq!(none, DockerPoolSettings::default());
        // No settings: an empty label, so a container from before pools counts
        // as current.
        assert_eq!(none.label(), "");

        let applied = DockerPoolSettings::from_pool(&AgentPoolSettings {
            cpu_limit: Some("1500m".into()),
            memory_limit: Some("2Gi".into()),
            max_concurrency: Some(2),
            warm_worker_idle_seconds: Some(600),
            image: Some("registry.example/cloacina-agent:1.2.3".into()),
            // No Docker counterpart: not in the applied settings or the label.
            cpu_request: Some("1".into()),
            memory_request: Some("1Gi".into()),
            service_account_name: Some("team-data".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(applied.memory_bytes, Some(2 << 30));
        assert_eq!(applied.nano_cpus, Some(1_500_000_000));
        assert_eq!(applied.max_concurrency, Some(2));
        assert_eq!(
            applied.label(),
            "image=registry.example/cloacina-agent:1.2.3;memory=2147483648;\
             nano_cpus=1500000000;max_concurrency=2;warm_worker_idle_seconds=600"
        );

        assert!(matches!(
            DockerPoolSettings::from_pool(&AgentPoolSettings {
                memory_limit: Some("2GB".into()),
                ..Default::default()
            }),
            Err(ActuatorError::Settings(_))
        ));
    }

    /// CLOACINA-T-1510: the pool Secrets have no Docker counterpart. The
    /// container is the one the same pool with no Secrets gets, and the
    /// actuator warns once while the pool sets them.
    #[tokio::test]
    async fn pool_secrets_are_ignored_with_one_warning() {
        let plain = AgentPoolSettings {
            memory_limit: Some("512Mi".into()),
            ..Default::default()
        };
        let with_secrets = AgentPoolSettings {
            tenant_env: Some(false),
            secret_env: vec!["etl-warehouse".into()],
            secret_files: vec![cloacina_api_types::AgentPoolSecretFile {
                secret: "etl-tls".into(),
                mount_path: None,
            }],
            ..plain.clone()
        };
        let spawned = |settings: AgentPoolSettings| async move {
            let ops = Arc::new(MockOps::with_running(0));
            let act = actuator(ops.clone(), minter())
                .with_pools(Arc::new(FixedPools::default_pool(settings)));
            act.reconcile("acme", 1).await.unwrap();
            let spec = ops.spawn_specs.lock().unwrap()[0].clone();
            (spec, act)
        };
        let (plain_spec, _) = spawned(plain.clone()).await;
        let (secret_spec, act) = spawned(with_secrets.clone()).await;
        assert_eq!(secret_spec.settings, plain_spec.settings);
        assert_eq!(secret_spec.settings.label(), plain_spec.settings.label());
        assert_eq!(secret_spec.image, plain_spec.image);

        // The reconcile warned already: no second warning.
        assert!(!act.warn_pool_secrets("acme", "default", &with_secrets));
        // A pool that drops the fields is forgotten; setting them warns again.
        assert!(!act.warn_pool_secrets("acme", "default", &plain));
        assert!(act.warn_pool_secrets("acme", "default", &with_secrets));
        // Another pool warns on its own.
        assert!(act.warn_pool_secrets("acme", "etl", &with_secrets));
        assert_eq!(
            pool_secret_fields(&with_secrets),
            ["tenant_env", "secret_env", "secret_files"]
        );
        assert!(pool_secret_fields(&plain).is_empty());
    }

    /// CLOACINA-T-1518: the Docker actuator mounts no workflow secret. It
    /// warns once while the tenant has some, and the container is as before.
    #[tokio::test]
    async fn workflow_secrets_are_not_mounted_with_one_warning() {
        struct WithSecrets;
        #[async_trait]
        impl AgentPoolSource for WithSecrets {
            async fn pools(
                &self,
                tenant_id: &str,
            ) -> Result<Vec<(String, AgentPoolSettings)>, ActuatorError> {
                FixedPools::default_pool(AgentPoolSettings::default())
                    .pools(tenant_id)
                    .await
            }
            async fn workflow_secrets(
                &self,
                _tenant_id: &str,
            ) -> Result<Vec<(String, String)>, ActuatorError> {
                Ok(vec![("orders-db".into(), "orders-db-prod".into())])
            }
        }
        let ops = Arc::new(MockOps::with_running(0));
        let act = actuator(ops.clone(), minter()).with_pools(Arc::new(WithSecrets));
        act.reconcile("acme", 1).await.unwrap();
        let spec = ops.spawn_specs.lock().unwrap()[0].clone();
        assert!(!format!("{spec:?}").contains("orders-db"), "{spec:?}");
        // The reconcile warned already.
        assert!(!act.warn_workflow_secrets("acme", &["orders-db".into()]));
        assert!(!act.warn_workflow_secrets("acme", &[]));
        assert!(act.warn_workflow_secrets("acme", &["orders-db".into()]));
    }

    #[tokio::test]
    async fn spawn_applies_image_limits_and_concurrency() {
        let settings = AgentPoolSettings {
            cpu_limit: Some("2".into()),
            memory_limit: Some("512Mi".into()),
            max_concurrency: Some(1),
            warm_worker_idle_seconds: Some(600),
            image: Some("registry.example/cloacina-agent:1.2.3".into()),
            ..Default::default()
        };
        let ops = Arc::new(MockOps::with_running(0));
        let act = actuator(ops.clone(), minter())
            .with_pools(Arc::new(FixedPools::default_pool(settings)));
        act.reconcile("acme", 1).await.unwrap();

        let specs = ops.spawn_specs.lock().unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].image, "registry.example/cloacina-agent:1.2.3");
        let host = spawn_host_config(&specs[0]).unwrap();
        assert_eq!(host.memory, Some(512 << 20));
        assert_eq!(host.nano_cpus, Some(2_000_000_000));
        assert_eq!(host.network_mode.as_deref(), Some("cloacina_net"));
        let env = spawn_env(&specs[0]);
        assert!(env.contains(&"CLOACINA_AGENT_MAX_CONCURRENCY=1".to_string()));
        // CLOACINA-T-1291: the pool's warm worker idle time.
        assert!(env.contains(&"CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS=600".to_string()));
        // CLOACINA-T-1027: the agent reports the container's limits.
        assert!(env.contains(&"CLOACINA_AGENT_CPU=2000m".to_string()));
        assert!(env.contains(&format!("CLOACINA_AGENT_MEMORY={}", 512 << 20)));
        // The pool `default` sets no pool env.
        assert!(!env.iter().any(|e| e.starts_with("CLOACINA_AGENT_POOL=")));
    }

    #[tokio::test]
    async fn spawn_with_no_settings_is_as_before_pools() {
        let ops = Arc::new(MockOps::with_running(0));
        let act = actuator(ops.clone(), minter());
        act.reconcile("acme", 1).await.unwrap();
        let specs = ops.spawn_specs.lock().unwrap();
        assert_eq!(specs[0].image, "cloacina-agent:latest");
        assert_eq!(
            spawn_env(&specs[0]),
            vec![
                "CLOACINA_SERVER=http://server:8080".to_string(),
                "CLOACINA_API_KEY=clk_test_0".to_string(),
            ]
        );
        let host = spawn_host_config(&specs[0]).unwrap();
        assert_eq!(host.memory, None);
        assert_eq!(host.nano_cpus, None);
        assert_eq!(specs[0].settings.label(), "");
    }

    /// CLOACINA-T-1256: the key gets to the container only in its environment.
    /// The body sets no command and no entrypoint. Thus nothing puts the key in
    /// the command line of the agent, which a task can read.
    #[tokio::test]
    async fn spawn_keeps_the_key_out_of_the_agents_command_line() {
        let ops = Arc::new(MockOps::with_running(0));
        let act = actuator(ops.clone(), minter());
        act.reconcile("acme", 1).await.unwrap();
        let specs = ops.spawn_specs.lock().unwrap();
        let body = spawn_body(&specs[0], "d1");
        assert_eq!(body.cmd, None);
        assert_eq!(body.entrypoint, None);
        let env = body.env.unwrap();
        assert!(env.contains(&"CLOACINA_API_KEY=clk_test_0".to_string()));
        let elsewhere = serde_json::json!({
            "labels": body.labels,
            "image": body.image,
        })
        .to_string();
        assert!(!elsewhere.contains("clk_test_0"), "{elsewhere}");
    }

    /// CLOACINA-T-1101: when the server setting is `json`, a started agent
    /// container has the variable. The default adds nothing: the test above
    /// checks the full environment.
    #[tokio::test]
    async fn spawn_gives_the_agent_the_log_format_of_the_config() {
        let mut cfg = config();
        cfg.agent_log_format = cloacina::task_logs::LogFormat::Json;
        let ops = Arc::new(MockOps::with_running(0));
        let act = DockerActuator::new(ops.clone(), minter(), cfg);
        act.reconcile("acme", 1).await.unwrap();

        let specs = ops.spawn_specs.lock().unwrap();
        assert_eq!(
            spawn_env(&specs[0]),
            vec![
                "CLOACINA_SERVER=http://server:8080".to_string(),
                "CLOACINA_API_KEY=clk_test_0".to_string(),
                "CLOACINA_AGENT_LOG_FORMAT=json".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn containers_with_old_settings_are_replaced() {
        // Two containers from before the setting, one already current.
        let label = "max_concurrency=2";
        let ops = Arc::new(MockOps::with_containers(vec![
            container("old-1", "default", ""),
            container("old-2", "default", ""),
            container("new-1", "default", label),
        ]));
        let act = actuator(ops.clone(), minter()).with_pools(Arc::new(FixedPools::default_pool(
            AgentPoolSettings {
                max_concurrency: Some(2),
                ..Default::default()
            },
        )));
        let out = act.reconcile("acme", 3).await.unwrap();
        assert_eq!(
            ops.stops.lock().unwrap().as_slice(),
            &["old-1".to_string(), "old-2".to_string()]
        );
        assert_eq!(out.stopped, 2);
        assert_eq!(out.spawned, 2);
        assert_eq!(out.running, 3);
        assert!(
            ops.spawn_specs
                .lock()
                .unwrap()
                .iter()
                .all(|s| s.settings.label() == label)
        );
    }

    #[tokio::test]
    async fn each_pool_runs_its_own_count() {
        let ops = Arc::new(MockOps::with_containers(vec![
            container("d-1", "default", ""),
            container("b-1", "big", "max_concurrency=1"),
            container("b-2", "big", "max_concurrency=1"),
            container("b-3", "big", "max_concurrency=1"),
            // A pool that no longer exists.
            container("gone-1", "gone", ""),
        ]));
        let act = actuator(ops.clone(), minter()).with_pools(Arc::new(FixedPools(vec![(
            "big".to_string(),
            AgentPoolSettings {
                max_concurrency: Some(1),
                max_agents: Some(2),
                ..Default::default()
            },
        )])));
        // 2 is the desired count of `default`; `big` runs its own 2.
        let out = act.reconcile("acme", 2).await.unwrap();
        assert_eq!(
            ops.stops.lock().unwrap().as_slice(),
            &["gone-1".to_string(), "b-1".to_string()]
        );
        let specs = ops.spawn_specs.lock().unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].pool, "default");
        assert_eq!(out.spawned, 1);
        assert_eq!(out.stopped, 2);
        assert_eq!(out.running, 4);
    }

    #[tokio::test]
    async fn a_spawn_in_another_pool_names_the_pool() {
        let ops = Arc::new(MockOps::with_running(0));
        let act = actuator(ops.clone(), minter()).with_pools(Arc::new(FixedPools(vec![(
            "big".to_string(),
            AgentPoolSettings {
                max_agents: Some(1),
                ..Default::default()
            },
        )])));
        act.reconcile("acme", 0).await.unwrap();
        let specs = ops.spawn_specs.lock().unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].pool, "big");
        assert!(spawn_env(&specs[0]).contains(&"CLOACINA_AGENT_POOL=big".to_string()));
    }

    #[tokio::test]
    async fn remove_pool_stops_only_that_pool() {
        let ops = Arc::new(MockOps::with_containers(vec![
            container("d-1", "default", ""),
            container("b-1", "big", ""),
        ]));
        let act = actuator(ops.clone(), minter());
        act.remove_pool("acme", "big").await.unwrap();
        assert_eq!(ops.stops.lock().unwrap().as_slice(), &["b-1".to_string()]);
        assert!(act.remove_pool("acme", "default").await.is_err());
    }

    /// CLOACINA-T-1095: tenant removal stops the containers of each pool.
    #[tokio::test]
    async fn remove_agents_stops_every_pool() {
        let ops = Arc::new(MockOps::with_containers(vec![
            container("d-1", "default", ""),
            container("b-1", "big", ""),
        ]));
        let act = actuator(ops.clone(), minter());
        act.remove_agents("acme").await.unwrap();
        assert_eq!(
            ops.stops.lock().unwrap().as_slice(),
            &["d-1".to_string(), "b-1".to_string()]
        );
        assert_eq!(ops.spawns.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_name_prefix_of_an_agent_key_has_its_tenant() {
        assert_eq!(agent_key_name_prefix("acme"), "agent:acme:");
    }

    /// CLOACINA-T-1055: the actuator replaces a container whose key cannot act as
    /// an agent, and revokes its key. Such a container has no key label (it
    /// started before the `agent` role), or its key is not a live `agent` key.
    #[tokio::test]
    async fn containers_on_keys_that_are_not_agent_keys_are_replaced() {
        let ops = Arc::new(MockOps::with_containers(vec![
            ContainerRef {
                key_id: None,
                ..container("before-upgrade", "default", "")
            },
            ContainerRef {
                key_id: Some("read-key".to_string()),
                ..container("on-read-key", "default", "")
            },
            container("ok", "default", ""),
        ]));
        let m = minter();
        let act = actuator(ops.clone(), m.clone());
        let out = act.reconcile("acme", 3).await.unwrap();
        assert_eq!(
            ops.stops.lock().unwrap().as_slice(),
            &["before-upgrade".to_string(), "on-read-key".to_string()]
        );
        assert_eq!(out.stopped, 2);
        assert_eq!(out.spawned, 2);
        assert_eq!(out.running, 3);
        // The key that is known is revoked by id...
        assert_eq!(
            m.revoked.lock().unwrap().as_slice(),
            &["read-key".to_string()]
        );
        // ...and every key but those of the three agents now running is
        // revoked by the sweep: that takes the key of `before-upgrade`.
        let kept = m.kept.lock().unwrap();
        assert_eq!(kept.len(), 1);
        let mut keep = kept[0].clone();
        keep.sort();
        assert_eq!(keep, vec!["k-ok", "minted-0", "minted-1"]);
        // The new containers are labelled with their key's id.
        let specs = ops.spawn_specs.lock().unwrap();
        assert_eq!(specs[0].key_id, "minted-0");
        assert_eq!(specs[0].api_key, "clk_test_0");
    }

    /// CLOACINA-T-1761: a container of an earlier version has no deployment
    /// label. The actuator owns it when the database has its key, also a revoked
    /// one. It leaves each other one alone: no stop, no revoke, no count.
    #[tokio::test]
    async fn containers_with_no_deployment_label_are_owned_by_their_key() {
        let unlabelled = |id: &str, key: Option<&str>| ContainerRef {
            key_id: key.map(str::to_string),
            labelled: false,
            ..container(id, "default", "")
        };
        let ops = Arc::new(MockOps::with_containers(vec![
            unlabelled("ours", Some("k-ours")),
            unlabelled("ours-revoked", Some("revoked")),
            unlabelled("other", Some("unknown")),
            unlabelled("no-key", None),
        ]));
        let m = minter();
        let act = actuator(ops.clone(), m.clone());
        let out = act.reconcile("acme", 1).await.unwrap();
        assert_eq!((out.running, out.spawned, out.stopped), (1, 0, 1));
        assert_eq!(*ops.stops.lock().unwrap(), ["ours-revoked"]);

        ops.stops.lock().unwrap().clear();
        act.remove_agents("acme").await.unwrap();
        assert_eq!(*ops.stops.lock().unwrap(), ["ours", "ours-revoked"]);
        assert!(!m.revoked.lock().unwrap().contains(&"unknown".to_string()));
    }

    /// Finding 12: the actuator revokes the key of a stopped container.
    #[tokio::test]
    async fn a_stopped_container_loses_its_key() {
        let ops = Arc::new(MockOps::with_running(3));
        let m = minter();
        let act = actuator(ops.clone(), m.clone());
        act.reconcile("acme", 1).await.unwrap();
        assert_eq!(
            m.revoked.lock().unwrap().as_slice(),
            &["k-c0".to_string(), "k-c1".to_string()]
        );
        assert_eq!(m.kept.lock().unwrap()[0], vec!["k-c2".to_string()]);

        // A removed pool: its containers stop and their keys are revoked.
        let ops = Arc::new(MockOps::with_containers(vec![
            container("d-1", "default", ""),
            container("b-1", "big", ""),
        ]));
        let m = minter();
        let act = actuator(ops.clone(), m.clone());
        act.remove_pool("acme", "big").await.unwrap();
        assert_eq!(m.revoked.lock().unwrap().as_slice(), &["k-b-1".to_string()]);
    }

    #[test]
    fn kind_is_docker() {
        let ops = Arc::new(MockOps::with_running(0));
        let minter = Arc::new(MockMinter::default());
        assert_eq!(actuator(ops, minter).kind(), "docker");
    }

    #[test]
    fn config_defaults() {
        let c = DockerConfig::from_lookup(|_| None);
        assert_eq!(c.image, "cloacina-agent:latest");
        assert_eq!(c.network, None);
        assert_eq!(c.server_url, "http://server:8080");
    }
}
