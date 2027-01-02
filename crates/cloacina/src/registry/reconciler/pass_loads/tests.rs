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

//! CLOACINA-T-1757: packages that subscribe to a trigger of each other, in
//! one pass. Each version goes through the registry, and the reconciler loads
//! it from its metadata document. SQLite, in memory.

use std::sync::Arc;

use super::super::{PackageLoadMode, ReconcileResult, ReconcilerConfig, RegistryReconciler};
use crate::Runtime;
use crate::dal::PackageBlobStore;
use crate::registry::workflow_registry::WorkflowRegistryImpl;

type Registry = WorkflowRegistryImpl<PackageBlobStore>;

pub(in crate::registry::reconciler) struct Server {
    pub(in crate::registry::reconciler) db: crate::database::Database,
    pub(in crate::registry::reconciler) reconciler: RegistryReconciler,
    runtime: Arc<Runtime>,
    dir: tempfile::TempDir,
}

impl Server {
    pub(in crate::registry::reconciler) async fn start() -> Self {
        Self::on(crate::database::test_database().await)
    }

    /// A server on a database that another one can use too.
    pub(in crate::registry::reconciler) fn on(db: crate::database::Database) -> Self {
        let (reconciler, runtime) = Self::reconciler(&db);
        Self {
            db,
            reconciler,
            runtime,
            dir: tempfile::TempDir::new().unwrap(),
        }
    }

    pub(in crate::registry::reconciler) fn registry(db: &crate::database::Database) -> Registry {
        Registry::new(PackageBlobStore::new(db.clone()), db.clone()).expect("registry")
    }

    fn reconciler(db: &crate::database::Database) -> (RegistryReconciler, Arc<Runtime>) {
        let config = ReconcilerConfig {
            package_load_mode: PackageLoadMode::MetadataOnly,
            ..ReconcilerConfig::default()
        };
        let runtime = Arc::new(Runtime::empty());
        let (_, stopped) = tokio::sync::watch::channel(false);
        let reconciler = RegistryReconciler::new(Arc::new(Self::registry(db)), config, stopped)
            .expect("reconciler")
            .with_runtime(runtime.clone())
            .with_cron_registrar(Arc::new(
                crate::runner::default_runner::cron_api::DalCronRegistrar::new(
                    db.clone(),
                    Arc::new(tokio::sync::Notify::new()),
                ),
            ));
        (reconciler, runtime)
    }

    pub(in crate::registry::reconciler) fn restart(&mut self) {
        (self.reconciler, self.runtime) = Self::reconciler(&self.db);
    }

    /// Stores a version as built. Its package and its workflow are `name`. It
    /// has the trigger `<name>_trigger`, and its workflow subscribes to
    /// `subscribes`.
    pub(in crate::registry::reconciler) async fn publish(
        &self,
        name: &str,
        version: &str,
        subscribes: &[&str],
    ) {
        let trigger = serde_json::json!({
            "name": format!("{name}_trigger"),
            "workflow_name": name,
            "package_name": name,
            "poll_interval": "60s",
        });
        let id = self.upload(name, version).await;
        self.build(id, name, subscribes, serde_json::json!([trigger]))
            .await;
    }

    /// Registers a version. No server sees it before its build.
    pub(in crate::registry::reconciler) async fn upload(
        &self,
        name: &str,
        version: &str,
    ) -> uuid::Uuid {
        let source = self.dir.path().join(format!("{name}-{version}"));
        std::fs::create_dir_all(source.join("workflow").join(name)).unwrap();
        std::fs::write(
            source.join("package.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"{version}\"\n\
                 interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
                 extension = \"cloacina\"\n\n[metadata]\nworkflow_name = \"{name}\"\n\
                 language = \"python\"\nentry_module = \"{name}.tasks\"\n"
            ),
        )
        .unwrap();
        let archive = source.with_extension("cloacina");
        fidius_core::package::pack_package(&source, Some(&archive)).unwrap();
        Self::registry(&self.db)
            .register_workflow_package(std::fs::read(&archive).unwrap())
            .await
            .expect("register the package")
    }

