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

//! CLOACINA-T-0553 / CLOACINA-T-0554 Phase 2 deferred AC — full reconciler boot exercising
//! the cross-package fan-out and reverse-order unload pipeline.
//!
//! Drives `RegistryReconciler::reconcile` end-to-end against a live
//! `ComputationGraphScheduler` + scoped `Runtime` + DAL-backed
//! `WorkflowRegistry`. Two fixtures: `reactor-only-rust` (publishes
//! `shared_rx` with accumulators α/β) and `reactor-subscriber-rust`
//! (binds a CG to `shared_rx` by string name). The test asserts:
//!
//! 1. Both packages load through `reconcile` in registration order.
//! 2. The publisher's reactor lands in the scheduler with the right
//!    accumulator contract.
//! 3. The subscriber's CG is bound to the publisher's reactor via the
//!    cross-package fan-out path (CLOACINA-T-0544 M2 idempotent contract match).
//! 4. An event sent into the publisher's accumulator endpoint reaches
//!    the dispatcher without error (proves the wiring is live).
//! 5. Reverse-order unload: deleting the publisher first while the
//!    subscriber is still bound returns the CLOACINA-T-0554 Phase 2 reject-with-
//!    bound-subscribers error; deleting the subscriber first then
//!    re-reconciling unloads cleanly; then deleting the publisher and
//!    re-reconciling tears the reactor down.
//!
//! NOTE: `mixed-rust` (single cdylib carrying every primitive,
//! including a workflow with `triggers = ["mixed_trigger"]`) cannot
//! load through this reconciler path today. The trigger validation
//! requires `runtime.get_trigger("mixed_trigger")` to succeed, but
//! `Runtime::seed_from_inventory` does not see entries submitted by
//! independently-compiled cdylibs (each fixture has its own
//! `[workspace]`, so its `cloacina-workflow-plugin` is a separate
//! compilation with distinct linker symbols). The daemon's
//! CLOACINA-T-0553 trigger registration loop has the same dependency. A proper
//! fix requires constructing trigger impls from FFI metadata rather
//! than expecting host-process inventory to span cdylibs — tracked
//! separately so this e2e suite can ship.

use crate::fixtures::{TestFixture, get_or_init_fixture};
use cloacina::Runtime;
use cloacina::computation_graph::scheduler::ComputationGraphScheduler;
use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
use cloacina::registry::RegistryDal;
use cloacina::registry::reconciler::{ReconcilerConfig, RegistryReconciler};
use cloacina::registry::traits::WorkflowRegistry;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use serial_test::serial;
use std::sync::Arc;
use tokio::sync::watch;

fn pack_fixture(fixture_name: &str) -> Vec<u8> {
    let cargo_manifest_dir =
        std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set");
    let workspace_root = std::path::PathBuf::from(&cargo_manifest_dir)
        .parent()
        .expect("crate parent")
        .parent()
        .expect("workspace root")
        .to_path_buf();
    let project_path = workspace_root.join(format!("examples/fixtures/{}", fixture_name));
    assert!(
        project_path.join("package.toml").exists(),
        "fixture {} missing package.toml at {}",
        fixture_name,
        project_path.display()
    );

    let temp_dir = tempfile::TempDir::new().expect("tempdir");
    let archive_path = temp_dir.path().join(format!(
        "{}-{}.cloacina",
        fixture_name,
        uuid::Uuid::new_v4()
    ));
    fidius_core::package::pack_package(&project_path, Some(&archive_path))
        .expect("fidius pack_package");
    std::fs::read(&archive_path).expect("read archive")
}

fn read_fixture_dylib(fixture_name: &str) -> Vec<u8> {
    let cargo_manifest_dir =
        std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set");
    let workspace_root = std::path::PathBuf::from(&cargo_manifest_dir)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let lib_basename = fixture_name.replace('-', "_");
    let ext = if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    for profile in &["debug", "release"] {
        let path = workspace_root
            .join(format!("examples/fixtures/{}", fixture_name))
            .join("target")
            .join(profile)
            .join(format!("lib{}.{}", lib_basename, ext));
        if path.exists() {
            return std::fs::read(&path).expect("read dylib");
        }
    }
    panic!(
        "no prebuilt dylib for fixture '{}'; run `angreal test integration` first",
        fixture_name
    );
}

