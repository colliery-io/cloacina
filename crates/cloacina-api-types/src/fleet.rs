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

//! API types of the agent fleet.

use serde::{Deserialize, Serialize};

/// One live agent of the fleet roster, which the server keeps in the
/// database.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AgentInfo {
    /// The id of the agent. The agent gives it at registration.
    pub agent_id: String,
    /// The target triple of the agent, for example `x86_64-unknown-linux-gnu`.
    /// The fleet sends an agent only the packages that have a build for its
    /// platform.
    pub target_triple: String,
    /// The largest number of tasks that the agent runs at one time.
    pub max_concurrency: u32,
    /// The number of tasks that the agent runs now.
    pub in_flight: u32,
    /// The free capacity of the agent at its last heartbeat: `max_concurrency -
    /// in_flight`.
    pub available_capacity: u32,
    /// Seconds since the last heartbeat of this agent. An operator reads it
    /// to see if the agent is alive. The server computes it from the
    /// wall-clock time of the heartbeat in the roster.
    pub seconds_since_heartbeat: u64,
    /// The capability tags that the agent gives at registration
    /// (`--capabilities`).
    pub capabilities: Vec<String>,
    /// The tenant that the agent registered for, if any.
    pub tenant_id: Option<String>,
}

/// The name of the pool that each tenant has. An agent that registers no pool
/// is in it, and a task that names no pool runs in it.
pub const DEFAULT_AGENT_POOL: &str = "default";

/// The default of an agent's own share of its memory, as
/// the agent's `--reserved-memory` reads it: `128Mi`. The agent keeps this
/// much for itself and offers the rest of its memory to tasks. The server
/// uses the same value when it checks, at publish, that a task fits one
/// agent of its pool.
pub const DEFAULT_AGENT_RESERVED_MEMORY: &str = "128Mi";

/// [`DEFAULT_AGENT_RESERVED_MEMORY`] in bytes.
pub const DEFAULT_AGENT_RESERVED_MEMORY_BYTES: u64 = 128 << 20;

/// Prefix of the capability an agent registers to say which pool it is in
/// (`pool:<name>`).
pub const AGENT_POOL_CAPABILITY_PREFIX: &str = "pool:";

/// The pool an agent is in, from the capabilities it registered: the first
/// `pool:<name>` capability, or [`DEFAULT_AGENT_POOL`] when it has none.
pub fn agent_pool_of(capabilities: &[String]) -> &str {
    capabilities
        .iter()
        .find_map(|c| c.strip_prefix(AGENT_POOL_CAPABILITY_PREFIX))
        .filter(|name| !name.is_empty())
        .unwrap_or(DEFAULT_AGENT_POOL)
}

