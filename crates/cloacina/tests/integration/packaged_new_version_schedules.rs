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
//!
//! CLOACINA-T-1664: when the load of a new version fails, the same pass goes
//! back to the version before it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use cloacina::dal::UnifiedRegistryStorage;
use cloacina::registry::CronWorkflowRegistrar;
use cloacina::registry::reconciler::{ReconcilerConfig, RegistryReconciler};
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
    /// The schedules whose fires since an unload are kept.
    kept_since_unload: Mutex<Vec<String>>,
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

    async fn keep_fires_since(
        &self,
        schedule_id: &str,
        _since: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), String> {
        let what = self.live.lock().unwrap().get(schedule_id).cloned();
        self.kept_since_unload.lock().unwrap().extend(what);
        Ok(())
    }
}

/// A registry on SQLite, and a reconciler that loads in the process.
struct Server {
    db: Database,
    runtime: Arc<Runtime>,
    schedules: Arc<Schedules>,
    reconciler: RegistryReconciler,
    _db_dir: tempfile::TempDir,
    _stop: tokio::sync::watch::Sender<bool>,
}

impl Server {
    async fn start() -> Self {
        let db_dir = tempfile::TempDir::new().expect("tempdir");
        let url = format!("sqlite://{}", db_dir.path().join("versions.db").display());
        let db = Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");

        let runtime = Arc::new(Runtime::empty());
        let schedules = Arc::new(Schedules::default());
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let reconciler = RegistryReconciler::new(
            Arc::new(self::registry(&db)),
            ReconcilerConfig {
                default_tenant_id: "public".to_string(),
                ..ReconcilerConfig::default()
            },
            stopped,
        )
        .expect("reconciler")
        .with_runtime(runtime.clone())
        .with_cron_registrar(schedules.clone());
        Self {
            db,
            runtime,
            schedules,
            reconciler,
            _db_dir: db_dir,
            _stop: stop,
        }
    }

    /// Stores `version` of the fixture as built, with `library`, as after an
    /// upload and its build. Returns the id of its row.
    async fn publish(&self, version: &str, library: Vec<u8>) -> uuid::Uuid {
        let mut writer = registry(&self.db);
        let package_id = writer
            .register_workflow_package(fixture_archive(version))
            .await
            .expect("register the package");
        writer.claim_next_build().await.expect("claim the build");
        writer
            .mark_build_success(package_id, library)
            .await
            .expect("mark the package built");
        package_id
    }

    /// Each stored version of the fixture, oldest first: its version, its
    /// state and the reason on its row.
    async fn versions(&self) -> Vec<(String, &'static str, Option<String>)> {
        let mut versions = registry(&self.db)
            .list_package_versions("trigger-only-rust")
            .await
            .expect("list the versions");
        versions.reverse();
        versions
            .into_iter()
            .map(|v| {
                let state = if v.active {
                    "active"
                } else if v.superseded {
                    "superseded"
                } else {
                    "live"
                };
                (v.version, state, v.build_error)
            })
            .collect()
    }

    /// Asserts that `version` of the fixture is the one loaded version, with
    /// its schedules and its poll triggers.
    async fn assert_in_service(&self, version: &str, when: &str) {
        assert_eq!(
            self.loaded().await,
            vec![format!("trigger-only-rust {version}")],
            "{when}"
        );
        assert_eq!(self.schedules.now(), fixture_schedules(), "{when}");
        for name in ["trigger_only_count", "trigger_only_custom"] {
            assert!(
                self.runtime.get_trigger(name).is_some(),
                "the poll trigger {name} in the runtime, {when}"
            );
        }
    }

    /// The packages that the reconciler holds loaded, as `name version`.
    async fn loaded(&self) -> Vec<String> {
        let status = self.reconciler.get_status().await;
        status
            .package_details
            .iter()
            .map(|d| format!("{} {}", d.package_name, d.version))
            .collect()
    }
}

fn registry(db: &Database) -> WorkflowRegistryImpl<UnifiedRegistryStorage> {
    WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db.clone())
        .expect("registry")
}

/// The schedules of the fixture.
fn fixture_schedules() -> Vec<String> {
    vec![
        "cron trigger_only_cron_workflow */10 * * * * *".to_string(),
        "poll trigger_only_custom_workflow trigger_only_count".to_string(),
        "poll trigger_only_custom_workflow trigger_only_custom".to_string(),
    ]
}

