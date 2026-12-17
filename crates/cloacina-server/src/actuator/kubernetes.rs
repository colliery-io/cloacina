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
//! (`cloacina-tenant-<sanitized>`, REQ-007). The agent pods register
//! themselves through the usual `cloacina-agent` path. They use a key of the
//! tenant that [`KeyMinter`] mints. A `Secret` of the tenant delivers the key
//! as `CLOACINA_API_KEY`.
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
use super::settings::{AgentPoolSource, DalPoolSource, DefaultPoolOnly, fixed_agent_count};
use super::{ActuatorError, FleetActuator, ReconcileOutcome, reconcile_delta};

/// The label that marks a workload as managed by the actuator.
const LABEL_MANAGED: &str = "cloacina.managed";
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

/// The default namespace prefix (REQ-007: a namespace for each tenant).
const NAMESPACE_PREFIX: &str = "cloacina-tenant-";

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
    pub cpu_request: String,
    pub memory_request: String,
    pub cpu_limit: String,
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
/// limit after the `cloacina-tenant-` prefix.
pub fn tenant_namespace(tenant_id: &str) -> String {
    let budget = DNS_LABEL_MAX - NAMESPACE_PREFIX.len();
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
    format!("{NAMESPACE_PREFIX}{segment}")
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
    pub namespace: String,
    /// The [`pool_deployment_name`] of the pool.
    pub name: String,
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
    pub image: String,
    pub server_url: String,
    /// The Secret from which the agent reads its key (as `CLOACINA_API_KEY`).
    pub secret_name: String,
    pub secret_key: String,
    /// The id of the API key in the Secret: the pod template annotation
    /// `KEY_ID_ANNOTATION`. `None` leaves the annotation out.
    pub key_id: Option<String>,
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
    pub namespace: String,
    /// The [`pool_network_policy_name`] of the pool.
    pub name: String,
    /// The `app.kubernetes.io/name` pod label of the pool
    /// ([`pool_deployment_name`]).
    pub pod_app_label: String,
    /// The extra egress rules. Empty: the policy allows nothing more.
    pub extra_egress: Vec<AgentEgressRule>,
}

