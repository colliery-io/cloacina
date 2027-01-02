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

//! Kubernetes fleet actuator (CLOACINA-T-0814, COLLIERY-I-0126).
//!
//! This is the production counterpart of the Docker development actuator
//! ([`super::docker`]). It makes the running agent count of a tenant agree
//! with the desired count. It sets `replicas` of one `cloacina-agent`
//! `Deployment` in the **own namespace of the tenant**
//! (`cloacina-tenant-<sanitized>`, REQ-007). Before each change in a namespace,
//! [`super::namespaces`] checks its owner.
//!
//! The agent pods register themselves through the usual `cloacina-agent` path.
//! They use a key of the tenant that [`KeyMinter`] mints. A `Secret` of the
//! tenant delivers the key as `CLOACINA_API_KEY`.
//!
//! [`KubeOps`] holds the Kubernetes API, and [`KeyMinter`] holds the agent key
//! mint (the Docker actuator uses the same trait). Thus a unit test of
//! [`KubernetesActuator::reconcile`] needs NO live cluster and NO database.
//! The test checks the counts of the ensure, scale and mint calls.
//!
//! ## Pools (CLOACINA-T-1021)
//! The agents of a tenant are in pools, with one `Deployment` for each pool in
//! the namespace of the tenant. The pool `default` keeps the name
//! `cloacina-agent`. Another pool is `cloacina-agent-<pool>`. On each
//! reconcile, the settings of each pool come from [`AgentPoolSource`]:
//! resources, concurrency, image, service account and extra egress. The
//! actuator applies them with server-side apply. Thus a changed setting
//! changes the pod template, and Kubernetes rolls the Deployment.
//!
//! ## Tenant isolation (NFR-004 / REQ-007)
//! `tenant_namespace(tenant)` is the key of each namespace, Deployment and
//! Secret. Thus the actuator touches only the namespace of the tenant that it
//! reconciles.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use tracing::{info, warn};

use cloacina::database::Database;
use cloacina_api_types::{
    AgentEgressRule, AgentPoolSecretFile, AgentPoolSettings, DEFAULT_AGENT_POOL,
};

use super::docker::{DalKeyMinter, KeyMinter, minter_with_notice};
use super::namespaces::{DalRecords, TenantNamespaces, namespace_prefix};
use super::settings::{AgentPoolSource, DalPoolSource, DefaultPoolOnly, fixed_agent_count};
use super::{ActuatorError, FleetActuator, ReconcileOutcome, reconcile_delta};

/// The label that marks a workload as managed by the actuator.
pub(super) const LABEL_MANAGED: &str = "cloacina.managed";
/// The label that ties a managed workload to its tenant.
const LABEL_TENANT: &str = "cloacina.tenant";
/// The Kubernetes app label (the same as the convention of the chart).
const LABEL_APP: &str = "app.kubernetes.io/name";
/// The `--agent-id` of the agent (CLOACINA-T-1145). The actuator sets it to
/// the name of the pod.
pub const AGENT_ID_ENV: &str = "CLOACINA_AGENT_ID";

/// The label that names the pool of the workload of a pool. The pool
/// `default` does not get it, so its objects stay as they were before pools.
const LABEL_POOL: &str = "cloacina.pool";

/// The pod label keys that the actuator sets itself. The `pod_labels` of a
/// pool cannot set them. `LABEL_APP` is the selector of the Deployment,
/// which cannot change after Kubernetes creates the Deployment.
pub const RESERVED_POD_LABELS: [&str; 4] = [LABEL_APP, LABEL_MANAGED, LABEL_TENANT, LABEL_POOL];

/// The name of the agent `Deployment` of the pool `default`. It is in the
/// namespace of the tenant, so the name does not need the tenant. The
/// Deployment of another pool is `cloacina-agent-<pool>`: see
/// [`pool_deployment_name`].
const AGENT_DEPLOYMENT_NAME: &str = "cloacina-agent";
/// The name of the `Secret` of each tenant that holds the agent key.
pub const AGENT_SECRET_NAME: &str = "cloacina-agent-key";
/// The key in [`AGENT_SECRET_NAME`] that holds the plaintext agent key.
const AGENT_SECRET_KEY: &str = "api-key";
/// The name of the `Secret` of each tenant whose keys each agent of the
/// tenant gets as environment variables (CLOACINA-T-1290). Providers read
/// their credentials from them (COLLIERY-I-0696, decisions 12 to 20). The
/// deployment team creates and fills it in the namespace of the tenant. The
/// actuator only refers to it, as optional, so an agent with no such Secret
/// starts as before. A pod reads only Secrets of its own namespace. Thus the
/// agents of a tenant never get the Secret of another tenant.
pub const TENANT_ENV_SECRET_NAME: &str = "cloacina-tenant-env";
/// The pod template annotation that names the id of the API key in the Secret
/// (CLOACINA-T-1055). It tells the actuator which key the agents of the tenant
/// hold. A new key changes the template, so the Deployment rolls.
///
/// The same annotation on the Deployment itself names the key that the Secret
/// holds now. It rolls nothing (CLOACINA-T-1488).
const KEY_ID_ANNOTATION: &str = "cloacina.io/agent-key-id";
/// The name of the agent `NetworkPolicy` of each tenant (REQ-007,
/// CLOACINA-T-0819).
const AGENT_NETWORK_POLICY_NAME: &str = "cloacina-agent-fleet";

/// The prefix of the `NetworkPolicy` of a pool, which has its extra egress.
const POOL_NETWORK_POLICY_PREFIX: &str = "cloacina-agent-pool-";

/// The name of the agent `Deployment` of a pool. It is also the value of the
/// `app.kubernetes.io/name` pod label of the pool, so no two pools select the
/// same pods.
pub fn pool_deployment_name(pool: &str) -> String {
    if pool == DEFAULT_AGENT_POOL {
        AGENT_DEPLOYMENT_NAME.to_string()
    } else {
        format!("{AGENT_DEPLOYMENT_NAME}-{pool}")
    }
}

/// The name of the `NetworkPolicy` of a pool.
pub fn pool_network_policy_name(pool: &str) -> String {
    format!("{POOL_NETWORK_POLICY_PREFIX}{pool}")
}

/// The uid and gid of the agent image (`docker/Dockerfile.agent:70-76`). The
/// pod and container `securityContext` use them, so a PodSecurity
/// `restricted` cluster admits the pod.
const AGENT_RUN_AS: i64 = 10001;
/// The field manager of the server-side apply. It owns the namespace, Secret
/// and Deployment objects. It does NOT own `spec.replicas`, which a separate
/// patch sets. Thus the apply of the actuator never conflicts with its own
/// scale.
const FIELD_MANAGER: &str = "cloacina-fleet-actuator";

/// The maximum length of a DNS-1123 label (Kubernetes namespace and object
/// names).
const DNS_LABEL_MAX: usize = 63;

/// The requests and limits of the agent container. The defaults fit the real
/// use of the agent. It embeds a CPython interpreter (PyO3), unpacks a
/// `workflow/` and `vendor/` tree, and `dlopen`s cdylibs. Thus the memory
/// limit is large (1Gi), so that a Python package with vendored dependencies
/// does not get an OOM kill. The CPU request is small: the agent is a
/// WebSocket client that is mostly idle and uses more CPU under load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentResources {
    /// The CPU request, as a Kubernetes quantity (default `250m`).
    pub cpu_request: String,
    /// The memory request, as a Kubernetes quantity (default `256Mi`).
    pub memory_request: String,
    /// The CPU limit, as a Kubernetes quantity (default `1`).
    pub cpu_limit: String,
    /// The memory limit, as a Kubernetes quantity (default `1Gi`).
    pub memory_limit: String,
}

impl Default for AgentResources {
    fn default() -> Self {
        Self {
            cpu_request: "250m".to_string(),
            memory_request: "256Mi".to_string(),
            cpu_limit: "1".to_string(),
            memory_limit: "1Gi".to_string(),
        }
    }
}

impl AgentResources {
    /// The resources of the server settings: `CLOACINA_AGENT_CPU_REQUEST`,
    /// `_MEMORY_REQUEST`, `_CPU_LIMIT`, `_MEMORY_LIMIT`, each with its default.
    pub fn from_env() -> Self {
        Self::from_lookup(&env_lookup)
    }

    /// [`Self::from_env`] over any lookup, so tests need no process
    /// environment.
    fn from_lookup(lookup: &impl Fn(&str) -> Option<String>) -> Self {
        let get = |key: &str| nonempty(lookup, key);
        let defaults = Self::default();
        Self {
            cpu_request: get("CLOACINA_AGENT_CPU_REQUEST").unwrap_or(defaults.cpu_request),
            memory_request: get("CLOACINA_AGENT_MEMORY_REQUEST").unwrap_or(defaults.memory_request),
            cpu_limit: get("CLOACINA_AGENT_CPU_LIMIT").unwrap_or(defaults.cpu_limit),
            memory_limit: get("CLOACINA_AGENT_MEMORY_LIMIT").unwrap_or(defaults.memory_limit),
        }
    }

    /// These resources, with the values that a pool sets in place of these
    /// values.
    pub fn with_pool(&self, pool: &AgentPoolSettings) -> Self {
        let pick = |own: &Option<String>, default: &String| own.clone().unwrap_or(default.clone());
        Self {
            cpu_request: pick(&pool.cpu_request, &self.cpu_request),
            memory_request: pick(&pool.memory_request, &self.memory_request),
            cpu_limit: pick(&pool.cpu_limit, &self.cpu_limit),
            memory_limit: pick(&pool.memory_limit, &self.memory_limit),
        }
    }
}

/// Where `cloacina-server` runs, so that the agent `NetworkPolicy` of each
/// tenant can allow egress from the agents to the server (CLOACINA-T-0819). The
/// chart gives it through `CLOACINA_SERVER_NAMESPACE`,
/// `CLOACINA_SERVER_POD_SELECTOR` and `CLOACINA_SERVER_PORT`.
#[derive(Debug, Clone)]
pub struct ServerEndpoint {
    /// The namespace of the server pods (`.Release.Namespace`).
    pub namespace: String,
    /// The server pod labels (the `selectorLabels` of the chart) that the egress
    /// rule selects.
    pub pod_labels: BTreeMap<String, String>,
    /// The server pod port that the agents connect to (containerPort and service
    /// port, 8080).
    pub port: u16,
}

/// The Kubernetes actuator configuration, read from the environment. It is
/// the same as [`super::docker::DockerConfig`] without the Docker network
/// setting. Pods in the cluster reach the server through the DNS name of the
/// Service.
#[derive(Debug, Clone)]
pub struct KubernetesConfig {
    /// The agent image (`CLOACINA_AGENT_IMAGE`, default `cloacina-agent:latest`).
    pub image: String,
    /// The server URL that the agent gets as `CLOACINA_SERVER`
    /// (`CLOACINA_AGENT_SERVER_URL`, default `http://server:8080`).
    pub server_url: String,
    /// The resource requests and limits of the agent container
    /// (`CLOACINA_AGENT_*`).
    pub resources: AgentResources,
    /// Whether to install an agent `NetworkPolicy` for each tenant
    /// (`CLOACINA_FLEET_NETWORK_POLICY`, default ON). It is a second layer of
    /// defense for REQ-007.
    pub network_policy_enabled: bool,
    /// The server endpoint that the egress of the NetworkPolicy allows. `None`
    /// when the chart does not give it. Then, with `network_policy_enabled`, the
    /// server does not start (`preflight`, CLOACINA-T-1069).
    pub server_endpoint: Option<ServerEndpoint>,
    /// The namespace of the cluster DNS service (`CLOACINA_FLEET_DNS_NAMESPACE`,
    /// default `kube-system`).
    pub dns_namespace: String,
    /// The log format of the agents (`CLOACINA_AGENT_LOG_FORMAT`, default
    /// `text`). The actuator sets the same variable on each agent pod
    /// (CLOACINA-T-1101). The server checks the value at start and gives it here.
    /// [`KubernetesConfig::from_env`] keeps the default.
    pub agent_log_format: cloacina::task_logs::LogFormat,
    /// How long a managed agent drains on SIGTERM, in seconds
    /// (`CLOACINA_AGENT_DRAIN_SECONDS`, the name that the agent uses,
    /// CLOACINA-T-1029, CLOACINA-T-1202). No value: the default of the agent, and
    /// no grace period on the pod (the Kubernetes default).
    pub agent_drain_seconds: Option<u32>,
    /// The PEM of the extra CA certificates of the server (CLOACINA-T-1398). The
    /// actuator writes it to the Secret [`EXTRA_CA_SECRET_NAME`] of each tenant
    /// namespace. It mounts the Secret into the agent and compiler pods. `None`:
    /// no Secret, no mount, and the manifests are as before.
    pub extra_ca_bundle: Option<String>,
}

