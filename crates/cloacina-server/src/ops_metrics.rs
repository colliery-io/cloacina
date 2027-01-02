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

//! The publisher of operational metrics (CLOACINA-T-0718).
//!
//! On a fixed tick, it gathers a snapshot of the health of the server itself
//! (server, compiler, fleet, reconciler). It pushes the snapshot to the
//! Operations UI over the WS substrate. It pushes **directly to the in-memory
//! delivery sink**, NOT to the durable `delivery_outbox`. Ops metrics are
//! ephemeral data, and only the latest snapshot is of interest. The durable
//! path would collect rows with no retention. The publisher runs only while a
//! subscriber has a connection, so it gathers nothing when no Operations page
//! is open.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use cloacina::registry::error::RegistryError;
use cloacina::registry::workflow_registry as registry;
use cloacina_api_types::operations::{OpsMetricsEvent, ReconcilerStatus, ServerHealthLite};
use cloacina_api_types::{AgentInfo, CompilerStatus, ServerMessage};
use tokio::sync::watch;
use tracing::warn;

use crate::AppState;

/// The recipient that the Operations UI subscribes to. The delivery sink
/// matches `(recipient, tenant)` exactly. CLOACINA-T-0779 publishes a SEPARATE
/// snapshot for each tenant under this recipient. Thus each connection gets
/// the operational state of its OWN tenant: `None` for an admin, the tenant
/// for the key of a tenant. A connection with no tenant is the connection of
/// an admin. The delivery socket refuses a key with no tenant that is not an
/// admin (CLOACINA-T-1053).
const OPS_RECIPIENT: &str = "ops_metrics:global";

/// The interval between two publishes.
const PUBLISH_INTERVAL: Duration = Duration::from_secs(5);

/// Starts the background publisher of ops metrics.
pub fn spawn(state: AppState, mut shutdown: watch::Receiver<bool>) {
    tokio::spawn(async move {
        // Monotonic push id (NOT a DB row id) for the SDK's dedup window.
        let id_counter = AtomicI64::new(1);
        // Poll for subscribers every second (cheap — just a recipient check) so a
        // newly-connected UI gets its first snapshot within ~1s instead of waiting
        // up to PUBLISH_INTERVAL for the next global tick. That wait was the
        // cold-start that made live pages look "down" on open (CLOACINA-T-0774).
        // Snapshots are still only gathered + pushed on the PUBLISH_INTERVAL
        // cadence once a subscriber is connected, plus once immediately when one
        // first connects.
        const CHECK: Duration = Duration::from_secs(1);
        let mut ticker = tokio::time::interval(CHECK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // CLOACINA-T-0779: per-tenant ops. Each connection subscribes to OPS under
        // its own tenant (admin = None; a scoped key = its tenant), and the
        // delivery sink matches (recipient, tenant) exactly — so we publish a
        // SEPARATE, tenant-scoped snapshot to each connected view. A tenant sees
        // its own build queue / reconciler / fleet / graph health, never another's.
        let mut last_listening: HashSet<Option<String>> = HashSet::new();
        // The last snapshot of each view with a subscriber. When a read fails,
        // the next snapshot takes that part from here (CLOACINA-T-1791).
        let mut snapshots: HashMap<Option<String>, OpsMetricsEvent> = HashMap::new();
        let mut since_publish = PUBLISH_INTERVAL; // force a publish on first connect
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    // Candidate views: admin (None), the `public` tenant, and every
                    // tenant schema. We only gather for views with a live
                    // subscriber, so the cost is a single list query + one
                    // has_recipient check per candidate when nobody's watching.
                    let mut views: Vec<Option<String>> = vec![None, Some("public".to_string())];
                    if let Ok(schemas) =
                        cloacina::database::DatabaseAdmin::new(state.database.clone())
                            .list_tenant_schemas()
                            .await
                    {
                        views.extend(schemas.into_iter().map(Some));
                    }
                    let listening: HashSet<Option<String>> = views
                        .into_iter()
                        .filter(|v| state.delivery_sink.has_recipient(OPS_RECIPIENT, v.as_deref()))
                        .collect();
                    snapshots.retain(|view, _| listening.contains(view));
                    if listening.is_empty() {
                        last_listening.clear();
                        since_publish = PUBLISH_INTERVAL;
                        continue;
                    }
                    since_publish += CHECK;
                    let due = since_publish >= PUBLISH_INTERVAL;
                    for view in &listening {
                        // Publish on the interval, plus immediately when a view
                        // first connects (so its page populates within ~1s).
                        if !due && last_listening.contains(view) {
                            continue;
                        }
                        let last = snapshots.get(view);
                        let Some(event) = gather(&state, view.as_deref(), last).await else {
                            continue;
                        };
                        match serde_json::to_vec(&event) {
                            Ok(bytes) => {
                                let id = id_counter.fetch_add(1, Ordering::Relaxed);
                                let msg = ServerMessage::push(
                                    id,
                                    "ops_metrics",
                                    OPS_RECIPIENT,
                                    view.clone(),
                                    &bytes,
                                );
                                state
                                    .delivery_sink
                                    .push_direct(OPS_RECIPIENT, view.as_deref(), msg);
                            }
                            Err(e) => warn!(error = %e, "ops_metrics: serialize failed"),
                        }
                        snapshots.insert(view.clone(), event);
                    }
                    if due {
                        since_publish = Duration::ZERO;
                    }
                    last_listening = listening;
                }
            }
        }
    });
}

