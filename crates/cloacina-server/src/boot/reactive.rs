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

//! The computation graph layer of the server: the graph scheduler with its
//! cross-replica ownership, the delivery substrate, and the ownership
//! watchdog.

use super::LOG_TARGET;
use std::sync::Arc;

use anyhow::Result;
use cloacina::computation_graph::registry::EndpointRegistry;
use cloacina::computation_graph::scheduler::ComputationGraphScheduler;
use cloacina::database::Database;
use tracing::{info, warn};

use crate::{
    REACTOR_OWNERSHIP_CHECK_INTERVAL, REACTOR_OWNERSHIP_INDETERMINATE_TOLERANCE, ServerRunConfig,
    ServerTenantDals, TenantDatabaseCache,
};

/// The graph scheduler and the handles that the computation graph layer
/// shares with the rest of the server.
pub(crate) struct Reactive {
    /// The registry of graph endpoints. Each endpoint has a tenant.
    pub(crate) endpoint_registry: EndpointRegistry,
    /// The DAL of the global tables, on the admin pool.
    pub(crate) unified_dal: cloacina::dal::unified::DAL,
    /// The pool of each tenant schema.
    pub(crate) tenant_database_cache: Arc<TenantDatabaseCache>,
    /// The graph scheduler of this replica.
    pub(crate) graph_scheduler: Arc<ComputationGraphScheduler>,
}

/// Builds the graph scheduler. On Postgres it also opens the ownership
/// session of this replica, which holds the reactor advisory locks of the
/// replica on one pooled connection.
///
/// # Errors
///
/// It gives an error when the ownership session does not open. The server
/// does not start without it.
pub(crate) async fn build_graph_scheduler(
    config: &ServerRunConfig,
    admin_database: &Database,
    public_database: &Database,
) -> Result<Reactive> {
    // CLOACINA-T-1053: the server's registry requires a tenant on every
    // graph endpoint. The reconciler of each runner stamps its tenant
    // (`public` for the admin runner), so no graph loads with the allow-all
    // policy of embedded use, and a key reaches its own tenant's graphs only.
    let endpoint_registry = EndpointRegistry::requiring_tenants();
    // CLOACINA-T-1080: the admin DAL (global tables); the global runner's
    // own database is `public`'s pool.
    let unified_dal = cloacina::dal::unified::DAL::new(admin_database.clone());
    // CLOACINA-T-0862: the per-tenant schema-scoped `Database` cache, shared by
    // the routes (via AppState), the fleet secret resolver factory and the
    // graph scheduler: they must resolve the same tenant schemas.
    // CLOACINA-T-1080: `public` resolves to its own pool.
    let tenant_database_cache = Arc::new(
        TenantDatabaseCache::new(config.database_url.clone()).with_public(public_database.clone()),
    );
    // CLOACINA-T-1080: each tenant's reactive state, firings and recovery
    // events are in its own schema, through its own pool.
    let mut graph_scheduler_inner =
        ComputationGraphScheduler::with_dal(endpoint_registry.clone(), unified_dal.clone())
            .with_tenant_dals(Arc::new(ServerTenantDals::new(
                tenant_database_cache.clone(),
                admin_database.clone(),
            )))
            // CLOACINA-T-1380: a reactor that runs in this process (single
            // trust) has the same size limits as a reactor on an agent.
            .with_limits(crate::reactor_assigner::configured_limits());

    // CLOACINA-T-0851 / ADR CLOACINA-A-0012: install cross-replica reactor
    // ownership. Every server replica takes ONE dedicated pooled connection —
    // the "ownership session" — which carries all of this replica's reactor
    // advisory locks. Operators sizing the pool must account for that one
    // reserved connection per replica.
    //
    // Installed unconditionally on Postgres, not only when multi-replica:
    // with a single replica every claim simply succeeds locally and the
    // watchdog always confirms, so behaviour is unchanged. There is no reliable
    // way for a replica to know how many peers exist, and a coordination
    // mechanism that is only switched on when someone remembers to is one that
    // will be off during the incident.
    //
    // A failure here FAILS STARTUP rather than degrading quietly. Running the
    // reactive layer without coordination is precisely the split-brain this
    // exists to prevent, and it is invisible from the outside — a replica would
    // happily process a stream that another replica also owns. Refusing to
    // start is loud, recoverable, and honest about what is wrong.
    #[cfg(feature = "postgres")]
    {
        use cloacina::computation_graph::reactor_ownership::{OwnershipSession, PostgresOwnership};

        let session = OwnershipSession::connect(admin_database)
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "failed to establish the reactor-ownership session: {e}. This connection \
                     carries this replica's reactor advisory locks; without it the reactive \
                     layer cannot guarantee that only one replica runs a given reactor, so \
                     the server refuses to start rather than risk two replicas processing \
                     the same stream."
                )
            })?;
        // CLOACINA-A-0012 Amendment 3: publish this replica's address on every won
        // claim so injects landing on other replicas can be steered here.
        // CLOACINA_ADVERTISED_ADDRESS is injected by the Helm chart when
        // `reactorAffinity.enabled`; absent (compose, bare-metal, chart flag
        // off) publication is skipped and misses use the outbox fallback —
        // correct, just not hot.
        let ownership = match std::env::var("CLOACINA_ADVERTISED_ADDRESS") {
            Ok(addr) if !addr.is_empty() => {
                info!(target: LOG_TARGET, address = %addr, "reactor owner-address publication enabled");
                PostgresOwnership::new(session).with_publication(
                    cloacina::computation_graph::reactor_ownership::AddressPublication {
                        dal: unified_dal.clone(),
                        advertised_address: addr,
                    },
                )
            }
            _ => {
                info!(target: LOG_TARGET,
                    "no CLOACINA_ADVERTISED_ADDRESS; owner addresses will not be published \
                     (injects that miss fall back to the delivery outbox)"
                );
                PostgresOwnership::new(session)
            }
        };
        graph_scheduler_inner.set_ownership(Arc::new(ownership));
        info!(target: LOG_TARGET, "reactor ownership session established (one pooled connection reserved)");
    }

    let graph_scheduler = Arc::new(graph_scheduler_inner);
    Ok(Reactive {
        endpoint_registry,
        unified_dal,
        tenant_database_cache,
        graph_scheduler,
    })
}