/// The Secret in each tenant namespace that holds the extra CA certificates
/// of the server (CLOACINA-T-1398).
pub const EXTRA_CA_SECRET_NAME: &str = "cloacina-extra-ca-bundle";
/// The key of the PEM in [`EXTRA_CA_SECRET_NAME`].
pub const EXTRA_CA_SECRET_KEY: &str = "ca-bundle.pem";
/// Where an actuator pod mounts [`EXTRA_CA_SECRET_NAME`].
pub const EXTRA_CA_MOUNT_DIR: &str = "/etc/cloacina/extra-ca";

/// The extra CA certificates of the server, as the PEM text that the actuator
/// gives to tenant namespaces, if the server has them (CLOACINA-T-1398).
pub fn server_extra_ca_bundle() -> Option<String> {
    cloacina::registry::loader::extra_ca::installed().map(|bundle| bundle.pem().to_string())
}

/// Mounts the extra CA Secret read-only into the first container of `pod` (a
/// pod spec) and into each init container. Sets `CLOACINA_EXTRA_CA_BUNDLE` to
/// its path (CLOACINA-T-1398). The init container `fetch` of a build Job gives
/// it to git, cargo and uv (CLOACINA-T-1497). The function makes the `env` and
/// `volumeMounts` of a container and the `volumes` of the pod when they do not
/// exist.
pub fn add_extra_ca_bundle(pod: &mut serde_json::Value) {
    fn push(slot: &mut serde_json::Value, item: serde_json::Value) {
        if !slot.is_array() {
            *slot = serde_json::json!([]);
        }
        if let Some(items) = slot.as_array_mut() {
            items.push(item);
        }
    }
    push(
        &mut pod["volumes"],
        serde_json::json!({
            "name": "extra-ca",
            "secret": {
                "secretName": EXTRA_CA_SECRET_NAME,
                "items": [{ "key": EXTRA_CA_SECRET_KEY, "path": EXTRA_CA_SECRET_KEY }],
            }
        }),
    );
    let mount = |container: &mut serde_json::Value| {
        push(
            &mut container["volumeMounts"],
            serde_json::json!({ "name": "extra-ca", "mountPath": EXTRA_CA_MOUNT_DIR, "readOnly": true }),
        );
        push(
            &mut container["env"],
            serde_json::json!({
                "name": cloacina::registry::loader::extra_ca::EXTRA_CA_BUNDLE_ENV,
                "value": format!("{EXTRA_CA_MOUNT_DIR}/{EXTRA_CA_SECRET_KEY}"),
            }),
        );
    };
    mount(&mut pod["containers"][0]);
    if let Some(init) = pod.get_mut("initContainers").and_then(|v| v.as_array_mut()) {
        init.iter_mut().for_each(mount);
    }
}

/// Parses a `k=v,k2=v2` selector string into a label map. It skips empty
/// entries.
fn parse_label_selector(raw: &str) -> BTreeMap<String, String> {
    raw.split(',')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            let (k, v) = (k.trim(), v.trim());
            if k.is_empty() || v.is_empty() {
                None
            } else {
                Some((k.to_string(), v.to_string()))
            }
        })
        .collect()
}

/// Read one variable from the process environment.
fn env_lookup(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

/// `key` through `lookup`, trimmed; `None` when absent or empty.
fn nonempty(lookup: &impl Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    lookup(key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

impl KubernetesConfig {
    /// Reads the configuration from the process environment. An unset or empty
    /// variable keeps its default.
    pub fn from_env() -> Self {
        Self::from_lookup(&env_lookup)
    }

    /// [`Self::from_env`] over any lookup, so tests need no process
    /// environment.
    fn from_lookup(lookup: &impl Fn(&str) -> Option<String>) -> Self {
        let get = |key: &str| nonempty(lookup, key);
        let image = get("CLOACINA_AGENT_IMAGE").unwrap_or_else(|| "cloacina-agent:latest".into());
        let server_url =
            get("CLOACINA_AGENT_SERVER_URL").unwrap_or_else(|| "http://server:8080".into());

        let resources = AgentResources::from_lookup(lookup);

        // Default ON: a Kubernetes actuator implies a production cluster where the
        // per-tenant NetworkPolicy is wanted. Set CLOACINA_FLEET_NETWORK_POLICY=false
        // to disable.
        let network_policy_enabled = get("CLOACINA_FLEET_NETWORK_POLICY")
            .map(|v| {
                !matches!(
                    v.to_ascii_lowercase().as_str(),
                    "false" | "0" | "no" | "off"
                )
            })
            .unwrap_or(true);

        let dns_namespace =
            get("CLOACINA_FLEET_DNS_NAMESPACE").unwrap_or_else(|| "kube-system".into());

        // Only build a ServerEndpoint when the namespace AND a non-empty pod
        // selector are present — otherwise we cannot author a correct egress
        // allow and must skip the policy rather than strand the fleet.
        let server_endpoint = match (
            get("CLOACINA_SERVER_NAMESPACE"),
            get("CLOACINA_SERVER_POD_SELECTOR").map(|s| parse_label_selector(&s)),
        ) {
            (Some(namespace), Some(pod_labels)) if !pod_labels.is_empty() => Some(ServerEndpoint {
                namespace,
                pod_labels,
                port: get("CLOACINA_SERVER_PORT")
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(8080),
            }),
            _ => None,
        };

        Self {
            image,
            server_url,
            resources,
            network_policy_enabled,
            server_endpoint,
            dns_namespace,
            agent_log_format: Default::default(),
            agent_drain_seconds: get("CLOACINA_AGENT_DRAIN_SECONDS").and_then(|s| s.parse().ok()),
            // The bundle the server read at start (CLOACINA-T-1398).
            extra_ca_bundle: server_extra_ca_bundle(),
        }
    }
}

/// Makes the DNS-1123 label segment of the namespace of a tenant from its id.
///
/// A tenant id can have characters that a Kubernetes name cannot have
/// (uppercase, `_`, and others). The function makes the id lowercase. It
/// changes each run of other characters to one `-`, and removes `-` at the
/// start and the end. It cuts the result to fit in the 63 character label
/// limit after the prefix of this server ([`namespace_prefix`]).
pub fn tenant_namespace(tenant_id: &str) -> String {
    namespace_in(namespace_prefix(), tenant_id)
}

/// [`tenant_namespace`] with the given prefix.
pub(super) fn namespace_in(prefix: &str, tenant_id: &str) -> String {
    let budget = DNS_LABEL_MAX - prefix.len();
    let mut segment = String::with_capacity(tenant_id.len());
    let mut prev_dash = false;
    for c in tenant_id.to_ascii_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            segment.push(c);
            prev_dash = false;
        } else if !prev_dash {
            segment.push('-');
            prev_dash = true;
        }
    }
    let segment = segment.trim_matches('-');
    let segment: String = segment.chars().take(budget).collect();
    let segment = segment.trim_end_matches('-');
    // A wholly-invalid tenant id collapses to empty; fall back to a stable
    // marker so the namespace name is still a valid label.
    let segment = if segment.is_empty() {
        "unnamed"
    } else {
        segment
    };
    format!("{prefix}{segment}")
}

/// The tenant in `existing` whose namespace is the namespace of `tenant`, and
/// whose name is not `tenant` (CLOACINA-T-1070).
///
/// [`tenant_namespace`] is not one to one: `team_a`, `team__a`, `Team_A` and
/// `team_a_` map to one namespace. So do two names that agree in the
/// characters that the label keeps. Tenant create refuses a name for which
/// this function finds a tenant. Thus two tenants never share a namespace, its
/// agent key Secret or its Deployments. The tenant exists check handles a
/// tenant of the same name.
pub fn namespace_holder<'a, I>(tenant: &str, existing: I) -> Option<&'a str>
where
    I: IntoIterator<Item = &'a str>,
{
    let namespace = tenant_namespace(tenant);
    existing
        .into_iter()
        .find(|other| *other != tenant && tenant_namespace(other) == namespace)
}

/// All that [`KubeOps::ensure_deployment`] needs to make the agent
/// `Deployment` of one pool of a tenant. It has no replica count, because
/// `scale_deployment` sets that count.
#[derive(Debug, Clone)]
pub struct AgentDeployment {
    /// The namespace of the tenant.
    pub namespace: String,
    /// The [`pool_deployment_name`] of the pool.
    pub name: String,
    /// The tenant of the agents.
    pub tenant_id: String,
    /// The pool. `default` adds nothing to the manifest. Another pool adds the
    /// `cloacina.pool` label and `CLOACINA_AGENT_POOL`. The agent registers that
    /// variable as the capability `pool:<name>`.
    pub pool: String,
    /// The max concurrency of the agent (`CLOACINA_AGENT_MAX_CONCURRENCY`).
    /// `None` leaves the variable out, and the agent uses its own default.
    pub max_concurrency: Option<u32>,
    /// How many seconds an idle warm worker process stays alive
    /// (`CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS`, CLOACINA-T-1291). `None`
    /// leaves the variable out, and the agent uses its own default.
    pub warm_worker_idle_seconds: Option<u32>,
    /// The total CPU and memory of the agent (`CLOACINA_AGENT_CPU`,
    /// `CLOACINA_AGENT_MEMORY`), which it reports at registration
    /// (CLOACINA-T-1027). It is the limit of the pool, or the request when the
    /// pool sets no limit ([`super::settings::pool_agent_totals`]). `None` leaves
    /// the variable out. Then the agent reports no total, and the server packs it
    /// by its slots.
    pub cpu_total: Option<String>,
    /// The total memory of the agent (`CLOACINA_AGENT_MEMORY`). See `cpu_total`.
    pub memory_total: Option<String>,
    /// The ServiceAccount of the pods. `None` leaves `serviceAccountName` out, and
    /// the pods use the `default` ServiceAccount of the namespace.
    pub service_account_name: Option<String>,
    /// The labels that the pool adds to the pod template (not to the selector).
    /// The manifest skips a key in [`RESERVED_POD_LABELS`].
    pub pod_labels: BTreeMap<String, String>,
    /// The annotations that the pool adds to the pod template.
    pub pod_annotations: BTreeMap<String, String>,
    /// The `automountServiceAccountToken` of the pod. `None` means `false`: the
    /// pod mounts no token unless the pool asks for one (CLOACINA-T-1033).
    pub automount_service_account_token: Option<bool>,
    /// The image of the agent container.
    pub image: String,
    /// The server URL that the agent gets as `CLOACINA_SERVER`.
    pub server_url: String,
    /// The Secret from which the agent reads its key (as `CLOACINA_API_KEY`).
    pub secret_name: String,
    /// The key in the Secret that holds the agent key.
    pub secret_key: String,
    /// The pod template annotation `KEY_ID_ANNOTATION`: the id of the API key that
    /// the Secret held when the pods last rolled for a key. A new value rolls the
    /// pods. `None` leaves the annotation out.
    pub key_id: Option<String>,
    /// The id of the API key in the Secret now: the annotation
    /// `KEY_ID_ANNOTATION` of the Deployment itself. A new value rolls nothing
    /// (CLOACINA-T-1488).
    pub current_key_id: Option<String>,
    /// The resource requests and limits of the agent container.
    pub resources: AgentResources,
    /// The log format of the agent (`CLOACINA_AGENT_LOG_FORMAT`). For `text`, the
    /// pod does not get the variable, and the agent uses its own default.
    pub log_format: cloacina::task_logs::LogFormat,
    /// How long the agent drains on SIGTERM (CLOACINA-T-1029). The agent gets it
    /// as `CLOACINA_AGENT_DRAIN_SECONDS`. The `terminationGracePeriodSeconds` of
    /// the pod is this value plus [`DRAIN_GRACE_MARGIN_S`]. `None` leaves both
    /// out: the default drain of the agent (25 s) is inside the Kubernetes
    /// default grace period (30 s).
    pub drain_seconds: Option<u32>,
    /// Mount the Secret [`EXTRA_CA_SECRET_NAME`] and set
    /// `CLOACINA_EXTRA_CA_BUNDLE` (CLOACINA-T-1398). `false` leaves both out.
    pub extra_ca_bundle: bool,
    /// Give the pods the Secret [`TENANT_ENV_SECRET_NAME`] as `envFrom`
    /// (CLOACINA-T-1290). The pool's `tenant_env`, `true` when absent.
    pub tenant_env: bool,
    /// Secrets the pods get as `envFrom`, after [`TENANT_ENV_SECRET_NAME`],
    /// in this order (the pool's `secret_env`, CLOACINA-T-1510).
    pub secret_env: Vec<String>,
    /// Secrets the pods mount as files, read-only, mode 0440 (the pool's
    /// `secret_files`, CLOACINA-T-1510).
    pub secret_files: Vec<AgentPoolSecretFile>,
    /// The workflow secrets of the tenant, `(name, Kubernetes Secret)`
    /// (CLOACINA-T-1518). Every pool of the tenant mounts each, read-only,
    /// mode 0440, at `/var/run/cloacina/workflow-secrets/<name>/`.
    pub workflow_secrets: Vec<(String, String)>,
}

/// How many seconds the grace period of the pod gives after the drain of the
/// agent, for the hand-back reports and the exit (CLOACINA-T-1029).
pub const DRAIN_GRACE_MARGIN_S: u32 = 15;

/// All that [`KubeOps::ensure_network_policy`] needs to make the agent
/// `NetworkPolicy` of one tenant (CLOACINA-T-0819, a second layer of defense for
/// REQ-007).
#[derive(Debug, Clone)]
pub struct NetworkPolicySpec {
    /// The tenant namespace of the policy. The policy applies to its pods.
    pub namespace: String,
    /// The server endpoint that the egress rule lets the agents reach.
    pub server: ServerEndpoint,
    /// The namespace of the cluster DNS service. The policy allows DNS egress to
    /// it.
    pub dns_namespace: String,
}

/// All that [`KubeOps::ensure_pool_network_policy`] needs for the
/// `NetworkPolicy` of one pool: the extra egress rules of the pool, for the
/// pods of the pool only. NetworkPolicies add up. Thus the pods of the pool
/// get what the tenant policy allows (DNS and the server) and these rules.
#[derive(Debug, Clone)]
pub struct PoolNetworkPolicySpec {
    /// The namespace of the tenant.
    pub namespace: String,
    /// The [`pool_network_policy_name`] of the pool.
    pub name: String,
    /// The `app.kubernetes.io/name` pod label of the pool
    /// ([`pool_deployment_name`]).
    pub pod_app_label: String,
    /// The extra egress rules. Empty: the policy allows nothing more.
    pub extra_egress: Vec<AgentEgressRule>,
}

/// The ids of the API keys that a pool's `Deployment` names
/// (CLOACINA-T-1488).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeploymentKeys {
    /// The key of the Secret at the last apply: the annotation of the Deployment
    /// itself.
    pub current: Option<String>,
    /// The key of the Secret when the pods last rolled for a key: the annotation
    /// of the pod template. The pods can hold this key or a newer one.
    pub pods: Option<String>,
}