#[tokio::test]
async fn sqlite_a_new_version_of_a_rust_package_keeps_its_schedules() {
    let dylib = std::fs::read(fixture_library()).expect("read the library");
    let server = Server::start().await;
    let (runtime, schedules) = (&server.runtime, &server.schedules);

    let expected = fixture_schedules();
    let mut ids_of_last_version = Vec::new();
    for version in ["0.1.0", "0.2.0", "0.3.0"] {
        let package_id = server.publish(version, dylib.clone()).await;

        let pass = server.reconciler.reconcile().await.expect("reconcile");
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

/// CLOACINA-T-1664: a failed load between two good versions. The pass that
/// fails the load of the new version goes back to the version before it: the
/// registry has it active again, and its triggers and its schedules are back.
/// The version that failed is retired, with the reason.
#[tokio::test]
async fn sqlite_a_rust_version_that_fails_to_load_goes_back_to_the_earlier_one() {
    let dylib = std::fs::read(fixture_library()).expect("read the library");
    let server = Server::start().await;

    let first = server.publish("0.1.0", dylib.clone()).await;
    let pass = server.reconciler.reconcile().await.expect("reconcile");
    assert_eq!(pass.packages_loaded, vec![first]);

    // The library of 0.2.0 is not a library: the load fails at its first step.
    let broken = server.publish("0.2.0", b"not a library".to_vec()).await;
    let pass = server.reconciler.reconcile().await.expect("reconcile");
    assert_eq!(
        pass.packages_failed
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<_>>(),
        vec![broken],
        "the load of 0.2.0 fails"
    );
    assert_eq!(pass.packages_unloaded, vec![first]);
    assert_eq!(pass.packages_loaded, vec![first], "0.1.0 is loaded again");
    server
        .assert_in_service("0.1.0", "after the failed load of 0.2.0")
        .await;
    let versions = server.versions().await;
    assert_eq!(
        versions
            .iter()
            .map(|(v, state, _)| (v.as_str(), *state))
            .collect::<Vec<_>>(),
        vec![("0.1.0", "active"), ("0.2.0", "superseded")]
    );
    let reason = versions[1].2.clone().expect("the reason on 0.2.0");
    assert!(
        reason.starts_with("version 0.2.0 did not load: ")
            && reason.ends_with("; the server went back to version 0.1.0"),
        "{reason}"
    );
    assert_eq!(versions[0].2, None);
    // The registrar is asked for each schedule; it moves the cron ones.
    let mut kept = server.schedules.kept_since_unload.lock().unwrap().clone();
    kept.sort();
    assert_eq!(
        kept,
        fixture_schedules(),
        "each schedule of 0.1.0 keeps its fires since the unload"
    );

    // A pass with no new version changes nothing: 0.2.0 is not tried again.
    let pass = server.reconciler.reconcile().await.expect("reconcile");
    assert!(!pass.has_changes() && !pass.has_failures(), "{pass:?}");

    // A second version that fails: the return is to 0.1.0, the version that
    // was loaded, and not to 0.2.0.
    let late = server.publish("0.3.0", b"not a library".to_vec()).await;
    let pass = server.reconciler.reconcile().await.expect("reconcile");
    assert_eq!(
        pass.packages_failed
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<_>>(),
        vec![late],
        "the load of 0.3.0 fails"
    );
    server
        .assert_in_service("0.1.0", "after the failed load of 0.3.0")
        .await;
    assert_eq!(
        server
            .versions()
            .await
            .iter()
            .map(|(v, state, _)| (v.as_str(), *state))
            .collect::<Vec<_>>(),
        vec![
            ("0.1.0", "active"),
            ("0.2.0", "superseded"),
            ("0.3.0", "superseded")
        ]
    );

    // The next good version loads.
    let good = server.publish("0.4.0", dylib).await;
    let pass = server.reconciler.reconcile().await.expect("reconcile");
    assert!(
        pass.packages_failed.is_empty(),
        "{:?}",
        pass.packages_failed
    );
    assert_eq!(pass.packages_loaded, vec![good]);
    server
        .assert_in_service("0.4.0", "after the load of 0.4.0")
        .await;
}

/// CLOACINA-T-1664: a first version whose load fails has no version to go
/// back to. It stays the active version of the registry, and no version is
/// loaded.
#[tokio::test]
async fn sqlite_a_first_rust_version_that_fails_to_load_has_nothing_to_go_back_to() {
    let server = Server::start().await;
    let broken = server.publish("0.1.0", b"not a library".to_vec()).await;
    let pass = server.reconciler.reconcile().await.expect("reconcile");
    assert_eq!(
        pass.packages_failed
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<_>>(),
        vec![broken]
    );
    assert!(pass.packages_loaded.is_empty());
    assert_eq!(server.loaded().await, Vec::<String>::new());
    assert_eq!(server.schedules.now(), Vec::<String>::new());
    assert_eq!(
        server.versions().await,
        vec![("0.1.0".to_string(), "active", None)]
    );
}
