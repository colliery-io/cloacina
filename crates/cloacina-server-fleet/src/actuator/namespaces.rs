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

//! The owner of the namespace of a tenant (CLOACINA-T-1769).
//!
//! The name of the namespace comes from the name of the tenant, so two
//! deployments in one cluster can have the same one. The label
//! [`LABEL_DEPLOYMENT`] on the namespace names its owner: the identity of the
//! database ([`super::deployment::deployment_identity`]). The replicas of one
//! deployment share the database, so they are one owner. The Kubernetes
//! actuator changes nothing in the namespace of a different deployment.
//!
//! A server of version 0.15.0 or earlier writes no label. A namespace with no
//! label belongs to this deployment, unless something in it shows a different
//! one:
//! - the agent Deployment names a key that this database does not have;
//! - there are package builds, and this database has none of the packages.
//!
//! [`NamespaceOps`] holds the Kubernetes API, and [`OwnRecords`] holds the
//! database. Thus a unit test needs no cluster and no database.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use cloacina::database::Database;
use tracing::{info, warn};
use uuid::Uuid;

use super::ActuatorError;
use super::deployment::LABEL_DEPLOYMENT;
use super::docker::{DalKeyMinter, KeyMinter};
use super::kubernetes::namespace_in;

/// The setting for the start of the name of each tenant namespace.
pub const NAMESPACE_PREFIX_ENV: &str = "CLOACINA_FLEET_NAMESPACE_PREFIX";

/// The default of [`NAMESPACE_PREFIX_ENV`].
pub const DEFAULT_NAMESPACE_PREFIX: &str = "cloacina-tenant-";

/// The maximum length of a prefix. A namespace name has 63 characters at the
/// most, so the name of the tenant keeps 23 or more.
const PREFIX_MAX: usize = 40;

/// How many times [`TenantNamespaces::claim`] reads a namespace that changes
/// between the read and the write.
const CLAIM_TRIES: usize = 3;

/// The namespace prefix for a raw value of [`NAMESPACE_PREFIX_ENV`]. With no
/// value, it is [`DEFAULT_NAMESPACE_PREFIX`].
///
/// # Errors
///
/// Returns a message that names the setting when the prefix cannot start the
/// name of a namespace.
pub fn namespace_prefix_from(raw: Option<&str>) -> Result<String, String> {
    let Some(prefix) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(DEFAULT_NAMESPACE_PREFIX.to_string());
    };
    let valid = prefix.len() <= PREFIX_MAX
        && prefix.ends_with('-')
        && prefix.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && prefix
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !prefix.starts_with("kube-");
    if valid {
        Ok(prefix.to_string())
    } else {
        Err(format!(
            "{NAMESPACE_PREFIX_ENV}: '{prefix}' is not a namespace prefix. Use lower-case \
             letters, digits and '-', {PREFIX_MAX} characters or fewer. Start with a letter or a \
             digit, and end with '-'. Do not start with 'kube-'."
        ))
    }
}

/// [`namespace_prefix_from`] for the environment of the server.
///
/// # Errors
///
/// Returns the message of [`namespace_prefix_from`].
pub fn namespace_prefix_from_env() -> Result<String, String> {
    namespace_prefix_from(std::env::var(NAMESPACE_PREFIX_ENV).ok().as_deref())
}

/// The namespace prefix of this server. The start checks the setting, so the
/// default stands for a bad value only in a process that is not the server.
pub fn namespace_prefix() -> &'static str {
    static PREFIX: OnceLock<String> = OnceLock::new();
    PREFIX.get_or_init(|| {
        namespace_prefix_from_env().unwrap_or_else(|_| DEFAULT_NAMESPACE_PREFIX.to_string())
    })
}

/// A namespace, as the check of its owner reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceMark {
    /// The value of [`LABEL_DEPLOYMENT`].
    pub deployment: Option<String>,
    /// Whether the namespace has the label `cloacina.managed=true`. Each server
    /// version writes it.
    pub managed: bool,
    /// The `resourceVersion` of the read.
    pub version: String,
}

