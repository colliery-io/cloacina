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

//! Substrate guard (CLOACINA-T-0810, REQ-008).
//!
//! The operator selects the actuator **explicitly** (`CLOACINA_FLEET_ACTUATOR`).
//! The server checks the selection at start and **fails closed**. The Docker
//! actuator REFUSES to start when it finds Kubernetes. Thus the server never
//! scales Docker containers on a host whose real substrate is a cluster. It
//! also refuses when `DOCKER_HOST` has a value that does not work, and when
//! the Docker socket does not exist. An actuator with a bad configuration must
//! give a clear error at start, and never scale the wrong thing silently.
//!
//! The [`Substrate`] trait holds the Kubernetes and Docker probes. Thus a unit
//! test of the decision logic ([`evaluate`]) does not touch the real host.

use std::path::Path;
use std::sync::Arc;

use cloacina::database::Database;

use super::deployment::deployment_identity;
use super::docker::DockerActuator;
use super::docker_host::DockerEndpoint;
use super::kubernetes::KubernetesActuator;
use super::{ActuatorError, FleetActuator, NoopActuator};

/// The in-cluster mount of the Kubernetes service account token. When it
/// exists, or when the `KUBERNETES_SERVICE_HOST` variable has a value, the
/// server runs inside a pod.
const K8S_SA_TOKEN_PATH: &str = "/var/run/secrets/kubernetes.io/serviceaccount/token";

/// The errors of the actuator build at start. Each variant is fatal: when
/// `build_actuator` returns one, the server must refuse to start (fail
/// closed).
#[derive(Debug)]
pub enum GuardError {
    /// The selected actuator is not safe on the substrate that the server found.
    /// An example is the Docker actuator inside Kubernetes.
    Refused(String),
    /// The server cannot reach the selected substrate. Examples are no Docker
    /// socket, or no usable in-cluster Kubernetes credentials.
    Unavailable(String),
    /// `CLOACINA_FLEET_ACTUATOR` has a value that the server does not know.
    Unknown(String),
}

impl std::fmt::Display for GuardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GuardError::Refused(m) => write!(f, "fleet actuator refused (fail-closed): {m}"),
            GuardError::Unavailable(m) => write!(f, "fleet actuator substrate unavailable: {m}"),
            GuardError::Unknown(m) => write!(
                f,
                "unknown CLOACINA_FLEET_ACTUATOR value {m:?} (expected one of: none, docker, kubernetes)"
            ),
        }
    }
}

impl std::error::Error for GuardError {}

/// Probes the runtime substrate. The caller gives the probe, so a test of
/// [`evaluate`] does not use the environment, file system or Docker daemon of
/// the real host.
pub trait Substrate: Sync {
    /// Whether the server runs inside Kubernetes: the service account token
    /// mount exists, or `KUBERNETES_SERVICE_HOST` has a value.
    fn kubernetes_detected(&self) -> bool;
    /// The Docker daemon that `DOCKER_HOST` names, or the default socket.
    ///
    /// # Errors
    ///
    /// Returns the cause when there is no daemon address that the actuator can
    /// use.
    fn docker_endpoint(&self) -> Result<DockerEndpoint, String>;
}

/// The real host substrate: it reads environment variables and the file
/// system.
pub struct HostSubstrate;

impl Substrate for HostSubstrate {
    fn kubernetes_detected(&self) -> bool {
        std::env::var_os("KUBERNETES_SERVICE_HOST").is_some()
            || Path::new(K8S_SA_TOKEN_PATH).exists()
    }

    fn docker_endpoint(&self) -> Result<DockerEndpoint, String> {
        DockerEndpoint::from_env()
    }
}

/// The checked result of [`evaluate`]: which actuator to build. The decision
/// is apart from the build, so a unit test of the decision needs no Docker
/// client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Actuation is off: build a `NoopActuator`.
    Noop,
    /// Build the Docker actuator on this daemon.
    Docker(DockerEndpoint),
    /// Build the Kubernetes actuator.
    Kubernetes,
}

