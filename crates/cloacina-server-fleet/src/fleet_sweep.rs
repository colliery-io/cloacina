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

//! One tick of the fleet heartbeat sweeper (CLOACINA-T-0634, CLOACINA-T-1190).
//!
//! Each replica runs a tick once per heartbeat interval:
//!
//! 1. It evicts the agents whose heartbeat is older than the liveness window.
//!    It moves their open work packets to a live agent of the same tenant.
//!    After a database outage, it evicts no agent for one liveness window
//!    after the database comes back. Thus live agents can send a heartbeat
//!    again (CLOACINA-T-1191, [`AgentRegistry::sweep_dead`]).
//! 2. It closes the delivery socket of each agent on this replica that has no
//!    roster row (CLOACINA-T-1190). The session of an agent lasts as long as
//!    its socket. After a Postgres outage, no agent can write a heartbeat.
//!    Then the sweep can evict an agent whose socket stays open. That agent
//!    gets no work and does not know it. When its socket closes, it opens a
//!    new session and registers again.

use std::collections::HashSet;

use cloacina_fleet_protocol::{AGENT_RECIPIENT_PREFIX, WORK_PACKET_KIND};
use tracing::{info, warn};

use crate::agent_registry::AgentRegistry;
use crate::delivery_sink::WsDeliverySink;

/// The gauge of the agent sockets that one tick found with no roster row,
/// and closed (CLOACINA-T-1190). There is one per replica.
pub(crate) const UNREGISTERED_SOCKETS_GAUGE: &str = "cloacina_fleet_agent_sockets_unregistered";

/// The counter of the agent sockets that the sweep closed, on the replica
/// that closed them (CLOACINA-T-1245). A scrape between two ticks still sees
/// a close that the gauge no longer shows.
pub(crate) const CLOSED_SOCKETS_COUNTER: &str = "cloacina_fleet_agent_sockets_closed_total";

/// One tick of the fleet heartbeat sweeper. The tick logs errors, and the
/// next tick tries again.
pub async fn sweep_tick(
    registry: &AgentRegistry,
    outbox: &cloacina::dal::DAL,
    wake: &cloacina::delivery::WakeHandle,
    sink: &WsDeliverySink,
    reactors: Option<&crate::reactor_assigner::ReactorAssigner>,
) {
    match registry.sweep_dead().await {
        Ok(dead) => {
            // CLOACINA-T-1317: a dead agent's reactor starts are closed, not
            // moved: each carries the epoch of its owner.
            let work_only = match reactors {
                Some(reactors) => close_starts(reactors, &dead).await,
                None => HashSet::new(),
            };
            reclaim(registry, outbox, wake, &dead, &work_only).await
        }
        Err(e) => warn!(error = %e, "fleet: heartbeat sweep failed"),
    }
    // CLOACINA-T-1317: each reactor with no live owner gets one, at a new
    // epoch: after an agent died, and when the first agent of a tenant
    // connects.
    if let Some(reactors) = reactors {
        reactors.tick().await;
    }
    match close_unregistered_sockets(registry, sink).await {
        Ok(closed) => {
            metrics::gauge!(UNREGISTERED_SOCKETS_GAUGE).set(closed as f64);
            metrics::counter!(CLOSED_SOCKETS_COUNTER).increment(closed as u64);
        }
        // The roster cannot be read (the database is away): no socket is
        // closed, and the gauge keeps its value.
        Err(e) => warn!(
            error = %e,
            "fleet: the roster could not be read; no agent socket is closed this tick"
        ),
    }
}

/// Closes the reactor starts of each dead agent. Returns the agents for which a
/// read or a write failed (CLOACINA-T-1791).
async fn close_starts<'a>(
    reactors: &crate::reactor_assigner::ReactorAssigner,
    dead: &'a [cloacina_service_dal::FleetAgent],
) -> HashSet<&'a str> {
    let mut failed = HashSet::new();
    for agent in dead {
        if !reactors.close_starts_of(&agent.agent_id).await {
            failed.insert(agent.agent_id.as_str());
        }
    }
    failed
}

/// Closes the delivery socket of each agent on this replica that has no
/// roster row (CLOACINA-T-1190). Returns the closed sockets. A roster read
/// that fails stops the pass: on an error, the pass closes nothing.
async fn close_unregistered_sockets(
    registry: &AgentRegistry,
    sink: &WsDeliverySink,
) -> Result<usize, cloacina::error::ValidationError> {
    let mut closed = 0;
    for (agent_id, tenant) in sink.connected_agents() {
        if registry.agent_owner(&agent_id).await?.is_some() {
            continue;
        }
        let recipient = format!("{AGENT_RECIPIENT_PREFIX}{agent_id}");
        let n = sink.close(&recipient, tenant.as_deref());
        if n > 0 {
            closed += n;
            warn!(
                agent_id = %agent_id,
                tenant = ?tenant,
                "fleet: the agent has no roster row (evicted or removed) but its delivery \
                 socket is open on this replica; the socket is closed so the agent registers again"
            );
        }
    }
    Ok(closed)
}