/// The Kubernetes API operations of the owner check.
#[async_trait]
pub trait NamespaceOps: Send + Sync {
    /// Reads a namespace. `None`: it does not exist.
    async fn read_namespace(&self, name: &str) -> Result<Option<NamespaceMark>, ActuatorError>;
    /// Makes a namespace of `deployment`. `Ok(false)`: it exists already.
    async fn create_namespace(&self, name: &str, deployment: &str) -> Result<bool, ActuatorError>;
    /// Writes the label of `deployment` on the namespace of the read
    /// `version`. `Ok(false)`: the namespace changed after the read, and the call
    /// wrote nothing.
    async fn mark_namespace(
        &self,
        name: &str,
        deployment: &str,
        version: &str,
    ) -> Result<bool, ActuatorError>;
    /// The id of the API key that the agent Deployment of the pool `default`
    /// names. `None`: there is no such Deployment, or it names no key.
    async fn agent_key(&self, name: &str) -> Result<Option<String>, ActuatorError>;
    /// The package ids of the build Jobs in the namespace.
    async fn package_builds(&self, name: &str) -> Result<Vec<Uuid>, ActuatorError>;
    /// Whether the identity of the server can read namespaces. It uses a
    /// SelfSubjectAccessReview.
    async fn may_read_namespaces(&self) -> Result<bool, ActuatorError>;
}

mod kube_api {
    //! [`NamespaceOps`] on the real Kubernetes API, with the client of the
    //! agent side.

    use async_trait::async_trait;
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::api::core::v1::Namespace;
    use kube::Api;
    use kube::api::{ListParams, Patch, PatchParams, PostParams};
    use uuid::Uuid;

    use super::super::ActuatorError;
    use super::super::compiler::LABEL_BUILD;
    use super::super::deployment::LABEL_DEPLOYMENT;
    use super::super::kubernetes::{KubeApiOps, KubeOps, LABEL_MANAGED, pool_deployment_name};
    use super::{NamespaceMark, NamespaceOps};

    /// The field manager of the label of the deployment. A server of an earlier
    /// version applies the namespace with the manager of the actuator and with no
    /// such label. With that manager as the owner of the label, Kubernetes would
    /// remove the label at that apply.
    const FIELD_MANAGER: &str = "cloacina-namespace-owner";

    fn failed(what: &str, e: impl std::fmt::Display) -> ActuatorError {
        ActuatorError::Substrate(format!("namespace {what} failed: {e}"))
    }

    /// `false` for a conflict: the object exists, or it changed.
    fn no_conflict<T>(what: &str, result: Result<T, kube::Error>) -> Result<bool, ActuatorError> {
        match result {
            Ok(_) => Ok(true),
            Err(kube::Error::Api(e)) if e.code == 409 => Ok(false),
            Err(e) => Err(failed(what, e)),
        }
    }

    #[async_trait]
    impl NamespaceOps for KubeApiOps {
        async fn read_namespace(&self, name: &str) -> Result<Option<NamespaceMark>, ActuatorError> {
            let found = Api::<Namespace>::all(self.client.clone())
                .get_opt(name)
                .await
                .map_err(|e| failed("read", e))?;
            Ok(found.map(|ns| {
                let labels = ns.metadata.labels.unwrap_or_default();
                NamespaceMark {
                    deployment: labels.get(LABEL_DEPLOYMENT).cloned(),
                    managed: labels.get(LABEL_MANAGED).is_some_and(|v| v == "true"),
                    version: ns.metadata.resource_version.unwrap_or_default(),
                }
            }))
        }

        async fn create_namespace(
            &self,
            name: &str,
            deployment: &str,
        ) -> Result<bool, ActuatorError> {
            let namespace: Namespace = serde_json::from_value(serde_json::json!({
                "metadata": {
                    "name": name,
                    "labels": { LABEL_MANAGED: "true", LABEL_DEPLOYMENT: deployment },
                }
            }))
            .map_err(|e| failed("manifest", e))?;
            let params = PostParams {
                field_manager: Some(FIELD_MANAGER.to_string()),
                ..Default::default()
            };
            let made = Api::<Namespace>::all(self.client.clone())
                .create(&params, &namespace)
                .await;
            no_conflict("create", made)
        }