    /// Records the build of a version, with the `triggers` of its document.
    pub(in crate::registry::reconciler) async fn build(
        &self,
        id: uuid::Uuid,
        name: &str,
        subscribes: &[&str],
        triggers: serde_json::Value,
    ) {
        let document = serde_json::from_value(serde_json::json!({
            "format_version": crate::registry::PACKAGE_DESCRIPTION_VERSION,
            "language": "python",
            "described_by": "test",
            "package_name": name,
            "workflow_name": name,
            "tasks": [{
                "index": 0,
                "id": "only",
                "namespaced_id_template": format!("{{tenant}}::{name}::{name}::only"),
                "dependencies": [],
                "trigger_rules": { "type": "Always" },
                "retry_policy": crate::retry::RetryPolicy::default(),
            }],
            "workflow_triggers": subscribes,
            "triggers": triggers,
        }))
        .expect("document");

        let registry = Self::registry(&self.db);
        registry.claim_next_build().await.expect("claim");
        registry
            .mark_build_success_described(
                id,
                Vec::new(),
                &document,
                Default::default(),
                Vec::new(),
                Vec::new(),
            )
            .await
            .expect("record the build");
    }

    pub(in crate::registry::reconciler) async fn pass(&self) -> ReconcileResult {
        self.reconciler.reconcile().await.expect("reconcile")
    }

    /// The versions in service, as `name version`. The runtime has the
    /// workflow of each one, from that version.
    pub(in crate::registry::reconciler) async fn in_service(&self) -> Vec<String> {
        let mut names = Vec::new();
        for state in self.reconciler.loaded_packages.read().await.values() {
            let name = &state.metadata.package_name;
            let (_, version) = self.runtime.workflow_with_version(name).expect("workflow");
            assert_eq!(
                version.map(|v| v.package_id),
                Some(state.metadata.id),
                "{name}"
            );
            names.push(format!("{name} {}", state.metadata.version));
        }
        assert_eq!(self.runtime.workflow_names().len(), names.len());
        names.sort();
        names
    }
}

/// Two uploads that one pass gets: each order ends with the two new versions
/// in service.
#[tokio::test]
async fn a_subscriber_and_its_publisher_load_in_each_order() {
    for order in [["publisher", "subscriber"], ["subscriber", "publisher"]] {
        let server = Server::start().await;
        for version in ["1.0.0", "2.0.0"] {
            for name in order {
                let subscribes: &[&str] = match name {
                    "subscriber" => &["publisher_trigger"],
                    _ => &[],
                };
                server.publish(name, version, subscribes).await;
            }
            let result = server.pass().await;
            assert_eq!(result.packages_failed, vec![], "{order:?}");
            assert_eq!(
                server.in_service().await,
                [
                    format!("publisher {version}"),
                    format!("subscriber {version}")
                ],
                "{order:?}"
            );
        }
    }
}

/// A subscriber to a trigger that no package has fails, and its package goes
/// back. The passes after it do not try the version again. A second package
/// that waits for the failed one gets the trigger of the earlier version.
#[tokio::test]
async fn a_subscriber_to_an_unknown_trigger_fails_and_goes_back() {
    let server = Server::start().await;
    server.publish("first", "1.0.0", &[]).await;
    server.publish("second", "1.0.0", &["first_trigger"]).await;
    server.pass().await;

    server.publish("second", "2.0.0", &["first_trigger"]).await;
    server.publish("first", "2.0.0", &["nobody"]).await;
    let result = server.pass().await;
    assert_eq!(result.packages_failed.len(), 1);
    let reason = &result.packages_failed[0].1;
    assert!(
        reason.contains(
            "Package first v2.0.0 declares `#[workflow(triggers = [...])]` referencing \
             trigger(s) not registered in this runtime: [\"nobody\"]. Ensure the package \
             declaring those triggers is loaded first, or remove the typo."
        ),
        "{reason}"
    );
    assert_eq!(server.in_service().await, ["first 1.0.0", "second 2.0.0"]);

    let next = server.pass().await;
    assert!(!next.has_changes() && !next.has_failures());
}

/// Two packages that subscribe to each other load in one pass, also after a
/// restart. When one of them also misses a trigger that no package has, the
/// two fail, and nothing of them stays.
#[tokio::test]
async fn packages_that_subscribe_to_each_other_load_together() {
    let mut server = Server::start().await;
    server.publish("left", "1.0.0", &["right_trigger"]).await;
    server.publish("right", "1.0.0", &["left_trigger"]).await;
    for _ in 0..2 {
        assert_eq!(server.pass().await.packages_failed, vec![]);
        assert_eq!(server.in_service().await, ["left 1.0.0", "right 1.0.0"]);
        server.restart();
    }

    let server = Server::start().await;
    server.publish("left", "1.0.0", &["right_trigger"]).await;
    server
        .publish("right", "1.0.0", &["left_trigger", "nobody"])
        .await;
    assert_eq!(server.pass().await.packages_failed.len(), 2);
    assert!(server.in_service().await.is_empty());
    assert!(server.runtime.trigger_names().is_empty());
    assert!(server.runtime.task_namespaces().is_empty());
}