/// The Kubernetes API operations that the actuator needs. With this trait, a
/// unit test of `reconcile` uses a mock and needs no cluster. The test checks
/// the counts of the ensure, scale and mint calls.
#[async_trait]
pub trait KubeOps: Send + Sync {
    /// Makes sure that the agent key `Secret` of the tenant exists with
    /// `api_key`. Idempotent.
    async fn ensure_secret(
        &self,
        namespace: &str,
        name: &str,
        key: &str,
        api_key: &str,
    ) -> Result<(), ActuatorError>;
    /// Makes sure that a `ServiceAccount` exists in the tenant namespace with
    /// exactly these annotations (for a cloud workload identity). Idempotent.
    async fn ensure_service_account(
        &self,
        namespace: &str,
        name: &str,
        annotations: &BTreeMap<String, String>,
    ) -> Result<(), ActuatorError>;
    /// Makes sure that the agent `Deployment` of a pool exists. It does NOT set
    /// replicas. Idempotent. A changed pod template rolls the Deployment.
    async fn ensure_deployment(&self, spec: &AgentDeployment) -> Result<(), ActuatorError>;
    /// Makes sure that the `NetworkPolicy` of a pool exists with its extra egress
    /// rules. Idempotent.
    async fn ensure_pool_network_policy(
        &self,
        spec: &PoolNetworkPolicySpec,
    ) -> Result<(), ActuatorError>;
    /// Deletes a `Deployment`. A Deployment that does not exist is not an error.
    async fn delete_deployment(&self, namespace: &str, name: &str) -> Result<(), ActuatorError>;
    /// Deletes a `NetworkPolicy`. A policy that does not exist is not an error.
    async fn delete_network_policy(&self, namespace: &str, name: &str)
    -> Result<(), ActuatorError>;
    /// Makes sure that the agent `NetworkPolicy` of the tenant exists (a second
    /// layer of defense for REQ-007, CLOACINA-T-0819). It denies all ingress, and
    /// allows egress only to DNS and the server. Idempotent.
    async fn ensure_network_policy(&self, spec: &NetworkPolicySpec) -> Result<(), ActuatorError>;
    /// Sets the replica count of the agent `Deployment`.
    async fn scale_deployment(
        &self,
        namespace: &str,
        name: &str,
        replicas: u32,
    ) -> Result<(), ActuatorError>;
    /// The current ready replica count of the agent `Deployment` (0 if it does
    /// not exist).
    async fn count_ready_replicas(&self, namespace: &str, name: &str)
    -> Result<u32, ActuatorError>;
    /// True when the rollout of a `Deployment` is complete. Its status is of the
    /// current spec, and each replica runs the current pod template and is
    /// available. No pod of an older template remains. This is the test of
    /// `kubectl rollout status`. A Deployment that does not exist is complete,
    /// because it has no pod. CLOACINA-T-1083: the actuator revokes the old agent
    /// key only after this.
    async fn rollout_complete(&self, namespace: &str, name: &str) -> Result<bool, ActuatorError>;
    /// The API keys that a `Deployment` names. Empty when the Deployment does not
    /// exist, or when its last apply was before CLOACINA-T-1055.
    async fn deployment_keys(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<DeploymentKeys, ActuatorError>;
    /// Writes an empty value under `key` of a `Secret` that exists, with a merge
    /// patch (CLOACINA-T-1095). It makes no Secret: when the Secret does not
    /// exist, it gives `Ok(false)`. The server has `patch` on Secrets and no
    /// `delete`.
    async fn empty_secret_if_present(
        &self,
        namespace: &str,
        name: &str,
        key: &str,
    ) -> Result<bool, ActuatorError>;
    /// Whether the identity of the server can do `verb` on NetworkPolicies
    /// (`networking.k8s.io`) in all namespaces. It uses a
    /// SelfSubjectAccessReview (CLOACINA-T-1069). It reads and writes no object.
    async fn may_on_network_policies(&self, verb: &str) -> Result<bool, ActuatorError>;
    /// The pods of the Deployment of a pool, by its app label, with their
    /// deletion cost (CLOACINA-T-1145). It needs `list` on pods.
    async fn list_agent_pods(
        &self,
        _namespace: &str,
        _app: &str,
    ) -> Result<Vec<AgentPod>, ActuatorError> {
        Ok(Vec::new())
    }
    /// Sets the [`POD_DELETION_COST_ANNOTATION`] of a pod, or removes it with
    /// `None` (CLOACINA-T-1145). It needs `patch` on pods.
    async fn set_pod_deletion_cost(
        &self,
        _namespace: &str,
        _pod: &str,
        _cost: Option<i32>,
    ) -> Result<(), ActuatorError> {
        Ok(())
    }
    /// The events of `reason` about the pods of a namespace
    /// (CLOACINA-T-1511). Needs `list` on events. An event holds no Secret
    /// value.
    async fn list_pod_events(
        &self,
        _namespace: &str,
        _reason: &str,
    ) -> Result<Vec<PodEvent>, ActuatorError> {
        Ok(Vec::new())
    }
}

/// The annotation by which a ReplicaSet selects the pods that it deletes
/// first: the lowest cost first (Kubernetes 1.22 and later, on by default).
pub const POD_DELETION_COST_ANNOTATION: &str = "controller.kubernetes.io/pod-deletion-cost";

/// The deletion cost of the pod of a busy agent (CLOACINA-T-1145).
pub const BUSY_POD_DELETION_COST: i32 = 1000;

/// One pod of the Deployment of a pool.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentPod {
    /// The name of the pod.
    pub name: String,
    /// The deletion cost of the pod, as it is now.
    pub deletion_cost: Option<i32>,
    /// True while the pod is in the phase `Pending`: a container of it has
    /// not started (CLOACINA-T-1511).
    pub pending: bool,
    /// The containers of the pod that wait, init containers too, with the
    /// reason the kubelet gives (CLOACINA-T-1511).
    pub waiting: Vec<ContainerWaiting>,
}

/// The waiting state of one container: why it does not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerWaiting {
    /// For example `CreateContainerConfigError` or `ContainerCreating`.
    pub reason: String,
    /// The message of the waiting state, if it has one.
    pub message: Option<String>,
}

/// One event about a pod (core/v1 `Event`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodEvent {
    /// The name of the pod the event is about.
    pub pod: String,
    /// The reason of the event.
    pub reason: String,
    /// The message of the event.
    pub message: String,
}

/// The waiting reason of a container whose environment the kubelet cannot
/// build, for example from an `envFrom` Secret that is not there.
pub const CREATE_CONTAINER_CONFIG_ERROR: &str = "CreateContainerConfigError";

/// The reason of the kubelet event for a volume that it cannot mount. A
/// Secret volume whose Secret is not there gives it.
pub const FAILED_MOUNT: &str = "FailedMount";

/// The gauge of the missing pool Secrets (CLOACINA-T-1511). It is `1` for a
/// pool whose agents wait for a Secret, else `0`.
pub const POOL_SECRET_MISSING_GAUGE: &str = "cloacina_pool_secret_missing";

/// Describe the metrics of the Kubernetes actuator. Called once at server
/// start.
pub fn describe_metrics() {
    metrics::describe_gauge!(
        POOL_SECRET_MISSING_GAUGE,
        "1 when the agents of a pool wait for a Secret that is not in the \
         tenant namespace, else 0 (CLOACINA-T-1511). Set only by the replica \
         that led the fleet tick."
    );
}

/// The name of the Secret that a kubelet message reports as missing, or
/// `None`. The kubelet writes the error of its Secret lookup, which has the
/// form `secret "<name>" not found`:
///
/// - `envFrom`: the waiting message of a container in
///   [`CREATE_CONTAINER_CONFIG_ERROR`] is that error as it is
///   (`pkg/kubelet/kuberuntime/kuberuntime_container.go`, `startContainer`).
/// - Volume: the [`FAILED_MOUNT`] event message is
///   `MountVolume.SetUp failed for volume "<volume>" : <error>`
///   (`pkg/volume/util/operationexecutor/operation_executor.go`,
///   `generateVolumeMsg`; the error from `pkg/volume/secret/secret.go`,
///   `SetUpAt`).
///
/// The kubelet's Secret manager names the resource `secret`
/// (`pkg/kubelet/secret/secret_manager.go`).
pub fn missing_secret_in(message: &str) -> Option<&str> {
    const OPEN: &str = "secret \"";
    let end = message.find("\" not found")?;
    let start = message[..end].rfind(OPEN)? + OPEN.len();
    let name = &message[start..end];
    (!name.is_empty() && !name.contains('"')).then_some(name)
}