/// The pure decision logic of the substrate guard (REQ-008). Unit tests cover
/// each branch. It builds nothing and does no I/O other than the
/// [`Substrate`] probes that the caller gives.
///
/// - `none` → [`Decision::Noop`].
/// - `docker` → **refuse** if the probe finds Kubernetes; **unavailable** if there
///   is no daemon address that works; else [`Decision::Docker`] with the address.
/// - `kubernetes` → **refuse** when the server is not in a cluster (no
///   service account token and no `KUBERNETES_SERVICE_HOST`, fail closed);
///   else [`Decision::Kubernetes`] (CLOACINA-T-0814).
/// - each other value → [`GuardError::Unknown`].
///
/// # Errors
///
/// Returns `GuardError::Refused` when the substrate does not match the kind.
/// Returns `GuardError::Unavailable` when `DOCKER_HOST` has a value that does
/// not work, or the Docker socket does not exist.
/// Returns `GuardError::Unknown` for a kind it does not know.
pub fn evaluate(kind: &str, substrate: &dyn Substrate) -> Result<Decision, GuardError> {
    match kind {
        "none" => Ok(Decision::Noop),
        "docker" => {
            if substrate.kubernetes_detected() {
                return Err(GuardError::Refused(
                    "CLOACINA_FLEET_ACTUATOR=docker but Kubernetes was detected \
                     (KUBERNETES_SERVICE_HOST / service-account token mount). Refusing to \
                     scale Docker containers on a cluster substrate — set the actuator to \
                     'kubernetes' (CLOACI-T-0814) or 'none'."
                        .to_string(),
                ));
            }
            substrate
                .docker_endpoint()
                .map(Decision::Docker)
                .map_err(|e| {
                    GuardError::Unavailable(format!("CLOACINA_FLEET_ACTUATOR=docker: {e}"))
                })
        }
        "kubernetes" => {
            if !substrate.kubernetes_detected() {
                Err(GuardError::Refused(
                    "CLOACINA_FLEET_ACTUATOR=kubernetes but not running in-cluster \
                     (no KUBERNETES_SERVICE_HOST / service-account token mount). The \
                     Kubernetes actuator needs in-cluster credentials and refuses to start \
                     otherwise — run the server as a pod, or set the actuator to 'none'."
                        .to_string(),
                ))
            } else {
                Ok(Decision::Kubernetes)
            }
        }
        other => Err(GuardError::Unknown(other.to_string())),
    }
}

/// Reads the actuator kind that the operator selected
/// (`CLOACINA_FLEET_ACTUATOR`). The default is `"none"` (actuation off) when
/// the variable has no value or is empty.
pub fn actuator_kind_from_env() -> String {
    actuator_kind_from(std::env::var("CLOACINA_FLEET_ACTUATOR").ok())
}

/// The actuator kind from the raw `CLOACINA_FLEET_ACTUATOR` value.
fn actuator_kind_from(raw: Option<String>) -> String {
    raw.map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "none".to_string())
}

/// The warning that the server logs at start when the Docker actuator runs
/// with more than one tenant (CLOACINA-T-1133). `tenants` counts each tenant,
/// `public` included. The Docker actuator is for one user only. The
/// containers of all tenants share one Docker host and one network. There are
/// no namespaces, no network policies and no hardened pods. `None` for each
/// other actuator, or for one tenant.
pub fn docker_single_user_warning(kind: &str, tenants: usize) -> Option<String> {
    if kind != "docker" || tenants <= 1 {
        return None;
    }
    Some(format!(
        "the Docker fleet actuator is for one user only, and this server has {tenants} tenants: \
         every tenant's containers share one Docker host and one network, with no namespaces, \
         no network policies and no hardened pods. Use the Kubernetes actuator for several \
         teams on one server."
    ))
}

/// Builds the actuator for `kind`, and checks it against `substrate` (fail
/// closed). On `Ok`, the server continues. On `Err`, the caller MUST refuse to
/// start.
///
/// The actuator uses `database` to mint the agent keys of each tenant.
/// `compilers` turns on the compilers of each tenant (CLOACINA-T-1034).
/// `agent_log_format` is the log format of the agents that the actuator
/// starts (CLOACINA-T-1101). The actuator sends `key_notice` after it revokes
/// agent keys (CLOACINA-T-1083).
///
/// # Errors
///
/// Returns the `GuardError` of [`evaluate`]. Returns
/// `GuardError::Unavailable` when the constructor of the actuator fails, or
/// when the actuator cannot read the identity of the deployment.
pub async fn build_actuator(
    kind: &str,
    substrate: &dyn Substrate,
    database: Database,
    compilers: Option<super::compiler::CompilerSettings>,
    agent_log_format: cloacina::task_logs::LogFormat,
    key_notice: Option<Arc<dyn super::KeyRevocationNotice>>,
) -> Result<Arc<dyn FleetActuator>, GuardError> {
    let db_docker = database.clone();
    let compilers_docker = compilers.clone();
    let notice_docker = key_notice.clone();
    build_actuator_with(
        kind,
        substrate,
        move |endpoint| async move {
            let deployment = deployment_identity(&db_docker).await?;
            DockerActuator::from_env(
                &endpoint,
                &deployment,
                db_docker,
                compilers_docker,
                agent_log_format,
                notice_docker,
            )
            .map(|a| Arc::new(a) as Arc<dyn FleetActuator>)
        },
        move || async move {
            let deployment = deployment_identity(&database).await?;
            KubernetesActuator::from_env(
                &deployment,
                database,
                compilers,
                agent_log_format,
                key_notice,
            )
            .map(|a| Arc::new(a) as Arc<dyn FleetActuator>)
        },
    )
    .await
}