/// Whether an item of `item_tenant` is in the ops view of `view`.
/// CLOACINA-T-0779: the `None` view is the admin view, which sees each item.
/// Each other view matches the tenant exactly. Thus a tenant sees only its
/// own operational state.
///
/// CLOACINA-T-1053: `public` is a tenant as the others are. Its agents and
/// graphs carry `Some("public")` (CLOACINA-T-0817), so the `public` view
/// matches them exactly. An item with no tenant (an agent that a key with no
/// tenant registered) is in the admin view only.
fn in_view(item_tenant: Option<&str>, view: Option<&str>) -> bool {
    match view {
        None => true,
        Some(t) => item_tenant == Some(t),
    }
}

/// The value of a read, or `None` after an error, which goes to the log.
fn logged<T>(what: &str, read: Result<T, RegistryError>) -> Option<T> {
    read.inspect_err(|e| warn!(error = %e, "ops_metrics: {what} failed"))
        .ok()
}

/// Gathers one operational-metrics snapshot for the tenant of a view
/// (CLOACINA-T-0779). It replaces the four old REST pollers: `/health` and
/// `/ready`, `GET /v1/compiler/status`, `GET /v1/agents`, and the counts of
/// the reconciler and of package availability. `view` is `None` for the
/// admin view, or a tenant for the Operations page of a tenant. Thus each
/// tenant sees its own build queue, reconciler, fleet and graph health, and
/// never those of a different tenant.
///
/// After a failed read, a part keeps its value of `last`, the snapshot before.
/// `None`: such a part has no value yet, so there is nothing true to show
/// (CLOACINA-T-1791).
// Cognitive complexity 29 (limit 25), 15 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn gather(
    state: &AppState,
    view: Option<&str>,
    last: Option<&OpsMetricsEvent>,
) -> Option<OpsMetricsEvent> {
    // The database for this view: the tenant's schema, or admin for the global
    // view. `resolve("public")` returns the admin (public-schema) db. A tenant
    // whose database does not resolve never gets the numbers of the admin
    // schema: they are those of the tenant `public`.
    let db = match view {
        Some(t) => state
            .tenant_databases
            .resolve(t, &state.database)
            .await
            .inspect_err(
                |e| warn!(tenant = %t, error = %e, "ops_metrics: no database for the tenant"),
            )
            .ok(),
        None => Some(state.database.clone()),
    };

    // ── Server health rollup, scoped to this view. Deliberately RICHER than
    //    `/ready` (CLOACINA-T-0916): the LB readiness probe is platform-scoped
    //    (DB only), but the operations UI still wants crashed computation
    //    graphs surfaced here — informational, not a pool-ejection signal. ──
    let db_ready = match &db {
        Some(db) => db.get_postgres_connection().await.is_ok(),
        None => false,
    };
    let graphs = state.graph_scheduler.list_graphs().await;
    let crashed: Vec<String> = graphs
        .iter()
        .filter(|g| in_view(g.tenant_id.as_deref(), view) && !g.running)
        .map(|g| g.name.clone())
        .collect();
    let ready = db_ready && crashed.is_empty();
    let reason = if !db_ready {
        Some("database unreachable".to_string())
    } else if !crashed.is_empty() {
        Some(format!(
            "crashed computation graphs: {}",
            crashed.join(", ")
        ))
    } else {
        None
    };
    let server = ServerHealthLite {
        alive: true,
        ready,
        reason,
        tasks_run_in_process: Some(state.tasks_run_in_process),
    };

    // ── Compiler / build pipeline (same mapping as GET /v1/compiler/status),
    //    scoped to this view's schema (its own pending/building/heartbeat). ──
    let compiler = match &db {
        Some(db) => logged("build_queue_stats", registry::build_queue_stats(db).await),
        None => None,
    };
    let compiler = match compiler {
        Some(s) => {
            let status = if s.building > 0 {
                "building"
            } else if s.pending > 0 {
                "backlogged"
            } else {
                "idle"
            };
            CompilerStatus {
                status: status.to_string(),
                pending: s.pending,
                building: s.building,
                seconds_since_heartbeat: s
                    .heartbeat_at
                    .map(|h| (chrono::Utc::now() - h).num_seconds().max(0) as u64),
                last_success_at: s.last_success_at.map(|t| t.to_rfc3339()),
                last_failure_at: s.last_failure_at.map(|t| t.to_rfc3339()),
                tenants: Vec::new(),
            }
        }
        None => last?.compiler.clone(),
    };

    // ── Fleet roster (same mapping as GET /v1/agents). CLOACINA-T-0916: read
    //    from the DB-backed roster so the ops view spans every replica. ──
    let now = chrono::Utc::now();
    let fleet: Vec<AgentInfo> = match state.agent_registry.live_agents().await {
        Ok(agents) => agents
            .into_iter()
            .filter(|r| in_view(r.tenant_id.as_deref(), view))
            .map(|r| AgentInfo {
                agent_id: r.agent_id,
                target_triple: r.target_triple,
                max_concurrency: r.max_concurrency,
                in_flight: r.in_flight,
                available_capacity: r.available_capacity,
                seconds_since_heartbeat: (now - r.last_heartbeat_at.0).num_seconds().max(0) as u64,
                capabilities: r.capabilities,
                tenant_id: r.tenant_id,
            })
            .collect(),
        Err(e) => {
            warn!(error = %e, "ops_metrics: fleet roster read failed");
            last?.fleet.clone()
        }
    };

    // ── Reconciler / package availability, scoped to this view's schema. ──
    let reconciler = match &db {
        Some(db) => logged("reconciler_stats", registry::reconciler_stats(db).await),
        None => None,
    };
    let reconciler = match reconciler {
        Some(s) => ReconcilerStatus {
            status: if s.failed > 0 { "errors" } else { "ok" }.to_string(),
            built: s.built,
            failed: s.failed,
            last_built_at: s.last_built_at.map(|t| t.to_rfc3339()),
        },
        None => last?.reconciler.clone(),
    };

    Some(OpsMetricsEvent {
        server,
        compiler,
        fleet,
        reconciler,
        ts: chrono::Utc::now().to_rfc3339(),
    })
}

