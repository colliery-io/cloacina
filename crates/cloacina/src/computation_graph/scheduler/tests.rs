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

//! The unit tests of `scheduler`.

use super::*;
use crate::accumulator::{
    Accumulator, AccumulatorContext, AccumulatorRuntimeConfig, BoundarySender, CheckpointHandle,
    accumulator_runtime,
};
use crate::computation_graph::types::{GraphResult, InputCache};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TestEvent {
    value: f64,
}

/// A simple passthrough accumulator for tests.
struct TestAccumulatorFactory;

impl AccumulatorFactory for TestAccumulatorFactory {
    fn spawn(
        &self,
        name: String,
        boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
        shutdown_rx: watch::Receiver<bool>,
        config: AccumulatorSpawnConfig,
    ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
        let (socket_tx, socket_rx) = mpsc::channel(64);

        struct Passthrough;

        #[async_trait::async_trait]
        impl Accumulator for Passthrough {
            type Output = TestEvent;
            fn process(&mut self, event: Vec<u8>) -> Option<TestEvent> {
                serde_json::from_slice(&event).ok()
            }
        }

        let checkpoint = config
            .dal
            .map(|dal| CheckpointHandle::new(dal, config.graph_name.clone(), name.clone()));

        let sender = BoundarySender::with_freshness(
            boundary_tx,
            SourceName::new(&name),
            config.freshness.clone(),
        );
        let ctx = AccumulatorContext {
            output: sender,
            name: name.clone(),
            shutdown: shutdown_rx,
            checkpoint,
            health: config.health_tx,
        };

        let handle = tokio::spawn(accumulator_runtime(
            Passthrough,
            ctx,
            socket_rx,
            AccumulatorRuntimeConfig::default(),
        ));

        (socket_tx, handle)
    }
}

/// CLOACINA-T-1227: one scheduler runs one supervision loop, however many
/// runners start it. `shutdown_all` stops it.
#[tokio::test]
async fn ensure_supervision_starts_one_loop() {
    let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
    let interval = std::time::Duration::from_secs(60);
    assert!(scheduler.ensure_supervision(interval));
    assert!(!scheduler.ensure_supervision(interval));
    scheduler.shutdown_all().await;
    assert!(scheduler.supervision.lock().unwrap().is_none());
    assert!(scheduler.ensure_supervision(interval));
    scheduler.shutdown_all().await;
}

#[tokio::test]
async fn test_load_graph_push_event_fires() {
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    let fire_count = Arc::new(AtomicU32::new(0));
    let fire_count_inner = fire_count.clone();

    let graph_fn: CompiledGraphFn = Arc::new(move |_cache: InputCache| {
        let fc = fire_count_inner.clone();
        Box::pin(async move {
            fc.fetch_add(1, Ordering::SeqCst);
            GraphResult::completed(vec![])
        })
    });

    let decl = ComputationGraphDeclaration {
        name: "test_graph".to_string(),
        accumulators: vec![AccumulatorDeclaration {
            name: "alpha".to_string(),
            factory: Arc::new(TestAccumulatorFactory),
        }],
        reactor: ReactorDeclaration {
            criteria: ReactionMode::WhenAny,
            strategy: InputStrategy::Latest,
            graph_fn,
            constructor: None,
        },
        tenant_id: None,
        reactor_name: None,
        topology: None,
    };

    scheduler.load_graph(decl).await.unwrap();

    // Push event via registry (simulating WebSocket push)
    let event = TestEvent { value: 42.0 };
    let bytes = serde_json::to_vec(&event).unwrap();
    registry
        .send_to_accumulator_waiting(
            "alpha",
            crate::reactor::endpoints::EndpointScope::untenanted(),
            bytes,
        )
        .await
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    assert_eq!(fire_count.load(Ordering::SeqCst), 1, "graph should fire");

    // List graphs
    let graphs = scheduler.list_graphs().await;
    assert_eq!(graphs.len(), 1);
    assert_eq!(graphs[0].name, "test_graph");
    assert!(!graphs[0].paused);

    scheduler.shutdown_all().await;
}

#[tokio::test]
async fn test_unload_graph_deregisters() {
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    let graph_fn: CompiledGraphFn =
        Arc::new(|_cache: InputCache| Box::pin(async { GraphResult::completed(vec![]) }));

    let decl = ComputationGraphDeclaration {
        name: "test_graph".to_string(),
        accumulators: vec![AccumulatorDeclaration {
            name: "alpha".to_string(),
            factory: Arc::new(TestAccumulatorFactory),
        }],
        reactor: ReactorDeclaration {
            criteria: ReactionMode::WhenAny,
            strategy: InputStrategy::Latest,
            graph_fn,
            constructor: None,
        },
        tenant_id: None,
        reactor_name: None,
        topology: None,
    };

    scheduler.load_graph(decl).await.unwrap();

    // Verify registered
    assert_eq!(
        registry
            .accumulator_count(
                "alpha",
                crate::reactor::endpoints::EndpointScope::untenanted()
            )
            .await,
        1
    );
    assert!(
        registry
            .list_reactors()
            .await
            .contains(&"test_graph".to_string())
    );

    // Unload
    scheduler
        .unload_graph("test_graph", TenantScope::untenanted())
        .await
        .unwrap();

    // Verify deregistered
    assert_eq!(
        registry
            .accumulator_count(
                "alpha",
                crate::reactor::endpoints::EndpointScope::untenanted()
            )
            .await,
        0
    );
    assert!(registry.list_reactors().await.is_empty());
}