#[tokio::test]
#[serial]
async fn reconciler_loads_cross_package_publisher_subscriber_end_to_end() {
    let publisher_archive = pack_fixture("reactor-only-rust");
    let publisher_dylib = read_fixture_dylib("reactor-only-rust");
    let subscriber_archive = pack_fixture("reactor-subscriber-rust");
    let subscriber_dylib = read_fixture_dylib("reactor-subscriber-rust");

    let fixture = get_or_init_fixture().await;
    let mut fixture = fixture
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    fixture.reset_database().await;
    fixture.initialize().await;

    let dal = fixture.get_dal();
    let storage_writer = fixture.create_storage();
    let mut registry_writer = dal.workflow_registry(storage_writer);

    // Register publisher first so its reactor exists by the time the
    // subscriber's CG load tries to bind. Ordering through the DAL
    // matters: the reconciler's reconcile() processes packages in the
    // order returned by list_workflows, which is registration order.
    let publisher_id = registry_writer
        .register_workflow_package(publisher_archive.clone())
        .await
        .expect("register publisher");
    registry_writer.claim_next_build().await.expect("claim 1");
    registry_writer
        .mark_build_success(publisher_id, publisher_dylib.clone())
        .await
        .expect("mark publisher built");

    let subscriber_id = registry_writer
        .register_workflow_package(subscriber_archive.clone())
        .await
        .expect("register subscriber");
    registry_writer.claim_next_build().await.expect("claim 2");
    registry_writer
        .mark_build_success(subscriber_id, subscriber_dylib.clone())
        .await
        .expect("mark subscriber built");

    let storage_reader = fixture.create_storage();
    let registry_reader: Arc<dyn WorkflowRegistry> = Arc::new(
        WorkflowRegistryImpl::new(storage_reader, fixture.get_database())
            .expect("WorkflowRegistryImpl::new"),
    );

    let endpoint_registry = EndpointRegistry::new();
    let scheduler = Arc::new(ComputationGraphScheduler::new(endpoint_registry.clone()));
    let runtime = Arc::new(Runtime::empty());

    let config = ReconcilerConfig {
        default_tenant_id: "public".to_string(),
        ..ReconcilerConfig::default()
    };
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    let reconciler = RegistryReconciler::new(registry_reader, config, shutdown_rx)
        .expect("reconciler new")
        .with_runtime(runtime.clone())
        .with_graph_scheduler(scheduler.clone());

    // ============ Phase 1: load both packages ============
    let result = reconciler.reconcile().await.expect("reconcile load");
    assert!(
        result.packages_failed.is_empty(),
        "no failures expected on initial reconcile; got {:?}",
        result.packages_failed
    );
    assert_eq!(
        result.packages_loaded.len(),
        2,
        "both publisher + subscriber should load on initial reconcile"
    );

    // Publisher's reactor must be in the scheduler with the declared
    // accumulator contract.
    let reactor_accs = scheduler
        .reactor_accumulator_names(
            "shared_rx",
            cloacina::tenant_scope::TenantScope::tenant("public"),
        )
        .await
        .expect("shared_rx must be loaded after reconcile");
    assert_eq!(
        reactor_accs,
        vec!["alpha".to_string(), "beta".to_string()],
        "shared_rx publishes (alpha, beta)"
    );

    // Subscriber's CG must be bound to shared_rx — list_graphs reflects
    // active subscribers via the graph_to_reactor map.
    let graphs = scheduler.list_graphs().await;
    assert!(
        graphs.iter().any(|g| g.name == "subscriber_graph"),
        "subscriber_graph must be loaded; got {:?}",
        graphs.iter().map(|g| &g.name).collect::<Vec<_>>()
    );

    // ============ Phase 2: live event delivery ============
    // Push raw bytes into the publisher's `alpha` accumulator endpoint
    // through the EndpointRegistry — same surface the WebSocket bridge
    // uses in production. The CG's graph_fn fires from the cdylib;
    // there is no host-side counter we can read from a packaged
    // graph, so the assertion is "the dispatcher accepts the event
    // without crashing the reactor task" — verified by checking the
    // scheduler still reports the reactor's accumulator contract
    // post-event.
    let event_bytes =
        serde_json::to_vec(&serde_json::json!({"value": 42.0})).expect("serialize event");
    endpoint_registry
        // The reconciler registered this endpoint under its
        // `default_tenant_id` ("public"), so the send must resolve in that
        // tenant's scope — the same way the WS bridge scopes by the
        // authenticated key's tenant (CLOACINA-T-0921).
        .send_to_accumulator_waiting("alpha", EndpointScope::tenant("public"), event_bytes)
        .await
        .expect("event send to accumulator should succeed");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        scheduler
            .reactor_accumulator_names(
                "shared_rx",
                cloacina::tenant_scope::TenantScope::tenant("public"),
            )
            .await
            .is_some(),
        "reactor must still be live after event delivery"
    );

    // ============ Phase 3: reverse-order unload — wrong order ============
    // Deleting the publisher while the subscriber is still bound must
    // surface CLOACINA-T-0544 M4's reject-with-subscribers guard through the
    // CLOACINA-T-0554 Phase 2 reverse-order pipeline. The reconciler reports
    // the rejection via the per-package failure list rather than
    // failing the whole reconcile (continue_on_package_error = true by
    // default).
    registry_writer
        .unregister_workflow_package_by_id(publisher_id)
        .await
        .expect("unregister publisher");
    let bad_unload = reconciler
        .reconcile()
        .await
        .expect("reconcile after publisher delete");
    assert!(
        bad_unload
            .packages_failed
            .iter()
            .any(|(_, msg)| msg.contains("shared_rx")
                && (msg.contains("subscribers") || msg.contains("subscriber"))),
        "reverse-order unload must reject publisher with subscribers-bound message; failures={:?}",
        bad_unload.packages_failed
    );
    assert!(
        scheduler
            .reactor_accumulator_names(
                "shared_rx",
                cloacina::tenant_scope::TenantScope::tenant("public"),
            )
            .await
            .is_some(),
        "reactor must still be live after rejected publisher unload"
    );

    // ============ Phase 4: reverse-order unload — right order ============
    // Drop the subscriber first; reactor's last subscriber goes away
    // and the next reconcile attempt clears the publisher.
    registry_writer
        .unregister_workflow_package_by_id(subscriber_id)
        .await
        .expect("unregister subscriber");
    let _ = reconciler
        .reconcile()
        .await
        .expect("reconcile after subscriber delete");
    let _ = reconciler
        .reconcile()
        .await
        .expect("reconcile second pass — picks up publisher unload retry");
    assert!(
        scheduler
            .reactor_accumulator_names(
                "shared_rx",
                cloacina::tenant_scope::TenantScope::tenant("public"),
            )
            .await
            .is_none(),
        "reactor must be torn down once publisher is unloaded after subscriber"
    );

    scheduler.shutdown_all().await;
}