/// Settings of one agent pool of a tenant, as a request
/// sends them (`PUT /v1/tenants/{tenant_id}/pools/{pool}`).
///
/// Each field is optional. A field that is absent means the server-wide
/// default (`CLOACINA_AGENT_*` on the server). The settings apply to every
/// managed agent of the pool: a pool has one size of agent.
///
/// The server refuses a request with an unknown field. The answers of the
/// pool routes carry [`AgentPoolSettingsInfo`], which ignores an unknown
/// field. Thus an older client reads an answer of a newer server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentPoolSettings {
    /// CPU request of the agent container, a Kubernetes quantity (`500m`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_request: Option<String>,
    /// Memory request of the agent container, a Kubernetes quantity (`8Gi`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_request: Option<String>,
    /// CPU limit of the agent container, a Kubernetes quantity (`4`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_limit: Option<String>,
    /// Memory limit of the agent container, a Kubernetes quantity (`32Gi`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit: Option<String>,
    /// How many tasks one agent runs at the same time (the agent's
    /// `--max-concurrency`). Absent: the agent's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<u32>,
    /// Seconds an idle warm worker process stays alive before the agent ends
    /// it (the agent's `--warm-worker-idle-seconds`), 1 to 86400. Absent: the
    /// agent's own default, 60.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_worker_idle_seconds: Option<u32>,
    /// Agent image. Absent: the server-wide `CLOACINA_AGENT_IMAGE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Name of the Kubernetes ServiceAccount the agent pods run as. The
    /// actuator creates it in the tenant namespace. Absent: the namespace's
    /// `default` ServiceAccount.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_account_name: Option<String>,
    /// Annotations the actuator puts on that ServiceAccount (for a cloud
    /// workload identity). Needs `service_account_name`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub service_account_annotations: std::collections::BTreeMap<String, String>,
    /// Labels that the actuator adds to the pods of the pool (the pod
    /// template of its Deployment). Some identity systems select pods by a
    /// label. The server refuses the labels that the actuator sets itself.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub pod_labels: std::collections::BTreeMap<String, String>,
    /// Annotations that the actuator adds to the pods of the pool (the pod
    /// template of its Deployment).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub pod_annotations: std::collections::BTreeMap<String, String>,
    /// The pod's `automountServiceAccountToken`. Absent means `false`: the
    /// pod mounts no ServiceAccount token. The agent does not call the
    /// Kubernetes API. Set `true` for a pool whose identity system needs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automount_service_account_token: Option<bool>,
    /// Extra egress rules for the pool's pods, added to the default (cluster
    /// DNS and the server only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_egress: Vec<AgentEgressRule>,
    /// Fewest agents of the pool, at most `max_agents`. The pool scales
    /// between the two on the work that waits for it. It goes back to this
    /// count when it is idle; `0` lets it scale to zero. Absent: the pool
    /// keeps `max_agents` agents. Not for the pool `default`: its floor is the
    /// server-wide `CLOACINA_AUTOSCALE_FLOOR`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_agents: Option<u32>,
    /// Most agents of the pool. Not for the pool `default`: its max is the
    /// agent limit of the tenant (`/v1/tenants/{tenant_id}/limits`). Each
    /// other pool must have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_agents: Option<u32>,
    /// Whether the pods get the tenant's Secret `cloacina-tenant-env` as
    /// `envFrom`. Absent means `true`. `false` leaves it out of this pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_env: Option<bool>,
    /// Kubernetes Secrets in the tenant namespace whose keys the pods get as
    /// environment variables (`envFrom`), in this order, after
    /// `cloacina-tenant-env`. On a key in two Secrets, the later Secret wins.
    /// Each Secret must exist: a pod waits until it does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_env: Vec<String>,
    /// Kubernetes Secrets in the tenant namespace that the pods mount as
    /// files, read-only, mode 0440.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_files: Vec<AgentPoolSecretFile>,
}

/// The folder under which a pool mounts its Secret files. An entry with no
/// `mount_path` goes to `<root>/<secret>`, and a `mount_path` must be below it.
pub const POOL_SECRET_FILES_ROOT: &str = "/var/run/cloacina/secrets";

/// One Kubernetes Secret that the pods of a pool mount as files: one file
/// per key of the Secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentPoolSecretFile {
    /// Name of the Secret in the tenant namespace.
    pub secret: String,
    /// Folder of the files, below `/var/run/cloacina/secrets`. Absent:
    /// `/var/run/cloacina/secrets/<secret>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_path: Option<String>,
}

impl AgentPoolSecretFile {
    /// The folder of the files of the Secret: `mount_path`, or else
    /// `<POOL_SECRET_FILES_ROOT>/<secret>`.
    pub fn effective_mount_path(&self) -> String {
        match &self.mount_path {
            Some(path) => path.clone(),
            None => format!("{POOL_SECRET_FILES_ROOT}/{}", self.secret),
        }
    }
}

/// One extra egress rule: a CIDR block the agent pods may reach, on the listed
/// ports. No ports means every port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentEgressRule {
    /// IPv4 or IPv6 CIDR block, with no host bits set (`198.51.100.0/24`).
    pub cidr: String,
    /// Ports the rule allows. Empty: every port.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<AgentEgressPort>,
}

/// One port of an [`AgentEgressRule`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct AgentEgressPort {
    /// Port number, 1 to 65535.
    pub port: u16,
    /// `TCP` (the default), `UDP` or `SCTP`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
}