/// The problems of a pool from its pods and the events of its namespace
/// (CLOACINA-T-1511), one sentence for each missing Secret. A
/// [`FAILED_MOUNT`] event counts only for a pending pod of the pool. An event
/// stays for about an hour, and a pod that started has its Secrets.
pub fn secret_problems(namespace: &str, pods: &[AgentPod], events: &[PodEvent]) -> Vec<String> {
    let in_env: std::collections::BTreeSet<&str> = pods
        .iter()
        .flat_map(|pod| &pod.waiting)
        .filter(|w| w.reason == CREATE_CONTAINER_CONFIG_ERROR)
        .filter_map(|w| w.message.as_deref().and_then(missing_secret_in))
        .collect();
    let in_volume: std::collections::BTreeSet<&str> = events
        .iter()
        .filter(|e| e.reason == FAILED_MOUNT)
        .filter(|e| pods.iter().any(|p| p.pending && p.name == e.pod))
        .filter_map(|e| missing_secret_in(&e.message))
        .collect();
    let waits = "the revoke of replaced agent keys waits until they start";
    in_env
        .into_iter()
        .map(|name| {
            format!(
                "secret '{name}' not found in namespace {namespace}: the agents of the pool \
                 cannot start ({CREATE_CONTAINER_CONFIG_ERROR}); {waits}"
            )
        })
        .chain(in_volume.into_iter().map(|name| {
            format!(
                "secret '{name}' not found in namespace {namespace}: the agents of the pool \
                 cannot mount it ({FAILED_MOUNT}); {waits}"
            )
        }))
        .collect()
}

/// The deletion costs to write before a pool loses pods (CLOACINA-T-1145).
/// The pod of the `i`-th idle agent gets `-1000 - (idle - i)`, so the first
/// idle pod goes first. The pod of a busy agent gets
/// [`BUSY_POD_DELETION_COST`]. A pod of no known agent (not registered yet)
/// gets no cost, so it goes after the idle pods and before the busy pods.
///
/// The id of a Kubernetes agent is the name of its pod. Gives only the pods whose
/// cost changes. Pure.
pub fn deletion_costs(
    pods: &[AgentPod],
    agents: &crate::autoscaler::removal::PoolAgents,
) -> Vec<(String, Option<i32>)> {
    let idle = agents.idle.len() as i32;
    pods.iter()
        .filter_map(|pod| {
            let want = if let Some(i) = agents.idle.iter().position(|a| a.agent_id == pod.name) {
                Some(-1000 - (idle - i as i32))
            } else if agents.busy.iter().any(|a| a.agent_id == pod.name) {
                Some(BUSY_POD_DELETION_COST)
            } else {
                None
            };
            (want != pod.deletion_cost).then(|| (pod.name.clone(), want))
        })
        .collect()
}

/// The verbs that the actuator uses on NetworkPolicies: server-side apply
/// (`create`, `patch`) and the removal of the policy of a pool (`delete`).
pub const NETWORK_POLICY_VERBS: [&str; 3] = ["create", "patch", "delete"];

/// The Kubernetes fleet actuator. It is generic over its API substrate
/// ([`KubeOps`]) and its key mint ([`KeyMinter`]), so that tests can replace
/// them. Production uses [`KubeApiOps`] and [`DalKeyMinter`] through
/// [`KubernetesActuator::from_env`].
pub struct KubernetesActuator {
    ops: Arc<dyn KubeOps>,
    minter: Arc<dyn KeyMinter>,
    pools: Arc<dyn AgentPoolSource>,
    config: KubernetesConfig,
    /// The tenant namespaces, with the check of their owner.
    namespaces: Arc<TenantNamespaces>,
    /// The tenant builds (CLOACINA-T-1409). `None`: off.
    compilers: Option<super::compiler::KubeBuilds>,
    /// The problems of each pool, `(tenant, pool)`, at the last reconcile
    /// of this replica (CLOACINA-T-1511). The log has one line for a change.
    reported: std::sync::Mutex<BTreeMap<(String, String), Vec<String>>>,
}

impl KubernetesActuator {
    /// Makes an actuator with the given parts. Tests use it. Each tenant has only
    /// the pool `default` with the defaults of the server, until
    /// [`Self::with_pools`] gives a source.
    pub fn new(
        ops: Arc<dyn KubeOps>,
        minter: Arc<dyn KeyMinter>,
        config: KubernetesConfig,
        namespaces: Arc<TenantNamespaces>,
    ) -> Self {
        Self {
            ops,
            minter,
            pools: Arc::new(DefaultPoolOnly),
            config,
            namespaces,
            compilers: None,
            reported: Default::default(),
        }
    }

    /// Reads the pools of each tenant from `pools`.
    pub fn with_pools(mut self, pools: Arc<dyn AgentPoolSource>) -> Self {
        self.pools = pools;
        self
    }

    /// Runs the tenant builds as Jobs (CLOACINA-T-1409) through `ops`.
    pub fn with_compilers(
        mut self,
        ops: Arc<dyn super::compiler::CompilerKubeOps>,
        settings: super::compiler::CompilerSettings,
        credentials: Arc<dyn super::compiler::BuildCredentials>,
        sources: Arc<dyn super::compiler::PackageSourceReader>,
    ) -> Self {
        self.compilers = Some(super::compiler::KubeBuilds::new(
            ops,
            settings,
            self.config.network_policy_enabled,
            self.config.dns_namespace.clone(),
            credentials,
            sources,
            self.namespaces.clone(),
        ));
        self
    }

    /// The production constructor: an in-cluster kube `Client` and a key mint on
    /// the DAL, configured from the environment. `deployment` is the identity of
    /// this deployment ([`super::deployment::deployment_identity`]).
    ///
    /// The client uses the **in-cluster** config (service account token and
    /// `KUBERNETES_SERVICE_HOST`). This is synchronous and makes no API call. The
    /// substrate guard already confirmed that the server is in a cluster (fail
    /// closed). Outside a cluster, this gives an error, and the guard makes it a
    /// fatal start failure.
    ///
    /// # Errors
    ///
    /// Returns `ActuatorError::Substrate` when the in-cluster config or the
    /// client is not available.
    pub fn from_env(
        deployment: &str,
        database: Database,
        compilers: Option<super::compiler::CompilerSettings>,
        agent_log_format: cloacina::task_logs::LogFormat,
        notice: Option<Arc<dyn super::KeyRevocationNotice>>,
    ) -> Result<Self, ActuatorError> {
        let ops = Arc::new(KubeApiOps::in_cluster()?);
        let admin = database.clone();
        // CLOACINA-T-1483.
        let sources = Arc::new(super::compiler::AdminPackageSources::new(database.clone()));
        let namespaces = Arc::new(TenantNamespaces::new(
            namespace_prefix(),
            deployment,
            ops.clone(),
            Arc::new(DalRecords::new(database.clone())),
        ));
        let actuator = Self {
            ops: ops.clone(),
            namespaces,
            // The tenant's agent key expires and is rotated (CLOACINA-T-1083).
            minter: minter_with_notice(
                Arc::new(
                    DalKeyMinter::new(database.clone()).with_expiry(super::agent_key_expiry()),
                ),
                notice,
            ),
            pools: Arc::new(DalPoolSource::new(database)),
            config: KubernetesConfig {
                agent_log_format,
                ..KubernetesConfig::from_env()
            },
            compilers: None,
            reported: Default::default(),
        };
        Ok(match compilers {
            Some(settings) => {
                let credentials = Arc::new(super::compiler::AdminBuildCredentials::new(
                    admin,
                    settings.security.clone(),
                ));
                actuator.with_compilers(ops, settings, credentials, sources)
            }
            None => actuator,
        })
    }

    /// Whether the actuator writes NetworkPolicies: the setting is on, and the
    /// chart gave the server endpoint.
    fn network_policy_active(&self) -> bool {
        self.config.network_policy_enabled && self.config.server_endpoint.is_some()
    }

    /// The start check of the agent NetworkPolicies (CLOACINA-T-1069). With
    /// `CLOACINA_FLEET_NETWORK_POLICY` on, the server must be able to write them.
    /// The server endpoint variables must have values. The identity of the server
    /// must be able to create, patch and delete NetworkPolicies. Otherwise the
    /// server does not start, and the error names what is missing.
    async fn check_network_policy_access(&self) -> Result<(), ActuatorError> {
        if !self.config.network_policy_enabled {
            return Ok(());
        }
        if self.config.server_endpoint.is_none() {
            return Err(ActuatorError::Substrate(
                "CLOACINA_FLEET_NETWORK_POLICY is on, but CLOACINA_SERVER_NAMESPACE and \
                 CLOACINA_SERVER_POD_SELECTOR are not both set: the server cannot write the \
                 agent NetworkPolicy of a tenant namespace. Set them (the cloacina-server \
                 chart does), or set CLOACINA_FLEET_NETWORK_POLICY=false"
                    .to_string(),
            ));
        }
        let mut missing = Vec::new();
        for verb in NETWORK_POLICY_VERBS {
            if !self.ops.may_on_network_policies(verb).await? {
                missing.push(verb);
            }
        }
        if !missing.is_empty() {
            return Err(ActuatorError::Substrate(format!(
                "CLOACINA_FLEET_NETWORK_POLICY is on, but the server's ServiceAccount may not \
                 {} networkpolicies (apiGroup networking.k8s.io) in the tenant namespaces. \
                 Grant the verbs create, patch and delete on networkpolicies in a ClusterRole \
                 bound to the server's ServiceAccount (the cloacina-server chart renders it \
                 with fleet.actuator=kubernetes), or set CLOACINA_FLEET_NETWORK_POLICY=false",
                missing.join(", ")
            )));
        }
        Ok(())
    }

    /// Writes the deletion costs of the pods of a pool that are not the same as
    /// what [`deletion_costs`] gives (CLOACINA-T-1145).
    async fn mark_pods(
        &self,
        namespace: &str,
        app: &str,
        agents: &crate::autoscaler::removal::PoolAgents,
    ) -> Result<(), ActuatorError> {
        let pods = self.ops.list_agent_pods(namespace, app).await?;
        for (pod, cost) in deletion_costs(&pods, agents) {
            self.ops
                .set_pod_deletion_cost(namespace, &pod, cost)
                .await?;
        }
        Ok(())
    }

    /// Read the problems of one pool from its pods and, when a pod is
    /// pending, from the [`FAILED_MOUNT`] events of the namespace
    /// (CLOACINA-T-1511). The server reads no Secret. With no `list` on
    /// events, only the problems of the pod status show.
    async fn read_pool_problems(
        &self,
        namespace: &str,
        pool: &str,
    ) -> Result<Vec<String>, ActuatorError> {
        let pods = self
            .ops
            .list_agent_pods(namespace, &pool_deployment_name(pool))
            .await?;
        if !pods.iter().any(|p| p.pending) {
            return Ok(Vec::new());
        }
        let events = match self.ops.list_pod_events(namespace, FAILED_MOUNT).await {
            Ok(events) => events,
            Err(e) => {
                tracing::debug!(namespace = %namespace, pool = %pool, error = %e, "fleet actuator: pod events not read");
                Vec::new()
            }
        };
        Ok(secret_problems(namespace, &pods, &events))
    }

    /// Keep the problems of a pool: set [`POOL_SECRET_MISSING_GAUGE`], and
    /// log a change one time, not on each tick.
    fn record_problems(&self, tenant_id: &str, pool: &str, problems: Vec<String>) {
        metrics::gauge!(
            POOL_SECRET_MISSING_GAUGE,
            "tenant" => tenant_id.to_string(),
            "pool" => pool.to_string()
        )
        .set(if problems.is_empty() { 0.0 } else { 1.0 });
        let mut reported = self.reported.lock().unwrap_or_else(|e| e.into_inner());
        let key = (tenant_id.to_string(), pool.to_string());
        if reported.get(&key).map_or(&[][..], Vec::as_slice) == problems.as_slice() {
            return;
        }
        if problems.is_empty() {
            info!(tenant = %tenant_id, pool = %pool, "fleet actuator: the pool's agents have their Secrets now (kubernetes)");
            reported.remove(&key);
        } else {
            warn!(tenant = %tenant_id, pool = %pool, problems = ?problems, "fleet actuator: the pool's agents cannot start (kubernetes)");
            reported.insert(key, problems);
        }
    }