/// The Kubernetes API operations that the actuator needs. With this trait, a
/// unit test of `reconcile` uses a mock and needs no cluster. The test checks
/// the counts of the ensure, scale and mint calls.
#[async_trait]
pub trait KubeOps: Send + Sync {
    /// Makes sure that the namespace of the tenant exists (REQ-007). Idempotent.
    async fn ensure_namespace(&self, namespace: &str) -> Result<(), ActuatorError>;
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
    /// The id of the API key of the pods of a `Deployment`: its pod template
    /// annotation `KEY_ID_ANNOTATION`. `None` when the Deployment does not exist,
    /// or when its last apply was before CLOACINA-T-1055.
    async fn deployment_key_id(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<Option<String>, ActuatorError>;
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
    pub message: Option<String>,
}

/// One event about a pod (core/v1 `Event`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodEvent {
    /// The name of the pod the event is about.
    pub pod: String,
    pub reason: String,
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
    ) -> Self {
        Self {
            ops,
            minter,
            pools: Arc::new(DefaultPoolOnly),
            config,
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
        ));
        self
    }

    /// The production constructor: an in-cluster kube `Client` and a key mint on
    /// the DAL, configured from the environment.
    ///
    /// The client uses the **in-cluster** config (service account token and
    /// `KUBERNETES_SERVICE_HOST`). This is synchronous and makes no API call. The
    /// substrate guard already confirmed that the server is in a cluster (fail
    /// closed). Outside a cluster, this gives an error, and the guard makes it a
    /// fatal start failure.
    pub fn from_env(
        database: Database,
        compilers: Option<super::compiler::CompilerSettings>,
        agent_log_format: cloacina::task_logs::LogFormat,
        notice: Option<Arc<dyn super::KeyRevocationNotice>>,
    ) -> Result<Self, ActuatorError> {
        let ops = Arc::new(KubeApiOps::in_cluster()?);
        let credentials = Arc::new(super::compiler::AdminBuildCredentials::new(
            database.clone(),
        ));
        // CLOACINA-T-1483.
        let sources = Arc::new(super::compiler::AdminPackageSources::new(database.clone()));
        let actuator = Self {
            ops: ops.clone(),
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
            Some(settings) => actuator.with_compilers(ops, settings, credentials, sources),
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

    /// Reconciles one pool of a tenant: its ServiceAccount, its NetworkPolicy,
    /// its Deployment and the replica count.
    // Cognitive complexity 44 (limit 25): CLOACINA-T-1563 splits this function.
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
            key_id: Some(key_id.to_string()),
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
        self.check_network_policy_access().await
    }

    async fn reconcile(
        &self,
        tenant_id: &str,
        desired: u32,
    ) -> Result<ReconcileOutcome, ActuatorError> {
        let namespace = tenant_namespace(tenant_id);

        // The tenant's pools, `default` first. A failed read stops here: the
        // agents stay as they are instead of being resized to the defaults.
        let pools = self.pools.pools(tenant_id).await?;
        // CLOACINA-T-1518: the workflow secrets of the tenant, mounted in
        // every pool. A failed read stops here too: a pod template without
        // them would roll every pool.
        let workflow_secrets = self.pools.workflow_secrets(tenant_id).await?;

        // REQ-007: the tenant's namespace is the isolation boundary.
        self.ops.ensure_namespace(&namespace).await?;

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
        // pool's Deployment, so all the tenant's agents share one key of role
        // `agent`. The `default` Deployment's pod template names the key in
        // use. With none named (a cold start, or a Deployment from before the
        // `agent` role), or one that is not a live `agent` key (revoked, a
        // `read` key, expired, or due for rotation: CLOACINA-T-1083), a new
        // key is minted and written to the Secret; the
        // annotation then changes on every pool's Deployment, which rolls its
        // pods onto the new key.
        let noted = self
            .ops
            .deployment_key_id(&namespace, &pool_deployment_name(DEFAULT_AGENT_POOL))
            .await?;
        let key_id = match noted {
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
        // Every pool's Deployment names `key_id` now, but the old pods hold
        // the old key until they are replaced (CLOACINA-T-1083). Revoke only
        // when every pool's rollout is complete; else a later reconcile does
        // it, or the old key expires.
        for (pool, _) in &pools {
            if !self
                .ops
                .rollout_complete(&namespace, &pool_deployment_name(pool))
                .await?
            {
                tracing::debug!(tenant = %tenant_id, pool = %pool, "fleet actuator revokes no agent key until the pool's rollout is complete (kubernetes)");
                return Ok(total);
            }
        }
        // Every pod runs on `key_id`: revoke every other key the actuator
        // minted for the tenant (finding 12 of CLOACINA-D-0019). That takes
        // the key just replaced and the `read` keys from before the `agent`
        // role. Not done after a failed pool: its pods may still hold the old
        // key.
        let revoked = self
            .minter
            .revoke_others(tenant_id, std::slice::from_ref(&key_id))
            .await?;
        if revoked > 0 {
            info!(tenant = %tenant_id, revoked, "fleet actuator revoked replaced agent keys (kubernetes)");
        }
        Ok(total)
    }

    /// Read now from the pods of the pool and the events of its namespace,
    /// so each replica answers the same (CLOACINA-T-1511).
    async fn pool_problems(
        &self,
        tenant_id: &str,
        pool: &str,
    ) -> Result<Vec<String>, ActuatorError> {
        self.read_pool_problems(&tenant_namespace(tenant_id), pool)
            .await
    }

    async fn remove_pool(&self, tenant_id: &str, pool: &str) -> Result<(), ActuatorError> {
        if pool == DEFAULT_AGENT_POOL {
            return Err(ActuatorError::Settings(
                "the pool 'default' is not removed".to_string(),
            ));
        }
        let namespace = tenant_namespace(tenant_id);
        self.ops
            .delete_deployment(&namespace, &pool_deployment_name(pool))
            .await?;
        self.ops
            .delete_network_policy(&namespace, &pool_network_policy_name(pool))
            .await?;
        // The pool's ServiceAccount stays: another pool may name it, and the
        // actuator has no right to delete ServiceAccounts.
        self.forget_problems(tenant_id, pool);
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
        let namespace = tenant_namespace(tenant_id);
        let pools = self.pools.pools(tenant_id).await?;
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
        for (pool, _) in &pools {
            self.forget_problems(tenant_id, pool);
        }
        info!(
            tenant = %tenant_id,
            namespace = %namespace,
            pools = pools.len(),
            secret_emptied = emptied,
            "fleet actuator removed the tenant's agents (kubernetes)"
        );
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
        "kubernetes"
    }
}

// ---------------------------------------------------------------------------
// Real KubeOps over the Kubernetes API (`kube` + `k8s-openapi`).
// ---------------------------------------------------------------------------

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{Event, Namespace, Pod, Secret, ServiceAccount};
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

/// The real [`KubeOps`], on an in-cluster kube `Client`.
///
/// It reconciles the namespace, Secret and Deployment objects with
/// **server-side apply**: an idempotent create or update under one field
/// manager. The applied Deployment has no `spec.replicas` on purpose. A
/// separate merge patch in [`KubeApiOps::scale_deployment`] sets it. Thus the
/// apply of the actuator never conflicts with its own scale.
pub struct KubeApiOps {
    pub(super) client: Client,
}

impl KubeApiOps {
    pub fn new(client: Client) -> Self {
        Self { client }
    }

    /// Builds the client from the in-cluster service account config. It is
    /// synchronous and makes no API call.
    pub fn in_cluster() -> Result<Self, ActuatorError> {
        let config = Config::incluster().map_err(|e| {
            ActuatorError::Substrate(format!("in-cluster kube config unavailable: {e}"))
        })?;
        Self::from_config(config)
    }

    /// Builds the client and its TLS configuration from a given config. It makes
    /// no API call. It is apart from `in_cluster`, so that a unit test can build
    /// the same client with no cluster (CLOACINA-T-1030).
    pub fn from_config(config: Config) -> Result<Self, ActuatorError> {
        let client = Client::try_from(config).map_err(|e| {
            ActuatorError::Substrate(format!("kube client construction failed: {e}"))
        })?;
        Ok(Self::new(client))
    }

    pub(super) fn apply_params() -> PatchParams {
        // `force` so the actuator always wins ownership of the fields it
        // manages (it is the sole owner of these objects).
        PatchParams::apply(FIELD_MANAGER).force()
    }
}

#[async_trait]
impl KubeOps for KubeApiOps {
    async fn ensure_namespace(&self, namespace: &str) -> Result<(), ActuatorError> {
        let api: Api<Namespace> = Api::all(self.client.clone());
        let ns = serde_json::json!({
            "apiVersion": "v1",
            "kind": "Namespace",
            "metadata": {
                "name": namespace,
                "labels": { LABEL_MANAGED: "true" },
            }
        });
        api.patch(namespace, &Self::apply_params(), &Patch::Apply(&ns))
            .await
            .map_err(|e| ActuatorError::Substrate(format!("ensure_namespace failed: {e}")))?;
        Ok(())
    }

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

    async fn deployment_key_id(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<Option<String>, ActuatorError> {
        let api: Api<Deployment> = Api::namespaced(self.client.clone(), namespace);
        let found = api
            .get_opt(name)
            .await
            .map_err(|e| ActuatorError::Substrate(format!("get deployment failed: {e}")))?;
        Ok(found
            .and_then(|d| d.spec)
            .and_then(|s| s.template.metadata)
            .and_then(|m| m.annotations)
            .and_then(|a| a.get(KEY_ID_ANNOTATION).cloned()))
    }

    async fn may_on_network_policies(&self, verb: &str) -> Result<bool, ActuatorError> {
        use k8s_openapi::api::authorization::v1::SelfSubjectAccessReview;
        let api: Api<SelfSubjectAccessReview> = Api::all(self.client.clone());
        // No namespace: every namespace, as the ClusterRole of the chart grants.
        let review: SelfSubjectAccessReview = serde_json::from_value(serde_json::json!({
            "apiVersion": "authorization.k8s.io/v1",
            "kind": "SelfSubjectAccessReview",
            "spec": {
                "resourceAttributes": {
                    "group": "networking.k8s.io",
                    "resource": "networkpolicies",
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
                    "SelfSubjectAccessReview for {verb} on networkpolicies failed: {e}"
                ))
            })?;
        Ok(answer.status.is_some_and(|s| s.allowed))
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
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// CLOACINA-T-1030: the server panicked at start with
    /// `fleet.actuator=kubernetes`. rustls had two crypto backends and no process
    /// default. This test does what the server does at start, with no cluster.
    /// It makes the first call of `main`, then builds the client of
    /// `KubeApiOps::in_cluster`. rustls panics here if it has no provider.
    #[tokio::test]
    async fn kube_client_tls_config_builds_with_no_cluster() {
        crate::install_default_crypto_provider();
        let config = Config::new("https://kubernetes.default.svc".parse().unwrap());
        KubeApiOps::from_config(config).expect("the kube client builds");
    }

    /// The `(namespace, name, annotations)` of one applied ServiceAccount.
    type AppliedServiceAccount = (String, String, BTreeMap<String, String>);

    /// A mock that records the ensure and scale calls and reports a fixed ready
    /// count.
    struct MockOps {
        ready: u32,
        namespaces: Mutex<Vec<String>>,
        secrets: AtomicU32,
        deployments: AtomicU32,
        scales: Mutex<Vec<(String, u32)>>,
        network_policies: Mutex<Vec<NetworkPolicySpec>>,
        /// Each applied Deployment spec, in order.
        deployment_specs: Mutex<Vec<AgentDeployment>>,
        /// The `(deployment name, replicas)` of each scale, in order.
        scaled: Mutex<Vec<(String, u32)>>,
        service_accounts: Mutex<Vec<AppliedServiceAccount>>,
        pool_policies: Mutex<Vec<PoolNetworkPolicySpec>>,
        /// The `kind/namespace/name` of each delete, in order.
        deleted: Mutex<Vec<String>>,
        /// The Deployment name whose apply fails, if there is one.
        fail_deployment: Option<String>,
        /// The key id that the pod template of the `default` Deployment names.
        key_id: Mutex<Option<String>>,
        /// The stored Secrets: `namespace/name/key` to the value.
        secret_values: Mutex<BTreeMap<String, String>>,
        /// A Deployment name whose next delete fails, once.
        fail_delete_once: Mutex<Option<String>>,
        /// The Deployment names whose rollout is not complete (CLOACINA-T-1083).
        rolling: Mutex<Vec<String>>,
        /// The NetworkPolicy verbs that the access review denies (CLOACINA-T-1069).
        denied_network_policy_verbs: Mutex<Vec<String>>,
        /// The agent pods that a list gives (CLOACINA-T-1145).
        pods: Mutex<Vec<AgentPod>>,
        /// The `(pod, cost)` of each written deletion cost, in order.
        cost_writes: Mutex<Vec<(String, Option<i32>)>>,
        /// The API refuses a pod patch (no RBAC rule).
        refuse_pod_patch: std::sync::atomic::AtomicBool,
        /// The pod events a list answers (CLOACINA-T-1511).
        events: Mutex<Vec<PodEvent>>,
    }

    impl MockOps {
        fn with_ready(ready: u32) -> Self {
            Self {
                rolling: Mutex::new(Vec::new()),
                secret_values: Mutex::new(BTreeMap::new()),
                fail_delete_once: Mutex::new(None),
                denied_network_policy_verbs: Mutex::new(Vec::new()),
                pods: Mutex::new(Vec::new()),
                cost_writes: Mutex::new(Vec::new()),
                refuse_pod_patch: std::sync::atomic::AtomicBool::new(false),
                events: Mutex::new(Vec::new()),
                ready,
                namespaces: Mutex::new(Vec::new()),
                secrets: AtomicU32::new(0),
                deployments: AtomicU32::new(0),
                scales: Mutex::new(Vec::new()),
                network_policies: Mutex::new(Vec::new()),
                deployment_specs: Mutex::new(Vec::new()),
                scaled: Mutex::new(Vec::new()),
                service_accounts: Mutex::new(Vec::new()),
                pool_policies: Mutex::new(Vec::new()),
                deleted: Mutex::new(Vec::new()),
                fail_deployment: None,
                // Running agents are on a live `agent` key; with none running
                // there is no Deployment yet.
                key_id: Mutex::new((ready > 0).then(|| "minted-before".to_string())),
            }
        }
    }

    #[async_trait]
    impl KubeOps for MockOps {
        async fn ensure_namespace(&self, namespace: &str) -> Result<(), ActuatorError> {
            self.namespaces.lock().unwrap().push(namespace.to_string());
            Ok(())
        }
        async fn ensure_secret(
            &self,
            namespace: &str,
            name: &str,
            key: &str,
            api_key: &str,
        ) -> Result<(), ActuatorError> {
            self.secrets.fetch_add(1, Ordering::SeqCst);
            self.secret_values
                .lock()
                .unwrap()
                .insert(format!("{namespace}/{name}/{key}"), api_key.to_string());
            Ok(())
        }
        async fn ensure_service_account(
            &self,
            namespace: &str,
            name: &str,
            annotations: &BTreeMap<String, String>,
        ) -> Result<(), ActuatorError> {
            self.service_accounts.lock().unwrap().push((
                namespace.to_string(),
                name.to_string(),
                annotations.clone(),
            ));
            Ok(())
        }
        async fn ensure_deployment(&self, spec: &AgentDeployment) -> Result<(), ActuatorError> {
            if self.fail_deployment.as_deref() == Some(spec.name.as_str()) {
                return Err(ActuatorError::Substrate("apply refused".to_string()));
            }
            self.deployments.fetch_add(1, Ordering::SeqCst);
            self.deployment_specs.lock().unwrap().push(spec.clone());
            if spec.name == pool_deployment_name(DEFAULT_AGENT_POOL) {
                *self.key_id.lock().unwrap() = spec.key_id.clone();
            }
            Ok(())
        }
        async fn ensure_pool_network_policy(
            &self,
            spec: &PoolNetworkPolicySpec,
        ) -> Result<(), ActuatorError> {
            self.pool_policies.lock().unwrap().push(spec.clone());
            Ok(())
        }
        async fn delete_deployment(
            &self,
            namespace: &str,
            name: &str,
        ) -> Result<(), ActuatorError> {
            {
                let mut fail = self.fail_delete_once.lock().unwrap();
                if fail.as_deref() == Some(name) {
                    *fail = None;
                    return Err(ActuatorError::Substrate("delete refused".to_string()));
                }
            }
            self.deleted
                .lock()
                .unwrap()
                .push(format!("deployment/{namespace}/{name}"));
            Ok(())
        }
        async fn delete_network_policy(
            &self,
            namespace: &str,
            name: &str,
        ) -> Result<(), ActuatorError> {
            self.deleted
                .lock()
                .unwrap()
                .push(format!("networkpolicy/{namespace}/{name}"));
            Ok(())
        }
        async fn ensure_network_policy(
            &self,
            spec: &NetworkPolicySpec,
        ) -> Result<(), ActuatorError> {
            self.network_policies.lock().unwrap().push(spec.clone());
            Ok(())
        }
        async fn scale_deployment(
            &self,
            namespace: &str,
            name: &str,
            replicas: u32,
        ) -> Result<(), ActuatorError> {
            self.scales
                .lock()
                .unwrap()
                .push((namespace.to_string(), replicas));
            self.scaled
                .lock()
                .unwrap()
                .push((name.to_string(), replicas));
            Ok(())
        }
        async fn count_ready_replicas(
            &self,
            _namespace: &str,
            _name: &str,
        ) -> Result<u32, ActuatorError> {
            Ok(self.ready)
        }
        async fn rollout_complete(
            &self,
            _namespace: &str,
            name: &str,
        ) -> Result<bool, ActuatorError> {
            Ok(!self.rolling.lock().unwrap().iter().any(|n| n == name))
        }
        async fn deployment_key_id(
            &self,
            _namespace: &str,
            _name: &str,
        ) -> Result<Option<String>, ActuatorError> {
            Ok(self.key_id.lock().unwrap().clone())
        }
        async fn empty_secret_if_present(
            &self,
            namespace: &str,
            name: &str,
            key: &str,
        ) -> Result<bool, ActuatorError> {
            let mut values = self.secret_values.lock().unwrap();
            match values.get_mut(&format!("{namespace}/{name}/{key}")) {
                Some(v) => {
                    v.clear();
                    Ok(true)
                }
                None => Ok(false),
            }
        }
        async fn may_on_network_policies(&self, verb: &str) -> Result<bool, ActuatorError> {
            Ok(!self
                .denied_network_policy_verbs
                .lock()
                .unwrap()
                .iter()
                .any(|v| v == verb))
        }
        async fn list_agent_pods(
            &self,
            _namespace: &str,
            _app: &str,
        ) -> Result<Vec<AgentPod>, ActuatorError> {
            Ok(self.pods.lock().unwrap().clone())
        }
        async fn set_pod_deletion_cost(
            &self,
            _namespace: &str,
            pod: &str,
            cost: Option<i32>,
        ) -> Result<(), ActuatorError> {
            if self.refuse_pod_patch.load(Ordering::SeqCst) {
                return Err(ActuatorError::Substrate("pods is forbidden".to_string()));
            }
            self.cost_writes
                .lock()
                .unwrap()
                .push((pod.to_string(), cost));
            Ok(())
        }
        async fn list_pod_events(
            &self,
            _namespace: &str,
            reason: &str,
        ) -> Result<Vec<PodEvent>, ActuatorError> {
            Ok(self
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| e.reason == reason)
                .cloned()
                .collect())
        }
    }

    // ── a missing pool Secret (CLOACINA-T-1511) ────────────────────────────

    /// The waiting message of a container whose `envFrom` Secret is not
    /// there: the kubelet's Secret lookup error as it is
    /// (`kuberuntime_container.go`, `startContainer`). Not yet seen on k3s
    /// (CLOACINA-T-1520).
    const ENV_FROM_MESSAGE: &str = r#"secret "etl-env" not found"#;

    /// The `FailedMount` event message of a pod whose Secret volume has no
    /// Secret (`operation_executor.go`, `generateVolumeMsg`, with the error
    /// of `secret.go`, `SetUpAt`). Not yet seen on k3s (CLOACINA-T-1520).
    const FAILED_MOUNT_MESSAGE: &str =
        r#"MountVolume.SetUp failed for volume "sec-0" : secret "etl-tls" not found"#;

    fn waiting_pod(name: &str, reason: &str, message: Option<&str>) -> AgentPod {
        AgentPod {
            name: name.to_string(),
            pending: true,
            waiting: vec![ContainerWaiting {
                reason: reason.to_string(),
                message: message.map(str::to_string),
            }],
            ..Default::default()
        }
    }

    fn failed_mount(pod: &str, message: &str) -> PodEvent {
        PodEvent {
            pod: pod.to_string(),
            reason: FAILED_MOUNT.to_string(),
            message: message.to_string(),
        }
    }

    #[test]
    fn the_parser_reads_the_secret_of_both_kubelet_messages() {
        assert_eq!(missing_secret_in(ENV_FROM_MESSAGE), Some("etl-env"));
        assert_eq!(missing_secret_in(FAILED_MOUNT_MESSAGE), Some("etl-tls"));
        // A volume whose name has the word does not confuse it.
        assert_eq!(
            missing_secret_in(
                r#"MountVolume.SetUp failed for volume "my-secret" : secret "a.b" not found"#
            ),
            Some("a.b")
        );
        // Other errors name no missing Secret.
        for other in [
            r#"configmap "etl" not found"#,
            r#"couldn't find key token in Secret ns/etl"#,
            r#"secret "etl" is forbidden"#,
            r#"secret "" not found"#,
            "",
        ] {
            assert_eq!(missing_secret_in(other), None, "{other}");
        }
    }

    #[test]
    fn each_missing_secret_is_one_problem_that_names_it_and_the_namespace() {
        let ns = "cloacina-tenant-payments";
        let pods = vec![
            waiting_pod("a", CREATE_CONTAINER_CONFIG_ERROR, Some(ENV_FROM_MESSAGE)),
            waiting_pod("b", CREATE_CONTAINER_CONFIG_ERROR, Some(ENV_FROM_MESSAGE)),
            waiting_pod("c", "ContainerCreating", None),
        ];
        let events = vec![
            failed_mount("c", FAILED_MOUNT_MESSAGE),
            failed_mount("c", FAILED_MOUNT_MESSAGE),
        ];
        let problems = secret_problems(ns, &pods, &events);
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(
            problems[0]
                .starts_with("secret 'etl-env' not found in namespace cloacina-tenant-payments")
                && problems[0].contains(CREATE_CONTAINER_CONFIG_ERROR),
            "{problems:?}"
        );
        assert!(
            problems[1]
                .starts_with("secret 'etl-tls' not found in namespace cloacina-tenant-payments")
                && problems[1].contains(FAILED_MOUNT),
            "{problems:?}"
        );
        // The text says that the key rotation waits too (design 3.5).
        assert!(
            problems.iter().all(|p| p.contains("agent key")),
            "{problems:?}"
        );
    }

    /// An event stays after its pod started, or is about a pod of another
    /// pool: it is no problem of this pool.
    #[test]
    fn a_failed_mount_of_a_pod_that_started_or_is_not_listed_is_no_problem() {
        let started = AgentPod {
            name: "c".to_string(),
            ..Default::default()
        };
        let events = vec![
            failed_mount("c", FAILED_MOUNT_MESSAGE),
            failed_mount("other-pool-pod", FAILED_MOUNT_MESSAGE),
        ];
        assert!(secret_problems("ns", &[started], &events).is_empty());
    }

    /// Through the test double: `pool_problems` (the `problems` of the pool
    /// routes) names the Secrets, and a reconcile records them. When the
    /// Secrets come and the pods start, both are empty again.
    #[tokio::test]
    async fn the_pool_shows_a_missing_secret_until_the_pods_start() {
        let ops = Arc::new(MockOps::with_ready(0));
        let pod_names = ["cloacina-agent-x1", "cloacina-agent-x2"];
        *ops.pods.lock().unwrap() = vec![
            waiting_pod(
                pod_names[0],
                CREATE_CONTAINER_CONFIG_ERROR,
                Some(ENV_FROM_MESSAGE),
            ),
            waiting_pod(pod_names[1], "ContainerCreating", None),
        ];
        *ops.events.lock().unwrap() = vec![failed_mount(pod_names[1], FAILED_MOUNT_MESSAGE)];
        let tenant = "t1511-kube";
        let act = actuator(ops.clone(), Arc::new(MockMinter::default()));

        let problems = act.pool_problems(tenant, DEFAULT_AGENT_POOL).await.unwrap();
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("'etl-env'"), "{problems:?}");
        assert!(problems[1].contains("'etl-tls'"), "{problems:?}");
        assert!(
            problems
                .iter()
                .all(|p| p.contains("cloacina-tenant-t1511-kube")),
            "{problems:?}"
        );

        act.reconcile(tenant, 2).await.unwrap();
        assert_eq!(act.reported_problems(tenant, DEFAULT_AGENT_POOL), problems);

        // The Secrets are created: the pods run, and the event stays.
        *ops.pods.lock().unwrap() = pod_names
            .iter()
            .map(|n| AgentPod {
                name: n.to_string(),
                ..Default::default()
            })
            .collect();
        assert!(
            act.pool_problems(tenant, DEFAULT_AGENT_POOL)
                .await
                .unwrap()
                .is_empty()
        );
        act.reconcile(tenant, 2).await.unwrap();
        assert!(act.reported_problems(tenant, DEFAULT_AGENT_POOL).is_empty());
    }

    /// The new pods of a rollout wait for a Secret, and the old pods stay
    /// ready. The ready count is the desired count, and the problem shows.
    #[tokio::test]
    async fn a_rollout_stuck_on_a_missing_secret_is_reported() {
        let ops = Arc::new(MockOps::with_ready(1));
        ops.rolling
            .lock()
            .unwrap()
            .push(pool_deployment_name(DEFAULT_AGENT_POOL));
        *ops.pods.lock().unwrap() = vec![
            pod("old", None),
            waiting_pod("new", CREATE_CONTAINER_CONFIG_ERROR, Some(ENV_FROM_MESSAGE)),
        ];
        let tenant = "t1511-kube-rollout";
        let act = actuator(ops.clone(), Arc::new(MockMinter::default()));
        act.reconcile(tenant, 1).await.unwrap();
        let reported = act.reported_problems(tenant, DEFAULT_AGENT_POOL);
        assert_eq!(reported.len(), 1, "{reported:?}");
        assert!(reported[0].contains("'etl-env'"), "{reported:?}");
    }

    // ── which pod goes (CLOACINA-T-1145) ───────────────────────────────────

    fn pod(name: &str, cost: Option<i32>) -> AgentPod {
        AgentPod {
            name: name.to_string(),
            deletion_cost: cost,
            ..Default::default()
        }
    }

    fn agents(idle: &[&str], busy: &[&str]) -> crate::autoscaler::removal::PoolAgents {
        let refs = |ids: &[&str]| {
            ids.iter()
                .map(|id| crate::autoscaler::removal::AgentRef {
                    agent_id: id.to_string(),
                    owner_key_id: None,
                })
                .collect()
        };
        crate::autoscaler::removal::PoolAgents {
            idle: refs(idle),
            busy: refs(busy),
        }
    }

    /// The pods of idle agents get the lowest costs, the first idle pod the
    /// lowest. Busy pods get a high cost, and a pod of no known agent gets none.
    /// The function gives only the changes.
    #[test]
    fn deletion_costs_put_idle_pods_first_and_busy_ones_last() {
        let pods = vec![
            pod("busy", None),
            pod("idle-new", None),
            pod("idle-old", Some(-1001)),
            pod("starting", Some(BUSY_POD_DELETION_COST)),
        ];
        let costs = deletion_costs(&pods, &agents(&["idle-new", "idle-old"], &["busy"]));
        assert_eq!(
            costs,
            vec![
                ("busy".to_string(), Some(BUSY_POD_DELETION_COST)),
                ("idle-new".to_string(), Some(-1002)),
                ("starting".to_string(), None),
            ]
        );
    }

    /// A pool goes down by one: the actuator writes the costs, then the count.
    /// The pod names give the agents of the pods.
    #[tokio::test]
    async fn a_step_down_marks_the_idle_pod_before_it_scales() {
        let ops = Arc::new(MockOps::with_ready(2));
        *ops.pods.lock().unwrap() = vec![pod("pod-busy", None), pod("pod-idle", None)];
        let tenant = "t1145-kube";
        crate::autoscaler::removal::set_pool_agents(
            tenant,
            DEFAULT_AGENT_POOL,
            agents(&["pod-idle"], &["pod-busy"]),
            std::time::Duration::from_secs(60),
        );
        let act = actuator(ops.clone(), Arc::new(MockMinter::default()));
        act.reconcile(tenant, 1).await.unwrap();
        assert_eq!(
            *ops.cost_writes.lock().unwrap(),
            vec![
                ("pod-busy".to_string(), Some(BUSY_POD_DELETION_COST)),
                ("pod-idle".to_string(), Some(-1001)),
            ]
        );
        assert_eq!(
            ops.scaled.lock().unwrap().last(),
            Some(&(pool_deployment_name(DEFAULT_AGENT_POOL), 1))
        );
    }

    /// The actuator cannot write the costs. With a busy agent, the pool keeps its
    /// pods this tick. With no busy agent, it scales down as before.
    #[tokio::test]
    async fn without_pod_rights_a_pool_with_a_busy_agent_keeps_its_pods() {
        let ops = Arc::new(MockOps::with_ready(2));
        *ops.pods.lock().unwrap() = vec![pod("pod-busy", None), pod("pod-idle", None)];
        ops.refuse_pod_patch.store(true, Ordering::SeqCst);
        let tenant = "t1145-kube-norbac";
        crate::autoscaler::removal::set_pool_agents(
            tenant,
            DEFAULT_AGENT_POOL,
            agents(&["pod-idle"], &["pod-busy"]),
            std::time::Duration::from_secs(60),
        );
        let act = actuator(ops.clone(), Arc::new(MockMinter::default()));
        act.reconcile(tenant, 1).await.unwrap();
        assert_eq!(
            ops.scaled.lock().unwrap().last(),
            Some(&(pool_deployment_name(DEFAULT_AGENT_POOL), 2)),
            "kept its pods"
        );
        crate::autoscaler::removal::set_pool_agents(
            tenant,
            DEFAULT_AGENT_POOL,
            agents(&["pod-idle", "pod-busy"], &[]),
            std::time::Duration::from_secs(60),
        );
        act.reconcile(tenant, 1).await.unwrap();
        assert_eq!(
            ops.scaled.lock().unwrap().last(),
            Some(&(pool_deployment_name(DEFAULT_AGENT_POOL), 1)),
            "no agent busy: as before"
        );
    }

    /// The id of the agent is the name of its pod (downward API).
    #[test]
    fn the_agent_id_is_the_pod_name() {
        let m = agent_deployment_manifest(&default_spec());
        let env = m["spec"]["template"]["spec"]["containers"][0]["env"]
            .as_array()
            .unwrap();
        let id = env
            .iter()
            .find(|e| e["name"] == AGENT_ID_ENV)
            .expect("the agent id variable");
        assert_eq!(id["valueFrom"]["fieldRef"]["fieldPath"], "metadata.name");
    }

    /// A mock minter. It counts, gives back a deterministic key, and records the
    /// keys to keep. A key id that starts with `minted-` is a live `agent` key.
    /// Each other id is not.
    #[derive(Default)]
    struct MockMinter {
        minted: AtomicU32,
        kept: Mutex<Vec<Vec<String>>>,
        /// What each `revoke_others` gives: the number of revoked keys.
        others: AtomicU32,
    }

    #[async_trait]
    impl KeyMinter for MockMinter {
        async fn mint(
            &self,
            _tenant_id: &str,
        ) -> Result<super::super::docker::MintedKey, ActuatorError> {
            let n = self.minted.fetch_add(1, Ordering::SeqCst);
            Ok(super::super::docker::MintedKey {
                id: format!("minted-{n}"),
                plaintext: format!("clk_test_{n}"),
            })
        }
        async fn is_live_agent_key(
            &self,
            _tenant_id: &str,
            key_id: &str,
        ) -> Result<bool, ActuatorError> {
            Ok(key_id.starts_with("minted-"))
        }
        async fn revoke(&self, _key_id: &str) -> Result<(), ActuatorError> {
            Ok(())
        }
        async fn revoke_others(
            &self,
            _tenant_id: &str,
            keep: &[String],
        ) -> Result<u32, ActuatorError> {
            self.kept.lock().unwrap().push(keep.to_vec());
            Ok(self.others.load(Ordering::SeqCst))
        }
    }

    fn server_endpoint() -> ServerEndpoint {
        let mut pod_labels = BTreeMap::new();
        pod_labels.insert(
            "app.kubernetes.io/name".to_string(),
            "cloacina-server".to_string(),
        );
        pod_labels.insert("app.kubernetes.io/instance".to_string(), "rel".to_string());
        ServerEndpoint {
            namespace: "cloacina-system".to_string(),
            pod_labels,
            port: 8080,
        }
    }

    fn config() -> KubernetesConfig {
        KubernetesConfig {
            image: "cloacina-agent:latest".to_string(),
            server_url: "http://server:8080".to_string(),
            resources: AgentResources::default(),
            network_policy_enabled: true,
            server_endpoint: Some(server_endpoint()),
            dns_namespace: "kube-system".to_string(),
            agent_log_format: Default::default(),
            agent_drain_seconds: None,
            extra_ca_bundle: None,
        }
    }

    /// CLOACINA-T-1029: with a drain, the agent gets it, and the grace period of
    /// the pod covers it. With no drain, the manifest is as before.
    #[test]
    fn the_drain_sets_the_agent_env_and_the_grace_period() {
        let mut spec = default_spec();
        let m = agent_deployment_manifest(&spec);
        assert!(m["spec"]["template"]["spec"]["terminationGracePeriodSeconds"].is_null());
        assert!(env_value(&m, "CLOACINA_AGENT_DRAIN_SECONDS").is_none());
        spec.drain_seconds = Some(600);
        let m = agent_deployment_manifest(&spec);
        assert_eq!(
            m["spec"]["template"]["spec"]["terminationGracePeriodSeconds"],
            serde_json::json!(615)
        );
        assert_eq!(
            env_value(&m, "CLOACINA_AGENT_DRAIN_SECONDS"),
            Some(&serde_json::json!("600"))
        );
    }

    /// CLOACINA-T-1029: a pool other than `default` runs the count that the
    /// autoscaler stored, kept in its bounds. With no stored count, it runs its
    /// min.
    #[tokio::test]
    async fn another_pool_runs_its_stored_count() {
        let scaled = AgentPoolSettings {
            min_agents: Some(0),
            max_agents: Some(3),
            ..Default::default()
        };
        struct Stored(Vec<(String, AgentPoolSettings)>, BTreeMap<String, u32>);
        #[async_trait]
        impl AgentPoolSource for Stored {
            async fn pools(
                &self,
                tenant_id: &str,
            ) -> Result<Vec<(String, AgentPoolSettings)>, ActuatorError> {
                FixedPools(self.0.clone()).pools(tenant_id).await
            }
            async fn stored_counts(
                &self,
                _tenant_id: &str,
            ) -> Result<BTreeMap<String, u32>, ActuatorError> {
                Ok(self.1.clone())
            }
        }
        for (stored, want) in [(None, 0), (Some(2), 2), (Some(9), 3)] {
            let ops = Arc::new(MockOps::with_ready(0));
            let counts: BTreeMap<String, u32> = stored
                .map(|n| [("big".to_string(), n)].into_iter().collect())
                .unwrap_or_default();
            let act = actuator(ops.clone(), minter()).with_pools(Arc::new(Stored(
                vec![("big".to_string(), scaled.clone())],
                counts,
            )));
            act.reconcile("acme", 1).await.unwrap();
            let scaled = ops.scaled.lock().unwrap().clone();
            assert!(
                scaled
                    .iter()
                    .any(|(name, n)| name == &pool_deployment_name("big") && *n == want),
                "stored {stored:?}: {scaled:?}"
            );
        }
    }

    fn actuator(ops: Arc<MockOps>, minter: Arc<MockMinter>) -> KubernetesActuator {
        KubernetesActuator::new(ops, minter, config())
    }

    #[tokio::test]
    async fn reconcile_scales_from_zero_and_mints_one_key() {
        let ops = Arc::new(MockOps::with_ready(0));
        let minter = Arc::new(MockMinter::default());
        let act = actuator(ops.clone(), minter.clone());

        let out = act.reconcile("acme", 3).await.unwrap();

        assert_eq!(out.spawned, 3);
        assert_eq!(out.stopped, 0);
        assert_eq!(out.running, 3);
        // Namespace ensured (REQ-007), secret minted+upserted once, deployment
        // ensured, scaled to the desired replica count.
        assert_eq!(
            ops.namespaces.lock().unwrap().as_slice(),
            &["cloacina-tenant-acme".to_string()]
        );
        assert_eq!(minter.minted.load(Ordering::SeqCst), 1);
        assert_eq!(ops.secrets.load(Ordering::SeqCst), 1);
        assert_eq!(ops.deployments.load(Ordering::SeqCst), 1);
        assert_eq!(
            ops.scales.lock().unwrap().as_slice(),
            &[("cloacina-tenant-acme".to_string(), 3u32)]
        );
        // REQ-007 defense-in-depth (CLOACINA-T-0819): a per-tenant NetworkPolicy is ensured
        // for the tenant namespace, carrying the plumbed server endpoint.
        let nps = ops.network_policies.lock().unwrap();
        assert_eq!(nps.len(), 1);
        assert_eq!(nps[0].namespace, "cloacina-tenant-acme");
        assert_eq!(nps[0].server.namespace, "cloacina-system");
        assert_eq!(nps[0].dns_namespace, "kube-system");
    }

    /// CLOACINA-T-1398: when the server has extra CA certificates, the tenant
    /// namespace gets the Secret with the PEM, and the agent Deployment mounts it.
    /// When the server has none, neither occurs.
    #[tokio::test]
    async fn the_extra_ca_bundle_goes_to_the_tenant_namespace_and_the_agents() {
        let pem = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
        let ops = Arc::new(MockOps::with_ready(0));
        let mut cfg = config();
        cfg.extra_ca_bundle = Some(pem.to_string());
        KubernetesActuator::new(ops.clone(), Arc::new(MockMinter::default()), cfg)
            .reconcile("acme", 1)
            .await
            .unwrap();
        assert_eq!(
            ops.secret_values
                .lock()
                .unwrap()
                .get("cloacina-tenant-acme/cloacina-extra-ca-bundle/ca-bundle.pem")
                .map(String::as_str),
            Some(pem)
        );
        assert!(
            ops.deployment_specs
                .lock()
                .unwrap()
                .iter()
                .all(|s| s.extra_ca_bundle)
        );

        let ops = Arc::new(MockOps::with_ready(0));
        actuator(ops.clone(), Arc::new(MockMinter::default()))
            .reconcile("acme", 1)
            .await
            .unwrap();
        assert!(
            !ops.secret_values
                .lock()
                .unwrap()
                .keys()
                .any(|k| k.contains(EXTRA_CA_SECRET_NAME))
        );
        assert!(
            ops.deployment_specs
                .lock()
                .unwrap()
                .iter()
                .all(|s| !s.extra_ca_bundle)
        );
    }

    /// CLOACINA-T-1398: the agent pod mounts the Secret read-only, and the
    /// variable names the file in it. Without the certificates, the pod has only
    /// its two emptyDirs and no such variable.
    #[test]
    fn the_agent_pod_mounts_the_extra_ca_bundle_only_when_set() {
        let plain = agent_deployment_manifest(&default_spec());
        let pod = &plain["spec"]["template"]["spec"];
        assert_eq!(pod["volumes"].as_array().unwrap().len(), 2);
        assert!(
            !pod["containers"][0]["env"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["name"] == "CLOACINA_EXTRA_CA_BUNDLE")
        );

        let spec = AgentDeployment {
            extra_ca_bundle: true,
            tenant_env: true,
            secret_env: Vec::new(),
            secret_files: Vec::new(),
            ..default_spec()
        };
        let m = agent_deployment_manifest(&spec);
        let pod = &m["spec"]["template"]["spec"];
        let volume = pod["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == "extra-ca")
            .expect("the volume");
        assert_eq!(volume["secret"]["secretName"], "cloacina-extra-ca-bundle");
        assert_eq!(volume["secret"]["items"][0]["key"], "ca-bundle.pem");
        let mount = pod["containers"][0]["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == "extra-ca")
            .expect("the mount");
        assert_eq!(mount["mountPath"], "/etc/cloacina/extra-ca");
        assert_eq!(mount["readOnly"], true);
        let env = pod["containers"][0]["env"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == "CLOACINA_EXTRA_CA_BUNDLE")
            .expect("the variable");
        assert_eq!(env["value"], "/etc/cloacina/extra-ca/ca-bundle.pem");
    }

    /// CLOACINA-T-1069: with the agent policy on, the start check passes when the
    /// server can write NetworkPolicies. It refuses when the server cannot: no
    /// server endpoint, or a verb that the RBAC does not grant. The message names
    /// what is missing. With the policy off, the check does nothing.
    #[tokio::test]
    async fn preflight_refuses_the_start_when_the_agent_policy_cannot_be_written() {
        let minter = Arc::new(MockMinter::default());

        let ops = Arc::new(MockOps::with_ready(0));
        KubernetesActuator::new(ops, minter.clone(), config())
            .preflight()
            .await
            .expect("the server may write NetworkPolicies");

        let mut cfg = config();
        cfg.server_endpoint = None;
        let ops = Arc::new(MockOps::with_ready(0));
        let err = KubernetesActuator::new(ops, minter.clone(), cfg)
            .preflight()
            .await
            .expect_err("no server endpoint stops the start")
            .to_string();
        assert!(err.contains("CLOACINA_SERVER_NAMESPACE"), "{err}");
        assert!(err.contains("CLOACINA_SERVER_POD_SELECTOR"), "{err}");
        assert!(err.contains("CLOACINA_FLEET_NETWORK_POLICY=false"), "{err}");

        let ops = Arc::new(MockOps::with_ready(0));
        *ops.denied_network_policy_verbs.lock().unwrap() =
            vec!["create".to_string(), "delete".to_string()];
        let err = KubernetesActuator::new(ops, minter.clone(), config())
            .preflight()
            .await
            .expect_err("a verb the RBAC does not grant stops the start")
            .to_string();
        assert!(
            err.contains("may not create, delete networkpolicies"),
            "{err}"
        );
        assert!(err.contains("networking.k8s.io"), "{err}");
        assert!(err.contains("ClusterRole"), "{err}");

        let mut cfg = config();
        cfg.network_policy_enabled = false;
        cfg.server_endpoint = None;
        let ops = Arc::new(MockOps::with_ready(0));
        *ops.denied_network_policy_verbs.lock().unwrap() = vec!["create".to_string()];
        KubernetesActuator::new(ops, minter, cfg)
            .preflight()
            .await
            .expect("with the policy off nothing is checked");
    }

    #[tokio::test]
    async fn reconcile_skips_network_policy_when_disabled_or_unplumbed() {
        // Enabled but server endpoint not plumbed → policy skipped (fail-OPEN),
        // and reconcile still succeeds (fleet not stranded).
        let mut cfg = config();
        cfg.server_endpoint = None;
        let ops = Arc::new(MockOps::with_ready(0));
        let minter = Arc::new(MockMinter::default());
        let act = KubernetesActuator::new(ops.clone(), minter, cfg);
        act.reconcile("acme", 1).await.unwrap();
        assert!(ops.network_policies.lock().unwrap().is_empty());

        // Explicitly disabled → policy skipped even when plumbed.
        let mut cfg = config();
        cfg.network_policy_enabled = false;
        let ops = Arc::new(MockOps::with_ready(0));
        let minter = Arc::new(MockMinter::default());
        let act = KubernetesActuator::new(ops.clone(), minter, cfg);
        act.reconcile("acme", 1).await.unwrap();
        assert!(ops.network_policies.lock().unwrap().is_empty());
    }

    /// CLOACINA-T-1290: each agent of a tenant gets the keys of the
    /// `cloacina-tenant-env` Secret of the tenant as environment variables. The
    /// reference is optional: with no Secret, the agent starts as before. It
    /// names a Secret of the own namespace of the pod, which is the namespace of
    /// the tenant.
    #[test]
    fn agent_deployment_takes_the_tenant_env_secret_as_optional_env() {
        for pool in [DEFAULT_AGENT_POOL, "gpu"] {
            let spec = AgentDeployment {
                namespace: tenant_namespace("acme"),
                name: pool_deployment_name(pool),
                tenant_id: "acme".to_string(),
                pool: pool.to_string(),
                max_concurrency: None,
                warm_worker_idle_seconds: None,
                cpu_total: None,
                memory_total: None,
                service_account_name: None,
                pod_labels: BTreeMap::new(),
                pod_annotations: BTreeMap::new(),
                automount_service_account_token: None,
                image: "cloacina-agent:latest".to_string(),
                server_url: "http://server:8080".to_string(),
                secret_name: AGENT_SECRET_NAME.to_string(),
                secret_key: AGENT_SECRET_KEY.to_string(),
                key_id: None,
                resources: AgentResources::default(),
                log_format: Default::default(),
                drain_seconds: None,
                extra_ca_bundle: false,
                tenant_env: true,
                secret_env: Vec::new(),
                secret_files: Vec::new(),
                workflow_secrets: Vec::new(),
            };
            let m = agent_deployment_manifest(&spec);
            assert_eq!(
                m["metadata"]["namespace"],
                serde_json::json!("cloacina-tenant-acme")
            );
            let container = &m["spec"]["template"]["spec"]["containers"][0];
            assert_eq!(
                container["envFrom"],
                serde_json::json!([{
                    "secretRef": { "name": "cloacina-tenant-env", "optional": true }
                }]),
                "pool {pool}"
            );
            // The agent's own variables stay in `env`, which wins over
            // `envFrom` for the same name.
            let names: Vec<&str> = container["env"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|e| e["name"].as_str())
                .collect();
            assert!(names.contains(&"CLOACINA_SERVER"), "{names:?}");
            assert!(names.contains(&"CLOACINA_API_KEY"), "{names:?}");
        }
    }

    #[test]
    // Cognitive complexity 26 (limit 25): CLOACINA-T-1565 splits this function.
    #[allow(clippy::cognitive_complexity)]
    fn agent_deployment_manifest_is_pod_security_restricted() {
        let spec = AgentDeployment {
            namespace: "cloacina-tenant-acme".to_string(),
            name: "cloacina-agent".to_string(),
            tenant_id: "acme".to_string(),
            pool: DEFAULT_AGENT_POOL.to_string(),
            max_concurrency: None,
            warm_worker_idle_seconds: None,
            cpu_total: None,
            memory_total: None,
            service_account_name: None,
            pod_labels: BTreeMap::new(),
            pod_annotations: BTreeMap::new(),
            automount_service_account_token: None,
            image: "cloacina-agent:latest".to_string(),
            server_url: "http://server:8080".to_string(),
            secret_name: AGENT_SECRET_NAME.to_string(),
            secret_key: AGENT_SECRET_KEY.to_string(),
            key_id: None,
            resources: AgentResources::default(),
            log_format: Default::default(),
            drain_seconds: None,
            extra_ca_bundle: false,
            tenant_env: true,
            secret_env: Vec::new(),
            secret_files: Vec::new(),
            workflow_secrets: Vec::new(),
        };
        let m = agent_deployment_manifest(&spec);
        let pod = &m["spec"]["template"]["spec"];

        // No service account token is mounted (CLOACINA-T-1033).
        assert_eq!(
            pod["automountServiceAccountToken"],
            serde_json::json!(false)
        );

        // The key reaches the agent as an environment variable from the
        // Secret, and no volume holds it: the agent takes the variable out of
        // its environment at start, and a mounted file would stay readable.
        let key_env = pod["containers"][0]["env"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == "CLOACINA_API_KEY")
            .expect("CLOACINA_API_KEY is set");
        assert_eq!(
            key_env["valueFrom"]["secretKeyRef"]["name"],
            serde_json::json!(AGENT_SECRET_NAME)
        );
        assert!(
            pod["volumes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v.get("secret").is_none())
        );
        // CLOACINA-T-1256: nothing on the agent's command line, which a task
        // can read in `/proc/<pid>/cmdline`. The key is only in the env.
        let container = &pod["containers"][0];
        assert!(container.get("command").is_none(), "{container}");
        assert!(container.get("args").is_none(), "{container}");

        // Pod securityContext (restricted admission).
        let psc = &pod["securityContext"];
        assert_eq!(psc["runAsNonRoot"], serde_json::json!(true));
        assert_eq!(psc["runAsUser"], serde_json::json!(10001));
        assert_eq!(psc["runAsGroup"], serde_json::json!(10001));
        assert_eq!(psc["fsGroup"], serde_json::json!(10001));
        assert_eq!(
            psc["seccompProfile"]["type"],
            serde_json::json!("RuntimeDefault")
        );

        // Container securityContext.
        let c = &pod["containers"][0];
        let csc = &c["securityContext"];
        assert_eq!(csc["allowPrivilegeEscalation"], serde_json::json!(false));
        assert_eq!(csc["readOnlyRootFilesystem"], serde_json::json!(true));
        assert_eq!(csc["capabilities"]["drop"], serde_json::json!(["ALL"]));

        // Resources from AgentResources defaults.
        assert_eq!(c["resources"]["requests"]["cpu"], serde_json::json!("250m"));
        assert_eq!(
            c["resources"]["requests"]["memory"],
            serde_json::json!("256Mi")
        );
        assert_eq!(c["resources"]["limits"]["cpu"], serde_json::json!("1"));
        assert_eq!(c["resources"]["limits"]["memory"], serde_json::json!("1Gi"));

        // emptyDir volumes + mounts for the writable paths under RO rootfs.
        let mounts = c["volumeMounts"].as_array().unwrap();
        let mount_paths: Vec<&str> = mounts
            .iter()
            .map(|mnt| mnt["mountPath"].as_str().unwrap())
            .collect();
        assert!(mount_paths.contains(&"/home/cloacina"));
        assert!(mount_paths.contains(&"/tmp"));
        let vols = pod["volumes"].as_array().unwrap();
        assert_eq!(vols.len(), 2);
        assert!(vols.iter().all(|v| v.get("emptyDir").is_some()));

        // NO probes (agent is a WS client; liveness via server heartbeat).
        assert!(c.get("livenessProbe").is_none());
        assert!(c.get("readinessProbe").is_none());
        assert!(c.get("startupProbe").is_none());
        // NO replicas (scaling is owned by scale_deployment).
        assert!(m["spec"].get("replicas").is_none());
    }

    #[test]
    fn network_policy_manifest_denies_ingress_and_allows_only_dns_and_server() {
        let np = network_policy_manifest(&NetworkPolicySpec {
            namespace: "cloacina-tenant-acme".to_string(),
            server: server_endpoint(),
            dns_namespace: "kube-system".to_string(),
        });
        let spec = &np["spec"];

        // Governs all pods; both policy types.
        assert_eq!(spec["podSelector"], serde_json::json!({}));
        assert_eq!(
            spec["policyTypes"],
            serde_json::json!(["Ingress", "Egress"])
        );
        // Ingress deny-all (empty list).
        assert_eq!(spec["ingress"], serde_json::json!([]));

        let egress = spec["egress"].as_array().unwrap();
        assert_eq!(egress.len(), 2, "exactly DNS + server egress allows");

        // (a) DNS rule: UDP+TCP 53 into the DNS namespace.
        let dns = &egress[0];
        assert_eq!(
            dns["to"][0]["namespaceSelector"]["matchLabels"]["kubernetes.io/metadata.name"],
            serde_json::json!("kube-system")
        );
        assert_eq!(
            dns["ports"],
            serde_json::json!([
                { "protocol": "UDP", "port": 53 },
                { "protocol": "TCP", "port": 53 },
            ])
        );

        // (b) server rule: server ns + server pod labels on the server port.
        let srv = &egress[1];
        assert_eq!(
            srv["to"][0]["namespaceSelector"]["matchLabels"]["kubernetes.io/metadata.name"],
            serde_json::json!("cloacina-system")
        );
        assert_eq!(
            srv["to"][0]["podSelector"]["matchLabels"]["app.kubernetes.io/name"],
            serde_json::json!("cloacina-server")
        );
        assert_eq!(
            srv["to"][0]["podSelector"]["matchLabels"]["app.kubernetes.io/instance"],
            serde_json::json!("rel")
        );
        assert_eq!(
            srv["ports"],
            serde_json::json!([{ "protocol": "TCP", "port": 8080 }])
        );
    }

    // ── pools and their settings (CLOACINA-T-1021) ──────────────────────────

    use super::super::settings::test_support::{BrokenPools, FixedPools};
    use cloacina_api_types::AgentEgressPort;

    fn minter() -> Arc<MockMinter> {
        Arc::new(MockMinter::default())
    }

    fn default_spec() -> AgentDeployment {
        AgentDeployment {
            namespace: "cloacina-tenant-acme".to_string(),
            name: pool_deployment_name(DEFAULT_AGENT_POOL),
            tenant_id: "acme".to_string(),
            pool: DEFAULT_AGENT_POOL.to_string(),
            max_concurrency: None,
            warm_worker_idle_seconds: None,
            cpu_total: None,
            memory_total: None,
            service_account_name: None,
            pod_labels: BTreeMap::new(),
            pod_annotations: BTreeMap::new(),
            automount_service_account_token: None,
            image: "cloacina-agent:latest".to_string(),
            server_url: "http://server:8080".to_string(),
            secret_name: AGENT_SECRET_NAME.to_string(),
            secret_key: AGENT_SECRET_KEY.to_string(),
            key_id: None,
            resources: AgentResources::default(),
            log_format: Default::default(),
            drain_seconds: None,
            extra_ca_bundle: false,
            tenant_env: true,
            secret_env: Vec::new(),
            secret_files: Vec::new(),
            workflow_secrets: Vec::new(),
        }
    }

    fn big_pool() -> AgentPoolSettings {
        AgentPoolSettings {
            cpu_request: Some("2".into()),
            memory_request: Some("16Gi".into()),
            cpu_limit: Some("8".into()),
            memory_limit: Some("32Gi".into()),
            max_concurrency: Some(1),
            max_agents: Some(2),
            ..Default::default()
        }
    }

    /// The full manifest of the pool `default` with no settings. It is what the
    /// actuator applied before pools. If this test fails, an upgrade rolls the
    /// Deployment of each tenant.
    #[test]
    fn default_pool_manifest_is_unchanged_from_before_pools() {
        let m = agent_deployment_manifest(&default_spec());
        let mut expected = serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {
                "name": "cloacina-agent",
                "namespace": "cloacina-tenant-acme",
                "labels": {
                    "app.kubernetes.io/name": "cloacina-agent",
                    "cloacina.managed": "true",
                    "cloacina.tenant": "acme",
                },
            },
            "spec": {
                "selector": {
                    "matchLabels": { "app.kubernetes.io/name": "cloacina-agent" }
                },
                "template": {
                    "metadata": {
                        "labels": {
                            "app.kubernetes.io/name": "cloacina-agent",
                            "cloacina.managed": "true",
                            "cloacina.tenant": "acme",
                        }
                    },
                    "spec": {
                        "securityContext": {
                            "runAsNonRoot": true,
                            "runAsUser": 10001,
                            "runAsGroup": 10001,
                            "fsGroup": 10001,
                            "seccompProfile": { "type": "RuntimeDefault" },
                        },
                        "containers": [{
                            "name": "cloacina-agent",
                            "image": "cloacina-agent:latest",
                            "securityContext": {
                                "allowPrivilegeEscalation": false,
                                "readOnlyRootFilesystem": true,
                                "capabilities": { "drop": ["ALL"] },
                            },
                            "env": [
                                { "name": "CLOACINA_SERVER", "value": "http://server:8080" },
                                {
                                    "name": "CLOACINA_API_KEY",
                                    "valueFrom": {
                                        "secretKeyRef": {
                                            "name": "cloacina-agent-key",
                                            "key": "api-key",
                                        }
                                    }
                                }
                            ],
                            "resources": {
                                "requests": { "cpu": "250m", "memory": "256Mi" },
                                "limits": { "cpu": "1", "memory": "1Gi" },
                            },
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
        // CLOACINA-T-1033: since pools were added, the pod mounts no service
        // account token by default.
        expected["spec"]["template"]["spec"]["automountServiceAccountToken"] = false.into();
        // CLOACINA-T-1145: the agent's id is its pod's name. Decided as one
        // roll of every agent pod on the upgrade (CHANGELOG upgrade note).
        expected["spec"]["template"]["spec"]["containers"][0]["env"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "name": "CLOACINA_AGENT_ID",
                "valueFrom": { "fieldRef": { "fieldPath": "metadata.name" } }
            }));
        // CLOACINA-T-1290: the tenant's optional `cloacina-tenant-env`
        // Secret. One roll of every agent pod on the upgrade, together with
        // the new agent image (CHANGELOG upgrade note).
        expected["spec"]["template"]["spec"]["containers"][0]["envFrom"] = serde_json::json!([{
            "secretRef": { "name": "cloacina-tenant-env", "optional": true }
        }]);
        assert_eq!(m, expected);
    }

    #[test]
    fn manifest_carries_resources_and_image() {
        let mut spec = default_spec();
        spec.image = "registry.example/cloacina-agent:1.2.3".to_string();
        spec.resources = AgentResources::default().with_pool(&big_pool());
        let m = agent_deployment_manifest(&spec);
        let c = &m["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(c["image"], "registry.example/cloacina-agent:1.2.3");
        assert_eq!(
            c["resources"],
            serde_json::json!({
                "requests": { "cpu": "2", "memory": "16Gi" },
                "limits": { "cpu": "8", "memory": "32Gi" },
            })
        );
    }

    #[test]
    fn resources_keep_the_default_for_each_value_a_pool_does_not_set() {
        let r = AgentResources::default().with_pool(&AgentPoolSettings {
            memory_limit: Some("32Gi".into()),
            ..Default::default()
        });
        assert_eq!(r.memory_limit, "32Gi");
        assert_eq!(r.memory_request, "256Mi");
        assert_eq!(r.cpu_request, "250m");
        assert_eq!(r.cpu_limit, "1");
    }

    fn env_value<'a>(m: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
        m["spec"]["template"]["spec"]["containers"][0]["env"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .map(|e| &e["value"])
    }

    #[test]
    fn manifest_sets_no_unpack_limit_env_for_the_default_limit() {
        let m = agent_deployment_manifest(&default_spec());
        assert!(env_value(&m, "CLOACINA_MAX_UNPACKED_BYTES").is_none());
    }

    // CLOACINA-T-1101: the agent's log format.
    #[test]
    fn manifest_sets_the_log_format_env_only_for_json() {
        // The default: no variable, so the manifest is as before the setting.
        let m = agent_deployment_manifest(&default_spec());
        assert!(env_value(&m, "CLOACINA_AGENT_LOG_FORMAT").is_none());

        let mut spec = default_spec();
        spec.log_format = cloacina::task_logs::LogFormat::Json;
        let json = agent_deployment_manifest(&spec);
        assert_eq!(
            env_value(&json, "CLOACINA_AGENT_LOG_FORMAT"),
            Some(&serde_json::json!("json"))
        );

        // The variable is all that the setting adds.
        let mut without = json.clone();
        without["spec"]["template"]["spec"]["containers"][0]["env"]
            .as_array_mut()
            .unwrap()
            .retain(|e| e["name"] != "CLOACINA_AGENT_LOG_FORMAT");
        assert_eq!(without, m);
    }

    /// The reconcile gives the server setting to the Deployment of each pool.
    #[tokio::test]
    async fn reconcile_gives_the_agents_the_log_format_of_the_config() {
        for (format, expected) in [
            (cloacina::task_logs::LogFormat::Text, None),
            (
                cloacina::task_logs::LogFormat::Json,
                Some(serde_json::json!("json")),
            ),
        ] {
            let mut cfg = config();
            cfg.agent_log_format = format;
            let ops = Arc::new(MockOps::with_ready(0));
            let act = KubernetesActuator::new(ops.clone(), Arc::new(MockMinter::default()), cfg);

            act.reconcile("acme", 1).await.unwrap();

            let specs = ops.deployment_specs.lock().unwrap();
            assert_eq!(specs.len(), 1);
            let m = agent_deployment_manifest(&specs[0]);
            assert_eq!(
                env_value(&m, "CLOACINA_AGENT_LOG_FORMAT"),
                expected.as_ref(),
                "{format}"
            );
        }
    }

    #[test]
    fn manifest_sets_max_concurrency_env_only_when_set() {
        let m = agent_deployment_manifest(&default_spec());
        assert!(env_value(&m, "CLOACINA_AGENT_MAX_CONCURRENCY").is_none());

        let mut spec = default_spec();
        spec.max_concurrency = Some(1);
        let m = agent_deployment_manifest(&spec);
        assert_eq!(
            env_value(&m, "CLOACINA_AGENT_MAX_CONCURRENCY"),
            Some(&serde_json::json!("1"))
        );
    }

    // CLOACINA-T-1291: the pool's warm worker idle time reaches its agents;
    // with none set the agent keeps its own default and the manifest is as
    // before.
    #[test]
    fn manifest_sets_the_warm_worker_idle_env_only_when_the_pool_sets_it() {
        let m = agent_deployment_manifest(&default_spec());
        assert!(env_value(&m, "CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS").is_none());

        let mut spec = default_spec();
        spec.warm_worker_idle_seconds = Some(600);
        let m = agent_deployment_manifest(&spec);
        assert_eq!(
            env_value(&m, "CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS"),
            Some(&serde_json::json!("600"))
        );
    }

    // CLOACINA-T-1027: a managed agent reports its pod's size as its totals.
    #[test]
    fn manifest_sets_the_agent_totals_env_only_when_the_pool_sets_a_size() {
        let m = agent_deployment_manifest(&default_spec());
        assert!(env_value(&m, "CLOACINA_AGENT_CPU").is_none());
        assert!(env_value(&m, "CLOACINA_AGENT_MEMORY").is_none());

        let mut spec = default_spec();
        spec.cpu_total = Some("4".to_string());
        spec.memory_total = Some("32Gi".to_string());
        let m = agent_deployment_manifest(&spec);
        assert_eq!(
            env_value(&m, "CLOACINA_AGENT_CPU"),
            Some(&serde_json::json!("4"))
        );
        assert_eq!(
            env_value(&m, "CLOACINA_AGENT_MEMORY"),
            Some(&serde_json::json!("32Gi"))
        );
    }

    #[test]
    fn manifest_sets_service_account_name_only_when_set() {
        let m = agent_deployment_manifest(&default_spec());
        let pod = &m["spec"]["template"]["spec"];
        assert!(pod.get("serviceAccountName").is_none());
        // No token is mounted unless the pool asks (CLOACINA-T-1033).
        assert_eq!(pod["automountServiceAccountToken"], false);

        let mut spec = default_spec();
        spec.service_account_name = Some("team-data".to_string());
        let m = agent_deployment_manifest(&spec);
        let pod = &m["spec"]["template"]["spec"];
        assert_eq!(pod["serviceAccountName"], "team-data");
        assert_eq!(pod["automountServiceAccountToken"], false);
    }

    fn string_map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn manifest_adds_pod_labels_to_the_template_and_not_to_the_selector() {
        let mut spec = default_spec();
        spec.pod_labels = string_map(&[("azure.workload.identity/use", "true"), ("team", "data")]);
        let m = agent_deployment_manifest(&spec);
        let labels = &m["spec"]["template"]["metadata"]["labels"];
        assert_eq!(labels["azure.workload.identity/use"], "true");
        assert_eq!(labels["team"], "data");
        // The actuator's own labels are still there.
        assert_eq!(labels["app.kubernetes.io/name"], "cloacina-agent");
        assert_eq!(labels["cloacina.managed"], "true");
        assert_eq!(labels["cloacina.tenant"], "acme");

        // A selector cannot change after the Deployment is created: it is the
        // same with and without the labels, and with other labels.
        let plain = agent_deployment_manifest(&default_spec());
        assert_eq!(m["spec"]["selector"], plain["spec"]["selector"]);
        assert_eq!(
            m["spec"]["selector"],
            serde_json::json!({ "matchLabels": { "app.kubernetes.io/name": "cloacina-agent" } })
        );
        spec.pod_labels = string_map(&[("team", "other")]);
        let changed = agent_deployment_manifest(&spec);
        assert_eq!(changed["spec"]["selector"], plain["spec"]["selector"]);
        // The Deployment's own labels do not take the pod labels.
        assert!(m["metadata"]["labels"].get("team").is_none());
    }

    /// A changed label or annotation changes the pod template. That change makes
    /// Kubernetes roll the Deployment.
    #[test]
    fn a_changed_pod_label_or_annotation_changes_the_pod_template() {
        let template =
            |spec: &AgentDeployment| agent_deployment_manifest(spec)["spec"]["template"].clone();
        let base = template(&default_spec());

        let mut labelled = default_spec();
        labelled.pod_labels = string_map(&[("team", "data")]);
        assert_ne!(template(&labelled), base);
        let mut relabelled = default_spec();
        relabelled.pod_labels = string_map(&[("team", "other")]);
        assert_ne!(template(&relabelled), template(&labelled));

        let mut annotated = default_spec();
        annotated.pod_annotations = string_map(&[("example.com/note", "a")]);
        assert_ne!(template(&annotated), base);

        let mut automount = default_spec();
        automount.automount_service_account_token = Some(true);
        assert_ne!(template(&automount), base);
    }

    /// The API refuses a label key that the actuator owns. If the database still
    /// holds one, the manifest keeps the value of the actuator.
    #[test]
    fn manifest_never_lets_a_pod_label_replace_one_the_actuator_owns() {
        let mut spec = default_spec();
        spec.pod_labels = string_map(&[
            ("app.kubernetes.io/name", "something-else"),
            ("cloacina.tenant", "globex"),
            ("cloacina.managed", "false"),
            ("cloacina.pool", "big"),
        ]);
        let m = agent_deployment_manifest(&spec);
        assert_eq!(m, agent_deployment_manifest(&default_spec()));
    }

    #[test]
    fn manifest_adds_pod_annotations_only_when_set() {
        let m = agent_deployment_manifest(&default_spec());
        assert!(
            m["spec"]["template"]["metadata"]
                .get("annotations")
                .is_none()
        );

        let mut spec = default_spec();
        spec.pod_annotations = string_map(&[("example.com/note", "free text")]);
        let m = agent_deployment_manifest(&spec);
        assert_eq!(
            m["spec"]["template"]["metadata"]["annotations"],
            serde_json::json!({ "example.com/note": "free text" })
        );
        // On the pod template, not on the Deployment itself.
        assert!(m["metadata"].get("annotations").is_none());
    }

    #[test]
    fn manifest_mounts_no_service_account_token_unless_the_pool_asks() {
        let pod = |v: Option<bool>| {
            let mut spec = default_spec();
            spec.automount_service_account_token = v;
            agent_deployment_manifest(&spec)["spec"]["template"]["spec"].clone()
        };
        assert_eq!(pod(None)["automountServiceAccountToken"], false);
        assert_eq!(pod(Some(false))["automountServiceAccountToken"], false);
        assert_eq!(pod(Some(true))["automountServiceAccountToken"], true);
    }

    /// What an injected identity token needs from the pod. The token is in a
    /// mounted volume, so the read-only root file system and the dropped
    /// capabilities have no effect. The user that is not root reads it through
    /// `fsGroup`. The pool settings do not change these values.
    #[test]
    fn identity_settings_keep_the_pod_hardening_and_fs_group() {
        let mut spec = default_spec();
        spec.service_account_name = Some("team-data".to_string());
        spec.pod_labels = string_map(&[("azure.workload.identity/use", "true")]);
        spec.automount_service_account_token = Some(false);
        let m = agent_deployment_manifest(&spec);
        let pod = &m["spec"]["template"]["spec"];
        assert_eq!(pod["securityContext"]["runAsUser"], 10001);
        assert_eq!(pod["securityContext"]["fsGroup"], 10001);
        assert_eq!(pod["securityContext"]["runAsNonRoot"], true);
        let c = &pod["containers"][0];
        assert_eq!(c["securityContext"]["readOnlyRootFilesystem"], true);
        assert_eq!(
            c["securityContext"]["capabilities"]["drop"],
            serde_json::json!(["ALL"])
        );
    }

    #[tokio::test]
    async fn reconcile_passes_pod_metadata_and_automount_to_the_deployment() {
        let settings = AgentPoolSettings {
            service_account_name: Some("team-data".into()),
            pod_labels: string_map(&[("azure.workload.identity/use", "true")]),
            pod_annotations: string_map(&[("example.com/note", "a")]),
            automount_service_account_token: Some(false),
            ..Default::default()
        };
        let ops = Arc::new(MockOps::with_ready(0));
        let act = actuator(ops.clone(), minter())
            .with_pools(Arc::new(FixedPools::default_pool(settings.clone())));
        act.reconcile("acme", 1).await.unwrap();
        {
            let specs = ops.deployment_specs.lock().unwrap();
            assert_eq!(specs[0].pod_labels, settings.pod_labels);
            assert_eq!(specs[0].pod_annotations, settings.pod_annotations);
            assert_eq!(specs[0].automount_service_account_token, Some(false));
        }

        // With no settings none of them is set.
        let ops = Arc::new(MockOps::with_ready(0));
        let act = actuator(ops.clone(), minter());
        act.reconcile("acme", 1).await.unwrap();
        let specs = ops.deployment_specs.lock().unwrap();
        assert!(specs[0].pod_labels.is_empty());
        assert!(specs[0].pod_annotations.is_empty());
        assert_eq!(specs[0].automount_service_account_token, None);
    }

    #[test]
    fn manifest_of_another_pool_has_its_own_name_selector_and_pool_env() {
        let mut spec = default_spec();
        spec.pool = "big".to_string();
        spec.name = pool_deployment_name("big");
        let m = agent_deployment_manifest(&spec);
        assert_eq!(m["metadata"]["name"], "cloacina-agent-big");
        // Its selector matches its own pods only, not the default pool's.
        assert_eq!(
            m["spec"]["selector"]["matchLabels"],
            serde_json::json!({ "app.kubernetes.io/name": "cloacina-agent-big" })
        );
        let labels = &m["spec"]["template"]["metadata"]["labels"];
        assert_eq!(labels["app.kubernetes.io/name"], "cloacina-agent-big");
        assert_eq!(labels["cloacina.pool"], "big");
        assert_eq!(labels["cloacina.tenant"], "acme");
        assert_eq!(m["metadata"]["labels"]["cloacina.pool"], "big");
        // The agent learns its pool from the env and registers `pool:big`.
        assert_eq!(
            env_value(&m, "CLOACINA_AGENT_POOL"),
            Some(&serde_json::json!("big"))
        );
        // The default pool sets neither.
        let d = agent_deployment_manifest(&default_spec());
        assert!(env_value(&d, "CLOACINA_AGENT_POOL").is_none());
        assert!(
            d["spec"]["template"]["metadata"]["labels"]
                .get("cloacina.pool")
                .is_none()
        );
    }

    #[test]
    fn pool_object_names() {
        assert_eq!(pool_deployment_name("default"), "cloacina-agent");
        assert_eq!(pool_deployment_name("big"), "cloacina-agent-big");
        assert_eq!(
            pool_network_policy_name("default"),
            "cloacina-agent-pool-default"
        );
        // The longest pool name still gives valid object names.
        let longest = "x".repeat(super::super::settings::MAX_POOL_NAME_LEN);
        assert!(pool_deployment_name(&longest).len() <= DNS_LABEL_MAX);
        assert!(pool_network_policy_name(&longest).len() <= DNS_LABEL_MAX);
    }

    #[test]
    fn service_account_manifest_carries_annotations() {
        let mut annotations = BTreeMap::new();
        annotations.insert(
            "eks.amazonaws.com/role-arn".to_string(),
            "arn:aws:iam::000000000000:role/example-team".to_string(),
        );
        let m = service_account_manifest("cloacina-tenant-acme", "team-data", &annotations);
        assert_eq!(m["kind"], "ServiceAccount");
        assert_eq!(m["metadata"]["name"], "team-data");
        assert_eq!(m["metadata"]["namespace"], "cloacina-tenant-acme");
        assert_eq!(m["metadata"]["labels"]["cloacina.managed"], "true");
        assert_eq!(
            m["metadata"]["annotations"],
            serde_json::json!({
                "eks.amazonaws.com/role-arn": "arn:aws:iam::000000000000:role/example-team"
            })
        );
        assert!(m.get("automountServiceAccountToken").is_none());
        // No annotations: the key is left out.
        let m = service_account_manifest("cloacina-tenant-acme", "team-data", &BTreeMap::new());
        assert!(m["metadata"].get("annotations").is_none());
    }

    #[test]
    fn pool_network_policy_adds_only_the_extra_egress_for_the_pool_pods() {
        let np = pool_network_policy_manifest(&PoolNetworkPolicySpec {
            namespace: "cloacina-tenant-acme".to_string(),
            name: pool_network_policy_name("big"),
            pod_app_label: pool_deployment_name("big"),
            extra_egress: vec![
                AgentEgressRule {
                    cidr: "198.51.100.0/24".to_string(),
                    ports: vec![
                        AgentEgressPort {
                            port: 443,
                            protocol: None,
                        },
                        AgentEgressPort {
                            port: 4317,
                            protocol: Some("UDP".to_string()),
                        },
                    ],
                },
                AgentEgressRule {
                    cidr: "192.0.2.7/32".to_string(),
                    ports: vec![],
                },
            ],
        });
        assert_eq!(np["metadata"]["name"], "cloacina-agent-pool-big");
        assert_eq!(np["metadata"]["namespace"], "cloacina-tenant-acme");
        let spec = &np["spec"];
        // Only the pool's pods; egress only (ingress stays denied by the
        // tenant policy).
        assert_eq!(
            spec["podSelector"],
            serde_json::json!({ "matchLabels": { "app.kubernetes.io/name": "cloacina-agent-big" } })
        );
        assert_eq!(spec["policyTypes"], serde_json::json!(["Egress"]));
        assert!(spec.get("ingress").is_none());
        assert_eq!(
            spec["egress"],
            serde_json::json!([
                {
                    "to": [{ "ipBlock": { "cidr": "198.51.100.0/24" } }],
                    "ports": [
                        { "protocol": "TCP", "port": 443 },
                        { "protocol": "UDP", "port": 4317 },
                    ],
                },
                // No ports: every port of the block.
                { "to": [{ "ipBlock": { "cidr": "192.0.2.7/32" } }] },
            ])
        );
    }

    #[test]
    fn pool_network_policy_with_no_rules_allows_nothing_more() {
        let np = pool_network_policy_manifest(&PoolNetworkPolicySpec {
            namespace: "cloacina-tenant-acme".to_string(),
            name: pool_network_policy_name(DEFAULT_AGENT_POOL),
            pod_app_label: pool_deployment_name(DEFAULT_AGENT_POOL),
            extra_egress: vec![],
        });
        assert_eq!(np["spec"]["egress"], serde_json::json!([]));
        assert_eq!(np["spec"]["policyTypes"], serde_json::json!(["Egress"]));
    }

    #[tokio::test]
    async fn reconcile_with_no_stored_pools_touches_only_the_default_pool() {
        let ops = Arc::new(MockOps::with_ready(0));
        let act = actuator(ops.clone(), minter());
        act.reconcile("acme", 2).await.unwrap();

        let specs = ops.deployment_specs.lock().unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "cloacina-agent");
        assert_eq!(specs[0].pool, "default");
        assert_eq!(specs[0].image, "cloacina-agent:latest");
        assert_eq!(specs[0].resources, AgentResources::default());
        assert_eq!(specs[0].max_concurrency, None);
        assert_eq!(specs[0].warm_worker_idle_seconds, None);
        assert_eq!(specs[0].service_account_name, None);
        assert!(ops.service_accounts.lock().unwrap().is_empty());
        // The tenant policy is unchanged; the default pool's own policy has no
        // rules.
        assert_eq!(ops.network_policies.lock().unwrap().len(), 1);
        let pool_policies = ops.pool_policies.lock().unwrap();
        assert_eq!(pool_policies.len(), 1);
        assert_eq!(pool_policies[0].name, "cloacina-agent-pool-default");
        assert_eq!(pool_policies[0].pod_app_label, "cloacina-agent");
        assert!(pool_policies[0].extra_egress.is_empty());
    }

    #[tokio::test]
    async fn reconcile_applies_default_pool_settings() {
        let mut annotations = BTreeMap::new();
        annotations.insert("example.com/role".to_string(), "team-data".to_string());
        let settings = AgentPoolSettings {
            memory_limit: Some("32Gi".into()),
            memory_request: Some("16Gi".into()),
            max_concurrency: Some(2),
            warm_worker_idle_seconds: Some(600),
            image: Some("registry.example/cloacina-agent:1.2.3".into()),
            service_account_name: Some("team-data".into()),
            service_account_annotations: annotations.clone(),
            extra_egress: vec![AgentEgressRule {
                cidr: "198.51.100.0/24".into(),
                ports: vec![AgentEgressPort {
                    port: 443,
                    protocol: None,
                }],
            }],
            ..Default::default()
        };
        let ops = Arc::new(MockOps::with_ready(0));
        let act = actuator(ops.clone(), minter())
            .with_pools(Arc::new(FixedPools::default_pool(settings.clone())));
        act.reconcile("acme", 1).await.unwrap();

        let specs = ops.deployment_specs.lock().unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "cloacina-agent");
        assert_eq!(specs[0].image, "registry.example/cloacina-agent:1.2.3");
        assert_eq!(specs[0].resources.memory_limit, "32Gi");
        assert_eq!(specs[0].resources.memory_request, "16Gi");
        // Not set by the pool: the server-wide default.
        assert_eq!(specs[0].resources.cpu_limit, "1");
        assert_eq!(specs[0].max_concurrency, Some(2));
        assert_eq!(specs[0].warm_worker_idle_seconds, Some(600));
        assert_eq!(specs[0].service_account_name.as_deref(), Some("team-data"));
        assert_eq!(
            ops.service_accounts.lock().unwrap().as_slice(),
            &[(
                "cloacina-tenant-acme".to_string(),
                "team-data".to_string(),
                annotations
            )]
        );
        let pool_policies = ops.pool_policies.lock().unwrap();
        assert_eq!(pool_policies[0].extra_egress, settings.extra_egress);
    }

    #[tokio::test]
    async fn reconcile_runs_one_deployment_per_pool_at_its_own_count() {
        let ops = Arc::new(MockOps::with_ready(0));
        let act = actuator(ops.clone(), minter())
            .with_pools(Arc::new(FixedPools(vec![("big".to_string(), big_pool())])));
        // 3 is the desired count of the pool `default`; `big` runs its own 2.
        let out = act.reconcile("acme", 3).await.unwrap();
        assert_eq!(out.spawned, 5);
        assert_eq!(out.running, 5);

        assert_eq!(
            ops.scaled.lock().unwrap().as_slice(),
            &[
                ("cloacina-agent".to_string(), 3u32),
                ("cloacina-agent-big".to_string(), 2u32),
            ]
        );
        let specs = ops.deployment_specs.lock().unwrap();
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].pool, "default");
        assert_eq!(specs[0].resources, AgentResources::default());
        assert_eq!(specs[1].pool, "big");
        assert_eq!(specs[1].name, "cloacina-agent-big");
        assert_eq!(specs[1].resources.memory_limit, "32Gi");
        assert_eq!(specs[1].max_concurrency, Some(1));
        // Every pool is in the tenant's one namespace.
        assert!(specs.iter().all(|s| s.namespace == "cloacina-tenant-acme"));
        assert_eq!(
            ops.namespaces.lock().unwrap().as_slice(),
            &["cloacina-tenant-acme".to_string()]
        );
        let names: Vec<String> = ops
            .pool_policies
            .lock()
            .unwrap()
            .iter()
            .map(|p| p.name.clone())
            .collect();
        assert_eq!(
            names,
            vec!["cloacina-agent-pool-default", "cloacina-agent-pool-big"]
        );
    }

    #[tokio::test]
    async fn reconcile_writes_no_pool_policy_when_the_tenant_policy_is_off() {
        let mut cfg = config();
        cfg.network_policy_enabled = false;
        let ops = Arc::new(MockOps::with_ready(0));
        let act = KubernetesActuator::new(ops.clone(), minter(), cfg);
        act.reconcile("acme", 1).await.unwrap();
        assert!(ops.pool_policies.lock().unwrap().is_empty());

        let mut cfg = config();
        cfg.server_endpoint = None;
        let ops = Arc::new(MockOps::with_ready(0));
        let act = KubernetesActuator::new(ops.clone(), minter(), cfg);
        act.reconcile("acme", 1).await.unwrap();
        assert!(ops.pool_policies.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn reconcile_changes_nothing_when_the_pools_cannot_be_read() {
        let ops = Arc::new(MockOps::with_ready(2));
        let act = actuator(ops.clone(), minter()).with_pools(Arc::new(BrokenPools));
        let err = act.reconcile("acme", 2).await.unwrap_err();
        assert!(matches!(err, ActuatorError::Settings(_)));
        // Not resized to the defaults: nothing was applied or scaled.
        assert!(ops.namespaces.lock().unwrap().is_empty());
        assert!(ops.deployment_specs.lock().unwrap().is_empty());
        assert!(ops.scaled.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failing_pool_does_not_stop_the_other_pools() {
        let mut ops = MockOps::with_ready(0);
        ops.fail_deployment = Some("cloacina-agent".to_string());
        let ops = Arc::new(ops);
        let act = actuator(ops.clone(), minter())
            .with_pools(Arc::new(FixedPools(vec![("big".to_string(), big_pool())])));
        let err = act.reconcile("acme", 3).await.unwrap_err();
        assert!(matches!(err, ActuatorError::Substrate(_)));
        // `big` was still applied and scaled.
        assert_eq!(
            ops.scaled.lock().unwrap().as_slice(),
            &[("cloacina-agent-big".to_string(), 2u32)]
        );
    }

    #[tokio::test]
    async fn remove_pool_deletes_the_pool_deployment_and_policy() {
        let ops = Arc::new(MockOps::with_ready(0));
        let act = actuator(ops.clone(), minter());
        act.remove_pool("acme", "big").await.unwrap();
        assert_eq!(
            ops.deleted.lock().unwrap().as_slice(),
            &[
                "deployment/cloacina-tenant-acme/cloacina-agent-big".to_string(),
                "networkpolicy/cloacina-tenant-acme/cloacina-agent-pool-big".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn remove_pool_refuses_the_default_pool() {
        let ops = Arc::new(MockOps::with_ready(0));
        let act = actuator(ops.clone(), minter());
        assert!(act.remove_pool("acme", "default").await.is_err());
        assert!(ops.deleted.lock().unwrap().is_empty());
    }

    /// CLOACINA-T-1095: tenant removal deletes the objects of each pool and the
    /// policy of the tenant, and empties the agent key in its Secret.
    #[tokio::test]
    async fn remove_agents_deletes_every_pool_and_empties_the_agent_key() {
        let ops = Arc::new(MockOps::with_ready(0));
        let act = actuator(ops.clone(), minter())
            .with_pools(Arc::new(FixedPools(vec![("big".to_string(), big_pool())])));
        act.reconcile("acme", 1).await.unwrap();
        let secret = "cloacina-tenant-acme/cloacina-agent-key/api-key";
        assert_eq!(
            ops.secret_values
                .lock()
                .unwrap()
                .get(secret)
                .map(String::as_str),
            Some("clk_test_0"),
            "the reconcile wrote the agent key"
        );

        act.remove_agents("acme").await.unwrap();

        assert_eq!(
            ops.deleted.lock().unwrap().as_slice(),
            &[
                "deployment/cloacina-tenant-acme/cloacina-agent-big".to_string(),
                "networkpolicy/cloacina-tenant-acme/cloacina-agent-pool-big".to_string(),
                "deployment/cloacina-tenant-acme/cloacina-agent".to_string(),
                "networkpolicy/cloacina-tenant-acme/cloacina-agent-fleet".to_string(),
            ]
        );
        assert_eq!(
            ops.secret_values
                .lock()
                .unwrap()
                .get(secret)
                .map(String::as_str),
            Some(""),
            "the agent key is still in the Secret after the removal"
        );
    }

    /// A second removal succeeds. A tenant that never had agents gets no Secret.
    #[tokio::test]
    async fn remove_agents_runs_again_and_makes_no_secret() {
        let ops = Arc::new(MockOps::with_ready(0));
        let act = actuator(ops.clone(), minter());
        act.remove_agents("acme").await.unwrap();
        act.remove_agents("acme").await.unwrap();
        assert!(ops.secret_values.lock().unwrap().is_empty());
        assert_eq!(ops.secrets.load(Ordering::SeqCst), 0);
    }

    /// A removal that stops at a delete leaves the key in the Secret. The retry
    /// completes the removal.
    #[tokio::test]
    async fn a_removal_stopped_at_a_delete_finishes_on_retry() {
        let ops = Arc::new(MockOps::with_ready(0));
        let act = actuator(ops.clone(), minter())
            .with_pools(Arc::new(FixedPools(vec![("big".to_string(), big_pool())])));
        act.reconcile("acme", 1).await.unwrap();
        *ops.fail_delete_once.lock().unwrap() = Some("cloacina-agent".to_string());

        assert!(act.remove_agents("acme").await.is_err());
        let secret = "cloacina-tenant-acme/cloacina-agent-key/api-key";
        assert_eq!(
            ops.secret_values
                .lock()
                .unwrap()
                .get(secret)
                .map(String::as_str),
            Some("clk_test_0")
        );

        act.remove_agents("acme").await.unwrap();
        assert_eq!(
            ops.secret_values
                .lock()
                .unwrap()
                .get(secret)
                .map(String::as_str),
            Some("")
        );
        assert!(
            ops.deleted
                .lock()
                .unwrap()
                .contains(&"deployment/cloacina-tenant-acme/cloacina-agent".to_string())
        );
    }

    #[test]
    fn parse_label_selector_handles_pairs_and_junk() {
        let m = parse_label_selector("a=1, b=2 ,,c=,=d,e=3");
        assert_eq!(m.get("a"), Some(&"1".to_string()));
        assert_eq!(m.get("b"), Some(&"2".to_string()));
        assert_eq!(m.get("e"), Some(&"3".to_string()));
        // empty value / empty key entries dropped.
        assert!(!m.contains_key("c"));
        assert_eq!(m.len(), 3);
    }

    /// CLOACINA-T-1055: some agents get a new key. They are from before the
    /// `agent` role (the Deployment names no key), or have a key that is not a
    /// live `agent` key.
    /// The actuator writes the Secret. The pod template of each pool names the new
    /// key, so it rolls. The actuator revokes each other key of the tenant.
    #[tokio::test]
    async fn agents_on_an_old_key_are_moved_to_a_new_agent_key() {
        for old in [None, Some("read-key-from-before".to_string())] {
            let ops = Arc::new(MockOps::with_ready(2));
            *ops.key_id.lock().unwrap() = old;
            let minter = Arc::new(MockMinter::default());
            let act = actuator(ops.clone(), minter.clone());

            // Converged on the count: only the key is wrong.
            let out = act.reconcile("acme", 2).await.unwrap();
            assert_eq!(out.spawned, 0);
            assert_eq!(minter.minted.load(Ordering::SeqCst), 1);
            assert_eq!(ops.secrets.load(Ordering::SeqCst), 1);
            let named = ops.deployment_specs.lock().unwrap()[0].key_id.clone();
            assert_eq!(named.as_deref(), Some("minted-0"));
            let kept = minter.kept.lock().unwrap().clone();
            assert_eq!(kept, vec![vec!["minted-0".to_string()]]);

            // The next reconcile finds the new key named and mints nothing.
            act.reconcile("acme", 2).await.unwrap();
            assert_eq!(minter.minted.load(Ordering::SeqCst), 1);
            assert_eq!(ops.secrets.load(Ordering::SeqCst), 1);
        }
    }

    /// More agents do not mint a key: the tenant keeps the key that it has.
    #[tokio::test]
    async fn a_scale_up_keeps_the_tenants_key() {
        let ops = Arc::new(MockOps::with_ready(1));
        let minter = Arc::new(MockMinter::default());
        let act = actuator(ops.clone(), minter.clone());
        let out = act.reconcile("acme", 3).await.unwrap();
        assert_eq!(out.spawned, 2);
        assert_eq!(minter.minted.load(Ordering::SeqCst), 0);
        assert_eq!(ops.secrets.load(Ordering::SeqCst), 0);
        assert_eq!(
            ops.deployment_specs.lock().unwrap()[0].key_id.as_deref(),
            Some("minted-before")
        );
    }

    /// A pool that fails keeps the old keys, because its pods can still hold one.
    #[tokio::test]
    async fn a_failed_pool_revokes_nothing() {
        let mut ops = MockOps::with_ready(0);
        ops.fail_deployment = Some(pool_deployment_name(DEFAULT_AGENT_POOL));
        let minter = Arc::new(MockMinter::default());
        let act = actuator(Arc::new(ops), minter.clone());
        assert!(act.reconcile("acme", 1).await.is_err());
        assert!(minter.kept.lock().unwrap().is_empty());
    }

    /// CLOACINA-T-1083: a new key rolls the pods, but the old pods hold the old
    /// key until Kubernetes replaces them. While the rollout of a pool is not
    /// complete, the actuator does not revoke the old key. The first reconcile
    /// after the rollout of each pool is complete revokes it.
    #[tokio::test]
    async fn the_old_key_is_revoked_only_after_every_pools_rollout_is_complete() {
        let ops = Arc::new(MockOps::with_ready(2));
        *ops.key_id.lock().unwrap() = Some("read-key-from-before".to_string());
        // The pool `big` is still rolling onto the new key.
        ops.rolling
            .lock()
            .unwrap()
            .push(pool_deployment_name("big"));
        let minter = Arc::new(MockMinter::default());
        let act = actuator(ops.clone(), minter.clone())
            .with_pools(Arc::new(FixedPools(vec![("big".to_string(), big_pool())])));

        act.reconcile("acme", 2).await.unwrap();
        assert_eq!(minter.minted.load(Ordering::SeqCst), 1);
        assert!(
            minter.kept.lock().unwrap().is_empty(),
            "the old key was revoked while the pool `big` still ran pods on it"
        );

        // The rollout of `big` completes: the next reconcile revokes.
        ops.rolling.lock().unwrap().clear();
        act.reconcile("acme", 2).await.unwrap();
        assert_eq!(minter.minted.load(Ordering::SeqCst), 1);
        assert_eq!(
            minter.kept.lock().unwrap().clone(),
            vec![vec!["minted-0".to_string()]]
        );
    }

    /// CLOACINA-T-1083: the same applies to the pool `default`.
    #[tokio::test]
    async fn a_rolling_default_pool_keeps_the_old_key() {
        let ops = Arc::new(MockOps::with_ready(1));
        *ops.key_id.lock().unwrap() = None;
        ops.rolling
            .lock()
            .unwrap()
            .push(pool_deployment_name(DEFAULT_AGENT_POOL));
        let minter = Arc::new(MockMinter::default());
        let act = actuator(ops.clone(), minter.clone());
        act.reconcile("acme", 1).await.unwrap();
        assert!(minter.kept.lock().unwrap().is_empty());
    }

    /// A minter whose keys are all due for rotation (CLOACINA-T-1083).
    #[derive(Default)]
    struct DueMinter {
        inner: MockMinter,
    }

    #[async_trait]
    impl KeyMinter for DueMinter {
        async fn mint(
            &self,
            tenant_id: &str,
        ) -> Result<super::super::docker::MintedKey, ActuatorError> {
            self.inner.mint(tenant_id).await
        }
        async fn is_live_agent_key(
            &self,
            _tenant_id: &str,
            key_id: &str,
        ) -> Result<bool, ActuatorError> {
            // `minted-before` has 10 days left: due. A key minted now is not.
            Ok(key_id.starts_with("minted-") && key_id != "minted-before")
        }
        async fn revoke(&self, key_id: &str) -> Result<(), ActuatorError> {
            self.inner.revoke(key_id).await
        }
        async fn revoke_others(
            &self,
            tenant_id: &str,
            keep: &[String],
        ) -> Result<u32, ActuatorError> {
            self.inner.revoke_others(tenant_id, keep).await
        }
    }

    /// CLOACINA-T-1083: the actuator replaces a key that is due for rotation as
    /// it replaces a key that is not live. The Secret gets a new key, and the
    /// pods of each pool move to it. The actuator revokes the old key after the
    /// rollout is complete.
    #[tokio::test]
    async fn a_key_due_for_rotation_is_replaced_and_the_pods_roll() {
        let ops = Arc::new(MockOps::with_ready(2));
        let minter = Arc::new(DueMinter::default());
        let act = KubernetesActuator::new(ops.clone(), minter.clone(), config());
        act.reconcile("acme", 2).await.unwrap();
        assert_eq!(minter.inner.minted.load(Ordering::SeqCst), 1);
        assert_eq!(
            ops.secret_values
                .lock()
                .unwrap()
                .get("cloacina-tenant-acme/cloacina-agent-key/api-key")
                .map(String::as_str),
            Some("clk_test_0")
        );
        assert_eq!(
            ops.deployment_specs.lock().unwrap()[0].key_id.as_deref(),
            Some("minted-0")
        );
        assert_eq!(
            minter.inner.kept.lock().unwrap().clone(),
            vec![vec!["minted-0".to_string()]]
        );
    }

    fn key_info(
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> cloacina::dal::unified::api_keys::ApiKeyInfo {
        cloacina::dal::unified::api_keys::ApiKeyInfo {
            id: uuid::Uuid::new_v4(),
            name: "agent:acme:x".to_string(),
            permissions: "agent".to_string(),
            created_at: chrono::Utc::now(),
            revoked: false,
            tenant_id: Some("acme".to_string()),
            is_admin: false,
            expires_at,
            issued_via: None,
            max_priority: None,
        }
    }

    /// CLOACINA-T-1083: the rule is 30 days, with rotation at 10 days left. A
    /// key is live with more than 10 days left, and due with less.
    #[test]
    fn a_key_is_rotated_when_10_days_are_left() {
        use super::super::docker::agent_key_is_live;
        let rule = super::super::AgentKeyExpiry::default();
        assert_eq!(rule.lifetime, chrono::Duration::days(30));
        assert_eq!(rule.rotate_before, chrono::Duration::days(10));
        let now = chrono::Utc::now();
        let days = |d: i64| Some(now + chrono::Duration::days(d));
        assert!(agent_key_is_live(
            &key_info(days(30)),
            "acme",
            Some(rule),
            now
        ));
        assert!(agent_key_is_live(
            &key_info(Some(
                now + chrono::Duration::days(10) + chrono::Duration::minutes(1)
            )),
            "acme",
            Some(rule),
            now
        ));
        assert!(!agent_key_is_live(
            &key_info(Some(
                now + chrono::Duration::days(10) - chrono::Duration::minutes(1)
            )),
            "acme",
            Some(rule),
            now
        ));
        assert!(!agent_key_is_live(
            &key_info(days(1)),
            "acme",
            Some(rule),
            now
        ));
        // An expired key is never live, with or without a rule.
        assert!(!agent_key_is_live(&key_info(days(-1)), "acme", None, now));
        // No expiry: live for the Docker minter (no rule); under the rule it
        // is a key from before the rule, and the first reconcile replaces it.
        assert!(agent_key_is_live(&key_info(None), "acme", None, now));
        assert!(!agent_key_is_live(&key_info(None), "acme", Some(rule), now));
        // Another tenant's key is not live.
        assert!(!agent_key_is_live(
            &key_info(days(30)),
            "beta",
            Some(rule),
            now
        ));
    }

    #[test]
    fn a_new_key_expires_after_the_lifetime() {
        let rule = super::super::AgentKeyExpiry::default();
        let now = chrono::Utc::now();
        assert_eq!(rule.expires_at(now), now + chrono::Duration::days(30));
        let rule = super::super::AgentKeyExpiry::from_days(7, 2).unwrap();
        assert_eq!(rule.expires_at(now), now + chrono::Duration::days(7));
        assert!(rule.is_due(Some(now + chrono::Duration::days(1)), now));
        assert!(!rule.is_due(Some(now + chrono::Duration::days(3)), now));
        assert!(!rule.is_due(None, now));
    }

    #[test]
    fn an_agent_key_rule_with_a_window_not_under_the_lifetime_is_refused() {
        for (lifetime, rotate) in [(30, 30), (10, 20), (30, 0), (0, 0)] {
            assert!(
                super::super::AgentKeyExpiry::from_days(lifetime, rotate).is_err(),
                "{lifetime}/{rotate}"
            );
        }
    }

    /// Counts the sent key revocation notices.
    #[derive(Default)]
    struct CountingNotice(AtomicU32);

    #[async_trait]
    impl super::super::KeyRevocationNotice for CountingNotice {
        async fn announce(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// CLOACINA-T-1083: when the actuator revokes the old key, each server gets
    /// the notice of CLOACINA-T-1128. When the actuator revokes nothing, no notice
    /// goes out.
    #[tokio::test]
    async fn the_revoke_of_the_old_key_sends_the_cross_server_notice() {
        let ops = Arc::new(MockOps::with_ready(2));
        *ops.key_id.lock().unwrap() = None;
        let inner = Arc::new(MockMinter::default());
        inner.others.store(1, Ordering::SeqCst);
        let notice = Arc::new(CountingNotice::default());
        let minter = minter_with_notice(inner.clone(), Some(notice.clone()));
        let act = KubernetesActuator::new(ops.clone(), minter, config());
        act.reconcile("acme", 2).await.unwrap();
        assert_eq!(inner.kept.lock().unwrap().len(), 1);
        assert_eq!(notice.0.load(Ordering::SeqCst), 1);

        inner.others.store(0, Ordering::SeqCst);
        act.reconcile("acme", 2).await.unwrap();
        assert_eq!(
            notice.0.load(Ordering::SeqCst),
            1,
            "nothing revoked: no notice"
        );
    }

    /// The single revoke of the Docker actuator (the key of a stopped container)
    /// also sends the notice.
    #[tokio::test]
    async fn a_single_revoke_sends_the_notice() {
        let notice = Arc::new(CountingNotice::default());
        let minter = minter_with_notice(Arc::new(MockMinter::default()), Some(notice.clone()));
        minter.revoke("minted-3").await.unwrap();
        assert_eq!(notice.0.load(Ordering::SeqCst), 1);
    }

    fn deployment(
        generation: i64,
        wanted: i32,
        status: Option<(i64, i32, i32, i32)>,
    ) -> Deployment {
        let mut d = Deployment::default();
        d.metadata.generation = Some(generation);
        d.spec = Some(k8s_openapi::api::apps::v1::DeploymentSpec {
            replicas: Some(wanted),
            ..Default::default()
        });
        d.status = status.map(|(observed, updated, total, available)| {
            k8s_openapi::api::apps::v1::DeploymentStatus {
                observed_generation: Some(observed),
                updated_replicas: Some(updated),
                replicas: Some(total),
                available_replicas: Some(available),
                ..Default::default()
            }
        });
        d
    }

    /// CLOACINA-T-1083: the test of `kubectl rollout status`.
    #[test]
    fn a_rollout_is_complete_when_every_pod_runs_the_new_template() {
        // Done: 2 wanted, 2 updated, 2 in all, 2 available.
        assert!(deployment_rollout_complete(&deployment(
            3,
            2,
            Some((3, 2, 2, 2))
        )));
        // The controller has not seen the new spec yet.
        assert!(!deployment_rollout_complete(&deployment(
            4,
            2,
            Some((3, 2, 2, 2))
        )));
        // One pod of the old template is left.
        assert!(!deployment_rollout_complete(&deployment(
            3,
            2,
            Some((3, 2, 3, 2))
        )));
        // Not every pod is on the new template yet.
        assert!(!deployment_rollout_complete(&deployment(
            3,
            2,
            Some((3, 1, 2, 2))
        )));
        // A new pod is not available yet.
        assert!(!deployment_rollout_complete(&deployment(
            3,
            2,
            Some((3, 2, 2, 1))
        )));
        // Scaled to zero, no pod left: done.
        assert!(deployment_rollout_complete(&deployment(
            3,
            0,
            Some((3, 0, 0, 0))
        )));
        assert!(deployment_rollout_complete(&deployment(1, 0, None)));
        // No status yet with pods wanted: not done.
        assert!(!deployment_rollout_complete(&deployment(1, 2, None)));
    }

    #[test]
    fn the_manifest_names_the_key_in_the_pod_template() {
        let mut spec = AgentDeployment {
            namespace: "cloacina-tenant-acme".to_string(),
            name: "cloacina-agent".to_string(),
            tenant_id: "acme".to_string(),
            pool: DEFAULT_AGENT_POOL.to_string(),
            max_concurrency: None,
            warm_worker_idle_seconds: None,
            service_account_name: None,
            pod_labels: BTreeMap::new(),
            pod_annotations: string_map(&[(KEY_ID_ANNOTATION, "from-the-pool")]),
            automount_service_account_token: None,
            image: "cloacina-agent:latest".to_string(),
            server_url: "http://server:8080".to_string(),
            secret_name: AGENT_SECRET_NAME.to_string(),
            secret_key: AGENT_SECRET_KEY.to_string(),
            key_id: Some("key-1".to_string()),
            resources: config().resources,
            cpu_total: None,
            memory_total: None,
            log_format: Default::default(),
            drain_seconds: None,
            extra_ca_bundle: false,
            tenant_env: true,
            secret_env: Vec::new(),
            secret_files: Vec::new(),
            workflow_secrets: Vec::new(),
        };
        let m = agent_deployment_manifest(&spec);
        // The actuator's value wins over a pool annotation of the same name.
        assert_eq!(
            m["spec"]["template"]["metadata"]["annotations"][KEY_ID_ANNOTATION],
            "key-1"
        );
        spec.key_id = None;
        spec.pod_annotations = BTreeMap::new();
        let m = agent_deployment_manifest(&spec);
        assert!(
            m["spec"]["template"]["metadata"]
                .get("annotations")
                .is_none()
        );
    }

    #[tokio::test]
    async fn reconcile_scales_down_without_minting() {
        let ops = Arc::new(MockOps::with_ready(5));
        let minter = Arc::new(MockMinter::default());
        let act = actuator(ops.clone(), minter.clone());

        let out = act.reconcile("acme", 2).await.unwrap();

        assert_eq!(out.spawned, 0);
        assert_eq!(out.stopped, 3);
        assert_eq!(out.running, 2);
        // Scale-down mints no key and touches no Secret.
        assert_eq!(minter.minted.load(Ordering::SeqCst), 0);
        assert_eq!(ops.secrets.load(Ordering::SeqCst), 0);
        assert_eq!(
            ops.scales.lock().unwrap().as_slice(),
            &[("cloacina-tenant-acme".to_string(), 2u32)]
        );
    }

    #[tokio::test]
    async fn reconcile_is_noop_when_converged() {
        let ops = Arc::new(MockOps::with_ready(3));
        let minter = Arc::new(MockMinter::default());
        let act = actuator(ops.clone(), minter.clone());

        let out = act.reconcile("acme", 3).await.unwrap();

        assert_eq!(out.spawned, 0);
        assert_eq!(out.stopped, 0);
        assert_eq!(out.running, 3);
        assert_eq!(minter.minted.load(Ordering::SeqCst), 0);
        assert_eq!(ops.secrets.load(Ordering::SeqCst), 0);
        // Deployment is still ensured (idempotent) and replicas reasserted.
        assert_eq!(ops.deployments.load(Ordering::SeqCst), 1);
        assert_eq!(
            ops.scales.lock().unwrap().as_slice(),
            &[("cloacina-tenant-acme".to_string(), 3u32)]
        );
    }

    #[tokio::test]
    async fn reconcile_scales_to_zero_without_minting() {
        let ops = Arc::new(MockOps::with_ready(2));
        let minter = Arc::new(MockMinter::default());
        let act = actuator(ops.clone(), minter.clone());

        let out = act.reconcile("acme", 0).await.unwrap();

        assert_eq!(out.spawned, 0);
        assert_eq!(out.stopped, 2);
        assert_eq!(out.running, 0);
        assert_eq!(minter.minted.load(Ordering::SeqCst), 0);
        assert_eq!(
            ops.scales.lock().unwrap().as_slice(),
            &[("cloacina-tenant-acme".to_string(), 0u32)]
        );
    }

    #[test]
    fn kind_is_kubernetes() {
        let ops = Arc::new(MockOps::with_ready(0));
        let minter = Arc::new(MockMinter::default());
        assert_eq!(actuator(ops, minter).kind(), "kubernetes");
    }

    #[test]
    fn namespace_is_sanitized_and_prefixed() {
        assert_eq!(tenant_namespace("acme"), "cloacina-tenant-acme");
        // Uppercase + underscores → lowercase + single dashes.
        assert_eq!(tenant_namespace("Acme_Corp"), "cloacina-tenant-acme-corp");
        // UUID-style ids stay valid labels.
        assert_eq!(
            tenant_namespace("11111111-2222-3333-4444-555555555555"),
            "cloacina-tenant-11111111-2222-3333-4444-555555555555"
        );
    }

    #[test]
    fn namespace_trims_and_collapses_invalid_runs() {
        // Leading/trailing junk trimmed; internal invalid runs collapse to one dash.
        assert_eq!(tenant_namespace("__a..b__"), "cloacina-tenant-a-b");
        // Wholly-invalid id collapses to the stable fallback.
        assert_eq!(tenant_namespace("___"), "cloacina-tenant-unnamed");
    }

    #[test]
    fn namespace_respects_dns_label_limit() {
        let long = "x".repeat(200);
        let ns = tenant_namespace(&long);
        assert!(ns.len() <= 63, "namespace too long: {} ({})", ns.len(), ns);
        assert!(ns.starts_with("cloacina-tenant-"));
    }

    /// CLOACINA-T-1070: names that tenant create accepts and that map to one
    /// namespace. Each is a valid schema name.
    #[test]
    fn valid_tenant_names_can_share_a_namespace() {
        let long = "a".repeat(47);
        let long_b = format!("{long}_b");
        let pairs = [
            ("team_a", "team__a"),
            ("team_a", "_team_a"),
            ("team_a", "team_a_"),
            ("team_a", "Team_A"),
            (long.as_str(), long_b.as_str()),
        ];
        for (a, b) in pairs {
            cloacina::database::connection::validate_schema_name(a).expect("valid");
            cloacina::database::connection::validate_schema_name(b).expect("valid");
            assert_eq!(tenant_namespace(a), tenant_namespace(b), "{a} / {b}");
        }
    }

    /// CLOACINA-T-1070: the check finds the other tenant of a namespace. It finds
    /// nothing for the same name or for a namespace of its own.
    #[test]
    fn namespace_holder_finds_the_other_tenant() {
        let existing = ["acme", "team_a", "zeta"];
        assert_eq!(namespace_holder("team__a", existing), Some("team_a"));
        assert_eq!(namespace_holder("Team_A", existing), Some("team_a"));
        assert_eq!(namespace_holder("team_a", existing), None);
        assert_eq!(namespace_holder("team_b", existing), None);
        assert_eq!(namespace_holder("team_b", []), None);
    }

    #[test]
    fn config_defaults() {
        let c = KubernetesConfig::from_lookup(&|_| None);
        assert_eq!(c.agent_drain_seconds, None);
        assert_eq!(c.image, "cloacina-agent:latest");
        assert_eq!(c.server_url, "http://server:8080");
        assert_eq!(c.resources.cpu_request, "250m");
        assert_eq!(c.resources.memory_limit, "1Gi");
        // Default ON, but skipped at reconcile when the server endpoint is absent.
        assert!(c.network_policy_enabled);
        assert!(c.server_endpoint.is_none());
        assert_eq!(c.dns_namespace, "kube-system");
    }

    #[test]
    fn config_builds_the_server_endpoint_from_its_variables() {
        let c = KubernetesConfig::from_lookup(&|k| {
            match k {
                "CLOACINA_SERVER_NAMESPACE" => Some("cloacina-system"),
                "CLOACINA_SERVER_POD_SELECTOR" => {
                    Some("app.kubernetes.io/name=cloacina-server,app.kubernetes.io/instance=rel")
                }
                "CLOACINA_SERVER_PORT" => Some("8080"),
                _ => None,
            }
            .map(str::to_string)
        });
        let ep = c.server_endpoint.expect("endpoint built from env");
        assert_eq!(ep.namespace, "cloacina-system");
        assert_eq!(ep.port, 8080);
        assert_eq!(
            ep.pod_labels.get("app.kubernetes.io/name"),
            Some(&"cloacina-server".to_string())
        );
    }

    /// The drain time of the agents has the agent's own name on the server
    /// too (CLOACINA-T-1202).
    #[test]
    fn config_reads_the_agent_drain_seconds() {
        let c = KubernetesConfig::from_lookup(&|k| {
            (k == "CLOACINA_AGENT_DRAIN_SECONDS").then(|| "600".to_string())
        });
        assert_eq!(c.agent_drain_seconds, Some(600));
    }

    // ── pool Secrets (CLOACINA-T-1510) ──────────────────────────────────────

    /// A pool other than `default` with the settings of 0.13 and none of the
    /// Secret fields.
    fn pool_of_0_13() -> AgentPoolSettings {
        AgentPoolSettings {
            service_account_name: Some("team-data".into()),
            pod_labels: string_map(&[("team", "data")]),
            pod_annotations: string_map(&[("example.com/note", "a")]),
            extra_egress: vec![AgentEgressRule {
                cidr: "198.51.100.0/24".into(),
                ports: vec![AgentEgressPort {
                    port: 5432,
                    protocol: None,
                }],
            }],
            max_agents: Some(2),
            ..big_pool()
        }
    }

    /// The manifest the actuator writes for [`pool_of_0_13`], through the
    /// reconcile.
    async fn reconciled_manifest(settings: AgentPoolSettings) -> serde_json::Value {
        let ops = Arc::new(MockOps::with_ready(0));
        let act = actuator(ops.clone(), minter())
            .with_pools(Arc::new(FixedPools(vec![("etl".to_string(), settings)])));
        act.reconcile("acme", 0).await.unwrap();
        let specs = ops.deployment_specs.lock().unwrap();
        let spec = specs
            .iter()
            .find(|s| s.pool == "etl")
            .expect("the pool etl is applied");
        agent_deployment_manifest(spec)
    }

    /// The manifest of [`pool_of_0_13`] as 0.13 wrote it, in full. A pool
    /// that sets none of the Secret fields keeps it byte for byte, so an
    /// upgrade rolls no pod. If this test fails, it rolls every such pool.
    const POOL_OF_0_13_MANIFEST: &str = r#"
        {
          "apiVersion": "apps/v1",
          "kind": "Deployment",
          "metadata": {
            "labels": {
              "app.kubernetes.io/name": "cloacina-agent-etl",
              "cloacina.managed": "true",
              "cloacina.pool": "etl",
              "cloacina.tenant": "acme"
            },
            "name": "cloacina-agent-etl",
            "namespace": "cloacina-tenant-acme"
          },
          "spec": {
            "selector": {
              "matchLabels": {
                "app.kubernetes.io/name": "cloacina-agent-etl"
              }
            },
            "template": {
              "metadata": {
                "annotations": {
                  "cloacina.io/agent-key-id": "minted-0",
                  "example.com/note": "a"
                },
                "labels": {
                  "app.kubernetes.io/name": "cloacina-agent-etl",
                  "cloacina.managed": "true",
                  "cloacina.pool": "etl",
                  "cloacina.tenant": "acme",
                  "team": "data"
                }
              },
              "spec": {
                "automountServiceAccountToken": false,
                "containers": [
                  {
                    "env": [
                      {
                        "name": "CLOACINA_SERVER",
                        "value": "http://server:8080"
                      },
                      {
                        "name": "CLOACINA_API_KEY",
                        "valueFrom": {
                          "secretKeyRef": {
                            "key": "api-key",
                            "name": "cloacina-agent-key"
                          }
                        }
                      },
                      {
                        "name": "CLOACINA_AGENT_ID",
                        "valueFrom": {
                          "fieldRef": {
                            "fieldPath": "metadata.name"
                          }
                        }
                      },
                      {
                        "name": "CLOACINA_AGENT_POOL",
                        "value": "etl"
                      },
                      {
                        "name": "CLOACINA_AGENT_MAX_CONCURRENCY",
                        "value": "1"
                      },
                      {
                        "name": "CLOACINA_AGENT_CPU",
                        "value": "8"
                      },
                      {
                        "name": "CLOACINA_AGENT_MEMORY",
                        "value": "32Gi"
                      }
                    ],
                    "envFrom": [
                      {
                        "secretRef": {
                          "name": "cloacina-tenant-env",
                          "optional": true
                        }
                      }
                    ],
                    "image": "cloacina-agent:latest",
                    "name": "cloacina-agent",
                    "resources": {
                      "limits": {
                        "cpu": "8",
                        "memory": "32Gi"
                      },
                      "requests": {
                        "cpu": "2",
                        "memory": "16Gi"
                      }
                    },
                    "securityContext": {
                      "allowPrivilegeEscalation": false,
                      "capabilities": {
                        "drop": [
                          "ALL"
                        ]
                      },
                      "readOnlyRootFilesystem": true
                    },
                    "volumeMounts": [
                      {
                        "mountPath": "/home/cloacina",
                        "name": "home"
                      },
                      {
                        "mountPath": "/tmp",
                        "name": "tmp"
                      }
                    ]
                  }
                ],
                "securityContext": {
                  "fsGroup": 10001,
                  "runAsGroup": 10001,
                  "runAsNonRoot": true,
                  "runAsUser": 10001,
                  "seccompProfile": {
                    "type": "RuntimeDefault"
                  }
                },
                "serviceAccountName": "team-data",
                "volumes": [
                  {
                    "emptyDir": {
                      "sizeLimit": "2Gi"
                    },
                    "name": "home"
                  },
                  {
                    "emptyDir": {
                      "sizeLimit": "1Gi"
                    },
                    "name": "tmp"
                  }
                ]
              }
            }
          }
        }
    "#;

    #[tokio::test]
    async fn a_pool_with_no_secret_field_keeps_the_manifest_of_0_13() {
        let m = reconciled_manifest(pool_of_0_13()).await;
        let expected: serde_json::Value = serde_json::from_str(POOL_OF_0_13_MANIFEST).unwrap();
        assert_eq!(m, expected);
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            serde_json::to_string(&expected).unwrap()
        );
        // `tenant_env: true` is the default, said out loud: the same bytes.
        let m = reconciled_manifest(AgentPoolSettings {
            tenant_env: Some(true),
            ..pool_of_0_13()
        })
        .await;
        assert_eq!(m, expected);
    }

    fn env_from(m: &serde_json::Value) -> serde_json::Value {
        m["spec"]["template"]["spec"]["containers"][0]["envFrom"].clone()
    }

    #[tokio::test]
    async fn tenant_env_false_drops_the_tenant_env_from() {
        let m = reconciled_manifest(AgentPoolSettings {
            tenant_env: Some(false),
            ..pool_of_0_13()
        })
        .await;
        // No `envFrom` at all: an empty list is left out.
        assert!(
            m["spec"]["template"]["spec"]["containers"][0]
                .get("envFrom")
                .is_none(),
            "{m}"
        );
        // The rest of the manifest is as before.
        let mut expected: serde_json::Value = serde_json::from_str(POOL_OF_0_13_MANIFEST).unwrap();
        expected["spec"]["template"]["spec"]["containers"][0]
            .as_object_mut()
            .unwrap()
            .remove("envFrom");
        assert_eq!(m, expected);

        let m = reconciled_manifest(AgentPoolSettings {
            tenant_env: Some(false),
            secret_env: vec!["etl-warehouse".into()],
            ..pool_of_0_13()
        })
        .await;
        assert_eq!(
            env_from(&m),
            serde_json::json!([
                { "secretRef": { "name": "etl-warehouse", "optional": false } }
            ])
        );
    }

    #[tokio::test]
    async fn secret_env_comes_after_the_tenant_env_in_the_given_order() {
        let m = reconciled_manifest(AgentPoolSettings {
            secret_env: vec!["zz-last-name".into(), "aa-first-name".into(), "mid".into()],
            ..pool_of_0_13()
        })
        .await;
        assert_eq!(
            env_from(&m),
            serde_json::json!([
                { "secretRef": { "name": "cloacina-tenant-env", "optional": true } },
                { "secretRef": { "name": "zz-last-name", "optional": false } },
                { "secretRef": { "name": "aa-first-name", "optional": false } },
                { "secretRef": { "name": "mid", "optional": false } },
            ])
        );
        // The agent's own variables stay in `env`, which wins over `envFrom`.
        let env = &m["spec"]["template"]["spec"]["containers"][0]["env"];
        assert_eq!(env[0]["name"], "CLOACINA_SERVER");
        assert_eq!(env[1]["name"], "CLOACINA_API_KEY");
    }

    #[tokio::test]
    async fn secret_files_are_read_only_volumes_with_mode_0440() {
        let m = reconciled_manifest(AgentPoolSettings {
            secret_files: vec![
                AgentPoolSecretFile {
                    secret: "etl-tls".into(),
                    mount_path: None,
                },
                AgentPoolSecretFile {
                    secret: "etl-ssh".into(),
                    mount_path: Some("/var/run/cloacina/secrets/ssh/keys".into()),
                },
            ],
            ..pool_of_0_13()
        })
        .await;
        let pod = &m["spec"]["template"]["spec"];
        assert_eq!(
            pod["volumes"],
            serde_json::json!([
                { "name": "home", "emptyDir": { "sizeLimit": "2Gi" } },
                { "name": "tmp", "emptyDir": { "sizeLimit": "1Gi" } },
                {
                    "name": "sec-0",
                    "secret": { "secretName": "etl-tls", "optional": false, "defaultMode": 0o440 }
                },
                {
                    "name": "sec-1",
                    "secret": { "secretName": "etl-ssh", "optional": false, "defaultMode": 0o440 }
                },
            ])
        );
        assert_eq!(
            pod["containers"][0]["volumeMounts"],
            serde_json::json!([
                { "name": "home", "mountPath": "/home/cloacina" },
                { "name": "tmp", "mountPath": "/tmp" },
                {
                    "name": "sec-0",
                    "mountPath": "/var/run/cloacina/secrets/etl-tls",
                    "readOnly": true
                },
                {
                    "name": "sec-1",
                    "mountPath": "/var/run/cloacina/secrets/ssh/keys",
                    "readOnly": true
                },
            ])
        );
        // 0440 is readable by the agent's group: the pod's fsGroup.
        assert_eq!(pod["securityContext"]["fsGroup"], AGENT_RUN_AS);
        // The env is untouched by file Secrets.
        assert_eq!(
            env_from(&m),
            serde_json::json!([
                { "secretRef": { "name": "cloacina-tenant-env", "optional": true } }
            ])
        );
    }

    /// The Secret files keep their own volumes beside the volume of the extra
    /// CA certificates.
    #[test]
    fn secret_files_sit_beside_the_extra_ca_volume() {
        let mut spec = default_spec();
        spec.extra_ca_bundle = true;
        spec.secret_files = vec![AgentPoolSecretFile {
            secret: "etl-tls".into(),
            mount_path: None,
        }];
        let m = agent_deployment_manifest(&spec);
        let names: Vec<&str> = m["spec"]["template"]["spec"]["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["name"].as_str())
            .collect();
        assert_eq!(names, ["home", "tmp", "sec-0", "extra-ca"]);
    }

    // ── CLOACINA-T-1518: workflow secrets ─────────────────────────────────

    /// Pools of a tenant with workflow secrets.
    struct WithWorkflowSecrets(Vec<(String, AgentPoolSettings)>, Vec<(String, String)>);

    #[async_trait]
    impl AgentPoolSource for WithWorkflowSecrets {
        async fn pools(
            &self,
            tenant_id: &str,
        ) -> Result<Vec<(String, AgentPoolSettings)>, ActuatorError> {
            FixedPools(self.0.clone()).pools(tenant_id).await
        }
        async fn workflow_secrets(
            &self,
            _tenant_id: &str,
        ) -> Result<Vec<(String, String)>, ActuatorError> {
            Ok(self.1.clone())
        }
    }

    /// Every pool mounts each workflow secret of the tenant, also a pool
    /// that names no Secret. Each mount: read-only, mode 0440, not optional,
    /// below its own root.
    #[tokio::test]
    async fn workflow_secrets_are_mounted_in_every_pool_read_only_with_mode_0440() {
        let ops = Arc::new(MockOps::with_ready(0));
        let act = actuator(ops.clone(), minter()).with_pools(Arc::new(WithWorkflowSecrets(
            vec![
                ("etl".to_string(), pool_of_0_13()),
                ("big".to_string(), AgentPoolSettings::default()),
            ],
            vec![
                ("orders-db".to_string(), "orders-db-prod".to_string()),
                ("stripe".to_string(), "stripe-key".to_string()),
            ],
        )));
        act.reconcile("acme", 0).await.unwrap();
        let specs = ops.deployment_specs.lock().unwrap().clone();
        let pools: Vec<&str> = specs.iter().map(|s| s.pool.as_str()).collect();
        for pool in ["default", "etl", "big"] {
            assert!(pools.contains(&pool), "{pools:?}");
        }
        for spec in &specs {
            let m = agent_deployment_manifest(spec);
            let pod = &m["spec"]["template"]["spec"];
            let volumes: Vec<&serde_json::Value> = pod["volumes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|v| v["name"].as_str().unwrap().starts_with("wfs-"))
                .collect();
            assert_eq!(
                volumes,
                [
                    &serde_json::json!({
                        "name": "wfs-0",
                        "secret": {
                            "secretName": "orders-db-prod", "optional": false, "defaultMode": 0o440
                        }
                    }),
                    &serde_json::json!({
                        "name": "wfs-1",
                        "secret": {
                            "secretName": "stripe-key", "optional": false, "defaultMode": 0o440
                        }
                    }),
                ],
                "pool {}",
                spec.pool
            );
            let mounts: Vec<&serde_json::Value> = pod["containers"][0]["volumeMounts"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|v| v["name"].as_str().unwrap().starts_with("wfs-"))
                .collect();
            assert_eq!(
                mounts,
                [
                    &serde_json::json!({
                        "name": "wfs-0",
                        "mountPath": "/var/run/cloacina/workflow-secrets/orders-db",
                        "readOnly": true
                    }),
                    &serde_json::json!({
                        "name": "wfs-1",
                        "mountPath": "/var/run/cloacina/workflow-secrets/stripe",
                        "readOnly": true
                    }),
                ],
                "pool {}",
                spec.pool
            );
            // Not in the environment.
            assert!(
                !m.to_string()
                    .contains("\"secretRef\":{\"name\":\"orders-db-prod\"")
            );
        }
    }

    /// The root of the workflow secrets is apart from the root of the pool
    /// Secrets. So a pool Secret path cannot shadow a workflow secret.
    #[test]
    fn the_workflow_secrets_root_is_apart_from_the_pool_secrets_root() {
        use cloacina::security::WORKFLOW_SECRETS_ROOT;
        use cloacina_api_types::POOL_SECRET_FILES_ROOT;
        assert_ne!(WORKFLOW_SECRETS_ROOT, POOL_SECRET_FILES_ROOT);
        assert!(!WORKFLOW_SECRETS_ROOT.starts_with(&format!("{POOL_SECRET_FILES_ROOT}/")));
        assert!(!POOL_SECRET_FILES_ROOT.starts_with(&format!("{WORKFLOW_SECRETS_ROOT}/")));
    }

    /// A pool beside the files of the pool and of the extra CA keeps its
    /// volume names apart.
    #[test]
    fn workflow_secret_volumes_sit_beside_the_pool_secret_files() {
        let mut spec = default_spec();
        spec.extra_ca_bundle = true;
        spec.secret_files = vec![AgentPoolSecretFile {
            secret: "etl-tls".into(),
            mount_path: None,
        }];
        spec.workflow_secrets = vec![("orders-db".into(), "orders-db-prod".into())];
        let m = agent_deployment_manifest(&spec);
        let names: Vec<&str> = m["spec"]["template"]["spec"]["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["name"].as_str())
            .collect();
        assert_eq!(names, ["home", "tmp", "sec-0", "wfs-0", "extra-ca"]);
    }

    /// The pool shows a workflow Secret that is not there, as it shows a
    /// pool Secret (CLOACINA-T-1511): the kubelet's FailedMount event names
    /// it.
    #[test]
    fn a_missing_workflow_secret_is_a_problem_of_the_pool() {
        let pods = [AgentPod {
            name: "p-1".into(),
            deletion_cost: None,
            pending: true,
            waiting: Vec::new(),
        }];
        let events = [PodEvent {
            pod: "p-1".into(),
            reason: FAILED_MOUNT.into(),
            message: "MountVolume.SetUp failed for volume \"wfs-0\" : secret \"orders-db-prod\" \
                      not found"
                .into(),
        }];
        let problems = secret_problems("cloacina-tenant-acme", &pods, &events);
        assert_eq!(problems.len(), 1);
        assert!(
            problems[0].contains("secret 'orders-db-prod' not found"),
            "{problems:?}"
        );
    }
}