        async fn mark_namespace(
            &self,
            name: &str,
            deployment: &str,
            version: &str,
        ) -> Result<bool, ActuatorError> {
            // With a `resourceVersion`, the API refuses the patch when the
            // namespace changed after the read.
            let patch = serde_json::json!({
                "metadata": {
                    "resourceVersion": version,
                    "labels": { LABEL_MANAGED: "true", LABEL_DEPLOYMENT: deployment },
                }
            });
            let params = PatchParams {
                field_manager: Some(FIELD_MANAGER.to_string()),
                ..Default::default()
            };
            let marked = Api::<Namespace>::all(self.client.clone())
                .patch(name, &params, &Patch::Merge(&patch))
                .await;
            no_conflict("label", marked)
        }

        async fn agent_key(&self, name: &str) -> Result<Option<String>, ActuatorError> {
            let deployment = pool_deployment_name(cloacina_api_types::DEFAULT_AGENT_POOL);
            Ok(self.deployment_keys(name, &deployment).await?.current)
        }

        async fn package_builds(&self, name: &str) -> Result<Vec<Uuid>, ActuatorError> {
            let jobs = Api::<Job>::namespaced(self.client.clone(), name)
                .list(&ListParams::default().labels(LABEL_BUILD))
                .await
                .map_err(|e| failed("build list", e))?;
            // A maintenance build has no package id.
            Ok(jobs
                .items
                .iter()
                .filter_map(|job| job.metadata.labels.as_ref()?.get(LABEL_BUILD)?.parse().ok())
                .collect())
        }

        async fn may_read_namespaces(&self) -> Result<bool, ActuatorError> {
            self.may("", "namespaces", "get").await
        }
    }
}

/// What the database of this deployment knows.
#[async_trait]
pub trait OwnRecords: Send + Sync {
    /// Whether the database has the key `key_id` of the tenant, also after a
    /// revoke of the key.
    async fn has_key(&self, tenant_id: &str, key_id: &str) -> Result<bool, ActuatorError>;
    /// Whether the tenant has the package `id`.
    async fn has_package(&self, tenant_id: &str, id: Uuid) -> Result<bool, ActuatorError>;
}

/// [`OwnRecords`] on the admin database.
pub struct DalRecords {
    database: Database,
}

impl DalRecords {
    /// Makes the records on the admin database.
    pub fn new(database: Database) -> Self {
        Self { database }
    }
}

#[async_trait]
impl OwnRecords for DalRecords {
    async fn has_key(&self, tenant_id: &str, key_id: &str) -> Result<bool, ActuatorError> {
        DalKeyMinter::new(self.database.clone())
            .has_key(tenant_id, key_id)
            .await
    }

    async fn has_package(&self, tenant_id: &str, id: Uuid) -> Result<bool, ActuatorError> {
        #[cfg(feature = "postgres")]
        return package_exists(&self.database, tenant_id, id)
            .await
            .map_err(|e| ActuatorError::Settings(format!("the packages were not read: {e}")));

        #[cfg(not(feature = "postgres"))]
        {
            let _ = (tenant_id, id);
            Ok(false)
        }
    }
}

