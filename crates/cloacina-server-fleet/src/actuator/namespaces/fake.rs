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

//! A fake cluster and fake records for the tests of the actuator: a test needs
//! no Kubernetes API and no database.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use super::*;

/// One namespace of the fake cluster.
#[derive(Debug, Clone, Default)]
pub struct FakeNamespace {
    pub deployment: Option<String>,
    pub managed: bool,
    /// Goes up at each change.
    pub version: u32,
    /// The key that the agent Deployment names.
    pub agent_key: Option<String>,
    /// The package ids of the build Jobs.
    pub builds: Vec<Uuid>,
}

/// The namespaces of one cluster. Two deployments can share it.
#[derive(Default)]
pub struct FakeCluster {
    pub namespaces: Mutex<BTreeMap<String, FakeNamespace>>,
    /// A different server that takes each namespace between the read and the
    /// write of this one: its identity.
    pub rival: Mutex<Option<String>>,
    pub refuse_read: bool,
}

impl FakeCluster {
    /// A cluster with one namespace, as a server of version 0.15.0 leaves it.
    pub fn with_unlabelled(name: &str, agent_key: Option<&str>, builds: Vec<Uuid>) -> Self {
        let cluster = Self::default();
        cluster.namespaces.lock().unwrap().insert(
            name.to_string(),
            FakeNamespace {
                managed: true,
                agent_key: agent_key.map(str::to_string),
                builds,
                ..Default::default()
            },
        );
        cluster
    }

    /// The names of the namespaces.
    pub fn names(&self) -> Vec<String> {
        self.namespaces.lock().unwrap().keys().cloned().collect()
    }

    /// The deployment that the label of a namespace names.
    pub fn owner_of(&self, name: &str) -> Option<String> {
        self.namespaces.lock().unwrap()[name].deployment.clone()
    }

    fn rival_writes(&self, name: &str) {
        if let Some(rival) = self.rival.lock().unwrap().take() {
            self.write(name, &rival);
        }
    }

    fn write(&self, name: &str, deployment: &str) {
        let mut all = self.namespaces.lock().unwrap();
        let ns = all.entry(name.to_string()).or_default();
        ns.deployment = Some(deployment.to_string());
        ns.managed = true;
        ns.version += 1;
    }
}

#[async_trait]
impl NamespaceOps for FakeCluster {
    async fn read_namespace(&self, name: &str) -> Result<Option<NamespaceMark>, ActuatorError> {
        let all = self.namespaces.lock().unwrap();
        Ok(all.get(name).map(|ns| NamespaceMark {
            deployment: ns.deployment.clone(),
            managed: ns.managed,
            version: ns.version.to_string(),
        }))
    }
    async fn create_namespace(&self, name: &str, deployment: &str) -> Result<bool, ActuatorError> {
        self.rival_writes(name);
        if self.namespaces.lock().unwrap().contains_key(name) {
            return Ok(false);
        }
        self.write(name, deployment);
        Ok(true)
    }
    async fn mark_namespace(
        &self,
        name: &str,
        deployment: &str,
        version: &str,
    ) -> Result<bool, ActuatorError> {
        self.rival_writes(name);
        if self.namespaces.lock().unwrap()[name].version.to_string() != version {
            return Ok(false);
        }
        self.write(name, deployment);
        Ok(true)
    }
    async fn agent_key(&self, name: &str) -> Result<Option<String>, ActuatorError> {
        Ok(self.namespaces.lock().unwrap()[name].agent_key.clone())
    }
    async fn package_builds(&self, name: &str) -> Result<Vec<Uuid>, ActuatorError> {
        Ok(self.namespaces.lock().unwrap()[name].builds.clone())
    }
    async fn may_read_namespaces(&self) -> Result<bool, ActuatorError> {
        Ok(!self.refuse_read)
    }
}

/// The keys and the packages that one database has.
#[derive(Default)]
pub struct FakeRecords {
    pub keys: BTreeSet<String>,
    pub packages: BTreeSet<Uuid>,
}

#[async_trait]
impl OwnRecords for FakeRecords {
    async fn has_key(&self, _tenant_id: &str, key_id: &str) -> Result<bool, ActuatorError> {
        Ok(self.keys.contains(key_id))
    }
    async fn has_package(&self, _tenant_id: &str, id: Uuid) -> Result<bool, ActuatorError> {
        Ok(self.packages.contains(&id))
    }
}

/// The namespaces of `deployment` in `cluster`, with the default prefix and an
/// empty database.
pub fn namespaces_of(cluster: &Arc<FakeCluster>, deployment: &str) -> Arc<TenantNamespaces> {
    Arc::new(TenantNamespaces::new(
        DEFAULT_NAMESPACE_PREFIX,
        deployment,
        cluster.clone(),
        Arc::new(FakeRecords::default()),
    ))
}

/// The namespaces of the one deployment of a new cluster.
pub fn namespaces() -> Arc<TenantNamespaces> {
    namespaces_of(&Arc::new(FakeCluster::default()), "1-1")
}