/// Closes the gap documented earlier: mixed-rust packs every primitive
/// into one cdylib, including a workflow that subscribes to a trigger
/// declared in the same cdylib (`triggers = ["mixed_trigger"]`). Before
/// the FFI Trigger bridge landed, this load failed at
/// the check of the trigger subscriptions because
/// `Runtime::seed_from_inventory` doesn't see entries from
/// independently-compiled cdylibs (each fixture is its own
/// `[workspace]`). With the bridge, `step_load_custom_triggers` now
/// dlopens the cdylib and registers an `FfiTriggerImpl` per declared
/// trigger BEFORE workflow validation runs, so the validation finds
/// the trigger via `runtime.get_trigger`. This test asserts:
///
/// 1. mixed-rust loads through `reconcile()` without errors.
/// 2. `mixed_trigger` is registered in the runtime as an FfiTriggerImpl.
/// 3. The trigger's `poll()` actually round-trips through the FFI: the
///    cdylib's user code returns `Skip`, the host adapter receives
///    `Ok(TriggerResult::Skip)`.
/// 4. The trigger's metadata accessors (name, poll_interval,
///    cron_expression, allow_concurrent) come back with the values
///    declared by the macro.
#[tokio::test]
#[serial]
async fn reconciler_loads_mixed_rust_with_in_package_trigger_subscription() {
    let archive = pack_fixture("mixed-rust");
    let dylib = read_fixture_dylib("mixed-rust");

    let fixture = get_or_init_fixture().await;
    let mut fixture = fixture
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    fixture.reset_database().await;
    fixture.initialize().await;

    let dal = fixture.get_dal();
    let storage_writer = fixture.create_storage();
    let mut registry_writer = dal.workflow_registry(storage_writer);
    let pkg_id = registry_writer
        .register_workflow_package(archive.clone())
        .await
        .expect("register mixed-rust");
    registry_writer.claim_next_build().await.expect("claim");
    registry_writer
        .mark_build_success(pkg_id, dylib.clone())
        .await
        .expect("mark built");

    let storage_reader = fixture.create_storage();
    let registry_reader: Arc<dyn WorkflowRegistry> = Arc::new(
        WorkflowRegistryImpl::new(storage_reader, fixture.get_database())
            .expect("WorkflowRegistryImpl::new"),
    );

    let endpoint_registry = EndpointRegistry::new();
    let scheduler = Arc::new(ComputationGraphScheduler::new(endpoint_registry));
    let runtime = Arc::new(Runtime::empty());

    let config = ReconcilerConfig {
        default_tenant_id: "public".to_string(),
        ..ReconcilerConfig::default()
    };
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    let reconciler = RegistryReconciler::new(registry_reader, config, shutdown_rx)
        .expect("reconciler new")
        .with_runtime(runtime.clone())
        .with_graph_scheduler(scheduler.clone());

    let result = reconciler.reconcile().await.expect("reconcile mixed-rust");
    assert!(
        result.packages_failed.is_empty(),
        "mixed-rust must load cleanly with the FFI Trigger bridge; failures = {:?}",
        result.packages_failed
    );
    assert_eq!(
        result.packages_loaded.len(),
        1,
        "exactly one package should load"
    );

    // FFI Trigger bridge: trigger is registered as an FfiTriggerImpl
    // adapter (cdylib's inventory entries don't reach the host's
    // inventory::iter, so this only succeeds because the bridge ran).
    let trigger = runtime
        .get_trigger("mixed_trigger")
        .expect("mixed_trigger must be registered after reconcile");
    assert_eq!(trigger.name(), "mixed_trigger");
    assert!(
        trigger.cron_expression().is_none(),
        "mixed_trigger is custom-poll, not cron"
    );
    // Macro emits poll_interval = "5s".
    assert_eq!(
        trigger.poll_interval(),
        std::time::Duration::from_secs(5),
        "poll_interval should round-trip from the macro declaration"
    );

    // Round-trip the actual poll() through FFI. The cdylib's user code
    // returns Skip; if the bridge is wired correctly, the host sees
    // Ok(TriggerResult::Skip).
    let poll_outcome = trigger.poll().await.expect("FFI poll round-trip");
    assert!(
        !poll_outcome.should_fire(),
        "mixed_trigger's user-code returns Skip; got fire=true"
    );

    // Reactor + workflow + graph must also have landed.
    assert!(
        scheduler
            .reactor_accumulator_names(
                "mixed_reactor",
                cloacina::tenant_scope::TenantScope::tenant("public"),
            )
            .await
            .is_some(),
        "mixed_reactor must be loaded"
    );
    assert!(
        runtime
            .workflow_names()
            .iter()
            .any(|n| n == "mixed_workflow"),
        "mixed_workflow must be registered"
    );
    assert!(
        runtime
            .computation_graph_names()
            .iter()
            .any(|n| n == "mixed_graph"),
        "mixed_graph must be registered"
    );

    scheduler.shutdown_all().await;
}