#[tokio::test]
async fn test_duplicate_load_rejected() {
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    let graph_fn: CompiledGraphFn =
        Arc::new(|_cache: InputCache| Box::pin(async { GraphResult::completed(vec![]) }));

    let decl = ComputationGraphDeclaration {
        name: "dup".to_string(),
        accumulators: vec![],
        reactor: ReactorDeclaration {
            criteria: ReactionMode::WhenAny,
            strategy: InputStrategy::Latest,
            graph_fn,
            constructor: None,
        },
        tenant_id: None,
        reactor_name: None,
        topology: None,
    };

    scheduler.load_graph(decl.clone()).await.unwrap();
    let err = scheduler.load_graph(decl).await.unwrap_err();
    assert!(err.contains("already loaded"));

    scheduler.shutdown_all().await;
}

// -----------------------------------------------------------------------
// CLOACINA-T-0924: tenant keying of reactors / graph_to_reactor / topologies
// -----------------------------------------------------------------------

fn nop_graph_fn() -> CompiledGraphFn {
    Arc::new(|_cache: InputCache| Box::pin(async { GraphResult::completed(vec![]) }))
}

fn tenant_decl(graph: &str, reactor: &str, tenant: Option<&str>) -> ComputationGraphDeclaration {
    ComputationGraphDeclaration {
        name: graph.to_string(),
        accumulators: vec![AccumulatorDeclaration {
            name: format!("{}_acc", graph),
            factory: Arc::new(TestAccumulatorFactory),
        }],
        reactor: ReactorDeclaration {
            criteria: ReactionMode::WhenAny,
            strategy: InputStrategy::Latest,
            graph_fn: nop_graph_fn(),
            constructor: None,
        },
        tenant_id: tenant.map(|t| t.to_string()),
        reactor_name: Some(reactor.to_string()),
        topology: Some(format!("{{\"graph\":\"{}\"}}", graph)),
    }
}

/// The inject edge redirects by ACCUMULATOR name, but the address is for
/// each REACTOR. Only the declaration links them, and the scheduler has it
/// only at load. So a lost claim must record the map from accumulator to
/// reactor. Else a replica that is not the owner cannot find where to
/// redirect, and each inject falls back to the outbox.
#[tokio::test]
async fn losing_a_claim_records_the_accumulator_to_reactor_mapping() {
    let registry = EndpointRegistry::new();
    let mut scheduler = ComputationGraphScheduler::new(registry.clone());
    scheduler.set_ownership(Arc::new(FakeOwnership {
        refuse_claim: std::sync::atomic::AtomicBool::new(true),
        ..Default::default()
    }));

    scheduler
        .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
        .await
        .expect("load succeeds even when the claim is lost");

    let key = scheduler
        .foreign_reactor_for_accumulator(TenantScope::tenant("acme"), "pipeline_acc")
        .await
        .expect("the graph's accumulator must map to its foreign reactor");
    assert_eq!(key.name, "rx");
    assert_eq!(key.tenant_id.as_deref(), Some("acme"));

    // Unknown accumulators and other tenants stay unmapped — a typo must
    // NOT produce a redirect.
    assert!(
        scheduler
            .foreign_reactor_for_accumulator(TenantScope::tenant("acme"), "nope")
            .await
            .is_none()
    );
    assert!(
        scheduler
            .foreign_reactor_for_accumulator(TenantScope::tenant("globex"), "events")
            .await
            .is_none()
    );
    scheduler.shutdown_all().await;
}

/// THE TAKEOVER PATH. A live cluster did not have it. After a kill of the
/// owner, no other replica claimed. A replica that lost a claim never
/// tried again.
///
/// A load that loses its claim keeps all its parts.
/// When the lock of the owner releases, the watchdog tick claims and
/// COMPLETES the stored load. The reactor runs, the skipped graph binds
/// run again, and the foreign marks go.
#[tokio::test]
async fn watchdog_tick_takes_over_a_foreign_reactor_when_the_owner_releases() {
    use crate::reactor::ownership::OwnershipWatchdog;

    let registry = EndpointRegistry::new();
    let mut scheduler = ComputationGraphScheduler::new(registry.clone());
    let fake = Arc::new(FakeOwnership {
        refuse_claim: std::sync::atomic::AtomicBool::new(true),
        ..Default::default()
    });
    scheduler.set_ownership(fake.clone());

    scheduler
        .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
        .await
        .expect("claim-lost load still succeeds");
    assert!(scheduler.reactors.read().await.is_empty(), "not started");
    assert!(
        scheduler
            .foreign_reactor_for_accumulator(TenantScope::tenant("acme"), "pipeline_acc")
            .await
            .is_some()
    );

    // Owner still alive: the tick must NOT take over.
    let mut wd = OwnershipWatchdog::new(3);
    scheduler.ownership_watchdog_tick(&mut wd).await;
    assert!(
        scheduler.reactors.read().await.is_empty(),
        "takeover must not happen while the owner holds the lock"
    );

    // Owner dies: its lock releases (the fake starts admitting claims).
    fake.refuse_claim
        .store(false, std::sync::atomic::Ordering::SeqCst);
    scheduler.ownership_watchdog_tick(&mut wd).await;

    assert_eq!(
        scheduler.reactors.read().await.len(),
        1,
        "the survivor must claim and START the reactor"
    );
    assert!(
        scheduler
            .foreign_reactor_for_accumulator(TenantScope::tenant("acme"), "pipeline_acc")
            .await
            .is_none(),
        "taken-over accumulators must stop redirecting away from this replica"
    );
    // The skipped graph bind was replayed: the graph resolves to the
    // reactor it declared.
    let graphs = scheduler.list_graphs().await;
    assert!(
        graphs.iter().any(|g| g.name == "pipeline"),
        "the pending graph bind must be replayed on takeover: {graphs:?}"
    );
    scheduler.shutdown_all().await;
}