/// The settings of one agent pool, as the pool routes return them. The same
/// fields and the same JSON as [`AgentPoolSettings`], but it ignores an
/// unknown field. Thus a client reads an answer of a newer server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AgentPoolSettingsInfo {
    /// CPU request of the agent container, a Kubernetes quantity (`500m`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_request: Option<String>,
    /// Memory request of the agent container, a Kubernetes quantity (`8Gi`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_request: Option<String>,
    /// CPU limit of the agent container, a Kubernetes quantity (`4`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_limit: Option<String>,
    /// Memory limit of the agent container, a Kubernetes quantity (`32Gi`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit: Option<String>,
    /// How many tasks one agent runs at the same time. Absent: the agent's
    /// own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<u32>,
    /// Seconds an idle warm worker process stays alive. Absent: the agent's
    /// own default, 60.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_worker_idle_seconds: Option<u32>,
    /// Agent image. Absent: the server-wide `CLOACINA_AGENT_IMAGE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Name of the Kubernetes ServiceAccount the agent pods run as. Absent:
    /// the namespace's `default` ServiceAccount.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_account_name: Option<String>,
    /// Annotations the actuator puts on that ServiceAccount.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub service_account_annotations: std::collections::BTreeMap<String, String>,
    /// Labels that the actuator adds to the pods of the pool.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub pod_labels: std::collections::BTreeMap<String, String>,
    /// Annotations that the actuator adds to the pods of the pool.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub pod_annotations: std::collections::BTreeMap<String, String>,
    /// The pod's `automountServiceAccountToken`. Absent means `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automount_service_account_token: Option<bool>,
    /// Extra egress rules for the pool's pods, added to the default (cluster
    /// DNS and the server only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_egress: Vec<AgentEgressRuleInfo>,
    /// Fewest agents of the pool. Absent: the pool keeps `max_agents` agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_agents: Option<u32>,
    /// Most agents of the pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_agents: Option<u32>,
    /// Whether the pods get `cloacina-tenant-env` as `envFrom`. Absent means
    /// `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_env: Option<bool>,
    /// Secrets the pods get as `envFrom`, in order, after
    /// `cloacina-tenant-env`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_env: Vec<String>,
    /// Secrets the pods mount as files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_files: Vec<AgentPoolSecretFileInfo>,
}

/// One Secret a pool mounts as files, as the pool routes return it. It
/// ignores an unknown field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AgentPoolSecretFileInfo {
    /// Name of the Secret in the tenant namespace.
    pub secret: String,
    /// Folder of the files. Absent: `/var/run/cloacina/secrets/<secret>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_path: Option<String>,
}

impl From<AgentPoolSecretFile> for AgentPoolSecretFileInfo {
    fn from(f: AgentPoolSecretFile) -> Self {
        Self {
            secret: f.secret,
            mount_path: f.mount_path,
        }
    }
}

impl From<AgentPoolSecretFileInfo> for AgentPoolSecretFile {
    fn from(f: AgentPoolSecretFileInfo) -> Self {
        Self {
            secret: f.secret,
            mount_path: f.mount_path,
        }
    }
}

/// One extra egress rule, as the pool routes return it. It ignores an
/// unknown field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AgentEgressRuleInfo {
    /// IPv4 or IPv6 CIDR block.
    pub cidr: String,
    /// Ports the rule allows. Empty: every port.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<AgentEgressPortInfo>,
}

/// One port of an [`AgentEgressRuleInfo`]. It ignores an unknown field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AgentEgressPortInfo {
    /// Port number, 1 to 65535.
    pub port: u16,
    /// `TCP` (the default), `UDP` or `SCTP`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
}

impl From<AgentEgressPort> for AgentEgressPortInfo {
    fn from(p: AgentEgressPort) -> Self {
        Self {
            port: p.port,
            protocol: p.protocol,
        }
    }
}

impl From<AgentEgressPortInfo> for AgentEgressPort {
    fn from(p: AgentEgressPortInfo) -> Self {
        Self {
            port: p.port,
            protocol: p.protocol,
        }
    }
}