/// Whether the schema of the tenant has the package `id`. A tenant that does
/// not exist has no package.
#[cfg(feature = "postgres")]
async fn package_exists(database: &Database, tenant_id: &str, id: Uuid) -> Result<bool, String> {
    use diesel::RunQueryDsl;
    use diesel::sql_types::{Bool, Text, Uuid as SqlUuid};

    #[derive(diesel::QueryableByName)]
    struct Found {
        #[diesel(sql_type = Bool)]
        found: bool,
    }

    // `public` has its rows in the schema of the admin connection.
    let table = if tenant_id == "public" {
        "workflow_packages".to_string()
    } else {
        let schema = cloacina::database::connection::validate_schema_name(tenant_id)
            .map_err(|e| e.to_string())?;
        format!("\"{schema}\".workflow_packages")
    };
    let conn = database
        .get_postgres_connection()
        .await
        .map_err(|e| e.to_string())?;
    conn.interact(move |conn| {
        let exists = diesel::sql_query("SELECT to_regclass($1) IS NOT NULL AS found")
            .bind::<Text, _>(&table)
            .get_result::<Found>(conn)?;
        if !exists.found {
            return Ok(false);
        }
        diesel::sql_query(format!(
            "SELECT EXISTS (SELECT 1 FROM {table} WHERE id = $1) AS found"
        ))
        .bind::<SqlUuid, _>(id)
        .get_result::<Found>(conn)
        .map(|row| row.found)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e: diesel::result::Error| e.to_string())
}

/// The owner of the namespace of a tenant.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Owner {
    /// The namespace does not exist.
    Absent,
    /// This deployment.
    Own,
    /// The namespace has no label of a deployment, and nothing in it shows a
    /// different one. `version`: its `resourceVersion`.
    Unmarked {
        /// The `resourceVersion` of the read.
        version: String,
    },
    /// A different deployment. The text is the reason for the operator.
    Other(String),
}

/// The tenant namespaces of this deployment.
pub struct TenantNamespaces {
    prefix: String,
    /// The identity of this deployment.
    deployment: String,
    ops: Arc<dyn NamespaceOps>,
    records: Arc<dyn OwnRecords>,
}

impl TenantNamespaces {
    /// Makes the namespaces of `deployment`, whose names start with `prefix`.
    pub fn new(
        prefix: &str,
        deployment: &str,
        ops: Arc<dyn NamespaceOps>,
        records: Arc<dyn OwnRecords>,
    ) -> Self {
        Self {
            prefix: prefix.to_string(),
            deployment: deployment.to_string(),
            ops,
            records,
        }
    }

    /// The name of the namespace of a tenant.
    pub fn name(&self, tenant_id: &str) -> String {
        namespace_in(&self.prefix, tenant_id)
    }

    /// The start check: the server must be able to read namespaces.
    ///
    /// # Errors
    ///
    /// Returns `ActuatorError::Substrate` when the access review fails, or when
    /// its answer is no.
    pub async fn check_access(&self) -> Result<(), ActuatorError> {
        if self.ops.may_read_namespaces().await? {
            return Ok(());
        }
        Err(ActuatorError::Substrate(
            "the server's ServiceAccount may not get namespaces, so the server cannot see \
             which deployment owns a tenant namespace. Grant the verb get on namespaces in a \
             ClusterRole bound to the server's ServiceAccount (the cloacina-server chart \
             renders it with fleet.actuator=kubernetes)"
                .to_string(),
        ))
    }

    /// Makes the namespace of the tenant a namespace of this deployment, and
    /// gives its name. It makes a namespace that does not exist, and writes its
    /// label on one that has none.
    ///
    /// # Errors
    ///
    /// Returns `ActuatorError::NamespaceTaken` when the namespace belongs to a
    /// different deployment. Returns a different error when a read or a write
    /// fails.
    pub async fn claim(&self, tenant_id: &str) -> Result<String, ActuatorError> {
        let name = self.name(tenant_id);
        for _ in 0..CLAIM_TRIES {
            let done = match self.owner(tenant_id, &name).await? {
                Owner::Own => return Ok(name),
                Owner::Other(reason) => return Err(ActuatorError::NamespaceTaken(reason)),
                Owner::Absent => self.ops.create_namespace(&name, &self.deployment).await?,
                Owner::Unmarked { version } => {
                    self.ops
                        .mark_namespace(&name, &self.deployment, &version)
                        .await?
                }
            };
            if done {
                info!(tenant = %tenant_id, namespace = %name, deployment = %self.deployment, "the tenant namespace belongs to this deployment now (kubernetes)");
                return Ok(name);
            }
        }
        Err(ActuatorError::Substrate(format!(
            "the namespace {name} changed during each of {CLAIM_TRIES} tries to write its label \
             {LABEL_DEPLOYMENT}"
        )))
    }