/// An empty registry, and a reconciler with a graph scheduler.
struct GraphServer {
    db: cloacina::Database,
    scheduler: Arc<ComputationGraphScheduler>,
    reconciler: RegistryReconciler,
    dir: tempfile::TempDir,
}

impl GraphServer {
    fn registry(
        db: &cloacina::Database,
    ) -> WorkflowRegistryImpl<cloacina::dal::UnifiedRegistryStorage> {
        let storage = cloacina::dal::UnifiedRegistryStorage::new(db.clone());
        WorkflowRegistryImpl::new(storage, db.clone()).expect("registry")
    }

    async fn start(fixture: &mut TestFixture) -> Self {
        fixture.reset_database().await;
        fixture.initialize().await;
        let endpoints = EndpointRegistry::new();
        Self::with_scheduler(fixture, ComputationGraphScheduler::new(endpoints))
    }

    /// A server that stores the state of its reactors, with its endpoints.
    async fn start_with_state(fixture: &mut TestFixture) -> (Self, EndpointRegistry) {
        fixture.reset_database().await;
        fixture.initialize().await;
        let endpoints = EndpointRegistry::new();
        let dal = cloacina::dal::DAL::new(fixture.get_database());
        let scheduler = ComputationGraphScheduler::with_dal(endpoints.clone(), dal);
        (Self::with_scheduler(fixture, scheduler), endpoints)
    }