    /// Forget the problems of a pool that goes away, and set its gauge to
    /// `0`.
    fn forget_problems(&self, tenant_id: &str, pool: &str) {
        self.reported
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(tenant_id.to_string(), pool.to_string()));
        metrics::gauge!(
            POOL_SECRET_MISSING_GAUGE,
            "tenant" => tenant_id.to_string(),
            "pool" => pool.to_string()
        )
        .set(0.0);
    }

    /// The problems this replica logged for a pool at its last reconcile.
    #[cfg(test)]
    fn reported_problems(&self, tenant_id: &str, pool: &str) -> Vec<String> {
        self.reported
            .lock()
            .unwrap()
            .get(&(tenant_id.to_string(), pool.to_string()))
            .cloned()
            .unwrap_or_default()
    }

    /// The key id for the pod template of a pool (CLOACINA-T-1488). `key_id` is
    /// the key of the Secret now. A value other than the one that the template
    /// has rolls the pods, which stops their long tasks.
    ///
    /// At a rotation the running agents renew their key themselves, so the
    /// template keeps its value. The pods roll onto `key_id` only when:
    ///
    /// - a person revoked the key that they started with, or that key is from
    ///   before the expiry rule;
    /// - the last key of the Secret was not valid any more when `key_id`
    ///   replaced it;
    /// - a live agent of the pool cannot renew its key.
    async fn pod_key_id(
        &self,
        tenant_id: &str,
        namespace: &str,
        pool: &str,
        key_id: &str,
    ) -> Result<String, ActuatorError> {
        use super::docker::AgentKeyState as State;
        let noted = self
            .ops
            .deployment_keys(namespace, &pool_deployment_name(pool))
            .await?;
        let Some(started_with) = noted.pods.filter(|id| id != key_id) else {
            return Ok(key_id.to_string());
        };
        let started_state = self
            .minter
            .agent_key_state(tenant_id, &started_with)
            .await?;
        // `Some` at the first apply after a rotation.
        let replaced = noted.current.filter(|id| id != key_id);
        let replaced_state = match &replaced {
            Some(id) => self.minter.agent_key_state(tenant_id, id).await?,
            None => State::Live,
        };
        let rolls = started_state == State::Invalid
            || matches!(replaced_state, State::Invalid | State::Expired)
            || self
                .pools
                .pools_that_cannot_renew(tenant_id)
                .await?
                .contains(pool);
        if rolls {
            info!(tenant = %tenant_id, pool = %pool, "fleet actuator rolls the pool onto the new agent key (kubernetes)");
            return Ok(key_id.to_string());
        }
        if replaced.is_some() {
            info!(tenant = %tenant_id, pool = %pool, "agent key rotated; the running agents renew their key and do not restart (kubernetes)");
        }
        Ok(started_with)
    }

    /// Reconciles one pool of a tenant: its ServiceAccount, its NetworkPolicy,
    /// its Deployment and the replica count.
    // Cognitive complexity 44 (limit 25), 16 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    #[allow(clippy::too_many_arguments)] // the tenant-wide inputs of one pool
    async fn reconcile_pool(
        &self,
        tenant_id: &str,
        namespace: &str,
        pool: &str,
        settings: &AgentPoolSettings,
        desired: u32,
        key_id: &str,
        workflow_secrets: &[(String, String)],
    ) -> Result<ReconcileOutcome, ActuatorError> {
        let name = pool_deployment_name(pool);

        // The pool's ServiceAccount, with its annotations (workload identity).
        // Applied before the Deployment so the pods can start.
        if let Some(sa) = &settings.service_account_name {
            self.ops
                .ensure_service_account(namespace, sa, &settings.service_account_annotations)
                .await?;
        }

        // The pool's extra egress. Written for every pool, also with no rules,
        // so that rules taken out of the settings go away. Not written when the
        // tenant policy is not: then nothing is denied.
        if self.network_policy_active() {
            self.ops
                .ensure_pool_network_policy(&PoolNetworkPolicySpec {
                    namespace: namespace.to_string(),
                    name: pool_network_policy_name(pool),
                    pod_app_label: name.clone(),
                    extra_egress: settings.extra_egress.clone(),
                })
                .await?;
        }

        // Ready replicas are our notion of "running" capacity. Absent
        // Deployment → 0 (treated as a cold start).
        let running = self.ops.count_ready_replicas(namespace, &name).await?;

        // CLOACINA-T-1145: before fewer replicas, steer which pods go. The
        // pods of idle agents get a low deletion cost (the one registered
        // last lowest), those of busy agents a high one; the ReplicaSet
        // deletes the lowest first. An agent's id is its pod's name. If
        // the costs cannot be written while an agent is busy, the count
        // stays this tick: a busy pod is never the one removed.
        let mut desired = desired;
        if desired < running
            && let Some(agents) = self.pools.pool_agents(tenant_id, pool)
            && let Err(e) = self.mark_pods(namespace, &name, &agents).await
        {
            if agents.busy.is_empty() {
                warn!(tenant = %tenant_id, pool = %pool, error = %e, "fleet actuator: pod deletion costs not written; scaling down anyway (no agent is busy)");
            } else {
                warn!(tenant = %tenant_id, pool = %pool, error = %e, "fleet actuator: pod deletion costs not written; the pool keeps its pods this tick");
                desired = running;
            }
        }
        let delta = reconcile_delta(running, desired);

        // Ensure the Deployment object exists (idempotent; never sets replicas).
        // The pool's settings override the server-wide defaults.
        let spec = AgentDeployment {
            namespace: namespace.to_string(),
            name: name.clone(),
            tenant_id: tenant_id.to_string(),
            pool: pool.to_string(),
            max_concurrency: settings.max_concurrency,
            warm_worker_idle_seconds: settings.warm_worker_idle_seconds,
            cpu_total: super::settings::pool_agent_totals(settings).0,
            memory_total: super::settings::pool_agent_totals(settings).1,
            service_account_name: settings.service_account_name.clone(),
            pod_labels: settings.pod_labels.clone(),
            pod_annotations: settings.pod_annotations.clone(),
            automount_service_account_token: settings.automount_service_account_token,
            image: settings
                .image
                .clone()
                .unwrap_or_else(|| self.config.image.clone()),
            server_url: self.config.server_url.clone(),
            secret_name: AGENT_SECRET_NAME.to_string(),
            secret_key: AGENT_SECRET_KEY.to_string(),
            key_id: Some(self.pod_key_id(tenant_id, namespace, pool, key_id).await?),
            current_key_id: Some(key_id.to_string()),
            resources: self.config.resources.with_pool(settings),
            log_format: self.config.agent_log_format,
            drain_seconds: self.config.agent_drain_seconds,
            extra_ca_bundle: self.config.extra_ca_bundle.is_some(),
            tenant_env: settings.tenant_env.unwrap_or(true),
            secret_env: settings.secret_env.clone(),
            secret_files: settings.secret_files.clone(),
            workflow_secrets: workflow_secrets.to_vec(),
        };
        self.ops.ensure_deployment(&spec).await?;

        // Drive replicas to desired.
        self.ops.scale_deployment(namespace, &name, desired).await?;

        // CLOACINA-T-1511: a pool whose agents are not all up, or whose
        // rollout is not done (the old pods stay ready while the new ones
        // wait), may wait for a Secret that is not there. Read its pods.
        // A failed read changes nothing that was recorded and does not fail
        // the pool.
        let check = running < desired
            || !self
                .ops
                .rollout_complete(namespace, &name)
                .await
                .unwrap_or(false);
        let problems = if check {
            self.read_pool_problems(namespace, pool).await
        } else {
            Ok(Vec::new())
        };
        match problems {
            Ok(problems) => self.record_problems(tenant_id, pool, problems),
            Err(e) => {
                tracing::debug!(tenant = %tenant_id, pool = %pool, error = %e, "fleet actuator: pool pods not read for problems")
            }
        }

        let spawned = delta.to_spawn;
        let stopped = delta.to_stop;
        if spawned > 0 || stopped > 0 {
            info!(
                tenant = %tenant_id,
                namespace = %namespace,
                pool = %pool,
                desired,
                running_before = running,
                spawned,
                stopped,
                "fleet actuator reconciled tenant agents (kubernetes)"
            );
        }

        Ok(ReconcileOutcome {
            spawned,
            stopped,
            running: running + spawned - stopped,
        })
    }
}

#[async_trait]
impl FleetActuator for KubernetesActuator {
    async fn preflight(&self) -> Result<(), ActuatorError> {
        self.namespaces.check_access().await?;
        self.check_network_policy_access().await
    }

    async fn reconcile(
        &self,
        tenant_id: &str,
        desired: u32,
    ) -> Result<ReconcileOutcome, ActuatorError> {
        // The tenant's pools, `default` first. A failed read stops here: the
        // agents stay as they are instead of being resized to the defaults.
        let pools = self.pools.pools(tenant_id).await?;
        // CLOACINA-T-1518: the workflow secrets of the tenant, mounted in
        // every pool. A failed read stops here too: a pod template without
        // them would roll every pool.
        let workflow_secrets = self.pools.workflow_secrets(tenant_id).await?;

        // REQ-007: the tenant's namespace is the isolation boundary. The
        // namespace of a different deployment stops here (CLOACINA-T-1769).
        let namespace = self.namespaces.claim(tenant_id).await?;

        // CLOACINA-T-1398: the server's extra CA bundle, for the agents'
        // WASM plugins. A pod cannot mount a Secret of another namespace, so
        // each tenant namespace gets its own copy.
        if let Some(pem) = &self.config.extra_ca_bundle {
            self.ops
                .ensure_secret(&namespace, EXTRA_CA_SECRET_NAME, EXTRA_CA_SECRET_KEY, pem)
                .await?;
        }

        // REQ-007 defense-in-depth (CLOACINA-T-0819): lock the namespace down with a
        // default-deny NetworkPolicy that only lets agents reach DNS + the server.
        // A server started with the policy on and no server endpoint does not
        // get here: `preflight` stops its start (CLOACINA-T-1069). The warning
        // below is for an actuator built without that check.
        if self.config.network_policy_enabled {
            match &self.config.server_endpoint {
                Some(server) => {
                    self.ops
                        .ensure_network_policy(&NetworkPolicySpec {
                            namespace: namespace.clone(),
                            server: server.clone(),
                            dns_namespace: self.config.dns_namespace.clone(),
                        })
                        .await?;
                }
                None => warn!(
                    tenant = %tenant_id,
                    namespace = %namespace,
                    "fleet NetworkPolicy enabled but server endpoint not plumbed \
                     (CLOACINA_SERVER_NAMESPACE / CLOACINA_SERVER_POD_SELECTOR); \
                     skipping policy to avoid stranding agents"
                ),
            }
        }

        // The tenant's agent key (CLOACINA-T-1055). One Secret backs every
        // pool's Deployment, so all the tenant's agents start with one key of
        // role `agent`. The `default` Deployment names the key of the Secret.
        // With none named (a cold start, or a Deployment from before the
        // `agent` role), or one that is not a live `agent` key (revoked, a
        // `read` key, expired, or due for rotation: CLOACINA-T-1083), a new
        // key is minted and written to the Secret. `pod_key_id` decides which
        // pools roll onto it.
        let noted = self
            .ops
            .deployment_keys(&namespace, &pool_deployment_name(DEFAULT_AGENT_POOL))
            .await?;
        let key_id = match noted.current {
            Some(id) if self.minter.is_live_agent_key(tenant_id, &id).await? => id,
            _ => {
                let key = self.minter.mint(tenant_id).await?;
                self.ops
                    .ensure_secret(
                        &namespace,
                        AGENT_SECRET_NAME,
                        AGENT_SECRET_KEY,
                        &key.plaintext,
                    )
                    .await?;
                info!(tenant = %tenant_id, namespace = %namespace, "fleet actuator minted the tenant's agent key (kubernetes)");
                key.id
            }
        };

        // One Deployment per pool. `desired` is the count of `default`; another
        // pool runs the count the autoscaler stored for it, held to its
        // bounds, else its min (CLOACINA-T-1029). A pool that fails does not
        // stop the others; the first error is returned after all were tried.
        let stored_counts = self.pools.stored_counts(tenant_id).await?;
        let mut total = ReconcileOutcome::default();
        let mut first_error = None;
        for (pool, settings) in &pools {
            let want = if pool == DEFAULT_AGENT_POOL {
                desired
            } else {
                match stored_counts.get(pool) {
                    Some(stored) => super::settings::pool_agent_count(settings, Some(*stored)),
                    None => fixed_agent_count(settings),
                }
            };
            match self
                .reconcile_pool(
                    tenant_id,
                    &namespace,
                    pool,
                    settings,
                    want,
                    &key_id,
                    &workflow_secrets,
                )
                .await
            {
                Ok(out) => {
                    total.spawned += out.spawned;
                    total.stopped += out.stopped;
                    total.running += out.running;
                }
                Err(e) => {
                    warn!(tenant = %tenant_id, pool = %pool, error = %e, "fleet actuator: pool reconcile failed");
                    first_error.get_or_insert(e);
                }
            }
        }
        if let Some(e) = first_error {
            return Err(e);
        }
        // The old pods of a pool that rolls hold the old key until they are
        // replaced (CLOACINA-T-1083). Revoke only when every pool's rollout is
        // complete; else a later reconcile does it, or the old key expires.
        let mut in_use = vec![key_id];
        for (pool, _) in &pools {
            let name = pool_deployment_name(pool);
            if !self.ops.rollout_complete(&namespace, &name).await? {
                tracing::debug!(tenant = %tenant_id, pool = %pool, "fleet actuator revokes no agent key until the pool's rollout is complete (kubernetes)");
                return Ok(total);
            }
            in_use.extend(self.ops.deployment_keys(&namespace, &name).await?.pods);
        }
        in_use.sort();
        in_use.dedup();
        // Each pod started with a key of `in_use` or a newer one: revoke every
        // key the actuator minted for the tenant before them (finding 12 of
        // CLOACINA-D-0019). That takes the key that the pools rolled away from
        // and the `read` keys from before the `agent` role. A key that a pool
        // did not roll away from ends at its expiry (CLOACINA-T-1488). Not
        // done after a failed pool: its pods may still hold the old key.
        let revoked = self.minter.revoke_older(tenant_id, &in_use).await?;
        if revoked > 0 {
            info!(tenant = %tenant_id, revoked, "fleet actuator revoked replaced agent keys (kubernetes)");
        }
        Ok(total)
    }