/// The delivery substrate of this replica: the WebSocket sink, the wake
/// handle of the relay, and the shutdown channel of the background loops.
pub(crate) struct Substrate {
    /// The WebSocket delivery sink of this replica.
    pub(crate) delivery_sink: Arc<crate::delivery_sink::WsDeliverySink>,
    /// Wakes the delivery relay.
    pub(crate) delivery_wake: cloacina::delivery::WakeHandle,
    /// The receiver that each background loop watches. The loops stop when
    /// the sender drops.
    pub(crate) shutdown_rx: tokio::sync::watch::Receiver<bool>,
    /// The sender of the shutdown channel. Keep it until the server stops.
    _shutdown_tx: tokio::sync::watch::Sender<bool>,
}

/// Starts the delivery relay, its Postgres `LISTEN` task, and the delivery
/// sweeper.
pub(crate) fn start_substrate(config: &ServerRunConfig, reactive: &Reactive) -> Substrate {
    // Substrate startup (COLLIERY-I-0114, tasks CLOACINA-T-0626/T-0627): construct the
    // WS delivery sink and the per-replica DeliveryRelay; spawn the relay's
    // event-driven drain loop and (on Postgres) the LISTEN task that forwards
    // NOTIFYs to the relay's wake handle. The `substrate_shutdown_tx` is
    // held in [`Substrate`] for the lifetime of `run()`; when it drops on shutdown, the spawned
    // tasks observe the receiver-side error and exit cleanly.
    let delivery_sink = Arc::new(crate::delivery_sink::WsDeliverySink::new());
    // CLOACINA-T-0851: reactive events addressed to accumulators are drained by
    // the same relay. Each replica's accumulator sink delivers only what it
    // actually hosts and answers NoRoute otherwise, so an event injected on any
    // replica reaches the one that owns the reactor without either sink needing
    // to know about the other.
    let accumulator_sink = Arc::new(
        cloacina::computation_graph::reactor_routing::AccumulatorDeliverySink::new(
            reactive.endpoint_registry.clone(),
        ),
    );
    let composite_sink = Arc::new(cloacina::delivery::CompositeDeliverySink::new(vec![
        delivery_sink.clone(),
        accumulator_sink,
    ]));
    let delivery_relay =
        cloacina::delivery::DeliveryRelay::new(reactive.unified_dal.clone(), composite_sink);
    let delivery_wake = delivery_relay.wake_handle();
    let (substrate_shutdown_tx, substrate_shutdown_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(delivery_relay.run(substrate_shutdown_rx.clone()));
    #[cfg(feature = "postgres")]
    tokio::spawn(cloacina::delivery::run_pg_listener(
        config.database_url.clone(),
        "delivery_outbox".to_string(),
        delivery_wake.clone(),
        substrate_shutdown_rx.clone(),
    ));
    // Safety-net sweeper (CLOACINA-T-0628): periodic backstop for missed NOTIFYs,
    // disconnects, and replica crashes between commit and ack. Default
    // 30s/60s cadence/threshold; backend-agnostic.
    let delivery_sweeper = cloacina::delivery::DeliverySweeper::new(
        reactive.unified_dal.clone(),
        delivery_wake.clone(),
    );
    tokio::spawn(delivery_sweeper.run(substrate_shutdown_rx.clone()));
    Substrate {
        delivery_sink,
        delivery_wake,
        shutdown_rx: substrate_shutdown_rx,
        _shutdown_tx: substrate_shutdown_tx,
    }
}

/// Starts the reactor-ownership watchdog when the graph scheduler has
/// ownership coordination. The watchdog stops when the substrate shuts down.
pub(crate) fn spawn_ownership_watchdog(reactive: &Reactive, substrate: &Substrate) {
    // CLOACINA-T-0851 / CLOACINA-A-0012 Amendment 1: reactor-ownership watchdog.
    //
    // Advisory locks auto-release when a replica DIES, which handles failover.
    // They do not help when the ownership connection drops while the replica
    // keeps running: Postgres frees the locks, another replica claims the
    // reactor, and this one would carry on running it unaware. This loop
    // re-asserts what we believe we own and halts anything we have lost.
    //
    // Cadence: with the default tolerance of 3 consecutive unverifiable checks,
    // a total loss of database contact is acted on after roughly
    // REACTOR_OWNERSHIP_CHECK_INTERVAL * 3. Short enough to bound
    // double-processing, long enough that an ordinary blip does not stop
    // healthy reactors — a reactive workload that flaps on every transient
    // error is worse than one that takes ~15s to notice a real partition.
    if reactive.graph_scheduler.has_ownership_coordination() {
        let scheduler_for_watchdog = reactive.graph_scheduler.clone();
        let mut watchdog_shutdown = substrate.shutdown_rx.clone();
        tokio::spawn(async move {
            use cloacina::computation_graph::reactor_ownership::OwnershipWatchdog;
            let mut watchdog = OwnershipWatchdog::new(REACTOR_OWNERSHIP_INDETERMINATE_TOLERANCE);
            let mut ticker = tokio::time::interval(REACTOR_OWNERSHIP_CHECK_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        let halted = scheduler_for_watchdog
                            .ownership_watchdog_tick(&mut watchdog)
                            .await;
                        if !halted.is_empty() {
                            warn!(target: LOG_TARGET,
                                count = halted.len(),
                                "reactor-ownership watchdog halted reactors this replica no \
                                 longer owns"
                            );
                        }
                    }
                    _ = watchdog_shutdown.changed() => {
                        info!(target: LOG_TARGET, "reactor-ownership watchdog shutting down");
                        break;
                    }
                }
            }
        });
    }
}
