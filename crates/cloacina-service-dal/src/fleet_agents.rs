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

//! Unified fleet-agent roster DAL (CLOACINA-T-0916).
//!
//! Stores the register and heartbeat state of each agent in ONE shared
//! table, not in an in-memory map of each replica. So each read that more
//! than one replica uses comes from the same table: same-tenant selection,
//! capacity views and the reclaim of dead agents. An agent is live when its
//! last heartbeat is recent. Readers filter on
//! `last_heartbeat_at >= now - timeout` through [`FleetAgentDAL::list_live`].
//!
//! The eviction of dead agents ([`FleetAgentDAL::sweep_dead`]) takes each
//! stale row with a compare-and-set DELETE (`WHERE agent_id = ? AND
//! last_heartbeat_at < cutoff`). When several replicas sweep at the same
//! time, exactly one owns the reclaim of each evicted agent.
//!
//! A row has an owner (CLOACINA-T-1051): its tenant and the API key that
//! registered it. [`FleetAgentDAL::register`] writes a row only when
//! [`Principal::may_register_agent`] allows it. So a key cannot take over an
//! agent id that another tenant or another key holds.
//!
//! The dispatch of work packets does not need the connection on this replica.
//! Packets go through the delivery-outbox substrate. The replica that holds
//! the delivery WebSocket of the agent delivers them (connection-ownership
//! routing, CLOACINA-A-0006).

use super::DAL;
use super::models::{NewUnifiedFleetAgent, UnifiedFleetAgent};
use cloacina::database::WriteTransaction;
use cloacina::database::schema::unified::fleet_agents;
use cloacina::database::universal_types::{UniversalTimestamp, UniversalUuid};
use cloacina::error::ValidationError;
use cloacina::security::ownership::{AgentOwner, Principal, Refusal};
use diesel::prelude::*;

/// Domain view of a roster row.
#[derive(Debug, Clone)]
pub struct FleetAgent {
    pub agent_id: String,
    pub tenant_id: Option<String>,
    pub target_triple: String,
    pub capabilities: Vec<String>,
    pub max_concurrency: u32,
    pub in_flight: u32,
    pub available_capacity: u32,
    pub registered_at: UniversalTimestamp,
    pub last_heartbeat_at: UniversalTimestamp,
    /// The API key that registered the agent. `None` on a row from before
    /// the owner column.
    pub owner_key_id: Option<uuid::Uuid>,
    /// The agent's total CPU in millicores, as it reported at registration
    /// (CLOACINA-T-1027). `None` = it reported none, and the fleet packs it by
    /// its slot count only.
    pub cpu_millis: Option<u64>,
    /// The agent's total memory in bytes (CLOACINA-T-1027). `None` as above.
    pub memory_bytes: Option<u64>,
    /// CLOACINA-T-1086: the agent's release, its protocol number and the
    /// plugin interface version of the Rust packages it loads, as it
    /// reported them at register. `None`: it reported none.
    pub agent_version: Option<String>,
    pub protocol_version: Option<u32>,
    pub plugin_interface_version: Option<u32>,
}

/// Registration input (the fields an agent supplies on `POST /v1/agent/register`).
/// The tenant and the owner of the row come from the key that registers
/// ([`FleetAgentDAL::register`]), never from the request.
#[derive(Debug, Clone)]
pub struct FleetAgentRegistration {
    pub agent_id: String,
    pub target_triple: String,
    pub capabilities: Vec<String>,
    pub max_concurrency: u32,
    /// Total CPU (millicores) and memory (bytes) of the agent
    /// (CLOACINA-T-1027). `None` when the agent reports none.
    pub cpu_millis: Option<u64>,
    pub memory_bytes: Option<u64>,
    /// CLOACINA-T-1086: the agent's release, protocol number and plugin
    /// interface version. `None` when the agent reports none.
    pub agent_version: Option<String>,
    pub protocol_version: Option<u32>,
    pub plugin_interface_version: Option<u32>,
}