    /// Read now from the pods of the pool and the events of its namespace,
    /// so each replica answers the same (CLOACINA-T-1511). A namespace of a
    /// different deployment is the one problem of each pool (CLOACINA-T-1769).
    async fn pool_problems(
        &self,
        tenant_id: &str,
        pool: &str,
    ) -> Result<Vec<String>, ActuatorError> {
        if let Some(reason) = self.namespaces.refusal(tenant_id).await? {
            return Ok(vec![reason]);
        }
        self.read_pool_problems(&self.namespaces.name(tenant_id), pool)
            .await
    }

    async fn remove_pool(&self, tenant_id: &str, pool: &str) -> Result<(), ActuatorError> {
        if pool == DEFAULT_AGENT_POOL {
            return Err(ActuatorError::Settings(
                "the pool 'default' is not removed".to_string(),
            ));
        }
        self.forget_problems(tenant_id, pool);
        let Some(namespace) = self.namespaces.for_removal(tenant_id, "the pool").await? else {
            return Ok(());
        };
        self.ops
            .delete_deployment(&namespace, &pool_deployment_name(pool))
            .await?;
        self.ops
            .delete_network_policy(&namespace, &pool_network_policy_name(pool))
            .await?;
        // The pool's ServiceAccount stays: another pool may name it, and the
        // actuator has no right to delete ServiceAccounts.
        info!(tenant = %tenant_id, namespace = %namespace, pool = %pool, "fleet actuator removed pool (kubernetes)");
        Ok(())
    }

    /// Tenant removal (CLOACINA-T-1095). It deletes the Deployment and the
    /// NetworkPolicy of each pool and the NetworkPolicy of the tenant. Then it
    /// writes an empty value over the agent key in the Secret of the tenant. The
    /// namespace stays, because the server has no `delete` on namespaces. The
    /// ServiceAccounts also stay. Each delete accepts an object that does not
    /// exist, so a second call succeeds.
    async fn remove_agents(&self, tenant_id: &str) -> Result<(), ActuatorError> {
        let pools = self.pools.pools(tenant_id).await?;
        for (pool, _) in &pools {
            self.forget_problems(tenant_id, pool);
        }
        let Some(namespace) = self.namespaces.for_removal(tenant_id, "the agents").await? else {
            return Ok(());
        };
        for (pool, _) in &pools {
            if pool == DEFAULT_AGENT_POOL {
                continue;
            }
            self.ops
                .delete_deployment(&namespace, &pool_deployment_name(pool))
                .await?;
            self.ops
                .delete_network_policy(&namespace, &pool_network_policy_name(pool))
                .await?;
        }
        self.ops
            .delete_deployment(&namespace, &pool_deployment_name(DEFAULT_AGENT_POOL))
            .await?;
        self.ops
            .delete_network_policy(&namespace, AGENT_NETWORK_POLICY_NAME)
            .await?;
        let emptied = self
            .ops
            .empty_secret_if_present(&namespace, AGENT_SECRET_NAME, AGENT_SECRET_KEY)
            .await?;
        info!(
            tenant = %tenant_id,
            namespace = %namespace,
            pools = pools.len(),
            secret_emptied = emptied,
            "fleet actuator removed the tenant's agents (kubernetes)"
        );
        Ok(())
    }

    async fn build_refusal(&self, tenant_id: &str) -> Result<Option<String>, ActuatorError> {
        self.namespaces.refusal(tenant_id).await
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
        "kubernetes"
    }
}

// ---------------------------------------------------------------------------
// Real KubeOps over the Kubernetes API (`kube` + `k8s-openapi`).
// ---------------------------------------------------------------------------

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{Event, Pod, Secret, ServiceAccount};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use kube::api::{DeleteParams, Patch, PatchParams};
use kube::{Api, Client, Config};

/// Builds the hardened agent `Deployment` manifest (CLOACINA-T-0819).
///
/// It is a pure function. Thus a unit test of the hardened pod spec needs NO
/// cluster. The spec has the pod and container `securityContext`, `emptyDir`
/// volumes for the writable paths of readOnlyRootFilesystem, and the resource
/// requests and limits.
///
/// NB: it has no `spec.replicas`, because `scale_deployment` owns scaling. It
/// has **no probes** on purpose. The agent is a WebSocket client with no
/// health endpoint. The server tracks liveness through heartbeat and eviction
/// (`CLOACINA_AGENT_LIVENESS_MISSES`). Do not add an httpGet probe here.
fn agent_deployment_manifest(spec: &AgentDeployment) -> serde_json::Value {
    let r = &spec.resources;
    // The app label is the Deployment name: `cloacina-agent` for the pool
    // `default` (as before pools), `cloacina-agent-<pool>` for another, so no
    // two pools of a namespace select the same pods.
    let app = spec.name.as_str();
    let mut manifest = serde_json::json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {
            "name": spec.name,
            "namespace": spec.namespace,
            "labels": {
                LABEL_APP: app,
                LABEL_MANAGED: "true",
                LABEL_TENANT: spec.tenant_id,
            },
        },
        "spec": {
            "selector": {
                "matchLabels": { LABEL_APP: app }
            },
            "template": {
                "metadata": {
                    "labels": {
                        LABEL_APP: app,
                        LABEL_MANAGED: "true",
                        LABEL_TENANT: spec.tenant_id,
                    }
                },
                "spec": {
                    // No service account token in the pod (CLOACINA-T-1033):
                    // the agent never calls the Kubernetes API, and task code
                    // runs in the agent process and could read a mounted token.
                    "automountServiceAccountToken": false,
                    // Pod-level securityContext: non-root, the agent image's uid/gid
                    // (Dockerfile.agent), fsGroup so the emptyDirs are group-writable,
                    // and the RuntimeDefault seccomp profile — required for PodSecurity
                    // `restricted` admission.
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": AGENT_RUN_AS,
                        "runAsGroup": AGENT_RUN_AS,
                        "fsGroup": AGENT_RUN_AS,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": "cloacina-agent",
                        "image": spec.image,
                        // Container-level hardening for `restricted` admission.
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "env": [
                            { "name": "CLOACINA_SERVER", "value": spec.server_url },
                            {
                                "name": "CLOACINA_API_KEY",
                                "valueFrom": {
                                    "secretKeyRef": {
                                        "name": spec.secret_name,
                                        "key": spec.secret_key,
                                    }
                                }
                            },
                            // CLOACINA-T-1145: the agent's id is its pod's
                            // name, so the server knows the pod of an idle
                            // agent when a pool steps down.
                            {
                                "name": AGENT_ID_ENV,
                                "valueFrom": {
                                    "fieldRef": { "fieldPath": "metadata.name" }
                                }
                            }
                        ],
                        // CLOACINA-T-1290: `envFrom`, the tenant's own
                        // variables for providers, and the pool's Secrets
                        // (CLOACINA-T-1510), comes from `add_pool_secrets`.
                        // A name in `env` above wins over the same name
                        // there, so a Secret cannot replace the agent's
                        // server, key or id.
                        "resources": {
                            "requests": { "cpu": r.cpu_request, "memory": r.memory_request },
                            "limits": { "cpu": r.cpu_limit, "memory": r.memory_limit },
                        },
                        // readOnlyRootFilesystem → the agent's writable paths must be
                        // emptyDir volumes. The agent unpacks each Python package's
                        // workflow/+vendor/ tree and caches cdylibs under $HOME
                        // (CLOACINA_AGENT_CACHE_DIR=/home/cloacina/.cloacina-agent-cache),
                        // so /home/cloacina is sized generously; /tmp covers CPython
                        // scratch.
                        "volumeMounts": [
                            { "name": "home", "mountPath": "/home/cloacina" },
                            { "name": "tmp", "mountPath": "/tmp" },
                        ],
                    }],
                    "volumes": [
                        { "name": "home", "emptyDir": { "sizeLimit": "2Gi" } },
                        { "name": "tmp", "emptyDir": { "sizeLimit": "1Gi" } },
                    ],
                }
            }
        }
    });

    // What a pool's settings add. Each is left out when not set, so the pool
    // `default` with no settings gives the manifest it gave before pools and
    // an upgrade rolls nothing.
    if spec.pool != DEFAULT_AGENT_POOL {
        manifest["metadata"]["labels"][LABEL_POOL] = spec.pool.clone().into();
        manifest["spec"]["template"]["metadata"]["labels"][LABEL_POOL] = spec.pool.clone().into();
    }
    // The pool's own pod labels and annotations go on the pod template only.
    // The selector stays the app label: a selector cannot change once the
    // Deployment exists. A key the actuator owns is skipped here too (the API
    // refuses it), so a stored value can never reach the selector's label.
    let template_meta = &mut manifest["spec"]["template"]["metadata"];
    for (key, value) in &spec.pod_labels {
        if !RESERVED_POD_LABELS.contains(&key.as_str()) {
            template_meta["labels"][key.as_str()] = value.clone().into();
        }
    }
    if !spec.pod_annotations.is_empty() {
        template_meta["annotations"] = serde_json::json!(spec.pod_annotations);
    }
    if let Some(key_id) = &spec.current_key_id {
        manifest["metadata"]["annotations"][KEY_ID_ANNOTATION] = key_id.clone().into();
    }
    let template_meta = &mut manifest["spec"]["template"]["metadata"];
    // After the pool's annotations, so a stored value cannot replace it.
    if let Some(key_id) = &spec.key_id {
        template_meta["annotations"][KEY_ID_ANNOTATION] = key_id.clone().into();
    }
    let pod = &mut manifest["spec"]["template"]["spec"];
    if let Some(sa) = &spec.service_account_name {
        pod["serviceAccountName"] = sa.clone().into();
    }
    if let Some(automount) = spec.automount_service_account_token {
        pod["automountServiceAccountToken"] = automount.into();
    }
    if let Some(env) = pod["containers"][0]["env"].as_array_mut() {
        if spec.pool != DEFAULT_AGENT_POOL {
            env.push(serde_json::json!({ "name": "CLOACINA_AGENT_POOL", "value": spec.pool }));
        }
        if let Some(n) = spec.max_concurrency {
            env.push(serde_json::json!({
                "name": "CLOACINA_AGENT_MAX_CONCURRENCY",
                "value": n.to_string(),
            }));
        }
        if let Some(n) = spec.warm_worker_idle_seconds {
            env.push(serde_json::json!({
                "name": "CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS",
                "value": n.to_string(),
            }));
        }
        // CLOACINA-T-1027: the totals the agent reports. Plain values, the
        // pool's own quantities: the agent reads the Kubernetes forms.
        if let Some(cpu) = &spec.cpu_total {
            env.push(serde_json::json!({ "name": "CLOACINA_AGENT_CPU", "value": cpu }));
        }
        if let Some(memory) = &spec.memory_total {
            env.push(serde_json::json!({ "name": "CLOACINA_AGENT_MEMORY", "value": memory }));
        }
        // The agent unpacks packages with the server's limit
        // (CLOACINA-T-1048). Not set for the default, so the manifest is as
        // before and an upgrade rolls nothing.
        if let Some(bytes) = cloacina::cloacina_workflow_plugin::unpack_limit::child_env_value() {
            env.push(serde_json::json!({
                "name": "CLOACINA_MAX_UNPACKED_BYTES",
                "value": bytes,
            }));
        }
        // The agent's log format (CLOACINA-T-1101). Not set for `text`, so
        // the manifest is as before and an upgrade rolls nothing.
        if let Some(format) = super::agent_log_format_env_value(spec.log_format) {
            env.push(serde_json::json!({
                "name": super::AGENT_LOG_FORMAT_ENV,
                "value": format,
            }));
        }
        // The agent's drain on SIGTERM (CLOACINA-T-1029). Not set by
        // default, so the manifest is as before and an upgrade rolls nothing.
        if let Some(seconds) = spec.drain_seconds {
            env.push(serde_json::json!({
                "name": "CLOACINA_AGENT_DRAIN_SECONDS",
                "value": seconds.to_string(),
            }));
        }
    }
    if let Some(seconds) = spec.drain_seconds {
        manifest["spec"]["template"]["spec"]["terminationGracePeriodSeconds"] =
            (u64::from(seconds) + u64::from(DRAIN_GRACE_MARGIN_S)).into();
    }
    add_pool_secrets(&mut manifest["spec"]["template"]["spec"], spec);
    // The extra CA bundle (CLOACINA-T-1398). Not set by default, so the
    // manifest is as before and an upgrade rolls nothing.
    if spec.extra_ca_bundle {
        add_extra_ca_bundle(&mut manifest["spec"]["template"]["spec"]);
    }
    manifest
}