/// A replica that does not win the claim must NOT start the reactor. The
/// design needs one writer for each reactor. But the load itself must
/// still succeed, because the package is here.
#[tokio::test]
async fn load_does_not_start_a_reactor_owned_by_another_replica() {
    let registry = EndpointRegistry::new();
    let mut scheduler = ComputationGraphScheduler::new(registry.clone());
    scheduler.set_ownership(Arc::new(FakeOwnership {
        refuse_claim: std::sync::atomic::AtomicBool::new(true),
        ..Default::default()
    }));

    let loaded = scheduler
        .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
        .await;

    assert!(
        loaded.is_ok(),
        "losing the claim is normal operation, not a load failure: {loaded:?}"
    );
    assert!(
        scheduler.reactors.read().await.is_empty(),
        "a reactor owned elsewhere must not run here"
    );
    scheduler.shutdown_all().await;
}

/// A won claim behaves as before.
#[tokio::test]
async fn load_starts_the_reactor_when_the_claim_is_won() {
    let registry = EndpointRegistry::new();
    let mut scheduler = ComputationGraphScheduler::new(registry.clone());
    scheduler.set_ownership(Arc::new(FakeOwnership::default()));

    scheduler
        .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
        .await
        .expect("claim won → reactor should start");
    assert_eq!(scheduler.reactors.read().await.len(), 1);
    scheduler.shutdown_all().await;
}

/// A [`ReactorOwnership`] that a test controls, to run the paths of a lost
/// claim in a known way. A test cannot cause the real failures (a dropped
/// connection, a taken lock, a check that cannot run) on a live database
/// when it wants. That is why they need a fake.
#[derive(Default)]
struct FakeOwnership {
    owned: std::sync::Mutex<Vec<crate::reactor::ownership::ReactorId>>,
    next_check: std::sync::Mutex<Option<crate::reactor::ownership::OwnershipCheck>>,
    refuse_claim: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl crate::reactor::ownership::ReactorOwnership for FakeOwnership {
    async fn claim(&self, id: &crate::reactor::ownership::ReactorId) -> Result<bool, String> {
        if self.refuse_claim.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(false);
        }
        self.owned.lock().unwrap().push(id.clone());
        Ok(true)
    }
    async fn release(&self, id: &crate::reactor::ownership::ReactorId) -> Result<(), String> {
        self.owned.lock().unwrap().retain(|o| o != id);
        Ok(())
    }
    async fn verify(&self) -> crate::reactor::ownership::OwnershipCheck {
        self.next_check
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(crate::reactor::ownership::OwnershipCheck::AllHeld)
    }
    async fn believed_owned(&self) -> Vec<crate::reactor::ownership::ReactorId> {
        self.owned.lock().unwrap().clone()
    }
}

/// With no owner of reactors (embedded use, SQLite), the watchdog must do
/// nothing. CLOACINA-A-0012 requires those deployments to stay the same. A
/// tick that stopped anything here breaks each current user.
#[tokio::test]
async fn watchdog_tick_is_inert_without_ownership_coordination() {
    use crate::reactor::ownership::OwnershipWatchdog;

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());
    scheduler
        .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
        .await
        .expect("graph should load");

    assert!(!scheduler.has_ownership_coordination());
    let mut wd = OwnershipWatchdog::new(3);
    let halted = scheduler.ownership_watchdog_tick(&mut wd).await;

    assert!(halted.is_empty(), "no ownership installed → nothing halted");
    assert_eq!(
        scheduler.reactors.read().await.len(),
        1,
        "the reactor must still be running"
    );
    scheduler.shutdown_all().await;
}