impl From<AgentEgressRule> for AgentEgressRuleInfo {
    fn from(r: AgentEgressRule) -> Self {
        Self {
            cidr: r.cidr,
            ports: r.ports.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<AgentEgressRuleInfo> for AgentEgressRule {
    fn from(r: AgentEgressRuleInfo) -> Self {
        Self {
            cidr: r.cidr,
            ports: r.ports.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<AgentPoolSettings> for AgentPoolSettingsInfo {
    fn from(s: AgentPoolSettings) -> Self {
        Self {
            cpu_request: s.cpu_request,
            memory_request: s.memory_request,
            cpu_limit: s.cpu_limit,
            memory_limit: s.memory_limit,
            max_concurrency: s.max_concurrency,
            warm_worker_idle_seconds: s.warm_worker_idle_seconds,
            image: s.image,
            service_account_name: s.service_account_name,
            service_account_annotations: s.service_account_annotations,
            pod_labels: s.pod_labels,
            pod_annotations: s.pod_annotations,
            automount_service_account_token: s.automount_service_account_token,
            extra_egress: s.extra_egress.into_iter().map(Into::into).collect(),
            min_agents: s.min_agents,
            max_agents: s.max_agents,
            tenant_env: s.tenant_env,
            secret_env: s.secret_env,
            secret_files: s.secret_files.into_iter().map(Into::into).collect(),
        }
    }
}

/// The settings that a client read, to send back in a request. The client
/// dropped each field that it does not know when it read them.
impl From<AgentPoolSettingsInfo> for AgentPoolSettings {
    fn from(s: AgentPoolSettingsInfo) -> Self {
        Self {
            cpu_request: s.cpu_request,
            memory_request: s.memory_request,
            cpu_limit: s.cpu_limit,
            memory_limit: s.memory_limit,
            max_concurrency: s.max_concurrency,
            warm_worker_idle_seconds: s.warm_worker_idle_seconds,
            image: s.image,
            service_account_name: s.service_account_name,
            service_account_annotations: s.service_account_annotations,
            pod_labels: s.pod_labels,
            pod_annotations: s.pod_annotations,
            automount_service_account_token: s.automount_service_account_token,
            extra_egress: s.extra_egress.into_iter().map(Into::into).collect(),
            min_agents: s.min_agents,
            max_agents: s.max_agents,
            tenant_env: s.tenant_env,
            secret_env: s.secret_env,
            secret_files: s.secret_files.into_iter().map(Into::into).collect(),
        }
    }
}

/// One agent pool of a tenant, as the pool routes return it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AgentPoolInfo {
    /// The tenant of the pool.
    pub tenant_id: String,
    /// Pool name. Every tenant has `default`.
    pub pool: String,
    /// The settings of the pool, as the server stores them. A field that is
    /// absent means the server-wide default.
    pub settings: AgentPoolSettingsInfo,
    /// How many agents the server keeps for the pool: the tenant's desired
    /// count for `default`, the pool's `max_agents` for another pool.
    pub desired_agents: u32,
    /// How many agents of the pool are alive now, of those that registered.
    pub live_agents: u32,
    /// What stops the agents of the pool from starting, one sentence each
    /// (CLOACINA-T-1511). The Kubernetes actuator reads it from the pod
    /// status and the pod events of the pool. It names each Secret of the
    /// pool that is not in the tenant namespace, and a tenant namespace that
    /// belongs to a different deployment. Empty when nothing is wrong,
    /// and with an actuator that does not check. An answer of an older
    /// server has no such field: it decodes as empty.
    #[serde(default)]
    pub problems: Vec<String>,
    /// `file`: the tenants file declares the pool. `api`: the API manages
    /// it (CLOACINA-T-1516). An answer of an older server has no such
    /// field: it decodes as `api`.
    #[serde(default)]
    pub managed_by: crate::tenants::ManagedBy,
}

/// A tenant's fleet-scaling view: requested count, live count, and the ceiling.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FleetScaleInfo {
    /// The tenant.
    pub tenant_id: String,
    /// The tenant's requested agent count (self-service provisioning target).
    pub desired_count: u32,
    /// Agents of this tenant that are live now (with a recent heartbeat). The
    /// server reads them from the roster in the database. The count is of the
    /// WHOLE fleet, whatever server replica each agent registered with.
    pub actual_count: u32,
    /// The hard ceiling of provisioning: the override of the tenant if it has
    /// one, else the platform default.
    pub effective_limit: u32,
    /// Platform-wide default (`CLOACINA_DEFAULT_MAX_AGENTS`).
    pub default_max_agents: u32,
}

/// Set (or replace) the exception to the agent limit of a tenant. Only a
/// platform admin key can do this.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SetAgentLimitRequest {
    /// The largest number of agents that the tenant may have.
    pub max_agents: u32,
}

/// The agent limit that applies to a tenant, and where it comes from.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TenantAgentLimitInfo {
    /// The tenant.
    pub tenant_id: String,
    /// Platform-wide default (`CLOACINA_DEFAULT_MAX_AGENTS`).
    pub default_max_agents: u32,
    /// The exception of the tenant, if it has one (else the default applies).
    pub tenant_override: Option<u32>,
    /// The limit that the server enforces: the override if the tenant has
    /// one, else the default.
    pub effective_limit: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// CLOACINA-T-1028: the text and the byte form of the default are one value.
    #[test]
    fn the_reserved_memory_default_is_one_value_in_both_forms() {
        assert_eq!(
            crate::resources::parse_memory_bytes(DEFAULT_AGENT_RESERVED_MEMORY),
            Ok(DEFAULT_AGENT_RESERVED_MEMORY_BYTES)
        );
    }

    #[test]
    fn agent_pool_of_reads_the_pool_capability() {
        assert_eq!(agent_pool_of(&caps(&[])), "default");
        assert_eq!(agent_pool_of(&caps(&["python", "gpu"])), "default");
        assert_eq!(agent_pool_of(&caps(&["python", "pool:big"])), "big");
        assert_eq!(agent_pool_of(&caps(&["pool:default"])), "default");
        // An empty name is no pool; the first pool capability wins.
        assert_eq!(agent_pool_of(&caps(&["pool:"])), "default");
        assert_eq!(agent_pool_of(&caps(&["pool:a", "pool:b"])), "a");
        // Only the exact prefix counts.
        assert_eq!(agent_pool_of(&caps(&["pools:big", "spool:big"])), "default");
    }

    #[test]
    fn pool_settings_serialize_only_what_is_set() {
        assert_eq!(
            serde_json::to_string(&AgentPoolSettings::default()).unwrap(),
            "{}"
        );
        let s: AgentPoolSettings =
            serde_json::from_str(r#"{"memory_limit":"32Gi","max_agents":2}"#).unwrap();
        assert_eq!(s.memory_limit.as_deref(), Some("32Gi"));
        assert_eq!(s.max_agents, Some(2));
        // A misspelt field is refused, not ignored.
        assert!(serde_json::from_str::<AgentPoolSettings>(r#"{"memory_limt":"32Gi"}"#).is_err());
    }

    /// CLOACINA-T-1149: the request types refuse an unknown field at each
    /// level.
    #[test]
    fn pool_request_types_refuse_an_unknown_field() {
        assert!(serde_json::from_str::<AgentEgressPort>(r#"{"port":443,"new":1}"#).is_err());
        assert!(
            serde_json::from_str::<AgentEgressRule>(r#"{"cidr":"198.51.100.0/24","new":1}"#)
                .is_err()
        );
        assert!(
            serde_json::from_str::<AgentPoolSettings>(
                r#"{"extra_egress":[{"cidr":"198.51.100.0/24","ports":[{"port":443,"new":1}]}]}"#
            )
            .is_err()
        );
    }

    /// CLOACINA-T-1149: an answer of a newer server, with a field this
    /// client does not know at each level, decodes.
    #[test]
    fn pool_answer_with_an_unknown_field_decodes() {
        let answer = r#"{
            "tenant_id": "acme",
            "pool": "big",
            "settings": {
                "memory_limit": "32Gi",
                "max_agents": 2,
                "a_new_setting": {"x": 1},
                "extra_egress": [{
                    "cidr": "198.51.100.0/24",
                    "a_new_rule_field": true,
                    "ports": [{"port": 443, "protocol": "TCP", "a_new_port_field": "y"}]
                }]
            },
            "desired_agents": 2,
            "live_agents": 1
        }"#;
        let info: AgentPoolInfo = serde_json::from_str(answer).unwrap();
        // CLOACINA-T-1511: an answer with no `problems` decodes as empty.
        assert!(info.problems.is_empty());
        assert_eq!(info.settings.memory_limit.as_deref(), Some("32Gi"));
        assert_eq!(info.settings.max_agents, Some(2));
        assert_eq!(info.settings.extra_egress[0].cidr, "198.51.100.0/24");
        assert_eq!(info.settings.extra_egress[0].ports[0].port, 443);
    }

    /// CLOACINA-T-1149: the request and the response type write the same
    /// JSON, and convert both ways with no loss.
    #[test]
    fn pool_request_and_response_types_write_the_same_json() {
        let settings = AgentPoolSettings {
            memory_limit: Some("32Gi".to_string()),
            pod_labels: [("team".to_string(), "data".to_string())].into(),
            extra_egress: vec![AgentEgressRule {
                cidr: "198.51.100.0/24".to_string(),
                ports: vec![AgentEgressPort {
                    port: 443,
                    protocol: Some("TCP".to_string()),
                }],
            }],
            max_agents: Some(2),
            ..Default::default()
        };
        let info = AgentPoolSettingsInfo::from(settings.clone());
        assert_eq!(
            serde_json::to_value(&settings).unwrap(),
            serde_json::to_value(&info).unwrap()
        );
        assert_eq!(AgentPoolSettings::from(info), settings);
        assert_eq!(
            serde_json::to_string(&AgentPoolSettingsInfo::default()).unwrap(),
            "{}"
        );
    }

    /// CLOACINA-T-1510: the pool Secret fields convert both ways with no
    /// loss. Both types write the same JSON. A field that has no value is
    /// not in the JSON. A body of 0.13 decodes with none of them.
    #[test]
    fn pool_secret_fields_round_trip() {
        let settings = AgentPoolSettings {
            tenant_env: Some(false),
            secret_env: vec!["b".into(), "a".into()],
            secret_files: vec![
                AgentPoolSecretFile {
                    secret: "tls".into(),
                    mount_path: None,
                },
                AgentPoolSecretFile {
                    secret: "ssh".into(),
                    mount_path: Some("/var/run/cloacina/secrets/ssh-keys".into()),
                },
            ],
            ..Default::default()
        };
        let info = AgentPoolSettingsInfo::from(settings.clone());
        let json = serde_json::to_value(&settings).unwrap();
        assert_eq!(json, serde_json::to_value(&info).unwrap());
        assert_eq!(
            json,
            serde_json::json!({
                "tenant_env": false,
                "secret_env": ["b", "a"],
                "secret_files": [
                    { "secret": "tls" },
                    { "secret": "ssh", "mount_path": "/var/run/cloacina/secrets/ssh-keys" },
                ],
            })
        );
        assert_eq!(AgentPoolSettings::from(info), settings);
        assert_eq!(
            serde_json::from_value::<AgentPoolSettings>(json).unwrap(),
            settings
        );

        let old: AgentPoolSettings =
            serde_json::from_str(r#"{"memory_limit":"2Gi","max_agents":1}"#).unwrap();
        assert_eq!(old.tenant_env, None);
        assert!(old.secret_env.is_empty() && old.secret_files.is_empty());

        // An entry refuses an unknown field in a request, and ignores it in
        // an answer.
        assert!(
            serde_json::from_str::<AgentPoolSettings>(
                r#"{"secret_files":[{"secret":"tls","mountpath":"/x"}]}"#
            )
            .is_err()
        );
        let info: AgentPoolSettingsInfo =
            serde_json::from_str(r#"{"secret_files":[{"secret":"tls","new":1}]}"#).unwrap();
        assert_eq!(info.secret_files[0].secret, "tls");
    }

    #[test]
    fn a_secret_file_mounts_below_the_root_by_default() {
        let f = AgentPoolSecretFile {
            secret: "etl-tls".into(),
            mount_path: None,
        };
        assert_eq!(
            f.effective_mount_path(),
            "/var/run/cloacina/secrets/etl-tls"
        );
        let f = AgentPoolSecretFile {
            mount_path: Some("/var/run/cloacina/secrets/x".into()),
            ..f
        };
        assert_eq!(f.effective_mount_path(), "/var/run/cloacina/secrets/x");
    }
}