    fn with_scheduler(fixture: &TestFixture, scheduler: ComputationGraphScheduler) -> Self {
        let db = fixture.get_database();
        let scheduler = Arc::new(scheduler);
        let (_, stopped) = watch::channel(false);
        let reconciler = RegistryReconciler::new(
            Arc::new(Self::registry(&db)),
            ReconcilerConfig {
                default_tenant_id: "public".to_string(),
                ..ReconcilerConfig::default()
            },
            stopped,
        )
        .expect("reconciler")
        .with_runtime(Arc::new(Runtime::empty()))
        .with_graph_scheduler(scheduler.clone());
        Self {
            db,
            scheduler,
            reconciler,
            dir: tempfile::TempDir::new().expect("tempdir"),
        }
    }

    /// Stores `version` of a fixture as built, as after an upload.
    async fn publish(&self, fixture: &str, version: &str) {
        let examples = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/fixtures")
            .join(fixture);
        let source = self.dir.path().join(format!("{fixture}-{version}"));
        std::fs::create_dir_all(source.join("src")).expect("source folder");
        for file in ["Cargo.toml", "src/lib.rs"] {
            std::fs::copy(examples.join(file), source.join(file)).expect("copy");
        }
        let manifest = std::fs::read_to_string(examples.join("package.toml")).expect("manifest");
        std::fs::write(
            source.join("package.toml"),
            manifest.replace("version = \"0.1.0\"", &format!("version = \"{version}\"")),
        )
        .expect("package.toml");
        let archive = self
            .dir
            .path()
            .join(format!("{fixture}-{version}.cloacina"));
        fidius_core::package::pack_package(&source, Some(&archive)).expect("pack");
        let mut registry = Self::registry(&self.db);
        let id = registry
            .register_workflow_package(std::fs::read(&archive).expect("archive"))
            .await
            .expect("register");
        registry.claim_next_build().await.expect("claim");
        registry
            .mark_build_success(id, read_fixture_dylib(fixture))
            .await
            .expect("mark built");
    }

    /// The packages in service, as `name version`.
    async fn in_service(&self) -> Vec<String> {
        let status = self.reconciler.get_status().await;
        let mut names: Vec<String> = status
            .package_details
            .iter()
            .map(|p| format!("{} {}", p.package_name, p.version))
            .collect();
        names.sort();
        names
    }

    async fn graphs(&self) -> Vec<String> {
        let graphs = self.scheduler.list_graphs().await;
        graphs.into_iter().map(|g| g.name).collect()
    }
}

const PUBLISHER: &str = "reactor-only-rust";
const SUBSCRIBER: &str = "reactor-subscriber-rust";

