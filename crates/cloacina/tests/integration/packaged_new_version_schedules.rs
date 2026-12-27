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

//! A new version of a Rust package keeps the schedules of its triggers
//! (CLOACINA-T-1631), on SQLite, in process.
//!
//! The fixture `examples/fixtures/trigger-only-rust` has one cron trigger and
//! two poll triggers. It is built here with `cargo build`. Each version is
//! registered and marked built in the registry, and one pass of the
//! reconciler unloads the old version and loads the new one, as after an
//! upload.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use cloacina::dal::UnifiedRegistryStorage;
use cloacina::registry::CronWorkflowRegistrar;
use cloacina::registry::reconciler::{ReconcilerConfig, RegistryReconciler};
use cloacina::registry::traits::WorkflowRegistry;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use cloacina::{Database, Runtime};

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/fixtures/trigger-only-rust")
}

/// Build the fixture once per test process and give the path of its library.
fn fixture_library() -> &'static Path {
    static LIBRARY: OnceLock<PathBuf> = OnceLock::new();
    LIBRARY.get_or_init(|| {
        let dir = fixture_dir();
        let target = dir.join("target");
        let status = std::process::Command::new(env!("CARGO"))
            .arg("build")
            .current_dir(&dir)
            .env("CARGO_TARGET_DIR", &target)
            .status()
            .expect("start cargo build of the trigger-only-rust fixture");
        assert!(status.success(), "the trigger-only-rust fixture builds");
        let ext = if cfg!(target_os = "macos") {
            "dylib"
        } else {
            "so"
        };
        let path = target
            .join("debug")
            .join(format!("libtrigger_only_rust.{ext}"));
        assert!(path.exists(), "built library at {}", path.display());
        path
    })
}

/// The source package of the fixture at this version, as an upload sends it.
fn fixture_archive(version: &str) -> Vec<u8> {
    let temp_dir = tempfile::TempDir::new().expect("tempdir");
    let source = temp_dir.path().join("trigger-only-rust");
    std::fs::create_dir_all(source.join("src")).expect("source folder");
    std::fs::copy(fixture_dir().join("Cargo.toml"), source.join("Cargo.toml")).expect("manifest");
    std::fs::copy(fixture_dir().join("src/lib.rs"), source.join("src/lib.rs")).expect("source");
    std::fs::write(
        source.join("package.toml"),
        format!(
            r#"[package]
name = "trigger-only-rust"
version = "{version}"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
language = "rust"
description = "Primitive-only fixture: triggers only"
"#
        ),
    )
    .expect("package.toml");
    let archive = temp_dir.path().join("trigger-only-rust.cloacina");
    fidius_core::package::pack_package(&source, Some(&archive)).expect("pack the fixture");
    std::fs::read(&archive).expect("read the archive")
}

/// The schedules that exist now: what a schedule fires, by its id.
#[derive(Default)]
struct Schedules {
    live: Mutex<BTreeMap<String, String>>,
}

impl Schedules {
    fn add(&self, what: String) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        self.live.lock().unwrap().insert(id.clone(), what);
        id
    }

    /// What each schedule fires, in order.
    fn now(&self) -> Vec<String> {
        let mut live: Vec<String> = self.live.lock().unwrap().values().cloned().collect();
        live.sort();
        live
    }

    fn ids(&self) -> Vec<String> {
        self.live.lock().unwrap().keys().cloned().collect()
    }
}

#[async_trait::async_trait]
impl CronWorkflowRegistrar for Schedules {
    async fn register_cron_workflow(
        &self,
        workflow_name: &str,
        cron_expression: &str,
        _timezone: &str,
    ) -> Result<String, String> {
        Ok(self.add(format!("cron {workflow_name} {cron_expression}")))
    }

    async fn unregister_cron_workflow(&self, schedule_id: &str) -> Result<(), String> {
        self.live.lock().unwrap().remove(schedule_id);
        Ok(())
    }

    async fn existing_schedule_ids(&self) -> Result<std::collections::HashSet<String>, String> {
        Ok(self.ids().into_iter().collect())
    }

    async fn register_poll_trigger(
        &self,
        trigger_name: &str,
        workflow_name: &str,
        _poll_interval_ms: i32,
        _allow_concurrent: bool,
    ) -> Result<String, String> {
        Ok(self.add(format!("poll {workflow_name} {trigger_name}")))
    }
}

#[tokio::test]
async fn sqlite_a_new_version_of_a_rust_package_keeps_its_schedules() {
    let dylib = std::fs::read(fixture_library()).expect("read the library");
    let db_dir = tempfile::TempDir::new().expect("tempdir");
    let url = format!("sqlite://{}", db_dir.path().join("versions.db").display());
    let db = Database::new(&url, "", 5);
    db.run_migrations().await.expect("migrations");

    let runtime = Arc::new(Runtime::empty());
    let reader: Arc<dyn WorkflowRegistry> = Arc::new(
        WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db.clone())
            .expect("registry"),
    );
    let schedules = Arc::new(Schedules::default());
    let (_stop, stopped) = tokio::sync::watch::channel(false);
    let reconciler = RegistryReconciler::new(
        reader,
        ReconcilerConfig {
            default_tenant_id: "public".to_string(),
            ..ReconcilerConfig::default()
        },
        stopped,
    )
    .expect("reconciler")
    .with_runtime(runtime.clone())
    .with_cron_registrar(schedules.clone());

    let expected = vec![
        "cron trigger_only_cron_workflow */10 * * * * *".to_string(),
        "poll trigger_only_custom_workflow trigger_only_count".to_string(),
        "poll trigger_only_custom_workflow trigger_only_custom".to_string(),
    ];
    let mut ids_of_last_version = Vec::new();
    for version in ["0.1.0", "0.2.0", "0.3.0"] {
        let mut writer =
            WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db.clone())
                .expect("registry");
        let package_id = writer
            .register_workflow_package(fixture_archive(version))
            .await
            .expect("register the package");
        writer.claim_next_build().await.expect("claim the build");
        writer
            .mark_build_success(package_id, dylib.clone())
            .await
            .expect("mark the package built");

        let pass = reconciler.reconcile().await.expect("reconcile");
        assert!(
            pass.packages_failed.is_empty(),
            "version {version}: {:?}",
            pass.packages_failed
        );
        assert_eq!(pass.packages_loaded, vec![package_id], "version {version}");
        assert_eq!(
            schedules.now(),
            expected,
            "the schedules of version {version}"
        );

        // The schedules are new ones: the unload removed those of the version before.
        let ids = schedules.ids();
        assert!(
            ids.iter().all(|id| !ids_of_last_version.contains(id)),
            "version {version} has a schedule of the version before"
        );
        ids_of_last_version = ids;

        // The runtime polls the library of this version.
        for name in ["trigger_only_count", "trigger_only_custom"] {
            assert!(
                runtime.get_trigger(name).is_some(),
                "the poll trigger {name} of version {version} in the runtime"
            );
        }
    }
}