fn to_domain(r: UnifiedFleetAgent) -> FleetAgent {
    FleetAgent {
        agent_id: r.agent_id,
        tenant_id: r.tenant_id,
        target_triple: r.target_triple,
        capabilities: serde_json::from_str(&r.capabilities).unwrap_or_default(),
        max_concurrency: r.max_concurrency.max(0) as u32,
        in_flight: r.in_flight.max(0) as u32,
        available_capacity: r.available_capacity.max(0) as u32,
        registered_at: r.registered_at,
        last_heartbeat_at: r.last_heartbeat_at,
        owner_key_id: r.owner_key_id.map(|u| u.0),
        // A total of zero or less is "none reported": nothing fits in it.
        cpu_millis: r
            .cpu_millis
            .and_then(|v| u64::try_from(v).ok())
            .filter(|v| *v > 0),
        memory_bytes: r
            .memory_bytes
            .and_then(|v| u64::try_from(v).ok())
            .filter(|v| *v > 0),
        agent_version: r.agent_version,
        protocol_version: r.protocol_version.and_then(|v| u32::try_from(v).ok()),
        plugin_interface_version: r
            .plugin_interface_version
            .and_then(|v| u32::try_from(v).ok()),
    }
}

/// Delete the one-time keys of an agent (CLOACINA-T-1172), on the
/// connection of the roster write. Postgres also deletes them by the
/// table's foreign key; SQLite does not check it.
macro_rules! delete_keys_of {
    ($conn:ident, $agent:expr) => {
        diesel::delete(
            cloacina::database::schema::unified::fleet_agent_keys::table
                .filter(cloacina::database::schema::unified::fleet_agent_keys::agent_id.eq($agent)),
        )
        .execute($conn)
    };
}

/// Whether an agent that reported `agent` is from before the full stop, and
/// the server is not (CLOACINA-T-1778).
fn is_before_full_stop(server: &str, agent: Option<&str>) -> bool {
    use cloacina::fleet::version::{Release, crosses_full_stop};
    match (Release::parse(server), agent.map(Release::parse)) {
        (Ok(server), Some(Ok(agent))) => crosses_full_stop(&agent, &server),
        _ => false,
    }
}

fn cutoff_for(timeout: std::time::Duration) -> UniversalTimestamp {
    let now = UniversalTimestamp::now();
    UniversalTimestamp(
        now.0
            - chrono::Duration::from_std(timeout).unwrap_or_else(|_| chrono::Duration::seconds(0)),
    )
}

/// Data access layer for the roster of the agent fleet.
#[derive(Clone)]
pub struct FleetAgentDAL<'a> {
    dal: &'a DAL,
}