/// A good check must not stop anything.
#[tokio::test]
async fn watchdog_tick_leaves_confirmed_reactors_running() {
    use crate::reactor::ownership::{OwnershipCheck, OwnershipWatchdog, ReactorId};

    let registry = EndpointRegistry::new();
    let mut scheduler = ComputationGraphScheduler::new(registry.clone());
    let fake = Arc::new(FakeOwnership::default());
    fake.owned
        .lock()
        .unwrap()
        .push(ReactorId::new(Some("acme"), "rx"));
    *fake.next_check.lock().unwrap() = Some(OwnershipCheck::AllHeld);
    scheduler.set_ownership(fake);

    scheduler
        .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
        .await
        .expect("graph should load");

    let mut wd = OwnershipWatchdog::new(3);
    assert!(scheduler.ownership_watchdog_tick(&mut wd).await.is_empty());
    assert_eq!(scheduler.reactors.read().await.len(), 1);
    scheduler.shutdown_all().await;
}

/// The full loss path: the check reports a lost lock, the watchdog says
/// stop, and the reactor stops.
#[tokio::test]
async fn watchdog_tick_halts_a_reactor_whose_lock_was_lost() {
    use crate::reactor::ownership::{OwnershipCheck, OwnershipWatchdog, ReactorId};

    let registry = EndpointRegistry::new();
    let mut scheduler = ComputationGraphScheduler::new(registry.clone());
    let lost = ReactorId::new(Some("acme"), "rx");
    let fake = Arc::new(FakeOwnership::default());
    *fake.next_check.lock().unwrap() = Some(OwnershipCheck::Lost(vec![lost.clone()]));
    scheduler.set_ownership(fake);

    scheduler
        .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
        .await
        .expect("graph should load");
    assert_eq!(scheduler.reactors.read().await.len(), 1);

    let mut wd = OwnershipWatchdog::new(3);
    let halted = scheduler.ownership_watchdog_tick(&mut wd).await;

    assert_eq!(halted, vec![lost], "the lost reactor must be halted");
    assert!(
        scheduler.reactors.read().await.is_empty(),
        "a reactor we no longer own must not keep running"
    );
    scheduler.shutdown_all().await;
}

/// Checks that fail for a long time must at last stop all. They must NOT
/// stop on the first short error. Both parts are necessary. An early stop
/// makes reactors stop and start. No stop leaves a replica that is cut off
/// to process each event twice, for ever.
#[tokio::test]
async fn watchdog_tick_halts_everything_after_sustained_indeterminacy() {
    use crate::reactor::ownership::{OwnershipCheck, OwnershipWatchdog, ReactorId};

    let registry = EndpointRegistry::new();
    let mut scheduler = ComputationGraphScheduler::new(registry.clone());
    let fake = Arc::new(FakeOwnership::default());
    fake.owned
        .lock()
        .unwrap()
        .push(ReactorId::new(Some("acme"), "rx"));
    *fake.next_check.lock().unwrap() = Some(OwnershipCheck::Indeterminate("db unreachable".into()));
    scheduler.set_ownership(fake);

    scheduler
        .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
        .await
        .expect("graph should load");

    let mut wd = OwnershipWatchdog::new(3);
    assert!(
        scheduler.ownership_watchdog_tick(&mut wd).await.is_empty(),
        "first unverifiable tick must be tolerated"
    );
    assert!(
        scheduler.ownership_watchdog_tick(&mut wd).await.is_empty(),
        "second unverifiable tick must be tolerated"
    );
    assert_eq!(
        scheduler.reactors.read().await.len(),
        1,
        "reactor still running while within tolerance"
    );

    let halted = scheduler.ownership_watchdog_tick(&mut wd).await;
    assert_eq!(halted.len(), 1, "threshold crossed → presume loss and halt");
    assert!(scheduler.reactors.read().await.is_empty());
    scheduler.shutdown_all().await;
}

/// A lost claim must stop the reactor, EVEN WHEN a subscriber still
/// declares it as its upstream. `unload_reactor` refuses then, on purpose.
/// The stop path must not refuse, else two replicas run the same reactor.
#[tokio::test]
async fn halt_unowned_stops_a_reactor_that_unload_would_refuse() {
    use crate::reactor::ownership::ReactorId;

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());
    scheduler
        .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
        .await
        .expect("graph should load");
    assert_eq!(scheduler.reactors.read().await.len(), 1);

    // Precondition: the ordinary unload path refuses while a subscriber
    // remains. If this ever stops being true the test below proves less
    // than it claims, so assert it rather than assume it.
    let refused = scheduler
        .unload_reactor("rx", TenantScope::tenant("acme"))
        .await;
    assert!(
        refused.is_err(),
        "unload_reactor should refuse while a subscriber remains; got {refused:?}"
    );
    assert_eq!(scheduler.reactors.read().await.len(), 1, "still loaded");

    let stopped = scheduler
        .halt_unowned_reactors(&[ReactorId::new(Some("acme"), "rx")])
        .await;

    assert_eq!(stopped.len(), 1, "the lost reactor must be stopped");
    assert!(
        scheduler.reactors.read().await.is_empty(),
        "halted reactor must be gone from the map"
    );

    scheduler.shutdown_all().await;
}