/// CLOACINA-T-1767: one pass gets a reactor and the graph of another package
/// that uses it. Each order of the uploads ends with the two in service, for
/// the first version and for a new one. Before the fix, the new version of the
/// graph failed when it came first, and its package went back.
#[tokio::test]
#[serial]
async fn a_graph_and_the_reactor_of_another_package_load_in_each_order() {
    let db = get_or_init_fixture().await;
    let mut db = db.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    for order in [[PUBLISHER, SUBSCRIBER], [SUBSCRIBER, PUBLISHER]] {
        let server = GraphServer::start(&mut db).await;
        for (version, order) in [("1.0.0", [PUBLISHER, SUBSCRIBER]), ("2.0.0", order)] {
            for fixture in order {
                server.publish(fixture, version).await;
            }
            let pass = server.reconciler.reconcile().await.expect("reconcile");
            assert_eq!(pass.packages_failed, vec![], "{order:?} {version}");
            assert_eq!(
                server.in_service().await,
                [
                    format!("{PUBLISHER} {version}"),
                    format!("{SUBSCRIBER} {version}")
                ],
                "{order:?}"
            );
            assert_eq!(server.graphs().await, ["subscriber_graph"], "{order:?}");
        }
        server.scheduler.shutdown_all().await;
    }

    // The first versions, with the graph first.
    let server = GraphServer::start(&mut db).await;
    for fixture in [SUBSCRIBER, PUBLISHER] {
        server.publish(fixture, "1.0.0").await;
    }
    let pass = server.reconciler.reconcile().await.expect("reconcile");
    assert_eq!(pass.packages_failed, vec![]);
    assert_eq!(server.graphs().await, ["subscriber_graph"]);
    server.scheduler.shutdown_all().await;
}

/// CLOACINA-T-1796: the first pass of a server after a restart. The reactor has
/// a stored event, and its package loads before the package of the graph. The
/// reactor fires with that graph. A reactor with no graph fires on it after the pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn the_stored_event_of_a_reactor_waits_for_the_graph_of_another_package() {
    let db = get_or_init_fixture().await;
    let mut db = db.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    for with_graph in [true, false] {
        let (server, endpoints) = GraphServer::start_with_state(&mut db).await;
        server.publish(PUBLISHER, "1.0.0").await;
        if with_graph {
            server.publish(SUBSCRIBER, "1.0.0").await;
        }
        let event = cloacina::computation_graph::types::serialize(&br#"{"value":5.0}"#.to_vec());
        let cache = std::collections::HashMap::from([("beta".to_string(), event.unwrap())]);
        cloacina::dal::DAL::new(server.db.clone())
            .checkpoint()
            .save_reactor_state(
                "shared_rx",
                serde_json::to_vec(&cache).unwrap(),
                br#"{"beta":true}"#.to_vec(),
                None,
            )
            .await
            .expect("store the event");

        // The graphs of the reactor at its first fire. 5 seconds is less than the
        // wait for a first graph, which is for a load with no pass.
        let first_fire = async {
            for _ in 0..500 {
                let reactor = endpoints
                    .get_reactor_handle("shared_rx", EndpointScope::tenant("public"))
                    .await;
                if let Some(fires) = reactor.map(|r| r.stats.recent_fires(10))
                    && !fires.is_empty()
                {
                    return Some((fires, server.graphs().await));
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            None
        };
        let (pass, first_fire) = tokio::join!(server.reconciler.reconcile(), first_fire);
        assert_eq!(pass.expect("reconcile").packages_failed, vec![]);
        let (fires, graphs) = first_fire.expect("the reactor fires");
        assert_eq!(fires.len(), 1, "with_graph {with_graph}");
        assert!(fires[0].ok);
        assert_eq!(fires[0].inputs["beta"], serde_json::json!({"value": 5.0}));
        let expected: &[&str] = if with_graph {
            &["subscriber_graph"]
        } else {
            &[]
        };
        assert_eq!(graphs, expected, "the graphs at the first fire");
        server.scheduler.shutdown_all().await;
    }
}

/// CLOACINA-T-1767: a graph whose reactor no package has fails, and the
/// message names the reactor. It loads after the package of the reactor comes.
#[tokio::test]
#[serial]
async fn a_graph_whose_reactor_no_package_has_fails_and_names_it() {
    let db = get_or_init_fixture().await;
    let mut db = db.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let server = GraphServer::start(&mut db).await;
    server.publish(SUBSCRIBER, "1.0.0").await;
    let pass = server.reconciler.reconcile().await.expect("reconcile");
    assert_eq!(pass.packages_failed.len(), 1);
    let reason = &pass.packages_failed[0].1;
    assert!(
        reason.contains(
            "package 'reactor-subscriber-rust' subscribes to reactor 'shared_rx' but no such \
             reactor is loaded"
        ),
        "{reason}"
    );
    assert!(server.in_service().await.is_empty());
    server.scheduler.shutdown_all().await;
}
