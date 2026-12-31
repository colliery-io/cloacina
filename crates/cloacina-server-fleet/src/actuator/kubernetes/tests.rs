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

//! The unit tests of `kubernetes`.

use super::*;
use crate::actuator::docker::AgentKeyState;
use crate::actuator::namespaces::fake::{FakeCluster, namespaces, namespaces_of};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

/// CLOACINA-T-1030: the server panicked at start with
/// `fleet.actuator=kubernetes`. rustls had two crypto backends and no process
/// default. This test does what the server does at start, with no cluster.
/// It makes the first call of `main`, then builds the client of
/// `KubeApiOps::in_cluster`. rustls panics here if it has no provider.
#[tokio::test]
async fn kube_client_tls_config_builds_with_no_cluster() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let config = Config::new("https://kubernetes.default.svc".parse().unwrap());
    KubeApiOps::from_config(config).expect("the kube client builds");
}

/// CLOACINA-T-1701: an API that takes the request and never answers gives an
/// error after the limit. The default of kube waits with no end.
#[tokio::test]
async fn an_api_with_no_answer_is_an_error() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let api = KubeApiOps::with_answer_limit(
        Config::new(url.parse().unwrap()),
        std::time::Duration::from_millis(200),
    )
    .expect("the kube client builds");
    let call = api.count_ready_replicas("ns", "agents");
    let answer = tokio::time::timeout(std::time::Duration::from_secs(20), call).await;
    assert!(
        matches!(answer, Ok(Err(ActuatorError::Substrate(_)))),
        "{answer:?}"
    );
}

/// The `(namespace, name, annotations)` of one applied ServiceAccount.
type AppliedServiceAccount = (String, String, BTreeMap<String, String>);

/// A mock that records the ensure and scale calls and reports a fixed ready
/// count.
struct MockOps {
    ready: u32,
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
    /// The key id that the pod template of each Deployment names before the
    /// first apply.
    key_id: Mutex<Option<String>>,
    /// The key ids of each applied Deployment.
    applied_keys: Mutex<BTreeMap<String, DeploymentKeys>>,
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
            applied_keys: Mutex::default(),
            // Running agents are on a live `agent` key; with none running
            // there is no Deployment yet.
            key_id: Mutex::new((ready > 0).then(|| "minted-before".to_string())),
        }
    }
}