/// The mode of the files of the Secret of a pool (CLOACINA-T-1510): the owner
/// and the group can read them. The `fsGroup` of the pod is the group of the
/// agent, so the agent and its workers can read them.
const POOL_SECRET_FILE_MODE: u32 = 0o440;

/// The pool's Secrets in the pod spec (CLOACINA-T-1510).
///
/// - `envFrom`: [`TENANT_ENV_SECRET_NAME`] (optional) unless the pool has
///   `tenant_env: false`, then each `secret_env` Secret in order (not
///   optional). On a key in two Secrets the later one wins; a name in `env`
///   wins over all of them. With no entry, the manifest has no `envFrom`.
/// - Files: one volume `sec-<n>` per `secret_files` entry (not optional,
///   mode 0440), mounted read-only at its path.
///
/// A pool that sets none of the fields gets the manifest of 0.13, so an
/// upgrade rolls nothing.
fn add_pool_secrets(pod: &mut serde_json::Value, spec: &AgentDeployment) {
    let container = &mut pod["containers"][0];
    if let Some(container) = container.as_object_mut() {
        let mut env_from = Vec::new();
        if spec.tenant_env {
            env_from.push(serde_json::json!({
                "secretRef": { "name": TENANT_ENV_SECRET_NAME, "optional": true }
            }));
        }
        for name in &spec.secret_env {
            env_from.push(serde_json::json!({
                "secretRef": { "name": name, "optional": false }
            }));
        }
        if env_from.is_empty() {
            container.remove("envFrom");
        } else {
            container.insert("envFrom".to_string(), env_from.into());
        }
    }
    for (i, entry) in spec.secret_files.iter().enumerate() {
        let volume = format!("sec-{i}");
        if let Some(volumes) = pod["volumes"].as_array_mut() {
            volumes.push(serde_json::json!({
                "name": volume,
                "secret": {
                    "secretName": entry.secret,
                    "optional": false,
                    "defaultMode": POOL_SECRET_FILE_MODE,
                }
            }));
        }
        if let Some(mounts) = pod["containers"][0]["volumeMounts"].as_array_mut() {
            mounts.push(serde_json::json!({
                "name": volume,
                "mountPath": entry.effective_mount_path(),
                "readOnly": true,
            }));
        }
    }
    add_workflow_secrets(pod, spec);
}

/// Put the workflow secrets of the tenant in the pod spec (CLOACINA-T-1518,
/// design CLOACINA-D-0023, section 3.6). Each secret gets a volume
/// `wfs-<n>` (not optional, mode 0440). The pod mounts it read-only at
/// `/var/run/cloacina/workflow-secrets/<name>/`. Every pool of the tenant
/// gets them: the server places a package's task in any pool, and the tenant
/// is the boundary. The agent reads the files and hands the value only to
/// the tasks of the packages the tenants file names. A missing Secret holds
/// the pods in `ContainerCreating`, which the pool's `problems` report.
///
/// With no workflow secret, the manifest is as before.
fn add_workflow_secrets(pod: &mut serde_json::Value, spec: &AgentDeployment) {
    let root = std::path::Path::new(cloacina::security::WORKFLOW_SECRETS_ROOT);
    for (i, (name, secret)) in spec.workflow_secrets.iter().enumerate() {
        let volume = format!("wfs-{i}");
        if let Some(volumes) = pod["volumes"].as_array_mut() {
            volumes.push(serde_json::json!({
                "name": volume,
                "secret": {
                    "secretName": secret,
                    "optional": false,
                    "defaultMode": POOL_SECRET_FILE_MODE,
                }
            }));
        }
        if let Some(mounts) = pod["containers"][0]["volumeMounts"].as_array_mut() {
            mounts.push(serde_json::json!({
                "name": volume,
                "mountPath": root.join(name).display().to_string(),
                "readOnly": true,
            }));
        }
    }
}

/// Builds the agent `NetworkPolicy` manifest of a tenant (CLOACINA-T-0819,
/// REQ-007).
///
/// It is a pure function. Thus a unit test of the egress allow list needs NO
/// cluster. This is the part with the most risk, because a wrong egress rule
/// cuts off the full fleet.
///
/// - `podSelector: {}` → the policy applies to each pod in the tenant
///   namespace.
/// - Ingress: **deny all** (an empty rule list). Agents serve no traffic.
/// - Egress: allow ONLY two things. (a) DNS (UDP and TCP 53 into the DNS
///   namespace), so that the agent can resolve the Service FQDN of the
///   server. (b) The cloacina-server pods (namespaceSelector and podSelector)
///   on the server port. The policy denies all other egress.
///
/// The namespace selectors use `kubernetes.io/metadata.name`. The API server
/// puts this fixed label on each namespace (GA since Kubernetes 1.21). Thus
/// the server and DNS namespaces need no extra labels.
fn network_policy_manifest(spec: &NetworkPolicySpec) -> serde_json::Value {
    let server_labels: serde_json::Map<String, serde_json::Value> = spec
        .server
        .pod_labels
        .iter()
        .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
        .collect();

    serde_json::json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": {
            "name": AGENT_NETWORK_POLICY_NAME,
            "namespace": spec.namespace,
            "labels": { LABEL_MANAGED: "true" },
        },
        "spec": {
            "podSelector": {},
            "policyTypes": ["Ingress", "Egress"],
            // Ingress: empty list → deny all inbound.
            "ingress": [],
            "egress": [
                // (a) DNS — UDP + TCP 53 into the cluster DNS namespace. Restricted
                // to that namespace + port (not a podSelector) so it stays correct
                // across kube-dns / CoreDNS pod-label differences.
                {
                    "to": [{
                        "namespaceSelector": {
                            "matchLabels": { "kubernetes.io/metadata.name": spec.dns_namespace }
                        }
                    }],
                    "ports": [
                        { "protocol": "UDP", "port": 53 },
                        { "protocol": "TCP", "port": 53 },
                    ],
                },
                // (b) the cloacina-server pods, on the server port. This is the
                // single allow the agents need to register/heartbeat/stream work.
                {
                    "to": [{
                        "namespaceSelector": {
                            "matchLabels": { "kubernetes.io/metadata.name": spec.server.namespace }
                        },
                        "podSelector": { "matchLabels": server_labels }
                    }],
                    "ports": [
                        { "protocol": "TCP", "port": spec.server.port }
                    ],
                },
            ],
        }
    })
}

/// Builds the `NetworkPolicy` of one pool (CLOACINA-T-1021): the extra egress
/// rules of the pool, for the pods of the pool only.
///
/// It is a pure function, so a unit test needs no cluster. The policy selects
/// the pods of the pool by their app label, and has only the `Egress` type.
/// Thus it adds allows to the tenant policy and removes none. Each rule is one
/// CIDR block (`ipBlock`). A rule with no ports allows each port. With no
/// rules, the policy allows nothing more.
fn pool_network_policy_manifest(spec: &PoolNetworkPolicySpec) -> serde_json::Value {
    let egress: Vec<serde_json::Value> = spec
        .extra_egress
        .iter()
        .map(|rule| {
            let mut out = serde_json::json!({ "to": [{ "ipBlock": { "cidr": rule.cidr } }] });
            if !rule.ports.is_empty() {
                let ports: Vec<serde_json::Value> = rule
                    .ports
                    .iter()
                    .map(|p| {
                        serde_json::json!({
                            "protocol": p.protocol.as_deref().unwrap_or("TCP"),
                            "port": p.port,
                        })
                    })
                    .collect();
                out["ports"] = ports.into();
            }
            out
        })
        .collect();

    serde_json::json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": {
            "name": spec.name,
            "namespace": spec.namespace,
            "labels": { LABEL_MANAGED: "true" },
        },
        "spec": {
            "podSelector": { "matchLabels": { LABEL_APP: spec.pod_app_label } },
            "policyTypes": ["Egress"],
            "egress": egress,
        }
    })
}

/// Builds the `ServiceAccount` manifest of a pool (CLOACINA-T-1021). The
/// annotations are the full set: server-side apply removes an annotation that
/// the settings no longer have. The manifest does not set
/// `automountServiceAccountToken`, as on the pod.
fn service_account_manifest(
    namespace: &str,
    name: &str,
    annotations: &BTreeMap<String, String>,
) -> serde_json::Value {
    let mut manifest = serde_json::json!({
        "apiVersion": "v1",
        "kind": "ServiceAccount",
        "metadata": {
            "name": name,
            "namespace": namespace,
            "labels": { LABEL_MANAGED: "true" },
        }
    });
    if !annotations.is_empty() {
        manifest["metadata"]["annotations"] = serde_json::json!(annotations);
    }
    manifest
}

/// How long the client waits for an answer of the Kubernetes API
/// (CLOACINA-T-1701). The API ends each request that it still works on after
/// 60 s.
const KUBE_ANSWER_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// The real [`KubeOps`], on an in-cluster kube `Client`.
///
/// It reconciles the Secret and Deployment objects with
/// **server-side apply**: an idempotent create or update under one field
/// manager. The applied Deployment has no `spec.replicas` on purpose. A
/// separate merge patch in [`KubeApiOps::scale_deployment`] sets it. Thus the
/// apply of the actuator never conflicts with its own scale.
pub struct KubeApiOps {
    pub(super) client: Client,
}

impl KubeApiOps {
    /// Makes the operations on the kube client `client`.
    pub fn new(client: Client) -> Self {
        Self { client }
    }

    /// Builds the client from the in-cluster service account config. It is
    /// synchronous and makes no API call.
    ///
    /// # Errors
    ///
    /// Returns `ActuatorError::Substrate` when the in-cluster config is not
    /// available, or the construction of the client fails.
    pub fn in_cluster() -> Result<Self, ActuatorError> {
        let config = Config::incluster().map_err(|e| {
            ActuatorError::Substrate(format!("in-cluster kube config unavailable: {e}"))
        })?;
        Self::from_config(config)
    }

    /// Builds the client and its TLS configuration from a given config. It makes
    /// no API call. It is apart from `in_cluster`, so that a unit test can build
    /// the same client with no cluster (CLOACINA-T-1030).
    ///
    /// # Errors
    ///
    /// Returns `ActuatorError::Substrate` when the construction of the client fails.
    pub fn from_config(config: Config) -> Result<Self, ActuatorError> {
        Self::with_answer_limit(config, KUBE_ANSWER_LIMIT)
    }

    /// Builds the client, with `limit` as the wait for an answer. The default
    /// of kube is no limit (CLOACINA-T-1701).
    fn with_answer_limit(
        mut config: Config,
        limit: std::time::Duration,
    ) -> Result<Self, ActuatorError> {
        config.read_timeout = Some(limit);
        let client = Client::try_from(config).map_err(|e| {
            ActuatorError::Substrate(format!("kube client construction failed: {e}"))
        })?;
        Ok(Self::new(client))
    }