/// A usual unload can remove a reactor between the liveness check and the
/// stop. That must do nothing: no panic, and no false "stopped".
#[tokio::test]
async fn halt_unowned_is_a_noop_for_a_reactor_that_is_not_loaded() {
    use crate::reactor::ownership::ReactorId;

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    let stopped = scheduler
        .halt_unowned_reactors(&[ReactorId::new(Some("acme"), "never_loaded")])
        .await;
    assert!(stopped.is_empty(), "nothing was loaded, so nothing stopped");
}

/// The stop of the reactor of one tenant must not touch the reactor of the
/// same name of another tenant. The owner key and the scheduler key must
/// agree.
#[tokio::test]
async fn halt_unowned_is_tenant_scoped() {
    use crate::reactor::ownership::ReactorId;

    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());
    for tenant in ["acme", "globex"] {
        scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some(tenant)))
            .await
            .unwrap_or_else(|e| panic!("tenant {tenant} should load: {e}"));
    }
    assert_eq!(scheduler.reactors.read().await.len(), 2);

    let stopped = scheduler
        .halt_unowned_reactors(&[ReactorId::new(Some("acme"), "rx")])
        .await;
    assert_eq!(stopped.len(), 1);

    let remaining = scheduler.list_reactors().await;
    assert_eq!(remaining.len(), 1, "globex's reactor must survive");
    assert_eq!(remaining[0].tenant_id.as_deref(), Some("globex"));

    scheduler.shutdown_all().await;
}

/// Two tenants load a graph AND a reactor with the SAME names on ONE shared
/// scheduler. Both stay, and neither replaces the other.
#[tokio::test]
async fn two_tenants_same_graph_and_reactor_names_coexist() {
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    for tenant in ["acme", "globex"] {
        scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some(tenant)))
            .await
            .unwrap_or_else(|e| panic!("tenant {tenant} should load its own graph: {e}"));
    }

    assert_eq!(scheduler.reactors.read().await.len(), 2);
    assert_eq!(scheduler.graph_to_reactor.read().await.len(), 2);
    assert_eq!(scheduler.graph_topologies.read().await.len(), 2);

    let graphs = scheduler.list_graphs().await;
    assert_eq!(graphs.len(), 2);
    let mut tenants: Vec<Option<String>> = graphs.iter().map(|g| g.tenant_id.clone()).collect();
    tenants.sort();
    assert_eq!(
        tenants,
        vec![Some("acme".to_string()), Some("globex".to_string())]
    );
    assert!(graphs.iter().all(|g| g.name == "pipeline"));

    let reactors = scheduler.list_reactors().await;
    assert_eq!(reactors.len(), 2);
    assert!(reactors.iter().all(|r| r.name == "rx"));

    scheduler.shutdown_all().await;
}

/// The unload of the graph of one tenant leaves the graph and the reactor
/// of the other tenant running.
#[tokio::test]
async fn unload_graph_is_tenant_scoped() {
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    for tenant in ["acme", "globex"] {
        scheduler
            .load_graph(tenant_decl("pipeline", "rx", Some(tenant)))
            .await
            .unwrap();
    }

    scheduler
        .unload_graph("pipeline", TenantScope::tenant("acme"))
        .await
        .expect("acme unloads its own graph");

    // Only globex's entries remain — and they are globex's.
    let reactors = scheduler.list_reactors().await;
    assert_eq!(reactors.len(), 1);
    assert_eq!(reactors[0].tenant_id.as_deref(), Some("globex"));
    let graphs = scheduler.list_graphs().await;
    assert_eq!(graphs.len(), 1);
    assert_eq!(graphs[0].tenant_id.as_deref(), Some("globex"));
    assert_eq!(scheduler.graph_topologies.read().await.len(), 1);

    scheduler.shutdown_all().await;
}

/// A tenant cannot see, unbind or stop the reactor of another tenant.
#[tokio::test]
async fn other_tenants_reactors_are_unreachable() {
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    scheduler
        .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
        .await
        .unwrap();

    let outsider = TenantScope::tenant("globex");
    assert!(
        scheduler
            .reactor_accumulator_names("rx", outsider)
            .await
            .is_none()
    );
    assert!(scheduler.unload_reactor("rx", outsider).await.is_err());
    assert!(
        scheduler
            .unbind_graph_from_reactor("pipeline", outsider)
            .await
            .is_err()
    );
    assert!(
        scheduler
            .bind_graph_to_reactor(
                "intruder".to_string(),
                "rx".to_string(),
                outsider,
                nop_graph_fn(),
            )
            .await
            .is_err()
    );

    // The owner's entries are untouched.
    assert!(
        scheduler
            .reactor_accumulator_names("rx", TenantScope::tenant("acme"))
            .await
            .is_some()
    );
    assert_eq!(scheduler.reactors.read().await.len(), 1);

    scheduler.shutdown_all().await;
}