    /// Why this deployment cannot use the namespace of the tenant. `None`: it
    /// can. It writes nothing.
    ///
    /// # Errors
    ///
    /// Returns an error when a read fails.
    pub async fn refusal(&self, tenant_id: &str) -> Result<Option<String>, ActuatorError> {
        Ok(match self.owner(tenant_id, &self.name(tenant_id)).await? {
            Owner::Other(reason) => Some(reason),
            Owner::Absent | Owner::Own | Owner::Unmarked { .. } => None,
        })
    }

    /// The name of the namespace for a removal of `what`. `None` when it belongs
    /// to a different deployment: this server removes nothing there, and the log
    /// says why.
    ///
    /// # Errors
    ///
    /// Returns an error when a read fails.
    pub async fn for_removal(
        &self,
        tenant_id: &str,
        what: &str,
    ) -> Result<Option<String>, ActuatorError> {
        match self.refusal(tenant_id).await? {
            None => Ok(Some(self.name(tenant_id))),
            Some(reason) => {
                warn!(tenant = %tenant_id, reason = %reason, "nothing removed for {what} (kubernetes)");
                Ok(None)
            }
        }
    }

    async fn owner(&self, tenant_id: &str, name: &str) -> Result<Owner, ActuatorError> {
        let Some(mark) = self.ops.read_namespace(name).await? else {
            return Ok(Owner::Absent);
        };
        match mark.deployment {
            Some(d) if d == self.deployment => return Ok(Owner::Own),
            Some(d) => return Ok(Owner::Other(self.labelled_reason(name, &d))),
            None => {}
        }
        // The name of a namespace of the operator can start with a prefix that
        // the operator chose, and the agent policy denies traffic to each pod.
        if !mark.managed && self.prefix != DEFAULT_NAMESPACE_PREFIX {
            return Ok(Owner::Other(
                self.unlabelled_reason(name, "no cloacina server made it"),
            ));
        }
        let other = match self.ops.agent_key(name).await? {
            Some(key) => (!self.records.has_key(tenant_id, &key).await?).then(|| {
                format!(
                    "its agents have the key {key}, which is not in the database of this server"
                )
            }),
            None => self.unknown_builds(tenant_id, name).await?,
        };
        Ok(match other {
            Some(why) => Owner::Other(self.unlabelled_reason(name, &why)),
            None => Owner::Unmarked {
                version: mark.version,
            },
        })
    }

    /// The reason when the namespace has package builds, and this database has
    /// none of the packages.
    async fn unknown_builds(
        &self,
        tenant_id: &str,
        name: &str,
    ) -> Result<Option<String>, ActuatorError> {
        let builds = self.ops.package_builds(name).await?;
        for id in &builds {
            if self.records.has_package(tenant_id, *id).await? {
                return Ok(None);
            }
        }
        Ok(builds.first().map(|id| {
            format!("it builds the package {id}, which is not in the database of this server")
        }))
    }

    fn labelled_reason(&self, name: &str, other: &str) -> String {
        let own = &self.deployment;
        format!(
            "the namespace {name} belongs to a different deployment ({LABEL_DEPLOYMENT}={other}; \
             this server is {own}), so this server starts no agents and no builds in it. If two \
             deployments use this cluster, give one of them its own fleet.namespacePrefix. If \
             this server has the restored database of that deployment, run: kubectl label \
             namespace -l {LABEL_DEPLOYMENT}={other} {LABEL_DEPLOYMENT}={own} --overwrite"
        )
    }

    fn unlabelled_reason(&self, name: &str, why: &str) -> String {
        format!(
            "the namespace {name} has no label {LABEL_DEPLOYMENT}, and {why}. So this server \
             starts no agents and no builds in it. If two deployments use this cluster, give one \
             of them its own fleet.namespacePrefix. If the namespace is for this server, run: \
             kubectl label namespace {name} {LABEL_DEPLOYMENT}={}",
            self.deployment
        )
    }
}

#[cfg(test)]
pub(super) mod fake;
#[cfg(test)]
mod tests;