    /// Whether the identity of the server can do `verb` on `resource` in all
    /// namespaces: a SelfSubjectAccessReview.
    pub(super) async fn may(
        &self,
        group: &str,
        resource: &str,
        verb: &str,
    ) -> Result<bool, ActuatorError> {
        use k8s_openapi::api::authorization::v1::SelfSubjectAccessReview;
        let api: Api<SelfSubjectAccessReview> = Api::all(self.client.clone());
        // No namespace: every namespace, as the ClusterRole of the chart grants.
        let review: SelfSubjectAccessReview = serde_json::from_value(serde_json::json!({
            "apiVersion": "authorization.k8s.io/v1",
            "kind": "SelfSubjectAccessReview",
            "spec": {
                "resourceAttributes": {
                    "group": group,
                    "resource": resource,
                    "verb": verb,
                }
            }
        }))
        .map_err(|e| ActuatorError::Substrate(format!("build access review: {e}")))?;
        let answer = api
            .create(&kube::api::PostParams::default(), &review)
            .await
            .map_err(|e| {
                ActuatorError::Substrate(format!(
                    "SelfSubjectAccessReview for {verb} on {resource} failed: {e}"
                ))
            })?;
        Ok(answer.status.is_some_and(|s| s.allowed))
    }

    pub(super) fn apply_params() -> PatchParams {
        // `force` so the actuator always wins ownership of the fields it
        // manages (it is the sole owner of these objects).
        PatchParams::apply(FIELD_MANAGER).force()
    }
}

#[async_trait]
impl KubeOps for KubeApiOps {
    async fn ensure_secret(
        &self,
        namespace: &str,
        name: &str,
        key: &str,
        api_key: &str,
    ) -> Result<(), ActuatorError> {
        let api: Api<Secret> = Api::namespaced(self.client.clone(), namespace);
        let secret = serde_json::json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": {
                "name": name,
                "namespace": namespace,
                "labels": { LABEL_MANAGED: "true" },
            },
            "type": "Opaque",
            "stringData": { key: api_key },
        });
        api.patch(name, &Self::apply_params(), &Patch::Apply(&secret))
            .await
            .map_err(|e| ActuatorError::Substrate(format!("ensure_secret failed: {e}")))?;
        Ok(())
    }

    async fn ensure_service_account(
        &self,
        namespace: &str,
        name: &str,
        annotations: &BTreeMap<String, String>,
    ) -> Result<(), ActuatorError> {
        let api: Api<ServiceAccount> = Api::namespaced(self.client.clone(), namespace);
        let sa = service_account_manifest(namespace, name, annotations);
        api.patch(name, &Self::apply_params(), &Patch::Apply(&sa))
            .await
            .map_err(|e| ActuatorError::Substrate(format!("ensure_service_account failed: {e}")))?;
        Ok(())
    }

    async fn ensure_pool_network_policy(
        &self,
        spec: &PoolNetworkPolicySpec,
    ) -> Result<(), ActuatorError> {
        let api: Api<NetworkPolicy> = Api::namespaced(self.client.clone(), &spec.namespace);
        let policy = pool_network_policy_manifest(spec);
        api.patch(&spec.name, &Self::apply_params(), &Patch::Apply(&policy))
            .await
            .map_err(|e| {
                ActuatorError::Substrate(format!("ensure_pool_network_policy failed: {e}"))
            })?;
        Ok(())
    }

    async fn delete_deployment(&self, namespace: &str, name: &str) -> Result<(), ActuatorError> {
        let api: Api<Deployment> = Api::namespaced(self.client.clone(), namespace);
        match api.delete(name, &DeleteParams::default()).await {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(e)) if e.code == 404 => Ok(()),
            Err(e) => Err(ActuatorError::Substrate(format!(
                "delete_deployment failed: {e}"
            ))),
        }
    }

    async fn delete_network_policy(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<(), ActuatorError> {
        let api: Api<NetworkPolicy> = Api::namespaced(self.client.clone(), namespace);
        match api.delete(name, &DeleteParams::default()).await {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(e)) if e.code == 404 => Ok(()),
            Err(e) => Err(ActuatorError::Substrate(format!(
                "delete_network_policy failed: {e}"
            ))),
        }
    }

    async fn empty_secret_if_present(
        &self,
        namespace: &str,
        name: &str,
        key: &str,
    ) -> Result<bool, ActuatorError> {
        let api: Api<Secret> = Api::namespaced(self.client.clone(), namespace);
        // A merge patch changes a Secret that exists and answers 404 for one
        // that does not; unlike an apply, it makes nothing.
        let patch = serde_json::json!({ "data": { key: "" } });
        match api
            .patch(name, &PatchParams::default(), &Patch::Merge(&patch))
            .await
        {
            Ok(_) => Ok(true),
            Err(kube::Error::Api(e)) if e.code == 404 => Ok(false),
            Err(e) => Err(ActuatorError::Substrate(format!(
                "empty_secret_if_present failed: {e}"
            ))),
        }
    }

    async fn ensure_deployment(&self, spec: &AgentDeployment) -> Result<(), ActuatorError> {
        let api: Api<Deployment> = Api::namespaced(self.client.clone(), &spec.namespace);
        let deployment = agent_deployment_manifest(spec);
        api.patch(
            &spec.name,
            &Self::apply_params(),
            &Patch::Apply(&deployment),
        )
        .await
        .map_err(|e| ActuatorError::Substrate(format!("ensure_deployment failed: {e}")))?;
        Ok(())
    }

    async fn ensure_network_policy(&self, spec: &NetworkPolicySpec) -> Result<(), ActuatorError> {
        let api: Api<NetworkPolicy> = Api::namespaced(self.client.clone(), &spec.namespace);
        let policy = network_policy_manifest(spec);
        api.patch(
            AGENT_NETWORK_POLICY_NAME,
            &Self::apply_params(),
            &Patch::Apply(&policy),
        )
        .await
        .map_err(|e| ActuatorError::Substrate(format!("ensure_network_policy failed: {e}")))?;
        Ok(())
    }

    async fn scale_deployment(
        &self,
        namespace: &str,
        name: &str,
        replicas: u32,
    ) -> Result<(), ActuatorError> {
        let api: Api<Deployment> = Api::namespaced(self.client.clone(), namespace);
        let patch = serde_json::json!({ "spec": { "replicas": replicas } });
        api.patch(name, &PatchParams::default(), &Patch::Merge(&patch))
            .await
            .map_err(|e| ActuatorError::Substrate(format!("scale_deployment failed: {e}")))?;
        Ok(())
    }

    async fn count_ready_replicas(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<u32, ActuatorError> {
        let api: Api<Deployment> = Api::namespaced(self.client.clone(), namespace);
        let found = api
            .get_opt(name)
            .await
            .map_err(|e| ActuatorError::Substrate(format!("get deployment failed: {e}")))?;
        let ready = found
            .and_then(|d| d.status)
            .and_then(|s| s.ready_replicas)
            .unwrap_or(0);
        Ok(ready.max(0) as u32)
    }

    async fn rollout_complete(&self, namespace: &str, name: &str) -> Result<bool, ActuatorError> {
        let api: Api<Deployment> = Api::namespaced(self.client.clone(), namespace);
        let found = api
            .get_opt(name)
            .await
            .map_err(|e| ActuatorError::Substrate(format!("get deployment failed: {e}")))?;
        Ok(found.is_none_or(|d| deployment_rollout_complete(&d)))
    }

    async fn deployment_keys(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<DeploymentKeys, ActuatorError> {
        let api: Api<Deployment> = Api::namespaced(self.client.clone(), namespace);
        let found = api
            .get_opt(name)
            .await
            .map_err(|e| ActuatorError::Substrate(format!("get deployment failed: {e}")))?;
        let Some(deployment) = found else {
            return Ok(DeploymentKeys::default());
        };
        let noted = |annotations: Option<BTreeMap<String, String>>| {
            annotations.and_then(|a| a.get(KEY_ID_ANNOTATION).cloned())
        };
        let pods = noted(
            deployment
                .spec
                .and_then(|s| s.template.metadata)
                .and_then(|m| m.annotations),
        );
        Ok(DeploymentKeys {
            // A Deployment of an older server has the template annotation only.
            current: noted(deployment.metadata.annotations).or_else(|| pods.clone()),
            pods,
        })
    }

    async fn may_on_network_policies(&self, verb: &str) -> Result<bool, ActuatorError> {
        self.may("networking.k8s.io", "networkpolicies", verb).await
    }

    async fn list_agent_pods(
        &self,
        namespace: &str,
        app: &str,
    ) -> Result<Vec<AgentPod>, ActuatorError> {
        let api: Api<Pod> = Api::namespaced(self.client.clone(), namespace);
        let params = kube::api::ListParams::default().labels(&format!("{LABEL_APP}={app}"));
        let pods = api
            .list(&params)
            .await
            .map_err(|e| ActuatorError::Substrate(format!("list agent pods failed: {e}")))?;
        Ok(pods
            .items
            .into_iter()
            .filter_map(|pod| {
                let name = pod.metadata.name?;
                let deletion_cost = pod
                    .metadata
                    .annotations
                    .as_ref()
                    .and_then(|a| a.get(POD_DELETION_COST_ANNOTATION))
                    .and_then(|v| v.parse().ok());
                let status = pod.status.as_ref();
                let pending = status.and_then(|s| s.phase.as_deref()) == Some("Pending");
                let waiting = status
                    .into_iter()
                    .flat_map(|s| {
                        s.init_container_statuses
                            .iter()
                            .flatten()
                            .chain(s.container_statuses.iter().flatten())
                    })
                    .filter_map(|c| c.state.as_ref()?.waiting.as_ref())
                    .map(|w| ContainerWaiting {
                        reason: w.reason.clone().unwrap_or_default(),
                        message: w.message.clone(),
                    })
                    .collect();
                Some(AgentPod {
                    name,
                    deletion_cost,
                    pending,
                    waiting,
                })
            })
            .collect())
    }

    async fn list_pod_events(
        &self,
        namespace: &str,
        reason: &str,
    ) -> Result<Vec<PodEvent>, ActuatorError> {
        let api: Api<Event> = Api::namespaced(self.client.clone(), namespace);
        let params = kube::api::ListParams::default()
            .fields(&format!("involvedObject.kind=Pod,reason={reason}"));
        let events = api
            .list(&params)
            .await
            .map_err(|e| ActuatorError::Substrate(format!("list pod events failed: {e}")))?;
        Ok(events
            .items
            .into_iter()
            .filter_map(|event| {
                Some(PodEvent {
                    pod: event.involved_object.name?,
                    reason: event.reason.unwrap_or_default(),
                    message: event.message.unwrap_or_default(),
                })
            })
            .collect())
    }

    async fn set_pod_deletion_cost(
        &self,
        namespace: &str,
        pod: &str,
        cost: Option<i32>,
    ) -> Result<(), ActuatorError> {
        let api: Api<Pod> = Api::namespaced(self.client.clone(), namespace);
        // A merge patch: `null` takes the annotation off.
        let value = cost.map(|c| c.to_string());
        let patch = serde_json::json!({
            "metadata": { "annotations": { POD_DELETION_COST_ANNOTATION: value } }
        });
        match api
            .patch(pod, &PatchParams::default(), &Patch::Merge(&patch))
            .await
        {
            Ok(_) => Ok(()),
            // Gone since the list: nothing to steer.
            Err(kube::Error::Api(e)) if e.code == 404 => Ok(()),
            Err(e) => Err(ActuatorError::Substrate(format!(
                "set pod deletion cost failed: {e}"
            ))),
        }
    }
}

/// The test of `kubectl rollout status` on a Deployment (CLOACINA-T-1083).
/// The controller saw the current spec. Each wanted replica runs the current
/// pod template and is available. No pod of an older template remains.
fn deployment_rollout_complete(deployment: &Deployment) -> bool {
    let generation = deployment.metadata.generation.unwrap_or(0);
    let wanted = deployment
        .spec
        .as_ref()
        .and_then(|s| s.replicas)
        .unwrap_or(1);
    let Some(status) = deployment.status.as_ref() else {
        return wanted == 0;
    };
    let observed = status.observed_generation.unwrap_or(0);
    let updated = status.updated_replicas.unwrap_or(0);
    let total = status.replicas.unwrap_or(0);
    let available = status.available_replicas.unwrap_or(0);
    observed >= generation && updated >= wanted && total <= updated && available >= updated
}

#[cfg(test)]
mod tests;