#[cfg(test)]
mod tests {
    use super::{OPS_RECIPIENT, in_view};

    // CLOACINA-T-1053: only the admin view (`None`) sees every tenant.
    #[test]
    fn admin_view_sees_every_item() {
        assert!(in_view(Some("acme"), None));
        assert!(in_view(Some("public"), None));
        assert!(in_view(None, None));
    }

    #[test]
    fn tenant_view_sees_its_own_items_only() {
        assert!(in_view(Some("acme"), Some("acme")));
        assert!(!in_view(Some("globex"), Some("acme")));
        assert!(!in_view(Some("public"), Some("acme")));
        assert!(!in_view(None, Some("acme")));
    }

    // `public` is a tenant: its view holds the items that carry `public`, not
    // the items with no tenant.
    #[test]
    fn public_view_is_the_public_tenant_not_the_items_with_no_tenant() {
        assert!(in_view(Some("public"), Some("public")));
        assert!(!in_view(None, Some("public")));
        assert!(!in_view(Some("acme"), Some("public")));
    }

    // CLOACINA-T-1566: a snapshot of a server from before
    // `server.tasks_run_in_process` still reads, and the field has no value.
    #[test]
    fn a_snapshot_with_no_tasks_run_in_process_reads_as_not_reported() {
        let old = serde_json::json!({
            "server": { "alive": true, "ready": true, "reason": null },
            "compiler": {
                "status": "idle", "pending": 0, "building": 0,
                "seconds_since_heartbeat": null,
                "last_success_at": null, "last_failure_at": null
            },
            "fleet": [],
            "reconciler": { "status": "ok", "built": 0, "failed": 0, "last_built_at": null },
            "ts": "2026-01-01T00:00:00Z"
        });
        let event: cloacina_api_types::OpsMetricsEvent =
            serde_json::from_value(old).expect("an old snapshot reads");
        assert_eq!(event.server.tasks_run_in_process, None);
    }

    // CLOACINA-T-0952: the ops stream must fan out to every tab on a tenant.
    #[test]
    fn ops_recipient_is_broadcast() {
        assert!(crate::delivery_sink::is_broadcast_recipient(OPS_RECIPIENT));
    }
}