/// EMBEDDED USE: with `tenant_id: None` everywhere, the keys are bare
/// names. The full life of a graph behaves as it did before the tenant
/// keys. A tenant view still finds the reactor with no tenant, as a
/// fallback.
#[tokio::test]
async fn untenanted_lifecycle_is_unchanged_and_globally_addressable() {
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    scheduler
        .load_graph(tenant_decl("pipeline", "rx", None))
        .await
        .unwrap();

    let key = scheduler
        .reactors
        .read()
        .await
        .keys()
        .next()
        .unwrap()
        .clone();
    assert_eq!(key, TenantKey::new(None, "rx"));

    // Untenanted callers address it by bare name, as always…
    assert!(
        scheduler
            .reactor_accumulator_names("rx", TenantScope::untenanted())
            .await
            .is_some()
    );
    // …and a tenant-scoped caller reaches it through the untenanted
    // fallback, which is how an embedded/inventory reactor stays usable
    // once a deployment grows tenants.
    assert!(
        scheduler
            .reactor_accumulator_names("rx", TenantScope::tenant("acme"))
            .await
            .is_some()
    );

    scheduler
        .unload_graph("pipeline", TenantScope::untenanted())
        .await
        .unwrap();
    assert!(scheduler.reactors.read().await.is_empty());
    assert!(scheduler.graph_to_reactor.read().await.is_empty());
    assert!(scheduler.graph_topologies.read().await.is_empty());
}

/// A tenant can subscribe to an upstream reactor with no tenant (embedded
/// use). `unload_graph` follows the bind back to that exact entry. It does
/// not look for a reactor of the same name in the tenant of the
/// subscriber.
#[tokio::test]
async fn tenant_graph_can_bind_untenanted_upstream() {
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    scheduler
        .load_reactor(
            "upstream".to_string(),
            vec![AccumulatorDeclaration {
                name: "alpha".to_string(),
                factory: Arc::new(TestAccumulatorFactory),
            }],
            ReactionMode::WhenAny,
            InputStrategy::Latest,
            None,
            vec![],
            None,
        )
        .await
        .unwrap();

    scheduler
        .bind_graph_to_reactor(
            "subscriber".to_string(),
            "upstream".to_string(),
            TenantScope::tenant("acme"),
            nop_graph_fn(),
        )
        .await
        .expect("a tenant may subscribe to an untenanted upstream");

    // The binding records the UNTENANTED reactor key…
    let bound = scheduler
        .graph_to_reactor
        .read()
        .await
        .get(&TenantKey::new(Some("acme"), "subscriber"))
        .cloned();
    assert_eq!(bound, Some(TenantKey::new(None, "upstream")));

    // …and unloading the subscriber (its last subscriber) tears down that
    // exact reactor.
    scheduler
        .unload_graph("subscriber", TenantScope::tenant("acme"))
        .await
        .unwrap();
    assert!(scheduler.reactors.read().await.is_empty());
}

/// The same graph name from two packages in the same tenant is still
/// "already loaded": a clear collision in one tenant.
#[tokio::test]
async fn same_tenant_duplicate_graph_is_rejected() {
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    scheduler
        .load_graph(tenant_decl("pipeline", "rx_a", Some("acme")))
        .await
        .unwrap();
    let err = scheduler
        .load_graph(tenant_decl("pipeline", "rx_b", Some("acme")))
        .await
        .expect_err("a second package in the same tenant must not silently replace");
    assert!(err.contains("already loaded"), "{err}");

    scheduler.shutdown_all().await;
}

// -----------------------------------------------------------------------
// CLOACINA-T-1053: on a server every graph has a tenant; `public` is one
// -----------------------------------------------------------------------

/// A scheduler whose registry requires tenants refuses a graph or a
/// reactor with no tenant. So the allow-all policy cannot exist on a
/// server.
#[tokio::test]
async fn t1053_server_scheduler_refuses_a_graph_with_no_tenant() {
    let registry = EndpointRegistry::requiring_tenants();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    let err = scheduler
        .load_graph(tenant_decl("pipeline", "rx", None))
        .await
        .expect_err("an untenanted graph must be refused");
    assert!(err.contains("has no tenant"), "{err}");

    let err = scheduler
        .load_reactor(
            "rx".to_string(),
            vec![],
            ReactionMode::WhenAny,
            InputStrategy::Latest,
            None,
            vec![],
            None,
        )
        .await
        .expect_err("an untenanted reactor must be refused");
    assert!(err.contains("has no tenant"), "{err}");

    let err = scheduler
        .bind_graph_to_reactor(
            "pipeline".to_string(),
            "rx".to_string(),
            TenantScope::untenanted(),
            nop_graph_fn(),
        )
        .await
        .expect_err("an untenanted bind must be refused");
    assert!(err.contains("has no tenant"), "{err}");

    assert!(scheduler.list_graphs().await.is_empty());
    assert!(scheduler.list_reactors().await.is_empty());
    assert!(registry.list_accumulator_keys().await.is_empty());
    assert!(registry.list_reactor_keys().await.is_empty());
}