impl<'a> FleetAgentDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// Register an agent for the key `by`, if the key may hold the id
    /// ([`Principal::may_register_agent`]). The row gets the tenant of the
    /// key and the key as its owner. Registration counts as a heartbeat.
    ///
    /// - No row has the id: the call inserts the row.
    /// - This key in this tenant holds the row: the call overwrites it (an
    ///   agent that restarts with the same `agent_id`).
    /// - The row has no owner and is in the tenant of the key: the call
    ///   overwrites it, and the key becomes its owner.
    /// - Any other row: the call writes nothing, and the answer is `Ok(Err(_))`.
    ///
    /// The read and the write are one transaction. The filter of the
    /// overwrite repeats the owner that the read found. So two registers for
    /// one id cannot both win. Two inserts of one new id: the second fails on
    /// the primary key, and the caller gets an error.
    pub async fn register(
        &self,
        reg: FleetAgentRegistration,
        by: &Principal,
    ) -> Result<Result<(), Refusal>, ValidationError> {
        let now = UniversalTimestamp::now();
        let by = by.clone();
        let row = NewUnifiedFleetAgent {
            agent_id: reg.agent_id,
            tenant_id: by.tenant_id.clone(),
            target_triple: reg.target_triple,
            capabilities: serde_json::to_string(&reg.capabilities)
                .unwrap_or_else(|_| "[]".to_string()),
            max_concurrency: reg.max_concurrency.min(i32::MAX as u32) as i32,
            in_flight: 0,
            available_capacity: reg.max_concurrency.min(i32::MAX as u32) as i32,
            registered_at: now,
            last_heartbeat_at: now,
            owner_key_id: Some(UniversalUuid(by.key_id)),
            cpu_millis: reg.cpu_millis.and_then(|v| i64::try_from(v).ok()),
            memory_bytes: reg.memory_bytes.and_then(|v| i64::try_from(v).ok()),
            agent_version: reg.agent_version,
            protocol_version: reg.protocol_version.and_then(|v| i32::try_from(v).ok()),
            plugin_interface_version: reg
                .plugin_interface_version
                .and_then(|v| i32::try_from(v).ok()),
        };
        let outcome = cloacina::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<Result<(), Refusal>, diesel::result::Error, _>(|conn| {
                let existing: Option<(Option<String>, Option<UniversalUuid>)> = fleet_agents::table
                    .filter(fleet_agents::agent_id.eq(&row.agent_id))
                    .select((fleet_agents::tenant_id, fleet_agents::owner_key_id))
                    .first(conn)
                    .optional()?;
                let existing = existing.map(|(tenant_id, key)| AgentOwner {
                    tenant_id,
                    owner_key_id: key.map(|k| k.0),
                });
                if let Err(refusal) = by.may_register_agent(existing.as_ref()) {
                    return Ok(Err(refusal));
                }
                let Some(existing) = existing else {
                    diesel::insert_into(fleet_agents::table)
                        .values(&row)
                        .execute(conn)?;
                    return Ok(Ok(()));
                };
                let same_id = fleet_agents::table.filter(fleet_agents::agent_id.eq(&row.agent_id));
                let written = match existing.owner_key_id {
                    Some(owner) => diesel::update(
                        same_id.filter(fleet_agents::owner_key_id.eq(UniversalUuid(owner))),
                    )
                    .set(&row)
                    .execute(conn)?,
                    None => diesel::update(same_id.filter(fleet_agents::owner_key_id.is_null()))
                        .set(&row)
                        .execute(conn)?,
                };
                // 0 rows: another register changed the owner after the read.
                Ok(if written == 1 {
                    Ok(())
                } else {
                    Err(Refusal::OtherKey)
                })
            })
        })
        .map_err(ValidationError::from)?;
        Ok(outcome)
    }

    /// Record a heartbeat: refresh `last_heartbeat_at` and the capacity
    /// fields. Returns `true` iff the agent is in the roster (`false` ⇒ the
    /// caller should tell the agent to re-register).
    ///
    /// A row that names a release from before the full stop counts as absent,
    /// and gets no write (CLOACINA-T-1778). The agent then registers again,
    /// and the register refuses it.
    pub async fn record_heartbeat(
        &self,
        agent_id: &str,
        in_flight: u32,
        available_capacity: u32,
    ) -> Result<bool, ValidationError> {
        self.record_heartbeat_as(
            cloacina::fleet::version::RELEASE,
            agent_id,
            in_flight,
            available_capacity,
        )
        .await
    }

    /// [`Self::record_heartbeat`] on a server of release `server`. The tests
    /// give the release.
    async fn record_heartbeat_as(
        &self,
        server: &str,
        agent_id: &str,
        in_flight: u32,
        available_capacity: u32,
    ) -> Result<bool, ValidationError> {
        let agent_id = agent_id.to_string();
        let server = server.to_string();
        let now = UniversalTimestamp::now();
        let affected = cloacina::interact_on_backend!(self.dal, |conn| {
            let release: Option<Option<String>> = fleet_agents::table
                .filter(fleet_agents::agent_id.eq(&agent_id))
                .select(fleet_agents::agent_version)
                .first(conn)
                .optional()?;
            if is_before_full_stop(&server, release.flatten().as_deref()) {
                return Ok(0);
            }
            diesel::update(fleet_agents::table.filter(fleet_agents::agent_id.eq(&agent_id)))
                .set((
                    fleet_agents::in_flight.eq(in_flight.min(i32::MAX as u32) as i32),
                    fleet_agents::available_capacity
                        .eq(available_capacity.min(i32::MAX as u32) as i32),
                    fleet_agents::last_heartbeat_at.eq(now),
                ))
                .execute(conn)
        })
        .map_err(ValidationError::from)?;
        Ok(affected == 1)
    }

    /// Who holds an agent id: the tenant and the owner key of its roster
    /// row. `None` when no row has the id.
    pub async fn agent_owner(&self, agent_id: &str) -> Result<Option<AgentOwner>, ValidationError> {
        let agent_id = agent_id.to_string();
        let row: Option<(Option<String>, Option<UniversalUuid>)> =
            cloacina::interact_on_backend!(self.dal, |conn| {
                fleet_agents::table
                    .filter(fleet_agents::agent_id.eq(&agent_id))
                    .select((fleet_agents::tenant_id, fleet_agents::owner_key_id))
                    .first(conn)
                    .optional()
            })
            .map_err(ValidationError::from)?;
        Ok(row.map(|(tenant_id, key)| AgentOwner {
            tenant_id,
            owner_key_id: key.map(|k| k.0),
        }))
    }

    /// All agents whose heartbeat is fresher than `timeout`: the live fleet.
    /// Each read that more than one replica uses goes through this filter:
    /// selection, capacity, operator views and autoscaler utilization.
    pub async fn list_live(
        &self,
        timeout: std::time::Duration,
    ) -> Result<Vec<FleetAgent>, ValidationError> {
        let cutoff = cutoff_for(timeout);
        let rows: Vec<UnifiedFleetAgent> = cloacina::interact_on_backend!(self.dal, |conn| {
            fleet_agents::table
                .filter(fleet_agents::last_heartbeat_at.ge(cutoff))
                .order(fleet_agents::agent_id.asc())
                .load(conn)
        })
        .map_err(ValidationError::from)?;
        Ok(rows.into_iter().map(to_domain).collect())
    }

    /// Evict agents whose heartbeat is older than `timeout`, and return the
    /// rows that THIS caller evicted. Each row gets a compare-and-set delete.
    /// When several replicas sweep at the same time, exactly one sweeper owns
    /// each stale agent. So the reclaim of a dead agent never fires twice.
    pub async fn sweep_dead(
        &self,
        timeout: std::time::Duration,
    ) -> Result<Vec<FleetAgent>, ValidationError> {
        let cutoff = cutoff_for(timeout);
        let rows: Vec<UnifiedFleetAgent> = cloacina::interact_on_backend!(self.dal, |conn| {
            let stale: Vec<UnifiedFleetAgent> = fleet_agents::table
                .filter(fleet_agents::last_heartbeat_at.lt(cutoff))
                .load(conn)?;
            let mut owned = Vec::with_capacity(stale.len());
            for row in stale {
                // CAS delete: 1 row affected ⇒ we own this eviction (a
                // concurrent sweeper — or a last-instant heartbeat — makes
                // this 0 and we skip).
                let affected = diesel::delete(
                    fleet_agents::table
                        .filter(fleet_agents::agent_id.eq(&row.agent_id))
                        .filter(fleet_agents::last_heartbeat_at.lt(cutoff)),
                )
                .execute(conn)?;
                if affected == 1 {
                    // CLOACINA-T-1172: the agent's one-time keys go with it.
                    delete_keys_of!(conn, &row.agent_id)?;
                    owned.push(row);
                }
            }
            Ok::<_, diesel::result::Error>(owned)
        })
        .map_err(ValidationError::from)?;
        Ok(rows.into_iter().map(to_domain).collect())
    }

    /// Remove an agent from the roster, with its one-time keys
    /// (CLOACINA-T-1172). Idempotent.
    pub async fn delete(&self, agent_id: &str) -> Result<(), ValidationError> {
        let agent_id = agent_id.to_string();
        cloacina::interact_on_backend!(self.dal, |conn| {
            delete_keys_of!(conn, &agent_id)?;
            diesel::delete(fleet_agents::table.filter(fleet_agents::agent_id.eq(&agent_id)))
                .execute(conn)
        })
        .map_err(ValidationError::from)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ServiceDal;
    use cloacina::database::{Database, test_database, test_database_file};
    use std::time::Duration;

    #[cfg(feature = "sqlite")]
    async fn dal_for(url: &str) -> DAL {
        let db = Database::new(url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        DAL::new(db)
    }

    #[cfg(feature = "sqlite")]
    fn key(tenant: Option<&str>) -> Principal {
        Principal {
            key_id: uuid::Uuid::new_v4(),
            tenant_id: tenant.map(str::to_string),
            is_admin: false,
        }
    }

    #[cfg(feature = "sqlite")]
    fn reg(id: &str, cap: u32) -> FleetAgentRegistration {
        FleetAgentRegistration {
            agent_id: id.to_string(),
            target_triple: "aarch64-apple-darwin".to_string(),
            capabilities: vec!["python".to_string()],
            max_concurrency: cap,
            cpu_millis: None,
            memory_bytes: None,
            agent_version: None,
            protocol_version: None,
            plugin_interface_version: None,
        }
    }

    /// CLOACINA-T-1778: on a server of 0.16, the heartbeat of an agent that
    /// registered with 0.15 is refused. An agent of 0.16
    /// keeps its session on servers of 0.16 and 0.17, in a roll in each
    /// direction.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn the_heartbeat_of_an_agent_from_before_the_full_stop_is_refused() {
        let (_dir, url) = test_database_file();
        let dal = dal_for(&url).await;
        let owner = key(Some("acme"));
        for release in ["0.15.0", "0.16.0", "0.17.0"] {
            let mut agent = reg(release, 2);
            agent.agent_version = Some(release.to_string());
            let registered = dal.fleet_agents().register(agent, &owner).await;
            registered.unwrap().unwrap();
        }
        for (server, agent, taken) in [
            ("0.15.0", "0.15.0", true),
            ("0.16.0", "0.15.0", false),
            ("0.17.0", "0.15.0", false),
            ("0.16.0", "0.16.0", true),
            ("0.17.0", "0.16.0", true),
            ("0.16.0", "0.17.0", true),
        ] {
            let dal = dal.fleet_agents();
            let known = dal.record_heartbeat_as(server, agent, 1, 1).await;
            assert_eq!(known.unwrap(), taken, "agent {agent}, server {server}");
        }
    }

    /// CLOACINA-T-1086: the versions an agent reports at register are on its
    /// row; a register with none clears them.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn the_versions_of_an_agent_are_on_its_row() {
        let (_dir, url) = test_database_file();
        let dal = dal_for(&url).await;
        let owner = key(Some("acme"));
        let mut versioned = reg("versioned", 2);
        versioned.agent_version = Some("0.13.1".to_string());
        versioned.protocol_version = Some(1);
        versioned.plugin_interface_version = Some(8);
        dal.fleet_agents()
            .register(versioned, &owner)
            .await
            .unwrap()
            .unwrap();
        let get = |live: &[FleetAgent]| {
            live.iter()
                .find(|a| a.agent_id == "versioned")
                .cloned()
                .unwrap()
        };
        let live = dal
            .fleet_agents()
            .list_live(std::time::Duration::from_secs(60))
            .await
            .unwrap();
        let row = get(&live);
        assert_eq!(row.agent_version.as_deref(), Some("0.13.1"));
        assert_eq!(row.protocol_version, Some(1));
        assert_eq!(row.plugin_interface_version, Some(8));

        dal.fleet_agents()
            .register(reg("versioned", 2), &owner)
            .await
            .unwrap()
            .unwrap();
        let live = dal
            .fleet_agents()
            .list_live(std::time::Duration::from_secs(60))
            .await
            .unwrap();
        let row = get(&live);
        assert_eq!(row.agent_version, None);
        assert_eq!(row.plugin_interface_version, None);
    }

    /// The multi-replica contract: an agent registers and sends heartbeats
    /// through one DAL handle (replica A). A DIFFERENT DAL handle over the same
    /// database (replica B) sees it, with fresh capacity.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn roster_visible_across_dal_handles() {
        let (_dir, url) = test_database_file();
        let dal_a = dal_for(&url).await;
        let dal_b = DAL::new(Database::new(&url, "", 5));

        dal_a
            .fleet_agents()
            .register(reg("a1", 4), &key(Some("acme")))
            .await
            .unwrap()
            .unwrap();

        // Replica B sees the live agent + its tenant.
        let live = dal_b
            .fleet_agents()
            .list_live(Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].agent_id, "a1");
        assert_eq!(live[0].tenant_id.as_deref(), Some("acme"));
        assert_eq!(live[0].available_capacity, 4);
        assert_eq!(
            dal_b
                .fleet_agents()
                .agent_owner("a1")
                .await
                .unwrap()
                .map(|o| o.tenant_id),
            Some(Some("acme".to_string()))
        );

        // A heartbeat landing on replica B does NOT flap ("not registered").
        assert!(
            dal_b
                .fleet_agents()
                .record_heartbeat("a1", 3, 1)
                .await
                .unwrap()
        );
        let live = dal_a
            .fleet_agents()
            .list_live(Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(live[0].in_flight, 3);
        assert_eq!(live[0].available_capacity, 1);
    }

    /// CLOACINA-T-1027: the row of an agent holds the totals that it reports.
    /// Another handle reads them back. Heartbeats keep them, and a new
    /// registration replaces them. An agent that reports none has none.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn agent_totals_are_stored_and_read_back() {
        let (_dir, url) = test_database_file();
        let dal_a = dal_for(&url).await;
        let dal_b = DAL::new(Database::new(&url, "", 5));
        let gi: u64 = 1 << 30;

        let owner = key(Some("acme"));
        let mut sized = reg("sized", 8);
        sized.cpu_millis = Some(4000);
        sized.memory_bytes = Some(32 * gi);
        dal_a
            .fleet_agents()
            .register(sized, &owner)
            .await
            .unwrap()
            .unwrap();
        dal_a
            .fleet_agents()
            .register(reg("by-hand", 4), &owner)
            .await
            .unwrap()
            .unwrap();

        let live = dal_b
            .fleet_agents()
            .list_live(Duration::from_secs(60))
            .await
            .unwrap();
        let get = |id: &str| live.iter().find(|a| a.agent_id == id).unwrap().clone();
        assert_eq!(get("sized").cpu_millis, Some(4000));
        assert_eq!(get("sized").memory_bytes, Some(32 * gi));
        assert_eq!(get("by-hand").cpu_millis, None);
        assert_eq!(get("by-hand").memory_bytes, None);

        // A heartbeat does not touch the totals.
        assert!(
            dal_b
                .fleet_agents()
                .record_heartbeat("sized", 3, 5)
                .await
                .unwrap()
        );
        let live = dal_a
            .fleet_agents()
            .list_live(Duration::from_secs(60))
            .await
            .unwrap();
        let sized = live.iter().find(|a| a.agent_id == "sized").unwrap();
        assert_eq!(sized.memory_bytes, Some(32 * gi));
        assert_eq!(sized.available_capacity, 5);

        // The agent comes back with no totals (started by hand this time).
        dal_a
            .fleet_agents()
            .register(reg("sized", 8), &owner)
            .await
            .unwrap()
            .unwrap();
        let live = dal_a
            .fleet_agents()
            .list_live(Duration::from_secs(60))
            .await
            .unwrap();
        let sized = live.iter().find(|a| a.agent_id == "sized").unwrap();
        assert_eq!(sized.cpu_millis, None);
        assert_eq!(sized.memory_bytes, None);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn heartbeat_on_unknown_agent_reports_not_registered() {
        let dal = DAL::new(test_database().await);
        assert!(
            !dal.fleet_agents()
                .record_heartbeat("ghost", 0, 0)
                .await
                .unwrap()
        );
        assert_eq!(dal.fleet_agents().agent_owner("ghost").await.unwrap(), None);
    }

    /// CLOACINA-T-1051: an agent that restarts registers again with its own
    /// id and key. The register overwrites the row, and the row stays its own.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn the_owner_registers_again_and_the_row_is_overwritten() {
        let dal = DAL::new(test_database().await);
        let owner = key(Some("t1"));
        dal.fleet_agents()
            .register(reg("a1", 1), &owner)
            .await
            .unwrap()
            .unwrap();
        dal.fleet_agents()
            .record_heartbeat("a1", 1, 0)
            .await
            .unwrap();
        dal.fleet_agents()
            .register(reg("a1", 8), &owner)
            .await
            .unwrap()
            .expect("the owner key registers its id again");
        let live = dal
            .fleet_agents()
            .list_live(Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].max_concurrency, 8);
        assert_eq!(live[0].in_flight, 0, "a register starts the row again");
        assert_eq!(live[0].tenant_id.as_deref(), Some("t1"));
        assert_eq!(live[0].owner_key_id, Some(owner.key_id));
    }

    /// CLOACINA-T-1051: the DAL refuses a register for an id that another
    /// tenant or another key holds, and changes nothing.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_register_for_an_id_that_is_held_is_refused_and_changes_nothing() {
        let dal = DAL::new(test_database().await);
        let owner = key(Some("t1"));
        dal.fleet_agents()
            .register(reg("a1", 2), &owner)
            .await
            .unwrap()
            .unwrap();

        // A key of another tenant.
        assert_eq!(
            dal.fleet_agents()
                .register(reg("a1", 64), &key(Some("t2")))
                .await
                .unwrap(),
            Err(Refusal::OtherTenant)
        );
        // A key with no tenant (a platform admin key has none) registers no
        // agent at all (CLOACINA-T-1118).
        assert_eq!(
            dal.fleet_agents()
                .register(reg("a1", 64), &key(None))
                .await
                .unwrap(),
            Err(Refusal::NoTenant)
        );
        // Another key of the same tenant.
        assert_eq!(
            dal.fleet_agents()
                .register(reg("a1", 64), &key(Some("t1")))
                .await
                .unwrap(),
            Err(Refusal::OtherKey)
        );

        let live = dal
            .fleet_agents()
            .list_live(Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].tenant_id.as_deref(), Some("t1"));
        assert_eq!(live[0].max_concurrency, 2);
        assert_eq!(live[0].owner_key_id, Some(owner.key_id));
        assert_eq!(
            dal.fleet_agents().agent_owner("a1").await.unwrap(),
            Some(AgentOwner {
                tenant_id: Some("t1".to_string()),
                owner_key_id: Some(owner.key_id),
            })
        );
    }

    /// CLOACINA-T-1051: a row from before the owner column has no owner. The
    /// next register by a key of its tenant claims it; a key of another
    /// tenant cannot.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_row_with_no_owner_is_claimed_by_the_next_register_of_its_tenant() {
        let dal = DAL::new(test_database().await);
        let first = key(Some("t1"));
        dal.fleet_agents()
            .register(reg("old", 2), &first)
            .await
            .unwrap()
            .unwrap();
        // Make it a row from before migration 058.
        cloacina::interact_on_backend!(dal, |conn| {
            diesel::update(fleet_agents::table.filter(fleet_agents::agent_id.eq("old")))
                .set(fleet_agents::owner_key_id.eq(None::<UniversalUuid>))
                .execute(conn)
        })
        .unwrap();
        assert_eq!(
            dal.fleet_agents().agent_owner("old").await.unwrap(),
            Some(AgentOwner {
                tenant_id: Some("t1".to_string()),
                owner_key_id: None,
            })
        );

        assert_eq!(
            dal.fleet_agents()
                .register(reg("old", 2), &key(Some("t2")))
                .await
                .unwrap(),
            Err(Refusal::OtherTenant)
        );
        let claimer = key(Some("t1"));
        dal.fleet_agents()
            .register(reg("old", 2), &claimer)
            .await
            .unwrap()
            .expect("a key of the row's tenant claims it");
        assert_eq!(
            dal.fleet_agents()
                .agent_owner("old")
                .await
                .unwrap()
                .unwrap()
                .owner_key_id,
            Some(claimer.key_id)
        );
        // Claimed: the key that registered it before the upgrade is now
        // another key.
        assert_eq!(
            dal.fleet_agents()
                .register(reg("old", 2), &first)
                .await
                .unwrap(),
            Err(Refusal::OtherKey)
        );
    }

    /// An id is free again once the liveness sweep has removed its row.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn an_evicted_agent_id_can_be_registered_by_another_key() {
        let dal = DAL::new(test_database().await);
        dal.fleet_agents()
            .register(reg("a1", 2), &key(Some("t1")))
            .await
            .unwrap()
            .unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(
            dal.fleet_agents()
                .sweep_dead(Duration::ZERO)
                .await
                .unwrap()
                .len(),
            1
        );
        dal.fleet_agents()
            .register(reg("a1", 2), &key(Some("t1")))
            .await
            .unwrap()
            .expect("the id is free");
    }

    /// Recency filter and sweep ownership: a zero-timeout cutoff makes each
    /// row stale. The sweeper evicts it and OWNS it exactly once.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sweep_dead_evicts_stale_rows_once() {
        let (_dir, url) = test_database_file();
        let dal_a = dal_for(&url).await;
        let dal_b = DAL::new(Database::new(&url, "", 5));
        dal_a
            .fleet_agents()
            .register(reg("stale", 2), &key(Some("t1")))
            .await
            .unwrap()
            .unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;

        // Fresh-enough timeout: nothing evicted, agent still live.
        assert!(
            dal_b
                .fleet_agents()
                .sweep_dead(Duration::from_secs(60))
                .await
                .unwrap()
                .is_empty()
        );

        // Zero timeout: the sweep on replica B evicts the agent registered on A.
        let dead = dal_b
            .fleet_agents()
            .sweep_dead(Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(dead.len(), 1);
        assert_eq!(dead[0].agent_id, "stale");
        assert_eq!(dead[0].tenant_id.as_deref(), Some("t1"));

        // Second sweep (any replica) owns nothing — reclaim can't double-fire.
        assert!(
            dal_a
                .fleet_agents()
                .sweep_dead(Duration::ZERO)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            dal_a
                .fleet_agents()
                .list_live(Duration::from_secs(60))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn delete_is_idempotent() {
        let dal = DAL::new(test_database().await);
        dal.fleet_agents()
            .register(reg("a1", 1), &key(Some("t1")))
            .await
            .unwrap()
            .unwrap();
        dal.fleet_agents().delete("a1").await.unwrap();
        dal.fleet_agents().delete("a1").await.unwrap();
        assert!(
            dal.fleet_agents()
                .list_live(Duration::from_secs(60))
                .await
                .unwrap()
                .is_empty()
        );
    }
}