#[async_trait]
impl KubeOps for MockOps {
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
        self.applied_keys.lock().unwrap().insert(
            spec.name.clone(),
            DeploymentKeys {
                current: spec.current_key_id.clone(),
                pods: spec.key_id.clone(),
            },
        );
        Ok(())
    }
    async fn ensure_pool_network_policy(
        &self,
        spec: &PoolNetworkPolicySpec,
    ) -> Result<(), ActuatorError> {
        self.pool_policies.lock().unwrap().push(spec.clone());
        Ok(())
    }
    async fn delete_deployment(&self, namespace: &str, name: &str) -> Result<(), ActuatorError> {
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
    async fn ensure_network_policy(&self, spec: &NetworkPolicySpec) -> Result<(), ActuatorError> {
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
    async fn rollout_complete(&self, _namespace: &str, name: &str) -> Result<bool, ActuatorError> {
        Ok(!self.rolling.lock().unwrap().iter().any(|n| n == name))
    }
    async fn deployment_keys(
        &self,
        _namespace: &str,
        name: &str,
    ) -> Result<DeploymentKeys, ActuatorError> {
        if let Some(keys) = self.applied_keys.lock().unwrap().get(name) {
            return Ok(keys.clone());
        }
        let key_id = self.key_id.lock().unwrap().clone();
        Ok(DeploymentKeys {
            current: key_id.clone(),
            pods: key_id,
        })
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
        problems[0].starts_with("secret 'etl-env' not found in namespace cloacina-tenant-payments")
            && problems[0].contains(CREATE_CONTAINER_CONFIG_ERROR),
        "{problems:?}"
    );
    assert!(
        problems[1].starts_with("secret 'etl-tls' not found in namespace cloacina-tenant-payments")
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
    /// What each revoke gives: the number of revoked keys.
    others: AtomicU32,
    /// The state of a key, when it is not what its id says.
    states: Mutex<BTreeMap<String, AgentKeyState>>,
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
    async fn agent_key_state(
        &self,
        _tenant_id: &str,
        key_id: &str,
    ) -> Result<AgentKeyState, ActuatorError> {
        if let Some(state) = self.states.lock().unwrap().get(key_id) {
            return Ok(*state);
        }
        Ok(if key_id.starts_with("minted-") {
            AgentKeyState::Live
        } else {
            AgentKeyState::Invalid
        })
    }
    async fn has_key(&self, _tenant_id: &str, _key_id: &str) -> Result<bool, ActuatorError> {
        unreachable!("only the Docker actuator calls it")
    }
    async fn revoke(&self, _key_id: &str) -> Result<(), ActuatorError> {
        Ok(())
    }
    async fn revoke_others(&self, _tenant_id: &str, keep: &[String]) -> Result<u32, ActuatorError> {
        self.kept.lock().unwrap().push(keep.to_vec());
        Ok(self.others.load(Ordering::SeqCst))
    }
    async fn revoke_older(&self, _tenant_id: &str, keep: &[String]) -> Result<u32, ActuatorError> {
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
    KubernetesActuator::new(ops, minter, config(), namespaces())
}

/// The server of `deployment` in `cluster`.
fn server_in(
    cluster: &Arc<FakeCluster>,
    deployment: &str,
    ops: Arc<MockOps>,
    minter: Arc<MockMinter>,
) -> KubernetesActuator {
    KubernetesActuator::new(ops, minter, config(), namespaces_of(cluster, deployment))
}

/// CLOACINA-T-1769: two servers with two databases and the same tenant in one
/// cluster. The second server writes, scales and deletes nothing in the
/// namespace of the first one. Its log and its API give one reason.
#[tokio::test]
async fn a_second_deployment_changes_nothing_in_the_namespace_of_the_first() {
    let cluster = Arc::new(FakeCluster::default());
    let first = server_in(
        &cluster,
        "1-1",
        Arc::new(MockOps::with_ready(0)),
        Arc::new(MockMinter::default()),
    );
    first.reconcile("public", 2).await.unwrap();

    let ops = Arc::new(MockOps::with_ready(2));
    let minter = Arc::new(MockMinter::default());
    let second = server_in(&cluster, "2-2", ops.clone(), minter.clone());
    let refused = second.reconcile("public", 1).await.unwrap_err();
    assert!(
        matches!(refused, ActuatorError::NamespaceTaken(_)),
        "{refused:?}"
    );
    let problems = second.pool_problems("public", DEFAULT_AGENT_POOL).await;
    assert_eq!(problems.unwrap(), [refused.to_string()]);
    assert_eq!(
        second.build_refusal("public").await.unwrap(),
        Some(refused.to_string())
    );
    second.remove_pool("public", "big").await.unwrap();
    second.remove_agents("public").await.unwrap();

    assert_eq!(ops.secrets.load(Ordering::SeqCst), 0);
    assert_eq!(ops.deployments.load(Ordering::SeqCst), 0);
    assert!(ops.scaled.lock().unwrap().is_empty());
    assert!(ops.network_policies.lock().unwrap().is_empty());
    assert!(ops.pool_policies.lock().unwrap().is_empty());
    assert!(ops.deleted.lock().unwrap().is_empty());
    assert_eq!(minter.minted.load(Ordering::SeqCst), 0);

    // The first one, and a second replica of it, go on.
    first.reconcile("public", 3).await.unwrap();
    let replica = Arc::new(MockOps::with_ready(2));
    server_in(&cluster, "1-1", replica.clone(), minter)
        .reconcile("public", 3)
        .await
        .unwrap();
    assert_eq!(replica.scaled.lock().unwrap().last().unwrap().1, 3);
}

#[tokio::test]
async fn reconcile_scales_from_zero_and_mints_one_key() {
    let ops = Arc::new(MockOps::with_ready(0));
    let minter = Arc::new(MockMinter::default());
    let cluster = Arc::new(FakeCluster::default());
    let act = server_in(&cluster, "1-1", ops.clone(), minter.clone());

    let out = act.reconcile("acme", 3).await.unwrap();

    assert_eq!(out.spawned, 3);
    assert_eq!(out.stopped, 0);
    assert_eq!(out.running, 3);
    // Namespace made (REQ-007), secret minted+upserted once, deployment
    // ensured, scaled to the desired replica count.
    assert_eq!(cluster.names(), ["cloacina-tenant-acme"]);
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
    KubernetesActuator::new(
        ops.clone(),
        Arc::new(MockMinter::default()),
        cfg,
        namespaces(),
    )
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
    KubernetesActuator::new(ops, minter.clone(), config(), namespaces())
        .preflight()
        .await
        .expect("the server may write NetworkPolicies");

    let mut cfg = config();
    cfg.server_endpoint = None;
    let ops = Arc::new(MockOps::with_ready(0));
    let err = KubernetesActuator::new(ops, minter.clone(), cfg, namespaces())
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
    let err = KubernetesActuator::new(ops, minter.clone(), config(), namespaces())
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
    KubernetesActuator::new(ops, minter, cfg, namespaces())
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
    let act = KubernetesActuator::new(ops.clone(), minter, cfg, namespaces());
    act.reconcile("acme", 1).await.unwrap();
    assert!(ops.network_policies.lock().unwrap().is_empty());

    // Explicitly disabled → policy skipped even when plumbed.
    let mut cfg = config();
    cfg.network_policy_enabled = false;
    let ops = Arc::new(MockOps::with_ready(0));
    let minter = Arc::new(MockMinter::default());
    let act = KubernetesActuator::new(ops.clone(), minter, cfg, namespaces());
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
            current_key_id: None,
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

/// The pod spec `pod` and its first container have the security context of
/// the restricted Pod Security admission.
fn assert_restricted_security_context(pod: &serde_json::Value) {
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
    let csc = &pod["containers"][0]["securityContext"];
    assert_eq!(csc["allowPrivilegeEscalation"], serde_json::json!(false));
    assert_eq!(csc["readOnlyRootFilesystem"], serde_json::json!(true));
    assert_eq!(csc["capabilities"]["drop"], serde_json::json!(["ALL"]));
}

#[test]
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
        current_key_id: None,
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

    assert_restricted_security_context(pod);

    let c = &pod["containers"][0];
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
        current_key_id: None,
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
        let act = KubernetesActuator::new(
            ops.clone(),
            Arc::new(MockMinter::default()),
            cfg,
            namespaces(),
        );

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
    let act = KubernetesActuator::new(ops.clone(), minter(), cfg, namespaces());
    act.reconcile("acme", 1).await.unwrap();
    assert!(ops.pool_policies.lock().unwrap().is_empty());

    let mut cfg = config();
    cfg.server_endpoint = None;
    let ops = Arc::new(MockOps::with_ready(0));
    let act = KubernetesActuator::new(ops.clone(), minter(), cfg, namespaces());
    act.reconcile("acme", 1).await.unwrap();
    assert!(ops.pool_policies.lock().unwrap().is_empty());
}

#[tokio::test]
async fn reconcile_changes_nothing_when_the_pools_cannot_be_read() {
    let ops = Arc::new(MockOps::with_ready(2));
    let cluster = Arc::new(FakeCluster::default());
    let act = server_in(&cluster, "1-1", ops.clone(), minter()).with_pools(Arc::new(BrokenPools));
    let err = act.reconcile("acme", 2).await.unwrap_err();
    assert!(matches!(err, ActuatorError::Settings(_)));
    // Not resized to the defaults: nothing was applied or scaled.
    assert!(cluster.names().is_empty());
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

/// The pools of `FixedPools`, and the pools with an agent of an older release.
struct PoolsWithOldAgents(FixedPools, &'static [&'static str]);

#[async_trait]
impl AgentPoolSource for PoolsWithOldAgents {
    async fn pools(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<(String, AgentPoolSettings)>, ActuatorError> {
        self.0.pools(tenant_id).await
    }
    async fn pools_that_cannot_renew(
        &self,
        _tenant_id: &str,
    ) -> Result<std::collections::BTreeSet<String>, ActuatorError> {
        Ok(self.1.iter().map(|p| p.to_string()).collect())
    }
}

/// Two reconciles of the pools `default` and `big`, whose pods started with
/// `minted-before`. That key has the state `before`. Gives the operations and
/// the minter. `old_agents`: the pools with an agent that cannot renew.
async fn rotate(
    before: AgentKeyState,
    old_agents: &'static [&'static str],
) -> (Arc<MockOps>, Arc<MockMinter>, KubernetesActuator) {
    let ops = Arc::new(MockOps::with_ready(2));
    let minter = Arc::new(MockMinter::default());
    minter
        .states
        .lock()
        .unwrap()
        .insert("minted-before".to_string(), before);
    let pools = PoolsWithOldAgents(
        FixedPools(vec![("big".to_string(), big_pool())]),
        old_agents,
    );
    let act = actuator(ops.clone(), minter.clone()).with_pools(Arc::new(pools));
    act.reconcile("acme", 2).await.unwrap();
    act.reconcile("acme", 2).await.unwrap();
    assert_eq!(minter.minted.load(Ordering::SeqCst), 1);
    assert_eq!(
        ops.secret_values
            .lock()
            .unwrap()
            .get("cloacina-tenant-acme/cloacina-agent-key/api-key")
            .map(String::as_str),
        Some("clk_test_0"),
        "new pods start with the new key"
    );
    (ops, minter, act)
}

/// The key that the pod template of the pool names after the last apply.
fn pod_key(ops: &MockOps, pool: &str) -> String {
    let keys = ops.applied_keys.lock().unwrap()[&pool_deployment_name(pool)].clone();
    assert_eq!(keys.current.as_deref(), Some("minted-0"), "{pool}");
    keys.pods.expect("a key")
}

/// CLOACINA-T-1488: at a rotation the Secret gets a new key, and no pod rolls:
/// the running agents renew their key. The old key stays valid.
#[tokio::test]
async fn a_key_due_for_rotation_rolls_no_pod() {
    let (ops, minter, act) = rotate(AgentKeyState::Due, &[]).await;
    assert_eq!(pod_key(&ops, DEFAULT_AGENT_POOL), "minted-before");
    assert_eq!(pod_key(&ops, "big"), "minted-before");
    let keep = vec!["minted-0".to_string(), "minted-before".to_string()];
    assert_eq!(*minter.kept.lock().unwrap(), vec![keep.clone(), keep]);

    // The old key expires; the agents left it long ago.
    minter
        .states
        .lock()
        .unwrap()
        .insert("minted-before".to_string(), AgentKeyState::Expired);
    act.reconcile("acme", 2).await.unwrap();
    assert_eq!(pod_key(&ops, "big"), "minted-before");

    // The next rotation, with the first key expired: no roll.
    minter
        .states
        .lock()
        .unwrap()
        .insert("minted-0".to_string(), AgentKeyState::Due);
    act.reconcile("acme", 2).await.unwrap();
    let keys = ops.applied_keys.lock().unwrap()[&pool_deployment_name("big")].clone();
    assert_eq!(keys.current.as_deref(), Some("minted-1"));
    assert_eq!(keys.pods.as_deref(), Some("minted-before"));
}

/// CLOACINA-T-1488: a pool with an agent of an older release rolls at the
/// rotation, as before. The other pool does not.
#[tokio::test]
async fn a_pool_with_an_agent_that_cannot_renew_rolls() {
    let (ops, minter, _) = rotate(AgentKeyState::Due, &["big"]).await;
    assert_eq!(pod_key(&ops, DEFAULT_AGENT_POOL), "minted-before");
    assert_eq!(pod_key(&ops, "big"), "minted-0");
    assert_eq!(
        minter.kept.lock().unwrap().last(),
        Some(&vec!["minted-0".to_string(), "minted-before".to_string()])
    );
}

/// A key that a person revoked, or that expired before the actuator replaced
/// it, rolls each pool: no agent can renew with it. Then the actuator keeps
/// only the new key.
#[tokio::test]
async fn a_key_that_is_not_valid_rolls_each_pool() {
    for state in [AgentKeyState::Invalid, AgentKeyState::Expired] {
        let (ops, minter, _) = rotate(state, &[]).await;
        assert_eq!(pod_key(&ops, DEFAULT_AGENT_POOL), "minted-0", "{state:?}");
        assert_eq!(pod_key(&ops, "big"), "minted-0", "{state:?}");
        assert_eq!(
            minter.kept.lock().unwrap().last(),
            Some(&vec!["minted-0".to_string()]),
            "{state:?}"
        );
    }
}

/// CLOACINA-T-1488: a person revokes the first key after a rotation. That
/// revoke takes the keys renewed from it too, so the pool rolls.
#[tokio::test]
async fn a_revoke_of_the_first_key_after_a_rotation_rolls_the_pool() {
    let (ops, minter, act) = rotate(AgentKeyState::Due, &[]).await;
    minter
        .states
        .lock()
        .unwrap()
        .insert("minted-before".to_string(), AgentKeyState::Invalid);
    act.reconcile("acme", 2).await.unwrap();
    assert_eq!(pod_key(&ops, "big"), "minted-0");
}

/// The key of the Secret is an annotation of the Deployment itself, so a new
/// one does not change the pod template.
#[test]
fn the_current_key_is_not_in_the_pod_template() {
    let mut spec = default_spec();
    spec.key_id = Some("k1".to_string());
    spec.current_key_id = Some("k1".to_string());
    let before = agent_deployment_manifest(&spec);
    spec.current_key_id = Some("k2".to_string());
    let after = agent_deployment_manifest(&spec);
    assert_eq!(after["metadata"]["annotations"][KEY_ID_ANNOTATION], "k2");
    assert_eq!(before["spec"], after["spec"]);
}

fn key_info(
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
) -> cloacina_service_dal::api_keys::ApiKeyInfo {
    cloacina_service_dal::api_keys::ApiKeyInfo {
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
    let agent_key_is_live =
        |key: &cloacina_service_dal::api_keys::ApiKeyInfo, tenant: &str, rule, now| {
            super::super::docker::agent_key_state(key, tenant, rule, now) == AgentKeyState::Live
        };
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
    let act = KubernetesActuator::new(ops.clone(), minter, config(), namespaces());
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

fn deployment(generation: i64, wanted: i32, status: Option<(i64, i32, i32, i32)>) -> Deployment {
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
        current_key_id: Some("key-1".to_string()),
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
    // The example of the fleet how-to (CLOACINA-T-1351).
    assert_eq!(
        tenant_namespace("tenant_acme"),
        "cloacina-tenant-tenant-acme"
    );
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

/// The manifest of 0.13, with the annotation that names the key of the Secret
/// on the Deployment itself (CLOACINA-T-1488). The pod template has no change,
/// so an upgrade rolls nothing.
fn manifest_of_0_13() -> serde_json::Value {
    let mut manifest: serde_json::Value = serde_json::from_str(POOL_OF_0_13_MANIFEST).unwrap();
    manifest["metadata"]["annotations"][KEY_ID_ANNOTATION] = "minted-0".into();
    manifest
}

#[tokio::test]
async fn a_pool_with_no_secret_field_keeps_the_manifest_of_0_13() {
    let m = reconciled_manifest(pool_of_0_13()).await;
    let expected = manifest_of_0_13();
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
    let mut expected = manifest_of_0_13();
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