/// [`build_actuator`] with the constructors of each substrate as arguments.
///
/// The real Kubernetes and Docker clients need the real host (a cluster or a
/// daemon), so a unit test cannot build them. With this seam, tests give mock
/// constructors. Then they check the *wiring*: a checked `kubernetes` or
/// `docker` decision goes to the actuator of that kind and returns it. The
/// Docker constructor gets the daemon address of the check. Production
/// calls [`build_actuator`] with the real constructors.
///
/// # Errors
///
/// Returns the `GuardError` of [`evaluate`]. Returns
/// `GuardError::Unavailable` when the constructor of the substrate fails.
pub async fn build_actuator_with<D, F, K, G>(
    kind: &str,
    substrate: &dyn Substrate,
    build_docker: D,
    build_kubernetes: K,
) -> Result<Arc<dyn FleetActuator>, GuardError>
where
    D: FnOnce(DockerEndpoint) -> F,
    F: Future<Output = Result<Arc<dyn FleetActuator>, ActuatorError>>,
    K: FnOnce() -> G,
    G: Future<Output = Result<Arc<dyn FleetActuator>, ActuatorError>>,
{
    match evaluate(kind, substrate)? {
        Decision::Noop => Ok(Arc::new(NoopActuator)),
        Decision::Docker(endpoint) => build_docker(endpoint)
            .await
            .map_err(|e| GuardError::Unavailable(e.to_string())),
        Decision::Kubernetes => build_kubernetes()
            .await
            .map_err(|e| GuardError::Unavailable(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeSubstrate {
        k8s: bool,
        docker: bool,
    }

    impl Substrate for FakeSubstrate {
        fn kubernetes_detected(&self) -> bool {
            self.k8s
        }
        fn docker_endpoint(&self) -> Result<DockerEndpoint, String> {
            if self.docker {
                Ok(endpoint())
            } else {
                Err("no daemon".to_string())
            }
        }
    }

    fn endpoint() -> DockerEndpoint {
        DockerEndpoint::Tcp("192.0.2.10:2375".to_string())
    }

    #[test]
    fn none_is_noop() {
        let s = FakeSubstrate {
            k8s: false,
            docker: false,
        };
        assert_eq!(evaluate("none", &s).unwrap(), Decision::Noop);
    }

    #[test]
    fn docker_with_kubernetes_refuses() {
        // Even with a Docker socket present, K8s detection must win (fail-closed).
        let s = FakeSubstrate {
            k8s: true,
            docker: true,
        };
        let err = evaluate("docker", &s).unwrap_err();
        assert!(matches!(err, GuardError::Refused(_)), "got {err:?}");
    }

    #[test]
    fn docker_with_socket_and_no_k8s_builds() {
        let s = FakeSubstrate {
            k8s: false,
            docker: true,
        };
        assert_eq!(
            evaluate("docker", &s).unwrap(),
            Decision::Docker(endpoint())
        );
    }

    #[test]
    fn docker_without_socket_is_unavailable() {
        let s = FakeSubstrate {
            k8s: false,
            docker: false,
        };
        let err = evaluate("docker", &s).unwrap_err();
        assert!(matches!(err, GuardError::Unavailable(_)), "got {err:?}");
    }

    #[test]
    fn kubernetes_not_in_cluster_refuses() {
        let s = FakeSubstrate {
            k8s: false,
            docker: true,
        };
        let err = evaluate("kubernetes", &s).unwrap_err();
        assert!(matches!(err, GuardError::Refused(_)), "got {err:?}");
    }

    #[test]
    fn kubernetes_in_cluster_is_kubernetes() {
        // In-cluster + kubernetes selected → build the K8s actuator (CLOACINA-T-0814).
        let s = FakeSubstrate {
            k8s: true,
            docker: false,
        };
        assert_eq!(evaluate("kubernetes", &s).unwrap(), Decision::Kubernetes);
    }

    #[test]
    fn unknown_value_errors() {
        let s = FakeSubstrate {
            k8s: false,
            docker: true,
        };
        let err = evaluate("podman", &s).unwrap_err();
        assert!(matches!(err, GuardError::Unknown(_)), "got {err:?}");
    }

    /// A stand-in actuator. With its `kind()`, the wiring tests check *which*
    /// constructor `build_actuator_with` called.
    struct TaggedActuator(&'static str);

    #[async_trait::async_trait]
    impl FleetActuator for TaggedActuator {
        async fn reconcile(
            &self,
            _tenant_id: &str,
            desired: u32,
        ) -> Result<super::super::ReconcileOutcome, ActuatorError> {
            Ok(super::super::ReconcileOutcome {
                spawned: 0,
                stopped: 0,
                running: desired,
            })
        }
        fn kind(&self) -> &'static str {
            self.0
        }
    }

    async fn never_docker(_: DockerEndpoint) -> Result<Arc<dyn FleetActuator>, ActuatorError> {
        panic!("docker constructor must not be called");
    }
    async fn never_kube() -> Result<Arc<dyn FleetActuator>, ActuatorError> {
        panic!("kubernetes constructor must not be called");
    }

    #[tokio::test]
    async fn build_routes_kubernetes_when_in_cluster() {
        // Mock the kube-client construction so no real cluster is needed; assert
        // the validated `kubernetes` decision routes to (and returns) it.
        let s = FakeSubstrate {
            k8s: true,
            docker: false,
        };
        let actuator = build_actuator_with("kubernetes", &s, never_docker, || async {
            Ok(Arc::new(TaggedActuator("kubernetes")) as Arc<dyn FleetActuator>)
        })
        .await
        .expect("kubernetes in-cluster should build");
        assert_eq!(actuator.kind(), "kubernetes");
    }

    /// CLOACINA-T-1760: the client gets the daemon address of the check.
    #[tokio::test]
    async fn build_gives_docker_the_checked_daemon() {
        let s = FakeSubstrate {
            k8s: false,
            docker: true,
        };
        let actuator = build_actuator_with(
            "docker",
            &s,
            |given| async move {
                assert_eq!(given, endpoint());
                Ok(Arc::new(TaggedActuator("docker")) as Arc<dyn FleetActuator>)
            },
            never_kube,
        )
        .await
        .expect("docker with a daemon builds");
        assert_eq!(actuator.kind(), "docker");
    }

    #[tokio::test]
    async fn build_refuses_kubernetes_when_not_in_cluster() {
        // Fail-closed: neither constructor runs; the guard refuses before build.
        let s = FakeSubstrate {
            k8s: false,
            docker: true,
        };
        // `build_actuator_with`'s Ok type (Arc<dyn FleetActuator>) isn't Debug,
        // so match rather than unwrap_err.
        match build_actuator_with("kubernetes", &s, never_docker, never_kube).await {
            Err(GuardError::Refused(_)) => {}
            other => panic!("expected Refused, got {:?}", other.err()),
        }
    }

    #[tokio::test]
    async fn build_surfaces_kube_construction_failure_as_unavailable() {
        // An in-cluster decision whose client construction fails must become a
        // fatal Unavailable (the server refuses to boot), not a silent noop.
        let s = FakeSubstrate {
            k8s: true,
            docker: false,
        };
        match build_actuator_with("kubernetes", &s, never_docker, || async {
            Err(ActuatorError::Substrate("no kubeconfig".into()))
        })
        .await
        {
            Err(GuardError::Unavailable(_)) => {}
            other => panic!("expected Unavailable, got {:?}", other.err()),
        }
    }

    #[tokio::test]
    async fn build_noop_constructs_neither() {
        let s = FakeSubstrate {
            k8s: false,
            docker: false,
        };
        let actuator = build_actuator_with("none", &s, never_docker, never_kube)
            .await
            .expect("none builds noop");
        assert_eq!(actuator.kind(), "none");
    }

    #[test]
    fn default_kind_is_none() {
        // An unset or empty value maps to "none".
        assert_eq!(actuator_kind_from(None), "none");
        assert_eq!(actuator_kind_from(Some("  ".into())), "none");
    }

    /// CLOACINA-T-1133: the Docker actuator with more than one tenant gets a
    /// warning that names the single-user rule. One tenant, or another actuator,
    /// gets no warning.
    #[test]
    fn docker_with_more_than_one_tenant_warns_of_the_single_user_rule() {
        let warning = docker_single_user_warning("docker", 2).expect("two tenants warn");
        assert!(warning.contains("for one user only"), "{warning}");
        assert!(warning.contains("2 tenants"), "{warning}");
        assert!(
            warning.contains("one Docker host and one network"),
            "{warning}"
        );

        assert_eq!(docker_single_user_warning("docker", 1), None);
        assert_eq!(docker_single_user_warning("docker", 0), None);
        assert_eq!(docker_single_user_warning("kubernetes", 5), None);
        assert_eq!(docker_single_user_warning("none", 5), None);
    }
}