/// The test loads a graph of the `public` tenant as the reconciler of the
/// admin runner does: with `tenant_id = Some("public")`. Its status has
/// that tenant. The key of another tenant and a key with no tenant cannot
/// reach its endpoints.
#[tokio::test]
async fn t1053_public_graph_is_closed_to_other_tenants_and_to_no_tenant_keys() {
    use crate::reactor::endpoints::{EndpointScope, KeyContext, ReactorOp};

    let registry = EndpointRegistry::requiring_tenants();
    let scheduler = ComputationGraphScheduler::new(registry.clone());
    scheduler
        .load_graph(tenant_decl("pipeline", "rx", Some("public")))
        .await
        .expect("a public graph loads");

    let graphs = scheduler.list_graphs().await;
    assert_eq!(graphs.len(), 1);
    assert_eq!(graphs[0].tenant_id.as_deref(), Some("public"));
    let reactors = scheduler.list_reactors().await;
    assert_eq!(reactors.len(), 1);
    assert_eq!(reactors[0].tenant_id.as_deref(), Some("public"));

    let id = uuid::Uuid::new_v4();
    let key = |tenant, is_admin| KeyContext {
        key_id: &id,
        tenant_id: tenant,
        is_admin,
    };
    for outsider in [key(Some("acme"), false), key(None, false)] {
        assert!(
            registry
                .check_accumulator_auth("pipeline_acc", &outsider)
                .await
                .is_err()
        );
        for op in [ReactorOp::ForceFire, ReactorOp::Pause, ReactorOp::Resume] {
            assert!(
                registry
                    .check_reactor_op_auth("rx", &outsider, &op)
                    .await
                    .is_err()
            );
            // The graph name is an alias of its reactor: closed too.
            assert!(
                registry
                    .check_reactor_op_auth("pipeline", &outsider, &op)
                    .await
                    .is_err()
            );
        }
        assert!(
            registry
                .list_accumulators_with_health_for_key(&outsider)
                .await
                .is_empty()
        );
        assert!(
            registry
                .send_to_accumulator_waiting(
                    "pipeline_acc",
                    EndpointScope::from_key_context(&outsider),
                    b"{}".to_vec()
                )
                .await
                .is_err()
        );
    }

    let public = key(Some("public"), false);
    assert!(
        registry
            .check_accumulator_auth("pipeline_acc", &public)
            .await
            .is_ok()
    );
    assert!(
        registry
            .check_reactor_op_auth("rx", &public, &ReactorOp::ForceFire)
            .await
            .is_ok()
    );
    let admin = key(None, true);
    assert!(
        registry
            .check_accumulator_auth("pipeline_acc", &admin)
            .await
            .is_ok()
    );

    scheduler.shutdown_all().await;
}

/// The search across tenants for a foreign accumulator is for an admin.
/// A caller with no tenant that is not an admin finds nothing.
#[tokio::test]
async fn t1053_foreign_lookup_across_tenants_needs_admin() {
    let registry = EndpointRegistry::requiring_tenants();
    let mut scheduler = ComputationGraphScheduler::new(registry.clone());
    scheduler.set_ownership(Arc::new(FakeOwnership {
        refuse_claim: std::sync::atomic::AtomicBool::new(true),
        ..Default::default()
    }));
    scheduler
        .load_graph(tenant_decl("pipeline", "rx", Some("acme")))
        .await
        .expect("load succeeds even when the claim is lost");

    assert!(
        scheduler
            .foreign_reactor_for_accumulator(TenantScope::untenanted(), "pipeline_acc")
            .await
            .is_none(),
        "no tenant and not admin must not resolve another tenant's accumulator"
    );
    let hit = scheduler
        .foreign_reactor_for_accumulator(TenantScope::admin(), "pipeline_acc")
        .await
        .expect("an admin resolves the unique match");
    assert_eq!(hit.tenant_id.as_deref(), Some("acme"));
    assert!(
        scheduler
            .foreign_reactor_for_accumulator(TenantScope::tenant("acme"), "pipeline_acc")
            .await
            .is_some()
    );
}

/// CLOACINA-T-1549: the scheduler refuses a reactor whose alias another
/// reactor of the tenant holds. The load unwinds: no endpoint of the refused reactor
/// stays, and the first reactor keeps its endpoints.
#[tokio::test]
async fn a_reactor_whose_alias_is_taken_is_refused_and_unwound() {
    let registry = EndpointRegistry::new();
    let scheduler = ComputationGraphScheduler::new(registry.clone());

    scheduler
        .load_graph(tenant_decl("pipeline_a", "rx_a", Some("acme")))
        .await
        .unwrap();
    // The graph name `rx_a` is an alias of reactor `rx_b`: the reactor
    // `rx_a` of the first graph holds that name.
    let err = scheduler
        .load_graph(tenant_decl("rx_a", "rx_b", Some("acme")))
        .await
        .expect_err("a taken alias must refuse the load");
    assert!(err.contains("cannot be loaded"), "{err}");

    let mut reactors: Vec<String> = registry
        .list_reactor_keys()
        .await
        .into_iter()
        .map(|k| k.name)
        .collect();
    reactors.sort();
    assert_eq!(reactors, vec!["pipeline_a".to_string(), "rx_a".to_string()]);
    let accumulators: Vec<String> = registry
        .list_accumulator_keys()
        .await
        .into_iter()
        .map(|k| k.name)
        .collect();
    assert_eq!(accumulators, vec!["pipeline_a_acc".to_string()]);
    let loaded: Vec<String> = scheduler
        .list_reactors()
        .await
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert_eq!(loaded, vec!["rx_a".to_string()]);

    scheduler.shutdown_all().await;
}