/// Moves the open rows of the dead agent `from` to the agent `to`: each row, or
/// only the work packets. Returns how many moved.
async fn move_rows(
    outbox: &cloacina::dal::DAL,
    from: &cloacina_service_dal::FleetAgent,
    to: &str,
    work_only: bool,
) -> Result<usize, cloacina::error::ValidationError> {
    let rows = outbox.delivery_outbox();
    let old = format!("{AGENT_RECIPIENT_PREFIX}{}", from.agent_id);
    let new = format!("{AGENT_RECIPIENT_PREFIX}{to}");
    if work_only {
        rows.reassign_open_rows_of_kind(&old, &new, WORK_PACKET_KIND, from.tenant_id.as_deref())
            .await
    } else {
        rows.reassign_open_rows(&old, &new).await
    }
}

/// Moves the open work of the agents that the sweep just evicted to a live
/// agent of the same tenant (CLOACINA-T-0634). Of an agent in `work_only`,
/// only the work packets move (CLOACINA-T-1791). The rows of its reactors
/// belong to the next owner of each reactor, which the assigner names.
// Cognitive complexity 44 (limit 25), 9 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
async fn reclaim(
    registry: &AgentRegistry,
    outbox: &cloacina::dal::DAL,
    wake: &cloacina::delivery::WakeHandle,
    dead: &[cloacina_service_dal::FleetAgent],
    work_only: &HashSet<&str>,
) {
    if dead.is_empty() {
        return;
    }
    info!(
        evicted = ?dead,
        "fleet: heartbeat sweeper evicted stale agent(s)"
    );
    metrics::counter!("cloacina_fleet_agents_evicted_total").increment(dead.len() as u64);

    // Re-target each dead agent's in-flight work to a live agent so it is
    // not pinned to a recipient whose connection is gone (which would spin
    // on NoRoute). The work keeps its task_execution_id, so the
    // FleetExecutor's awaiting rendezvous receives the new agent's result
    // unchanged. If no live agent exists, the rows stay put and the
    // FleetExecutor's timeout → retry path still recovers the task.
    for dead_rec in dead {
        let dead_id = &dead_rec.agent_id;
        // CLOACINA-T-0916: the target comes from the DB-read live roster: an
        // agent connected to ANY replica is eligible (the reassigned outbox
        // rows are delivered by whichever replica holds its socket).
        let snap = match registry.live_agents().await {
            Ok(snap) => snap,
            Err(e) => {
                warn!(
                    dead_agent = %dead_id,
                    error = %e,
                    "fleet: reclaim roster read failed"
                );
                continue;
            }
        };
        // Only to a live agent in the SAME tenant as the dead one (REQ-008
        // tenant isolation), greedy on most free capacity.
        let target = snap
            .iter()
            .filter(|a| a.available_capacity > 0 && a.tenant_id == dead_rec.tenant_id)
            .max_by_key(|a| a.available_capacity);
        match target {
            Some(t) => match move_rows(
                outbox,
                dead_rec,
                &t.agent_id,
                work_only.contains(dead_id.as_str()),
            )
            .await
            {
                Ok(n) if n > 0 => {
                    info!(
                        dead_agent = %dead_id,
                        target_agent = %t.agent_id,
                        reassigned = n,
                        "fleet: reclaimed dead agent's in-flight work"
                    );
                    metrics::counter!("cloacina_fleet_work_reassigned_total").increment(n as u64);
                    wake.wake();
                }
                Ok(_) => {}
                Err(e) => warn!(
                    dead_agent = %dead_id,
                    error = %e,
                    "fleet: reclaim reassign failed"
                ),
            },
            None => warn!(
                dead_agent = %dead_id,
                "fleet: no live agent to reclaim work; FleetExecutor timeout will retry"
            ),
        }
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use cloacina::database::{Database, test_database};
    use cloacina::delivery::{DeliveryOutcome, DeliverySink};
    use cloacina::models::delivery_outbox::DeliveryOutbox;
    use cloacina_service_dal::FleetAgentRegistration;
    use std::time::Duration;

    const AGENT: &str = "agent-1";
    const TENANT: &str = "public";

    async fn register(registry: &AgentRegistry) {
        register_as(registry, AGENT).await
    }

    async fn register_as(registry: &AgentRegistry, agent_id: &str) {
        registry
            .register(
                FleetAgentRegistration {
                    agent_id: agent_id.to_string(),
                    target_triple: "x86_64-unknown-linux-gnu".to_string(),
                    capabilities: vec![],
                    max_concurrency: 2,
                    cpu_millis: None,
                    memory_bytes: None,
                    agent_version: None,
                    protocol_version: None,
                    plugin_interface_version: None,
                },
                Vec::new(),
                &cloacina::security::ownership::Principal {
                    key_id: uuid::Uuid::nil(),
                    tenant_id: Some(TENANT.to_string()),
                    is_admin: false,
                },
            )
            .await
            .expect("register")
            .expect("the agent id is free");
    }

    fn packet() -> DeliveryOutbox {
        DeliveryOutbox {
            id: 1,
            recipient: format!("agent:{AGENT}"),
            kind: "work".to_string(),
            tenant_id: Some(TENANT.to_string()),
            payload: b"x".to_vec(),
            delivery_state: "pending".to_string(),
            delivery_attempts: 0,
            created_at: cloacina::database::universal_types::UniversalTimestamp::now(),
            delivered_at: None,
            acked_at: None,
        }
    }

    /// CLOACINA-T-1190: after a Postgres outage, the sweep evicts an agent whose
    /// socket is open on this replica. The tick closes that socket. The agent
    /// registers again, connects again and gets its work.
    #[tokio::test]
    async fn an_evicted_agent_loses_its_socket_and_gets_work_once_it_registers_again() {
        let db = test_database().await;
        let outbox = cloacina::dal::DAL::new(db.clone());
        // A liveness window of one second: the outage is longer.
        let registry = AgentRegistry::new(db, Duration::from_secs(1));
        let sink = WsDeliverySink::new();
        let wake = cloacina::delivery::WakeHandle::new();
        let recipient = format!("agent:{AGENT}");

        register(&registry).await;
        let (_, mut socket) = sink.register(&recipient, Some(TENANT));

        // No heartbeat for longer than the window, as while Postgres is
        // away; the next tick evicts the agent.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        sweep_tick(&registry, &outbox, &wake, &sink, None).await;
        assert!(
            registry.agent_owner(AGENT).await.unwrap().is_none(),
            "the sweep evicted the agent"
        );
        let closed = tokio::time::timeout(Duration::from_secs(2), socket.recv()).await;
        assert!(
            matches!(closed, Ok(None)),
            "the socket of an agent with no roster row is closed, got {closed:?}"
        );
        assert!(!sink.has_recipient(&recipient, Some(TENANT)));

        // The agent's new session: it registers again, then connects.
        register(&registry).await;
        let (_, mut socket) = sink.register(&recipient, Some(TENANT));
        sweep_tick(&registry, &outbox, &wake, &sink, None).await;
        assert!(
            sink.has_recipient(&recipient, Some(TENANT)),
            "a registered agent keeps its socket"
        );
        let live = registry.live_agents().await.unwrap();
        let tenant = Some(TENANT.to_string());
        let picked = crate::agent_registry::select_fleet_agent(
            &live,
            &tenant,
            &crate::package_needs::PackageNeeds::default(),
            &crate::agent_registry::TaskDemand::pool("default"),
            &crate::agent_registry::FleetLoad::new(),
        )
        .map(|a| a.agent_id.clone());
        assert_eq!(picked.as_deref(), Some(AGENT), "the agent is placed again");
        assert_eq!(
            sink.deliver(&packet()).await.unwrap(),
            DeliveryOutcome::Delivered
        );
        assert!(socket.recv().await.is_some(), "the work packet arrives");
    }

    /// Renames the roster table away (`away = true`) or back. While the table is
    /// away, each roster read fails, as while Postgres is away.
    async fn roster_away(db: &Database, away: bool) {
        use diesel::RunQueryDsl;
        let sql = if away {
            "ALTER TABLE fleet_agents RENAME TO fleet_agents_away"
        } else {
            "ALTER TABLE fleet_agents_away RENAME TO fleet_agents"
        };
        let conn = db.get_sqlite_connection().await.expect("connection");
        conn.interact(move |c| diesel::sql_query(sql).execute(c))
            .await
            .expect("interact")
            .expect("rename");
    }

    /// CLOACINA-T-1191: after a database outage longer than the liveness window,
    /// the sweep evicts no agent until one window after the database comes back.
    /// An agent that sends a heartbeat in that window keeps its roster row and
    /// its work. The sweep evicts an agent that is silent for the full window.
    #[tokio::test]
    async fn after_an_outage_the_sweep_waits_one_window_before_it_evicts() {
        const SILENT: &str = "agent-silent";
        let db = test_database().await;
        let outbox = cloacina::dal::DAL::new(db.clone());
        let registry = AgentRegistry::new(db.clone(), Duration::from_secs(1));
        let sink = WsDeliverySink::new();
        let wake = cloacina::delivery::WakeHandle::new();

        register(&registry).await;
        register_as(&registry, SILENT).await;
        let packet = outbox
            .delivery_outbox()
            .enqueue(cloacina::models::delivery_outbox::NewDeliveryOutbox {
                recipient: format!("agent:{AGENT}"),
                kind: "work".to_string(),
                tenant_id: Some(TENANT.to_string()),
                payload: b"x".to_vec(),
            })
            .await
            .expect("enqueue");

        // The database is away for longer than the window.
        roster_away(&db, true).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        sweep_tick(&registry, &outbox, &wake, &sink, None).await;
        roster_away(&db, false).await;

        // The first tick after the return evicts nothing.
        sweep_tick(&registry, &outbox, &wake, &sink, None).await;
        assert!(
            registry.agent_owner(AGENT).await.unwrap().is_some(),
            "the first sweep after the return keeps an agent with an old heartbeat"
        );
        assert!(registry.agent_owner(SILENT).await.unwrap().is_some());

        // One agent heartbeats; the other stays silent for a full window.
        assert!(registry.record_heartbeat(AGENT, 1, 1).await.unwrap());
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert!(registry.record_heartbeat(AGENT, 1, 1).await.unwrap());
        sweep_tick(&registry, &outbox, &wake, &sink, None).await;
        assert!(
            registry.agent_owner(SILENT).await.unwrap().is_some(),
            "no eviction before one window since the return"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(registry.record_heartbeat(AGENT, 1, 1).await.unwrap());
        sweep_tick(&registry, &outbox, &wake, &sink, None).await;

        assert!(
            registry.agent_owner(SILENT).await.unwrap().is_none(),
            "an agent silent for a full window after the return is evicted"
        );
        assert!(
            registry.agent_owner(AGENT).await.unwrap().is_some(),
            "an agent that heartbeats after the return is kept"
        );
        let row = outbox
            .delivery_outbox()
            .get(packet.id)
            .await
            .unwrap()
            .expect("the packet");
        assert_eq!(
            row.recipient,
            format!("agent:{AGENT}"),
            "the work of a kept agent is not moved"
        );
    }

    /// CLOACINA-T-1245: each socket that the sweep closes adds one to the
    /// counter. A tick that closes no socket adds nothing. The recorder is local
    /// to this thread, so the test runs its own current-thread runtime.
    #[test]
    fn the_counter_counts_the_sockets_the_sweep_closed() {
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let counted = |text: &str| -> Option<String> {
            text.lines()
                .find(|l| l.starts_with(CLOSED_SOCKETS_COUNTER))
                .map(|l| {
                    l.trim_start_matches(CLOSED_SOCKETS_COUNTER)
                        .trim()
                        .to_string()
                })
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        metrics::with_local_recorder(&recorder, || {
            rt.block_on(async {
                let db = test_database().await;
                let outbox = cloacina::dal::DAL::new(db.clone());
                let registry = AgentRegistry::new(db, Duration::from_secs(1));
                let sink = WsDeliverySink::new();
                let wake = cloacina::delivery::WakeHandle::new();
                let recipient = format!("agent:{AGENT}");

                register(&registry).await;
                let (_, _socket) = sink.register(&recipient, Some(TENANT));
                tokio::time::sleep(Duration::from_millis(1200)).await;
                sweep_tick(&registry, &outbox, &wake, &sink, None).await;
                assert!(!sink.has_recipient(&recipient, Some(TENANT)));
                assert_eq!(counted(&handle.render()).as_deref(), Some("1"));

                // The agent registers again: the next tick closes nothing.
                register(&registry).await;
                let (_, _socket) = sink.register(&recipient, Some(TENANT));
                sweep_tick(&registry, &outbox, &wake, &sink, None).await;
                assert!(sink.has_recipient(&recipient, Some(TENANT)));
                assert_eq!(counted(&handle.render()).as_deref(), Some("1"));
            })
        });
    }

    /// The tick closes only agent sockets with no roster row. A registered agent
    /// and the sockets of other recipients stay open.
    #[tokio::test]
    async fn a_registered_agent_and_other_recipients_keep_their_sockets() {
        let db = test_database().await;
        let outbox = cloacina::dal::DAL::new(db.clone());
        let registry = AgentRegistry::new(db, Duration::from_secs(60));
        let sink = WsDeliverySink::new();
        let wake = cloacina::delivery::WakeHandle::new();

        register(&registry).await;
        let (_, _agent) = sink.register(&format!("agent:{AGENT}"), Some(TENANT));
        let (_, _events) = sink.register("exec_events:e1", Some(TENANT));
        sweep_tick(&registry, &outbox, &wake, &sink, None).await;
        assert!(sink.has_recipient(&format!("agent:{AGENT}"), Some(TENANT)));
        assert!(sink.has_recipient("exec_events:e1", Some(TENANT)));
    }
}