/// CLOACINA-T-1402: an unload stops an accumulator that does not end at the
/// shutdown signal, so the task keeps nothing. Before, the unload left the
/// task in the process, with all that its source holds.
#[tokio::test]
async fn an_unload_stops_an_accumulator_that_does_not_end() {
    /// Its task ignores the shutdown signal, and holds a copy of the `Arc`.
    struct StuckFactory(Arc<()>);
    impl AccumulatorFactory for StuckFactory {
        fn spawn(
            &self,
            _name: String,
            _boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
            _shutdown_rx: watch::Receiver<bool>,
            _config: AccumulatorSpawnConfig,
        ) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
            let (socket_tx, socket_rx) = mpsc::channel(1);
            let held = self.0.clone();
            let handle = tokio::spawn(async move {
                let _held = (held, socket_rx);
                std::future::pending::<()>().await;
            });
            (socket_tx, handle)
        }
    }

    let held = Arc::new(());
    let holds = Arc::downgrade(&held);
    let scheduler = ComputationGraphScheduler::new(EndpointRegistry::new());
    scheduler
        .load_graph(ComputationGraphDeclaration {
            name: "stuck".to_string(),
            accumulators: vec![AccumulatorDeclaration {
                name: "alpha".to_string(),
                factory: Arc::new(StuckFactory(held)),
            }],
            reactor: ReactorDeclaration {
                criteria: ReactionMode::WhenAny,
                strategy: InputStrategy::Latest,
                graph_fn: Arc::new(|_| Box::pin(async { GraphResult::completed(vec![]) })),
                constructor: None,
            },
            tenant_id: None,
            reactor_name: None,
            topology: None,
        })
        .await
        .unwrap();
    scheduler.shutdown_all().await;
    drop(scheduler);
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while holds.upgrade().is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the task of the accumulator is gone");
}

/// A graph with the packaged passthrough accumulator `alpha`. Its reactor takes
/// each event in turn, and counts its fires in `fires`.
fn counting_graph(fires: Arc<AtomicU32>) -> ComputationGraphDeclaration {
    ComputationGraphDeclaration {
        name: "burst".to_string(),
        accumulators: vec![AccumulatorDeclaration {
            name: "alpha".to_string(),
            factory: Arc::new(
                crate::computation_graph::packaging_bridge::PassthroughAccumulatorFactory,
            ),
        }],
        reactor: ReactorDeclaration {
            criteria: ReactionMode::WhenAny,
            strategy: InputStrategy::Sequential,
            graph_fn: Arc::new(move |_| {
                let fires = fires.clone();
                Box::pin(async move {
                    fires.fetch_add(1, Ordering::SeqCst);
                    GraphResult::completed(vec![])
                })
            }),
            constructor: None,
        },
        tenant_id: None,
        reactor_name: None,
        topology: None,
    }
}

/// CLOACINA-T-1383: a burst of 5000 events to a reactor in the process gives
/// 5000 fires. Before, the push of an event to a full channel failed.
#[tokio::test]
async fn a_burst_of_pushed_events_fires_each_event() {
    let fires = Arc::new(AtomicU32::new(0));
    let graph =
        crate::computation_graph::embedded::EmbeddedGraph::spawn(counting_graph(fires.clone()))
            .await
            .unwrap();
    for n in 0..5000 {
        graph.push("alpha", &n).await.unwrap();
    }
    for _ in 0..1000 {
        if fires.load(Ordering::SeqCst) >= 5000 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(fires.load(Ordering::SeqCst), 5000);
    graph.shutdown().await;
}

/// CLOACINA-T-1383: a push that waits for room ends with an error at an
/// unload of the graph.
#[tokio::test]
async fn a_push_that_waits_for_room_ends_at_an_unload() {
    let registry = EndpointRegistry::new();
    // A paused reactor whose queue is at its limit takes nothing.
    let scheduler = ComputationGraphScheduler::new(registry.clone()).with_limits(
        crate::reactor::limits::ReactorLimits {
            queue_max_bytes: 1,
            ..crate::reactor::limits::ReactorLimits::OFF
        },
    );
    scheduler
        .load_graph(counting_graph(Arc::new(AtomicU32::new(0))))
        .await
        .unwrap();
    let scope = crate::reactor::endpoints::EndpointScope::untenanted();
    registry
        .get_reactor_handle("burst", scope)
        .await
        .expect("the reactor of the graph")
        .pause();
    let send = |registry: EndpointRegistry| async move {
        registry
            .send_to_accumulator_waiting("alpha", scope, b"1".to_vec())
            .await
    };
    while tokio::time::timeout(
        std::time::Duration::from_millis(300),
        send(registry.clone()),
    )
    .await
    .is_ok()
    {}
    let waits = tokio::spawn(send(registry.clone()));
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(!waits.is_finished());

    scheduler.shutdown_all().await;
    let ended = tokio::time::timeout(std::time::Duration::from_secs(1), waits)
        .await
        .expect("the push ends")
        .unwrap();
    assert!(ended.is_err(), "{ended:?}");
}
